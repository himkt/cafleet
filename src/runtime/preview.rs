use std::fmt::Write;
use std::time::Instant;

use rusqlite::{Connection, TransactionBehavior};

use crate::broker::{self, MessageRecord, MessageStatus};
use crate::coding_agent::catalog::{ComposerPlan, LiteralFraming};
use crate::coding_agent::detector::{
    ComposerContext, ComposerInspection, ComposerPhase, ComposerSource, ExpectedComposer,
};
use crate::coding_agent::geometry::Headroom;
use crate::coding_agent::{ComposerOperation, Detector};
use crate::db::with_database_budget;
use crate::error::CafleetError;
use crate::time::{Clock, Deadline};

use super::marker::{Marker, close_paste};
use super::{ByteInput, ProgrammaticWrite, PtyIo, Result, ScreenSnapshot, Transport};

fn fold_body(text: &str) -> Option<String> {
    if text.len() > ComposerPlan::MAX_PAYLOAD_BYTES {
        return None;
    }
    let trailing = text.trim_end().len();
    let mut folded = String::new();
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek().is_some_and(|&(_, next)| next == '\n') {
                    chars.next();
                }
                folded.push('⏎');
            }
            '\n' => folded.push('⏎'),
            '\t' => folded.push('␉'),
            '\0'..='\x1f' | '\x7f' => {
                write!(folded, "\\x{:02x}", u32::from(ch)).expect("writing to a String");
            }
            ' ' if index >= trailing => folded.push('␠'),
            ch if ch.is_control() || index >= trailing => {
                write!(folded, "\\u{{{:x}}}", u32::from(ch)).expect("writing to a String");
            }
            _ => folded.push(ch),
        }
        if folded.len() > ComposerPlan::MAX_PAYLOAD_BYTES {
            return None;
        }
    }
    Some(folded)
}

fn header(message: &MessageRecord) -> String {
    format!(
        "[cafleet #{} from #{}] resume your work if something was running",
        message.message_id, message.from_member_id,
    )
}

fn select_literal(
    message: &MessageRecord,
    inspection: &ComposerInspection,
    plan: &ComposerPlan,
    framing: LiteralFraming,
    plain_allowed: impl Fn(&str) -> bool,
) -> Result<Option<(String, Vec<u8>)>> {
    let Some(live) = inspection.live_composer() else {
        return Ok(None);
    };
    let head = header(message);
    let body = fold_body(&message.text).map(|body| format!("{head} | body: {body}"));
    let fetch = std::iter::once_with(|| {
        format!(
            "{head} | fetch: cafleet message show {} --json",
            message.message_id,
        )
    });
    for literal in body.into_iter().chain(fetch) {
        if literal.len() <= plan.max_literal_bytes(framing)
            && (framing != LiteralFraming::Plain || plain_allowed(&literal))
            && live.fits_visible(&literal, framing, Headroom::Zero)
        {
            let bytes = plan.literal_stage(&literal, framing)?;
            return Ok(Some((literal, bytes)));
        }
    }
    Ok(None)
}

pub(super) struct Preview {
    screen: ScreenSnapshot,
    inspection: ComposerInspection,
}

impl Preview {
    pub(super) fn inspect(
        detector: &Detector,
        source: ComposerSource<'_>,
        screen: ScreenSnapshot,
        literal: Option<&str>,
    ) -> Result<Self> {
        let expected = literal.map(|text| [text]);
        let inspection = detector.inspect_composer(
            &screen,
            ComposerContext {
                source,
                phase: if expected.is_some() {
                    ComposerPhase::PreSubmit
                } else {
                    ComposerPhase::Admission
                },
                operation: ComposerOperation::Prompt,
                fit_cols: screen.cols,
                expected: expected.as_ref().map(|chunks| ExpectedComposer {
                    chunks,
                    require_visible_literal: true,
                }),
            },
        )?;
        Ok(Self { screen, inspection })
    }
}

pub(super) struct MessagePty<'a, I, P> {
    pub(super) transport: &'a mut Transport,
    pub(super) outer: &'a mut I,
    pub(super) pty: &'a mut P,
    pub(super) clock: &'a dyn Clock,
}

pub(super) struct DeliveryReport {
    pub(super) reason: &'static str,
    pub(super) diagnostic: Option<(i64, String)>,
}

impl DeliveryReport {
    pub(super) fn held(reason: &'static str) -> Self {
        Self {
            reason,
            diagnostic: None,
        }
    }
}

enum Action {
    Enter,
    Literal {
        id: i64,
        text: String,
        bytes: Vec<u8>,
    },
}

