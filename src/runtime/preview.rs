use std::fmt::Write;
use std::time::{Duration, Instant};

use rusqlite::{Connection, TransactionBehavior};

use crate::broker::{self, MessageRecord, MessageStatus};
use crate::coding_agent::detector::{
    ComposerContext, ComposerInspection, ComposerPhase, ComposerSource,
};
use crate::coding_agent::terminal::{ComposerPlan, LiteralFraming};
use crate::coding_agent::{ComposerOperation, Detector};
use crate::db::with_database_budget;
use crate::error::CafleetError;
use crate::time::{Clock, Deadline};

use super::marker::{Marker, close_paste, notification_header};
use super::transport::PreviewReadiness;
use super::{ByteInput, ProgrammaticWrite, PtyIo, Result, ScreenSnapshot, Transport};

#[derive(Default)]
pub(super) struct PreviewSchedule {
    inbox_at: Option<Instant>,
    draft_at: Option<Instant>,
    #[cfg(test)]
    inbox_disabled: bool,
}

pub(super) struct PreviewDue {
    pub(super) inbox: bool,
    pub(super) draft: bool,
}

impl PreviewSchedule {
    pub(super) fn due(&mut self, now: Instant, occupied: bool) -> PreviewDue {
        if !occupied {
            self.released();
        }
        #[cfg(not(test))]
        let inbox_enabled = true;
        #[cfg(test)]
        let inbox_enabled = !self.inbox_disabled;
        let inbox = inbox_enabled && self.inbox_at.is_none_or(|at| now >= at);
        let draft = occupied && self.draft_at.is_none_or(|at| now >= at);
        if inbox {
            self.inbox_at = Some(now + Duration::from_millis(250));
        }
        if draft {
            self.draft_at = Some(now + Duration::from_millis(50));
        }
        PreviewDue { inbox, draft }
    }

    pub(super) fn released(&mut self) {
        self.draft_at = None;
    }