pub(super) struct Delivery<'a> {
    pub(super) recipient: i64,
    pub(super) marker: &'a mut Marker,
    pub(super) plan: &'a ComposerPlan,
    pub(super) framing: LiteralFraming,
    pub(super) allow_stage: bool,
    pub(super) deadline: Instant,
}

impl Delivery<'_> {
    pub(super) fn drive(
        self,
        conn: &mut Connection,
        io: MessagePty<'_, impl ByteInput, impl PtyIo>,
        preview: &Preview,
        plain_allowed: impl Fn(&str) -> bool,
        valid: impl FnOnce(&Connection) -> Result<bool>,
        halted: impl Fn() -> bool,
    ) -> Result<DeliveryReport> {
        let Self {
            recipient,
            marker,
            plan,
            framing,
            allow_stage,
            deadline,
        } = self;
        let Some(proof) = io.transport.take_input_drain() else {
            marker.reset_quiet();
            return Ok(DeliveryReport::held("draining"));
        };
        let Preview { screen, inspection } = preview;
        let text = inspection.chat_text();
        let enter = marker.observe(io.clock.now(), io.transport, screen, text.as_deref());
        if marker.fenced() {
            return Ok(DeliveryReport::held("storage_unavailable"));
        }
        let requires_paste = if marker.busy() {
            marker.requires_paste()
        } else {
            framing == LiteralFraming::BracketedPaste
        };
        if requires_paste && !io.transport.bracketed_paste() {
            marker.reset_quiet();
            return Ok(DeliveryReport::held("paste_disabled"));
        }
        let action = if enter && !halted() {
            Action::Enter
        } else if marker.busy() || text.as_deref() != Some("") || !allow_stage {
            return Ok(DeliveryReport::held("composer_busy"));
        } else if halted() {
            return Ok(DeliveryReport::held("draining"));
        } else {
            let queued = with_database_budget(conn, Deadline::until(deadline), |conn| {
                conn.busy_handler(Some(|_| false))?;
                broker::oldest_queued_message(conn, recipient)
            });
            let Some(message) = (match queued {
                Ok(message) => message,
                Err(cause) if cause.transient_storage() => {
                    return Ok(DeliveryReport::held("storage_unavailable"));
                }
                Err(cause) => return Err(cause),
            }) else {
                return Ok(DeliveryReport::held("ready"));
            };
            let Some((text, bytes)) =
                select_literal(&message, inspection, plan, framing, plain_allowed)?
            else {
                return Ok(DeliveryReport::held("composer_too_small"));
            };
            Action::Literal {
                id: message.message_id,
                text,
                bytes,
            }
        };

        let mut may_have_written = false;
        let mut short = None;
        let mut uncertain_frame = false;
        let mut report = DeliveryReport::held("ready");
        let progress = with_database_budget(conn, Deadline::until(deadline), |conn| {
            conn.busy_handler(Some(|_| false))?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !valid(&tx)? {
                marker.reset_quiet();
                return Ok(());
            }
            let bytes = match &action {
                Action::Enter => plan.submit(),
                Action::Literal { id, bytes, .. } => {
                    if broker::queued_head_id(&tx, recipient)? != Some(*id) {
                        return Ok(());
                    }
                    bytes
                }
            };
            if halted()
                || !io
                    .transport
                    .preview_ready(&proof, io.outer, io.pty, deadline)?
                || halted()
            {
                marker.reset_quiet();
                return Ok(());
            }
            let write = io.transport.write_preview(&proof, io.pty, bytes, deadline);
            if matches!(write, Err(CafleetError::DeadlineExceeded)) {
                marker.reset_quiet();
                return Ok(());
            }
            let unwritten = matches!(write, Ok(ProgrammaticWrite::Pending));
            match &action {
                Action::Enter => {
                    marker.attempt(io.transport, unwritten);
                    let diagnostic = match write {
                        Ok(ProgrammaticWrite::Partial { bytes }) => {
                            Some(format!("short message Enter write after {bytes} bytes"))
                        }
                        Err(cause) => Some(format!(
                            "uncertain message Enter write: {}",
                            cause.message()
                        )),
                        _ => None,
                    };
                    if let Some(diagnostic) = diagnostic {
                        report.diagnostic = Some((
                            marker
                                .message_id()
                                .expect("Enter requires a staged message"),
                            diagnostic,
                        ));
                    }
                    return Ok(());
                }
                Action::Literal { .. } if unwritten => return Ok(()),
                Action::Literal { id, text, .. } => {
                    may_have_written = true;
                    marker.stage(*id, text, io.transport, framing);
                    let status = match write {
                        Ok(ProgrammaticWrite::Complete { .. }) => MessageStatus::Sent,
                        outcome => {
                            marker.cancel();
                            let diagnostic = match outcome {
                                Ok(ProgrammaticWrite::Partial { bytes }) => {
                                    short = Some(bytes);
                                    format!("short message literal write after {bytes} bytes")
                                }
                                Err(cause) => {
                                    uncertain_frame = framing == LiteralFraming::BracketedPaste;
                                    format!("uncertain message literal write: {}", cause.message())
                                }
                                _ => unreachable!(
                                    "complete and zero-byte writes have their own disposition"
                                ),
                            };
                            report.diagnostic = Some((*id, diagnostic));
                            MessageStatus::ManualOnly
                        }
                    };
                    broker::record_message_write(&tx, *id, status, &io.clock.wall_stamp())?;
                }
            }
            tx.commit()?;
            Ok(())
        });

        let cleanup = match (&action, short) {
            (Action::Literal { bytes, .. }, Some(written)) => {
                close_paste(io.pty, io.clock, bytes, written)
            }
            _ if uncertain_frame => Err(super::error("uncertain bracketed paste framing")),
            _ => Ok(()),
        };
        match progress {
            Err(cause) if may_have_written => {
                marker.fence();
                let Action::Literal { id, .. } = action else {
                    unreachable!("literal changed storage")
                };
                report = DeliveryReport {
                    reason: "storage_unavailable",
                    diagnostic: Some((
                        id,
                        format!("message write could not be recorded: {}", cause.message()),
                    )),
                };
            }
            Err(cause) if cause.transient_storage() => {
                marker.reset_quiet();
                report.reason = "storage_unavailable";
            }
            Err(cause) => return Err(cause),
            Ok(()) => {}
        }
        if let Err(cause) = cleanup {
            return Err(match report.diagnostic {
                Some((id, diagnostic)) => {
                    cause.with_diagnostic(format!("message {id}: {diagnostic}"))
                }
                None => cause,
            });
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_selects_the_first_fitting_rendered_line_and_keeps_blocked_messages_queued() {
        use crate::broker::MessageStatus::{Queued, Sent};
        use crate::runtime::service::test_support::scenario::{Paint, Runner, Step};
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::Duration;

        const BODY: &str = "界\r\n\x1b\x1b\x1b\x1b\x1b\x1b\x1b\x1b";
        #[derive(Debug)]
        enum Fit {
            Both,
            FetchOnly,
            Neither,
        }
        let cases = [(Fit::Both, 120), (Fit::FetchOnly, 105), (Fit::Neither, 96)];
        for (fit, limit) in cases {
            let mut runner = Runner::synthetic_with(Rc::new(Cell::new(Paint::Empty)), |composer| {
                composer["submission"]["prompt"]["plain_literal_limit"] =
                    serde_json::json!({"unit":"bytes","max":limit});
            });
            runner.step(Step::Message(BODY));
            runner.run_for(Duration::from_secs(3));
            let message = runner.message(BODY);
            let head = format!(
                "[cafleet #{} from #{}] resume your work if something was running",
                message.message_id, message.from_member_id
            );
            let (expected, status) = match fit {
                Fit::Both => (format!("{head} | body: 界⏎{}", "\\x1b".repeat(8)), Sent),
                Fit::FetchOnly => (
                    format!(
                        "{head} | fetch: cafleet message show {} --json",
                        message.message_id
                    ),
                    Sent,
                ),
                Fit::Neither => (String::new(), Queued),
            };
            assert_eq!(runner.child.written, expected.as_bytes(), "{fit:?}");
            assert_eq!(message.status, status, "{fit:?}");
            assert_eq!(message.text, BODY, "{fit:?}");
        }
    }

    #[test]
    fn folded_message_bodies_make_line_breaks_controls_and_trailing_whitespace_visible() {
        for (name, body, expected) in [
            ("Unicode", "日本語 🦀", "日本語 🦀"),
            ("line breaks", "a\r\nb\nc\rd", "a⏎b⏎c⏎d"),
            ("controls", "a\tb\x1b\x7f", "a␉b\\x1b\\x7f"),
            ("trailing whitespace", "two words \t ", "two words␠␉␠"),
        ] {
            assert_eq!(fold_body(body).as_deref(), Some(expected), "{name}");
        }
    }

    #[test]
    fn folded_message_bodies_enforce_the_limit_on_rendered_bytes() {
        for (name, input, input_bytes) in [("ASCII", "a", 1), ("control escapes", "\x1b", 4)] {
            let exact = input.repeat(ComposerPlan::MAX_PAYLOAD_BYTES / input_bytes);
            assert_eq!(
                fold_body(&exact).unwrap().len(),
                ComposerPlan::MAX_PAYLOAD_BYTES,
                "{name}"
            );
            assert!(fold_body(&format!("{exact}{input}")).is_none(), "{name}");
        }
    }
}