    #[cfg(test)]
    pub(super) fn without_inbox() -> Self {
        Self {
            inbox_disabled: true,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn wakes(&self, now: Instant) -> [Option<Instant>; 2] {
        [
            (!self.inbox_disabled).then_some(self.inbox_at.unwrap_or(now)),
            self.draft_at,
        ]
    }
}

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

fn select_literal(
    message: &MessageRecord,
    inspection: &ComposerInspection,
    plan: &ComposerPlan,
    framing: LiteralFraming,
    plain_allowed: impl Fn(&str) -> bool,
) -> Result<Option<Vec<u8>>> {
    let header = notification_header(message.message_id, message.from_member_id);
    let head = format!("{header} resume your work if something was running");
    let body = fold_body(&message.text).map(|body| format!("{head} | body: {body}"));
    let fetch = std::iter::once_with(|| {
        format!(
            "{head} | fetch: cafleet message show {} --json",
            message.message_id,
        )
    });
    for literal in body.into_iter().chain(fetch) {
        if let Some(literal) = inspection.insertion(&literal, framing)
            && literal.len() <= plan.max_literal_bytes(framing)
            && (framing != LiteralFraming::Plain || plain_allowed(&literal))
        {
            return Ok(Some(plan.literal_stage(&literal, framing)?));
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
        occupied: bool,
    ) -> Result<Self> {
        #[cfg(test)]
        test_support::record_inspection();
        let inspection = detector.inspect_composer(
            &screen,
            ComposerContext {
                source,
                phase: if occupied {
                    ComposerPhase::PreSubmit
                } else {
                    ComposerPhase::Admission
                },
                operation: ComposerOperation::Prompt,
                fit_cols: screen.cols,
                expected: None,
            },
        )?;
        Ok(Self { screen, inspection })
    }

    pub(super) fn chat_editor(&self) -> bool {
        use crate::coding_agent::detector::ComposerGuard;
        use crate::coding_agent::terminal::ComposerMode;
        matches!(
            self.inspection.guard,
            ComposerGuard::Clear | ComposerGuard::Queue
        ) && self
            .inspection
            .editor
            .as_ref()
            .is_some_and(|e| e.mode == ComposerMode::Chat && !e.clipped && !e.scrolled)
    }

    pub(super) fn verified_empty(&self) -> bool {
        self.inspection
            .notification()
            .is_some_and(|editor| editor.complete && editor.text.is_empty())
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
        sender: i64,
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
    pub(super) resize_pending: &'a dyn Fn() -> bool,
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
            resize_pending,
        } = self;
        marker.track(io.transport);
        let Some(proof) = io.transport.take_input_drain() else {
            if !io.transport.manual_input_pending() {
                marker.reset_quiet();
            }
            return Ok(DeliveryReport::held("draining"));
        };
        marker.track_observation_gaps(proof.observation_gap_count());
        let Preview { screen, inspection } = preview;
        if halted() {
            marker.reset_quiet();
            return Ok(DeliveryReport::held("draining"));
        }
        if !io.transport.preview_screen_current() || io.transport.manual_input_pending() {
            return Ok(DeliveryReport::held("draining"));
        }
        let editor = inspection.notification();
        let requires_paste = if marker.busy() {
            marker.requires_paste()
        } else {
            framing == LiteralFraming::BracketedPaste
        };
        if requires_paste && !io.transport.bracketed_paste() {
            marker.reset_quiet();
            return Ok(DeliveryReport::held("paste_disabled"));
        }
        let enter = marker.observe(io.clock.now(), io.transport, screen, editor);
        if marker.fenced() {
            return Ok(DeliveryReport::held("storage_unavailable"));
        }
        let action = if enter {
            Action::Enter
        } else if marker.busy() || !allow_stage || !editor.is_some_and(|editor| editor.admission) {
            return Ok(DeliveryReport::held("composer_busy"));
        } else {
            if framing == LiteralFraming::BracketedPaste && !io.transport.bracketed_paste() {
                return Ok(DeliveryReport::held("paste_disabled"));
            }
            if resize_pending() {
                return Ok(DeliveryReport::held("draining"));
            }
            let queued = with_database_budget(conn, Deadline::until(deadline), |conn| {
                conn.busy_handler(Some(|_| false))?;
                #[cfg(test)]
                test_support::record_head_read();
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
            let Some(bytes) = select_literal(&message, inspection, plan, framing, plain_allowed)?
            else {
                return Ok(DeliveryReport::held("composer_too_small"));
            };
            Action::Literal {
                id: message.message_id,
                sender: message.from_member_id,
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
            if halted() {
                marker.reset_quiet();
                return Ok(());
            }
            if resize_pending() {
                report.reason = "draining";
                return Ok(());
            }
            let readiness = io
                .transport
                .preview_ready(&proof, io.outer, io.pty, deadline)?;
            if halted() || matches!(readiness, PreviewReadiness::Changed) {
                marker.reset_quiet();
                return Ok(());
            }
            if resize_pending() {
                report.reason = "draining";
                return Ok(());
            }
            if matches!(readiness, PreviewReadiness::Interrupted) {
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
                    Ok(())
                }
                Action::Literal { .. } if unwritten => Ok(()),
                Action::Literal { id, sender, .. } => {
                    may_have_written = true;
                    let status = match write {
                        Ok(ProgrammaticWrite::Complete { .. }) => MessageStatus::Sent,
                        outcome => {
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
                            MessageStatus::Uncertain
                        }
                    };
                    let complete = status == MessageStatus::Sent;
                    let recorded =
                        broker::record_message_write(&tx, *id, status, &io.clock.wall_stamp())
                            .and_then(|()| tx.commit().map_err(Into::into));
                    if complete && recorded.is_ok() {
                        marker.stage(*id, *sender, io.transport, framing);
                    } else {
                        marker.hold_possible_write(*id, *sender, io.transport, framing);
                    }
                    recorded
                }
            }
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
pub(crate) mod test_support {
    use std::cell::Cell;

    pub(crate) fn multipart_payload<'a>(
        literal: &'a str,
        message: &crate::broker::MessageRecord,
    ) -> (&'a str, usize, usize) {
        let envelope = format!(
            "[cafleet #{} from #{}] resume your work if something was running | part: ",
            message.message_id, message.from_member_id,
        );
        let (payload, number) = literal
            .strip_prefix(&envelope)
            .and_then(|text| text.strip_suffix(']'))
            .and_then(|text| text.rsplit_once(" ["))
            .expect("the notification carries a numbered payload");
        let (index, total) = number.split_once('/').expect("the suffix has index/total");
        let index: usize = index.parse().expect("a decimal index");
        let total: usize = total.parse().expect("a decimal total");
        assert_eq!(number, format!("{index}/{total}"));
        assert!(total >= 2 && (1..=total).contains(&index));
        assert!(!payload.is_empty());
        (payload, index, total)
    }

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub(crate) struct Counts {
        pub(crate) inspections: usize,
        pub(crate) head_reads: usize,
    }

    thread_local! {
        static COUNTS: Cell<Counts> = const { Cell::new(Counts { inspections: 0, head_reads: 0 }) };
    }

    pub(super) fn record_inspection() {
        COUNTS.update(|mut counts| {
            counts.inspections += 1;
            counts
        });
    }

    pub(super) fn record_head_read() {
        COUNTS.update(|mut counts| {
            counts.head_reads += 1;
            counts
        });
    }

    pub(crate) fn take_counts() -> Counts {
        COUNTS.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding_agent::CodingAgent;

    fn measured_director_pty(
        agent: CodingAgent,
    ) -> &'static crate::coding_agent::terminal::DirectorPty {
        let version = match agent {
            CodingAgent::Claude => "2.1.337",
            CodingAgent::Codex => "0.177.3",
            CodingAgent::Opencode => "2.4.5",
        };
        agent
            .director_pty(version)
            .expect("the measured Director frontend is supported")
    }
    use crate::runtime::observation::{InputEligibility, ObservationHealth, Visibility};
    use crate::runtime::service::test_support::scenario::codex_composer_frame;
    use crate::runtime::transport::ScreenObserver;
    use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty};
    use crate::runtime::{TerminalSize, TransportLimits};
    use crate::time::test_support::TestClock;
    use std::cell::Cell;
    use std::sync::Arc;

    const HEADER: &str = "[cafleet #42 from #2]";

    #[derive(Default)]
    struct ReplayObserver {
        gap_count: u64,
    }

    impl ScreenObserver for ReplayObserver {
        fn observe(&mut self, _: &ScreenSnapshot) -> Result<()> {
            Ok(())
        }

        fn input_health(&self) -> ObservationHealth {
            ObservationHealth {
                visibility: Visibility::NotVisible,
                eligibility: InputEligibility::ComposerEmpty,
                degraded: false,
                diagnostic: None,
                gap_count: self.gap_count,
                pending_count: 0,
                writer_diagnostic: None,
                gap_open_since: None,
                geometry: None,
            }
        }

        fn parser_failure(&mut self) -> Result<()> {
            panic!("the replay bytes must parse successfully");
        }
    }

    struct Replay<'a> {
        clock: Arc<TestClock>,
        conn: Connection,
        marker: Marker,
        transport: Transport,
        pty: FakePty,
        outer: FakeInput,
        display: FakeDisplay,
        observer: ReplayObserver,
        detector: Detector,
        plan: ComposerPlan,
        source: ComposerSource<'a>,
        framing: LiteralFraming,
        resize_pending: Cell<bool>,
        recipient: Option<i64>,
    }

    impl<'a> Replay<'a> {
        fn new(
            agent: CodingAgent,
            version: &str,
            source: ComposerSource<'a>,
            size: TerminalSize,
            framing: LiteralFraming,
        ) -> Self {
            let clock = crate::runtime::test_support::virtual_clock();
            let transport = Transport::new(
                size,
                TransportLimits {
                    input_bytes: 65536,
                    display_bytes: 65536,
                    bytes_per_tick: 65536,
                },
                clock.clone(),
            )
            .unwrap();
            let mut marker = Marker::new();
            marker.stage(42, 2, &transport, framing);
            Self {
                clock,
                conn: crate::db::test_support::initialized_memory_conn(),
                marker,
                transport,
                pty: FakePty::new(b"", 65536),
                outer: FakeInput::default(),
                display: FakeDisplay::default(),
                observer: ReplayObserver::default(),
                detector: Detector::new(agent, Some(version)),
                plan: agent.composer_plan(ComposerOperation::Prompt).unwrap(),
                source,
                framing,
                resize_pending: Cell::new(false),
                recipient: None,
            }
        }

        fn resize(&mut self, size: TerminalSize) {
            self.transport.resize(&mut self.pty, size).unwrap();
        }

        fn queue(&mut self, body: &str) -> MessageRecord {
            use crate::broker::fleets::test_support::create_fleet_fixture;
            use crate::broker::members::test_support::register;

            let (fleet, sender) = create_fleet_fixture(&mut self.conn, "preview replay");
            let recipient = register(&mut self.conn, fleet, "recipient", Some("%1"));
            self.recipient = Some(recipient);
            self.marker = Marker::new();
            broker::send_message(&mut self.conn, sender, recipient, body).unwrap()
        }

        fn drain(&mut self, advance: u64, bytes: &[u8]) -> (Preview, Instant) {
            self.clock.advance(Duration::from_millis(advance));
            if !bytes.is_empty() {
                self.pty.output.chunks.push_back(bytes.to_vec());
            }
            let deadline = self.clock.now() + Duration::from_millis(200);
            let drain = self
                .transport
                .quiesce_for_input(
                    &mut self.outer,
                    &mut self.pty,
                    &mut self.display,
                    &mut self.observer,
                    deadline,
                )
                .unwrap();
            assert!(matches!(
                drain,
                crate::runtime::transport::InputDrain::Quiescent
            ));
            let preview = Preview::inspect(
                &self.detector,
                self.source,
                self.transport.snapshot(),
                self.marker.busy(),
            )
            .unwrap();
            (preview, deadline)
        }

        fn deliver(
            &mut self,
            preview: &Preview,
            deadline: Instant,
            halted: bool,
        ) -> DeliveryReport {
            self.deliver_with_validation(preview, deadline, halted, |_| Ok(true))
        }

        fn deliver_with_validation(
            &mut self,
            preview: &Preview,
            deadline: Instant,
            halted: bool,
            valid: impl FnOnce(&Cell<bool>) -> Result<bool>,
        ) -> DeliveryReport {
            let resize_pending = &self.resize_pending;
            Delivery {
                recipient: self.recipient.unwrap_or(42),
                marker: &mut self.marker,
                plan: &self.plan,
                framing: self.framing,
                allow_stage: self.recipient.is_some(),
                deadline,
                resize_pending: &|| resize_pending.get(),
            }
            .drive(
                &mut self.conn,
                MessagePty {
                    transport: &mut self.transport,
                    outer: &mut self.outer,
                    pty: &mut self.pty,
                    clock: self.clock.as_ref(),
                },
                preview,
                |_| true,
                |_| valid(resize_pending),
                || halted,
            )
            .unwrap()
        }

        fn step(
            &mut self,
            advance: u64,
            bytes: &[u8],
            halted: bool,
        ) -> (Option<String>, &'static str) {
            let (preview, deadline) = self.drain(advance, bytes);
            let report = self.deliver(&preview, deadline, halted);
            (
                preview
                    .inspection
                    .notification()
                    .map(|draft| draft.text.clone()),
                report.reason,
            )
        }
    }

    #[test]
    fn preview_schedule_advances_independent_deadlines_from_due_turns() {
        use std::time::Duration;

        let clock = crate::runtime::test_support::virtual_clock();
        let mut schedule = PreviewSchedule::default();
        for (name, advance, occupied, inbox, draft) in [
            ("first live turn", 0, false, true, false),
            ("first occupied turn", 1, true, false, true),
            ("49 ms since draft inspection", 49, true, false, false),
            ("50 ms since draft inspection", 1, true, false, true),
            ("249 ms since inbox admission", 198, true, false, true),
            ("250 ms since inbox admission", 1, true, true, false),
            ("late coincident turn", 750, true, true, true),
            ("no catch-up at same instant", 0, true, false, false),
            ("next draft inspection", 50, true, false, true),
        ] {
            clock.advance(Duration::from_millis(advance));
            let due = schedule.due(clock.now(), occupied);
            assert_eq!((due.inbox, due.draft), (inbox, draft), "{name}");
        }
    }

    #[test]
    fn preview_schedule_makes_a_restaged_draft_due_even_after_immediate_restage() {
        use std::time::Duration;

        let clock = crate::runtime::test_support::virtual_clock();
        let mut schedule = PreviewSchedule::default();
        let due = schedule.due(clock.now(), true);
        assert!(due.inbox && due.draft);
        schedule.released();
        let due = schedule.due(clock.now(), true);
        assert!(!due.inbox && due.draft);
        clock.advance(Duration::from_millis(1));
        let due = schedule.due(clock.now(), false);
        assert!(!due.inbox && !due.draft);
        let due = schedule.due(clock.now(), true);
        assert!(!due.inbox && due.draft);
    }

    fn native_wrap_frame(agent: CodingAgent, fixture: &str, cols: u16, body: &str) -> Vec<u8> {
        use crate::coding_agent::detector::test_support::fixture_bytes;
        use crate::coding_agent::terminal::test_support::bundled_fixture_value;

        let mut screen = bundled_fixture_value(fixture).clone();
        let width = usize::from(cols);
        let (first_row, first_prefix, continuation_prefix) = match agent {
            CodingAgent::Claude => (34, "❯\u{a0}", "  "),
            CodingAgent::Opencode => (3, "┃ ", "┃ "),
            CodingAgent::Codex => unreachable!("Codex uses a synthetic composer frame"),
        };
        let (first, second) = body.split_at(width - first_prefix.chars().count() - 2);
        let first = format!("{first_prefix}{first}");
        let second = format!("{continuation_prefix}{second}");
        screen["cols"] = cols.into();
        screen["cursor_row"] = (first_row + 1).into();
        screen["cursor_col"] = second.chars().count().into();
        let lines = screen["lines"].as_array_mut().unwrap();
        for line in lines.iter_mut() {
            *line = line
                .as_str()
                .unwrap()
                .chars()
                .take(width)
                .collect::<String>()
                .into();
        }
        lines[first_row] = first.into();
        lines[first_row + 1] = second.into();
        let styles = screen["cell_styles"].as_array_mut().unwrap();
        styles.retain(|run| run["start_col"].as_u64().unwrap() < u64::from(cols));
        for run in styles {
            run["end_col"] = run["end_col"].as_u64().unwrap().min(u64::from(cols)).into();
        }
        fixture_bytes(
            &screen,
            |_| {},
            screen["alternate_screen"].as_bool().unwrap(),
            None,
        )
    }

    #[test]
    fn wrapped_replays_submit_on_the_first_verified_resize_repaint() {
        let wide = TerminalSize {
            rows: 39,
            cols: 120,
        };
        for &agent in CodingAgent::all() {
            let narrow = TerminalSize {
                rows: wide.rows,
                cols: if agent == CodingAgent::Codex {
                    105
                } else {
                    115
                },
            };
            let (version, frame, resized) = match agent {
                CodingAgent::Claude | CodingAgent::Opencode => {
                    let (version, fixture) = if agent == CodingAgent::Claude {
                        ("2.1.325", "claude-2.1.325-director-wrap-tmux-120-1")
                    } else {
                        ("2.3.0", "opencode-2.3.0-director-wrap-tmux-120-1")
                    };
                    let body = format!("{HEADER} {}Z", "a".repeat(170));
                    (
                        version,
                        native_wrap_frame(agent, fixture, wide.cols, &body),
                        native_wrap_frame(agent, fixture, narrow.cols, &body),
                    )
                }
                CodingAgent::Codex => {
                    let literal = format!("{HEADER} {}end", "wrapped draft ".repeat(12));
                    let frame = codex_composer_frame(wide, &literal);
                    let resized = codex_composer_frame(narrow, &literal);
                    ("0.177.3", frame, resized)
                }
            };
            let director_pty = measured_director_pty(agent);
            for (source_name, source) in [
                ("Director", ComposerSource::Director(director_pty)),
                ("member", ComposerSource::Member),
            ] {
                for (kind, split) in [("coalesced", false), ("split", true)] {
                    let name = format!("{} {source_name} {kind}", agent.name());
                    let mut replay =
                        Replay::new(agent, version, source, wide, LiteralFraming::Plain);
                    let (preview, _) = replay.drain(0, &frame);
                    let text = preview
                        .inspection
                        .notification()
                        .map(|draft| draft.text.as_str());
                    assert!(
                        text.is_some_and(|text| text.starts_with(HEADER)),
                        "{name}: {text:?}"
                    );
                    assert!(
                        replay.pty.written.is_empty() && replay.marker.busy(),
                        "{name}"
                    );
                    replay.resize(narrow);
                    if split {
                        let (text, _) = replay.step(900, b"\x1b[0m", false);
                        assert!(
                            text.as_deref().is_some_and(|text| text.starts_with(HEADER)),
                            "{name}: {text:?}"
                        );
                        assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
                        assert!(replay.marker.busy(), "{name}");
                        replay.step(50, b"", false);
                        assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
                        assert!(replay.marker.busy(), "{name}");
                    }
                    let repaint_advance = if split { 0 } else { 900 };
                    let (text, _) = replay.step(repaint_advance, &resized, false);
                    assert!(
                        text.as_deref().is_some_and(|text| text.starts_with(HEADER)),
                        "{name}: {text:?}"
                    );
                    assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
                    replay.step(2000, b"", false);
                    assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
                }
            }
        }
    }

    #[test]
    fn a_changed_tail_after_split_resize_submits_once_without_a_full_repaint() {
        let wide = TerminalSize {
            rows: 39,
            cols: 120,
        };
        for &agent in CodingAgent::all() {
            let narrow = TerminalSize {
                rows: wide.rows,
                cols: 115,
            };
            let (version, frame, first_row) = match agent {
                CodingAgent::Claude => (
                    "2.1.337",
                    native_wrap_frame(
                        agent,
                        "claude-2.1.325-director-wrap-tmux-120-1",
                        wide.cols,
                        &format!("{HEADER} {}", "a".repeat(170)),
                    ),
                    35,
                ),
                CodingAgent::Opencode => (
                    "2.4.5",
                    native_wrap_frame(
                        agent,
                        "opencode-2.3.0-director-wrap-tmux-120-1",
                        wide.cols,
                        &format!("{HEADER} {}", "a".repeat(170)),
                    ),
                    4,
                ),
                CodingAgent::Codex => (
                    "0.177.3",
                    codex_composer_frame(wide, &format!("{HEADER} {}", "aa ".repeat(60))),
                    wide.rows - 3,
                ),
            };
            let director_pty = measured_director_pty(agent);
            for (role, source) in [
                ("Director", ComposerSource::Director(director_pty)),
                ("member", ComposerSource::Member),
            ] {
                let name = format!("{} {role}", agent.name());
                let mut replay = Replay::new(agent, version, source, wide, LiteralFraming::Plain);
                replay.drain(0, &frame);
                replay.resize(narrow);
                replay.drain(500, b"\x1b[0m");
                let (row, col) = replay.transport.snapshot().cursor.expect("painted cursor");
                let tail_col = HEADER.len() + 4;
                let update = format!("\x1b[{first_row};{tail_col}HX\x1b[{};{}H", row + 1, col + 1);
                let (preview, deadline) = replay.drain(400, update.as_bytes());
                let visible = &preview
                    .inspection
                    .notification()
                    .unwrap_or_else(|| panic!("{name}: valid header after a tail-only repaint"))
                    .text;
                assert!(
                    visible.starts_with(&format!("{HEADER} X")),
                    "{name}: {visible:?}"
                );
                replay.deliver(&preview, deadline, false);
                assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
                replay.step(1000, b"", false);
                assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
            }
        }
    }

    #[test]
    fn resize_release_uses_the_first_eligible_empty_frame_after_a_hold() {
        let wide = TerminalSize {
            rows: 39,
            cols: 120,
        };
        let narrow = TerminalSize {
            rows: 39,
            cols: 115,
        };
        let literal = HEADER;
        let visible = [
            codex_composer_frame(wide, literal).as_slice(),
            b"\x1b[?2004h",
        ]
        .concat();
        let empty = codex_composer_frame(narrow, "");

        for (name, stopped_bytes, halted, reason) in [
            (
                "paste disabled",
                b"\x1b[?2004l".as_slice(),
                false,
                "paste_disabled",
            ),
            ("turn halted", b"".as_slice(), true, "draining"),
        ] {
            let mut replay = Replay::new(
                CodingAgent::Codex,
                "0.177.3",
                ComposerSource::Member,
                wide,
                LiteralFraming::BracketedPaste,
            );
            assert_eq!(
                replay.step(0, &visible, false).0.as_deref(),
                Some(literal),
                "{name}"
            );
            assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
            replay.resize(narrow);
            let held_frame = [empty.as_slice(), stopped_bytes].concat();
            assert_eq!(replay.step(50, &held_frame, halted).1, reason, "{name}");
            assert!(replay.marker.busy(), "{name}");
            replay.observer.gap_count = 1;
            replay.step(50, b"\x1b[?2004h", false);
            assert!(!replay.marker.busy(), "{name}");
            assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
        }
    }

    #[test]
    fn late_manual_input_invalidates_the_final_write_proof_after_resize() {
        let wide = TerminalSize {
            rows: 39,
            cols: 120,
        };
        let narrow = TerminalSize {
            rows: 39,
            cols: 105,
        };
        let literal = HEADER;
        let mut replay = Replay::new(
            CodingAgent::Codex,
            "0.177.3",
            ComposerSource::Member,
            wide,
            LiteralFraming::Plain,
        );
        replay.resize(narrow);
        let frame = codex_composer_frame(narrow, literal);
        let (preview, deadline) = replay.drain(0, &frame);
        assert_eq!(
            preview
                .inspection
                .notification()
                .map(|draft| draft.text.as_str()),
            Some(literal)
        );
        replay.outer.chunks.push_back(b"x".to_vec());
        replay.deliver(&preview, deadline, false);
        assert!(replay.pty.written.is_empty());
        assert!(replay.marker.busy());
        replay.step(0, b"", false);
        assert_eq!(replay.pty.written, b"x");
        replay.step(50, b"", false);
        assert_eq!(replay.pty.written, b"x");
        replay.step(0, &frame, false);
        assert_eq!(
            replay.pty.written,
            [b"x".as_slice(), replay.plan.submit()].concat()
        );
        assert!(replay.marker.busy());
    }

    #[test]
    fn clipped_whitespace_holds_enter_until_a_repaint_verifies_ordinary_chat() {
        let size = TerminalSize {
            rows: 39,
            cols: 120,
        };
        let row = size.rows - 2;
        let mut clipped = codex_composer_frame(size, "   ");
        clipped.extend(format!("\x1b[{row};{}H\x1b[2m↓\x1b[0m\x1b[{row};6H", size.cols).as_bytes());
        let director_pty = measured_director_pty(CodingAgent::Codex);
        for (role, source) in [
            ("Director", ComposerSource::Director(director_pty)),
            ("member", ComposerSource::Member),
        ] {
            let mut free = Replay::new(
                CodingAgent::Codex,
                "0.177.3",
                source,
                size,
                LiteralFraming::Plain,
            );
            let queued = free.queue("notification waiting for verified chat");
            free.step(0, &clipped, false);
            free.step(600_001, b"", false);
            assert!(free.pty.written.is_empty(), "{role}");
            assert!(!free.marker.busy(), "{role}");
            assert_eq!(
                broker::get_message(&free.conn, queued.message_id).unwrap(),
                queued,
                "{role}"
            );
            for (name, draft, submits) in [
                ("slash command", "   /status", false),
                ("bang command", "   !echo", false),
                ("ordinary chat", "   sample draft", true),
            ] {
                let mut replay = Replay::new(
                    CodingAgent::Codex,
                    "0.177.3",
                    source,
                    size,
                    LiteralFraming::Plain,
                );
                replay.step(0, &clipped, false);
                replay.step(600_001, b"", false);
                assert!(replay.pty.written.is_empty(), "{role}: {name}");
                assert!(replay.marker.busy(), "{role}: {name}");

                replay.step(0, &codex_composer_frame(size, draft), false);
                replay.step(599_999, b"", false);
                assert!(replay.pty.written.is_empty(), "{role}: {name}");
                replay.step(1, b"", false);
                let expected = if submits { replay.plan.submit() } else { b"" };
                assert_eq!(replay.pty.written, expected, "{role}: {name}");
            }
        }
    }

    fn opencode_editor_frame(cols: u16, drafts: &[&str]) -> Vec<u8> {
        use std::fmt::Write;

        let width = usize::from(cols);
        let mut frame = format!("\x1b[2J\x1b[1;1H\x1b[38;2;255;255;255m{:width$}", "");
        for (index, text) in drafts.iter().enumerate() {
            let row = index + 2;
            let inner = width - 2;
            write!(
                frame,
                "\x1b[{row};1H\x1b[38;2;239;108;108m┃\x1b[38;2;255;255;255m {text:inner$}"
            )
            .unwrap();
        }
        let bottom = drafts.len() + 2;
        write!(frame, "\x1b[{bottom};1H{:width$}", "").unwrap();
        write!(
            frame,
            concat!(
                "\x1b[{};1H\x1b[38;2;239;108;108mcafleet-ask\x1b[38;2;128;128;128m · ",
                "\x1b[38;2;255;255;255mGPT-6 Luna\x1b[38;2;128;128;128m · 10.9K (1%) · OpenCode Go · ",
                "\x1b[38;2;255;255;255mctrl+p\x1b[38;2;128;128;128m menu\x1b[0m\x1b[{};{}H"
            ),
            bottom + 1,
            bottom - 1,
            drafts.last().expect("frame contains an editor row").len() + 3
        )
        .unwrap();
        frame.into_bytes()
    }

    #[test]
    fn full_opencode_window_holds_both_enter_paths_without_start_evidence() {
        let size = TerminalSize {
            rows: 40,
            cols: 120,
        };
        let director_pty = measured_director_pty(CodingAgent::Opencode);
        for (name, start, quiet_ms) in [
            ("matching header", HEADER, 0),
            ("different draft", "visible continuation", 600_000),
        ] {
            let first = format!("{start}{}", " tail".repeat((116 - start.len()) / 5));
            let continuation = "rest ".repeat(23);
            let partial = opencode_editor_frame(
                size.cols,
                &[
                    &first,
                    &continuation,
                    &continuation,
                    &continuation,
                    &continuation,
                    "end",
                ],
            );
            let verified = opencode_editor_frame(size.cols, &[start]);
            for (role, source) in [
                ("Director", ComposerSource::Director(director_pty)),
                ("member", ComposerSource::Member),
            ] {
                let mut replay = Replay::new(
                    CodingAgent::Opencode,
                    "2.4.5",
                    source,
                    size,
                    LiteralFraming::Plain,
                );
                let (preview, deadline) = replay.drain(0, &partial);
                let region = preview
                    .inspection
                    .editor
                    .as_ref()
                    .expect("the native frame is located")
                    .editable;
                assert_eq!(region.bottom - region.top, 6, "{role}: {name}");
                replay.deliver(&preview, deadline, false);
                replay.step(600_000, b"", false);
                replay.step(50, b"", false);
                assert!(replay.pty.written.is_empty(), "{role}: {name}");
                assert!(replay.marker.busy(), "{role}: {name}");

                let (text, _) = replay.step(0, &verified, false);
                assert_eq!(text.as_deref(), Some(start), "{role}: {name}");
                if quiet_ms > 0 {
                    replay.step(quiet_ms - 1, b"", false);
                    assert!(replay.pty.written.is_empty(), "{role}: {name}");
                    replay.step(1, b"", false);
                }
                assert_eq!(replay.pty.written, replay.plan.submit(), "{role}: {name}");
            }
        }
    }

    #[test]
    fn opencode_partitions_a_sub_512_scalar_body_when_the_draft_fills_the_window() {
        let size = TerminalSize { rows: 40, cols: 80 };
        let draft = "human draft ".repeat(4) + "end";
        let frame = opencode_editor_frame(size.cols, &[&draft]);
        let director_pty = measured_director_pty(CodingAgent::Opencode);
        for (role, source) in [
            ("Director", ComposerSource::Director(director_pty)),
            ("member", ComposerSource::Member),
        ] {
            for (name, words, multipart) in [("five rows", 42, false), ("six rows", 57, true)] {
                let mut replay = Replay::new(
                    CodingAgent::Opencode,
                    "2.4.5",
                    source,
                    size,
                    LiteralFraming::Plain,
                );
                let body = "body ".repeat(words);
                let queued = replay.queue(body.trim_end());
                let (_, reason) = replay.step(0, &frame, false);
                let head = format!(
                    " [cafleet #{} from #{}] resume your work if something was running",
                    queued.message_id, queued.from_member_id
                );
                let literal = std::str::from_utf8(&replay.pty.written).unwrap();
                if multipart {
                    let literal = literal
                        .strip_prefix(' ')
                        .expect("the draft needs a separator");
                    let (payload, index, total) = test_support::multipart_payload(literal, &queued);
                    assert_eq!((index, total), (1, 2), "{role}: {name}: {reason}");
                    assert!(body.starts_with(payload), "{role}: {name}");
                    assert!(literal.chars().count() < 512, "{role}: {name}");
                } else {
                    assert_eq!(
                        literal,
                        format!("{head} | body: {}", body.trim_end()),
                        "{role}: {name}: {reason}"
                    );
                }
                assert_eq!(
                    broker::get_message(&replay.conn, queued.message_id)
                        .unwrap()
                        .status,
                    if multipart {
                        MessageStatus::Queued
                    } else {
                        MessageStatus::Sent
                    },
                    "{role}: {name}"
                );
            }
        }
    }

    #[test]
    fn multipart_round_trip_keeps_boundary_spaces_and_replans_for_a_two_digit_total() {
        let size = TerminalSize {
            rows: 20,
            cols: 560,
        };
        let mut replay = Replay::new(
            CodingAgent::Codex,
            "0.177.3",
            ComposerSource::Member,
            size,
            LiteralFraming::Plain,
        );
        let beginning = "a ".repeat(1980);
        let body = format!("{beginning}日本語\r\n🦀\x1b [4/8]  ");
        let folded = format!("{beginning}日本語⏎🦀\\x1b [4/8]␠␠");
        let message = replay.queue(&body);
        let empty = codex_composer_frame(size, "");
        let mut reassembled = String::new();
        let mut cut_a_space = false;
        for index in 1..=10 {
            let start = replay.pty.written.len();
            replay.step(50, &empty, false);
            for _ in 0..20 {
                if replay.pty.written.len() > start {
                    break;
                }
                replay.step(250, b"", false);
            }
            let literal = std::str::from_utf8(&replay.pty.written[start..])
                .unwrap()
                .to_owned();
            let (payload, actual_index, total) =
                test_support::multipart_payload(&literal, &message);
            assert_eq!((actual_index, total), (index, 10));
            if index < total {
                assert_eq!(literal.chars().count(), 512, "part {index}");
                cut_a_space |= payload.ends_with(' ') || payload.starts_with(' ');
            }
            reassembled.push_str(payload);
            let stored = broker::get_message(&replay.conn, message.message_id).unwrap();
            assert_eq!(stored.text, body, "part {index}");
            assert_eq!(
                stored.status,
                if index == total {
                    MessageStatus::Sent
                } else {
                    MessageStatus::Queued
                },
                "part {index}"
            );

            let literal_end = replay.pty.written.len();
            replay.step(50, &codex_composer_frame(size, &literal), false);
            assert_eq!(
                &replay.pty.written[literal_end..],
                replay.plan.submit(),
                "part {index}"
            );
        }
        assert!(cut_a_space);
        assert_eq!(reassembled, folded);
    }

    #[test]
    fn a_partial_paste_resumes_after_a_matching_editor_and_closes_after_a_conflict() {
        let size = TerminalSize {
            rows: 20,
            cols: 120,
        };
        for (name, contradictory) in [("matching prefix", false), ("conflicting draft", true)] {
            let mut replay = Replay::new(
                CodingAgent::Codex,
                "0.177.3",
                ComposerSource::Member,
                size,
                LiteralFraming::BracketedPaste,
            );
            let message = replay.queue("hello");
            let literal = format!(
                "{} resume your work if something was running | body: hello",
                notification_header(message.message_id, message.from_member_id)
            );
            let prefix = &literal[..40];
            let redraw = if contradictory {
                "conflicting draft"
            } else {
                prefix
            };
            let offset = b"\x1b[200~".len() + prefix.len();
            replay.pty.max_write = offset;
            replay.pty.redraw_after_write = Some((offset, codex_composer_frame(size, redraw)));
            let mut empty = codex_composer_frame(size, "");
            empty.extend_from_slice(b"\x1b[?2004h");
            replay.step(0, &empty, false);
            let recorded = broker::get_message(&replay.conn, message.message_id).unwrap();
            assert_eq!(recorded.text, message.text, "{name}");
            if contradictory {
                let expected = format!("\x1b[200~{prefix}\x1b[201~");
                assert_eq!(recorded.status, MessageStatus::Uncertain, "{name}");
                assert_eq!(replay.pty.written, expected.as_bytes(), "{name}");
                replay.step(600_001, &codex_composer_frame(size, &literal), false);
                assert_eq!(replay.pty.written, expected.as_bytes(), "{name}");
            } else {
                let staged = format!("\x1b[200~{literal}\x1b[201~");
                assert_eq!(recorded.status, MessageStatus::Sent, "{name}");
                assert_eq!(replay.pty.written, staged.as_bytes(), "{name}");
                replay.step(50, &codex_composer_frame(size, &literal), false);
                assert_eq!(
                    replay.pty.written,
                    format!("{staged}\r").as_bytes(),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn scalar_limit_counts_draft_separators_and_preserves_body_numbering() {
        let size = TerminalSize {
            rows: 20,
            cols: 560,
        };
        for (role, source) in [
            (
                "Director",
                ComposerSource::Director(measured_director_pty(CodingAgent::Codex)),
            ),
            ("Member", ComposerSource::Member),
        ] {
            for (name, editor, scalars, multipart) in [
                ("exact limit", "", 512, false),
                ("over limit", "", 513, true),
                ("separator fits", "draft", 511, false),
                ("separator exceeds limit", "draft", 512, true),
            ] {
                let mut replay = Replay::new(
                    CodingAgent::Codex,
                    "0.177.3",
                    source,
                    size,
                    LiteralFraming::Plain,
                );
                let suffix = " [1/2]";
                let template =
                    "[cafleet #1 from #1] resume your work if something was running | body: ";
                let body = "x".repeat(scalars - template.len() - suffix.len()) + suffix;
                let queued = replay.queue(&body);
                let prefix = format!(
                    "{} resume your work if something was running | body: ",
                    notification_header(queued.message_id, queued.from_member_id)
                );
                assert_eq!(prefix.len(), template.len(), "{role}: {name}");
                replay.step(0, &codex_composer_frame(size, editor), false);
                let inserted = std::str::from_utf8(&replay.pty.written).unwrap();
                assert_eq!(inserted.chars().count(), 512, "{role}: {name}");
                let literal = if editor.is_empty() {
                    inserted
                } else {
                    inserted
                        .strip_prefix(' ')
                        .expect("the draft needs a separator")
                };
                if multipart {
                    let (payload, index, total) = test_support::multipart_payload(literal, &queued);
                    assert_eq!((index, total), (1, 2), "{role}: {name}");
                    assert!(body.starts_with(payload), "{role}: {name}");
                } else {
                    assert_eq!(literal, format!("{prefix}{body}"), "{role}: {name}");
                }
                assert_eq!(
                    broker::get_message(&replay.conn, queued.message_id)
                        .unwrap()
                        .status,
                    if multipart {
                        MessageStatus::Queued
                    } else {
                        MessageStatus::Sent
                    },
                    "{role}: {name}"
                );
            }
        }
    }

    #[test]
    fn native_queue_hint_only_allows_an_occupied_slot_to_submit() {
        let size = TerminalSize {
            rows: 39,
            cols: 120,
        };
        let mut frame = codex_composer_frame(size, HEADER);
        frame
            .extend_from_slice(b"\x1b[39;1H\x1b[2K  \x1b[1mtab\x1b[0m to queue message\x1b[37;24H");
        let director_pty = measured_director_pty(CodingAgent::Codex);
        for (role, source) in [
            ("Director", ComposerSource::Director(director_pty)),
            ("member", ComposerSource::Member),
        ] {
            let mut free = Replay::new(
                CodingAgent::Codex,
                "0.177.3",
                source,
                size,
                LiteralFraming::Plain,
            );
            let queued = free.queue("queued behind the native hint");
            free.step(0, &frame, false);
            free.step(600_001, b"", false);
            assert!(free.pty.written.is_empty(), "{role}");
            assert!(!free.marker.busy(), "{role}");
            assert_eq!(
                broker::get_message(&free.conn, queued.message_id).unwrap(),
                queued,
                "{role}"
            );

            let mut occupied = Replay::new(
                CodingAgent::Codex,
                "0.177.3",
                source,
                size,
                LiteralFraming::Plain,
            );
            occupied.step(0, &frame, false);
            assert_eq!(occupied.pty.written, occupied.plan.submit(), "{role}");
            occupied.step(600_001, b"", false);
            assert_eq!(occupied.pty.written, occupied.plan.submit(), "{role}");
        }
    }

    #[test]
    fn duplicate_size_at_the_final_write_check_preserves_eligibility() {
        let wide = TerminalSize {
            rows: 39,
            cols: 120,
        };
        let narrow = TerminalSize {
            rows: 39,
            cols: 105,
        };
        let director_pty = measured_director_pty(CodingAgent::Codex);
        for (name, source) in [
            ("Director", ComposerSource::Director(director_pty)),
            ("member", ComposerSource::Member),
        ] {
            let mut replay = Replay::new(
                CodingAgent::Codex,
                "0.177.3",
                source,
                wide,
                LiteralFraming::Plain,
            );
            replay.resize(narrow);
            let (preview, deadline) = replay.drain(0, &codex_composer_frame(narrow, HEADER));
            replay.deliver_with_validation(&preview, deadline, false, |pending| {
                pending.set(true);
                Ok(true)
            });
            assert!(replay.resize_pending.get(), "{name}");
            assert!(replay.pty.written.is_empty(), "{name}");
            replay.resize(narrow);
            replay.resize(narrow);
            replay.resize_pending.set(false);
            replay.step(50, b"", false);
            assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
            replay.step(600_000, b"", false);
            assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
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
    fn a_body_over_the_frame_byte_limit_starts_a_multipart_delivery() {
        let size = TerminalSize {
            rows: 20,
            cols: 560,
        };
        let mut replay = Replay::new(
            CodingAgent::Codex,
            "0.177.3",
            ComposerSource::Member,
            size,
            LiteralFraming::Plain,
        );
        let body = "chunk ".repeat(ComposerPlan::MAX_PAYLOAD_BYTES / "chunk ".len()) + "last chunk";
        assert!(body.len() > ComposerPlan::MAX_PAYLOAD_BYTES);
        let message = replay.queue(&body);
        replay.step(0, &codex_composer_frame(size, ""), false);
        for _ in 0..256 {
            if !replay.pty.written.is_empty() {
                break;
            }
            replay.step(250, b"", false);
        }
        let literal = std::str::from_utf8(&replay.pty.written).unwrap();
        let (payload, index, total) = test_support::multipart_payload(literal, &message);
        assert_eq!(index, 1);
        assert!(total >= 129);
        assert!(body.starts_with(payload));
        assert_eq!(literal.chars().count(), 512);
        assert_eq!(
            broker::get_message(&replay.conn, message.message_id).unwrap(),
            message
        );
    }
}
