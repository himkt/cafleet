use std::fmt::Write;
use std::time::{Duration, Instant};

use rusqlite::{Connection, TransactionBehavior};

use crate::broker::{self, MessageRecord, MessageStatus};
use crate::coding_agent::catalog::{ComposerPlan, LiteralFraming};
use crate::coding_agent::detector::{
    ComposerContext, ComposerInspection, ComposerPhase, ComposerSource,
};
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
        use crate::coding_agent::catalog::ComposerMode;
        use crate::coding_agent::detector::ComposerGuard;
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
    use crate::coding_agent::{CodingAgent, ProfileCatalog};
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
            let catalog = ProfileCatalog::bundled();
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
                detector: Detector::new(catalog, agent, Some(version)),
                plan: catalog
                    .composer_plan(agent, ComposerOperation::Prompt)
                    .unwrap(),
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
        use crate::coding_agent::catalog::test_support::bundled_fixture_value;
        use crate::coding_agent::detector::test_support::fixture_bytes;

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
    fn wrapped_replays_submit_once_after_the_latest_resize_repaint_is_quiet() {
        let catalog = ProfileCatalog::bundled();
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
            let profile = catalog.director_profile(agent).unwrap();
            for (source_name, source) in [
                ("Director", ComposerSource::Director(profile)),
                ("member", ComposerSource::Member),
            ] {
                for (kind, split, restore) in [
                    ("coalesced", false, false),
                    ("split", true, false),
                    ("restored before quiet", true, true),
                ] {
                    let name = format!("{} {source_name} {kind}", agent.name());
                    let mut replay =
                        Replay::new(agent, version, source, wide, LiteralFraming::Plain);
                    let (text, _) = replay.step(0, &frame, false);
                    assert!(
                        text.as_deref().is_some_and(|text| text.starts_with(HEADER)),
                        "{name}: {text:?}"
                    );
                    assert!(
                        replay.pty.written.is_empty() && replay.marker.busy(),
                        "{name}"
                    );
                    replay.resize(narrow);
                    if split {
                        replay.step(900, b"\x1b[0m", false);
                        assert!(
                            replay.pty.written.is_empty() && replay.marker.busy(),
                            "{name}"
                        );
                        replay.step(999, b"", false);
                        assert!(
                            replay.pty.written.is_empty() && replay.marker.busy(),
                            "{name}"
                        );
                    }
                    let repaint_advance = if split { 0 } else { 900 };
                    let (text, _) = replay.step(repaint_advance, &resized, false);
                    assert!(
                        text.as_deref().is_some_and(|text| text.starts_with(HEADER)),
                        "{name}: {text:?}"
                    );
                    assert!(
                        replay.pty.written.is_empty() && replay.marker.busy(),
                        "{name}"
                    );
                    replay.step(999, b"", false);
                    assert!(replay.pty.written.is_empty(), "{name}");
                    if restore {
                        replay.resize(wide);
                        let (text, _) = replay.step(1, &frame, false);
                        assert!(
                            text.as_deref().is_some_and(|text| text.starts_with(HEADER)),
                            "{name}: {text:?}"
                        );
                        replay.step(999, b"", false);
                        assert!(replay.pty.written.is_empty(), "{name}");
                    }
                    replay.step(1, b"", false);
                    assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
                    replay.step(2000, b"", false);
                    assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
                }
            }
        }
    }

    #[test]
    fn a_changed_tail_after_split_resize_submits_once_without_a_full_repaint() {
        let catalog = ProfileCatalog::bundled();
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
            let profile = catalog.director_profile(agent).unwrap();
            for (role, source) in [
                ("Director", ComposerSource::Director(profile)),
                ("member", ComposerSource::Member),
            ] {
                let name = format!("{} {role}", agent.name());
                let mut replay = Replay::new(agent, version, source, wide, LiteralFraming::Plain);
                replay.step(0, &frame, false);
                replay.resize(narrow);
                replay.step(500, b"\x1b[0m", false);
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
                replay.step(999, b"", false);
                assert!(replay.pty.written.is_empty(), "{name}");
                replay.step(1, b"", false);
                assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
                replay.step(1000, b"", false);
                assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
            }
        }
    }

    #[test]
    fn resize_release_requires_fresh_quiet_after_eligibility_loss_or_recovered_gap() {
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

        for (name, stopped_bytes, halted, gap_count, reason) in [
            (
                "paste disabled",
                b"\x1b[?2004l".as_slice(),
                false,
                0,
                "paste_disabled",
            ),
            ("turn halted", b"".as_slice(), true, 0, "draining"),
            (
                "recovered observation gap",
                b"".as_slice(),
                false,
                1,
                "composer_busy",
            ),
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
            replay.step(1000, b"", false);
            assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
            replay.resize(narrow);
            assert_eq!(
                replay.step(0, &empty, false).0.as_deref(),
                Some(""),
                "{name}"
            );
            replay.step(999, b"", false);
            assert!(replay.marker.busy(), "{name}");

            replay.observer.gap_count = gap_count;
            assert_eq!(replay.step(1, stopped_bytes, halted).1, reason, "{name}");
            assert!(replay.marker.busy(), "{name}");
            if gap_count == 0 {
                replay.step(2000, b"", halted);
                assert!(replay.marker.busy(), "{name}");
                replay.step(0, b"\x1b[?2004h", false);
                assert!(replay.marker.busy(), "{name}");
            }
            replay.step(999, b"", false);
            assert!(replay.marker.busy(), "{name}");
            replay.step(1, b"", false);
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
        assert_eq!(replay.step(0, &frame, false).0.as_deref(), Some(literal));
        let (preview, deadline) = replay.drain(1000, b"");
        replay.outer.chunks.push_back(b"x".to_vec());
        replay.deliver(&preview, deadline, false);
        assert!(replay.pty.written.is_empty());
        assert!(replay.marker.busy());
        replay.step(0, b"", false);
        assert_eq!(replay.pty.written, b"x");
        replay.step(1000, b"", false);
        assert_eq!(replay.pty.written, b"x");
        replay.step(0, &frame, false);
        replay.step(999, b"", false);
        assert_eq!(replay.pty.written, b"x");
        replay.step(1, b"", false);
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
        let catalog = ProfileCatalog::bundled();
        let profile = catalog.director_profile(CodingAgent::Codex).unwrap();
        for (role, source) in [
            ("Director", ComposerSource::Director(profile)),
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
        let catalog = ProfileCatalog::bundled();
        let profile = catalog.director_profile(CodingAgent::Opencode).unwrap();
        for (name, start, quiet_ms) in [
            ("matching header", HEADER, 1000),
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
                ("Director", ComposerSource::Director(profile)),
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
                replay.step(quiet_ms, b"", false);
                replay.step(50, b"", false);
                assert!(replay.pty.written.is_empty(), "{role}: {name}");
                assert!(replay.marker.busy(), "{role}: {name}");

                let (text, _) = replay.step(0, &verified, false);
                assert_eq!(text.as_deref(), Some(start), "{role}: {name}");
                replay.step(quiet_ms - 1, b"", false);
                assert!(replay.pty.written.is_empty(), "{role}: {name}");
                replay.step(1, b"", false);
                assert_eq!(replay.pty.written, replay.plan.submit(), "{role}: {name}");
            }
        }
    }

    #[test]
    fn opencode_selects_fetch_before_a_body_would_fill_the_editor_window() {
        let size = TerminalSize { rows: 40, cols: 80 };
        let draft = "human draft ".repeat(4) + "end";
        let frame = opencode_editor_frame(size.cols, &[&draft]);
        let catalog = ProfileCatalog::bundled();
        let profile = catalog.director_profile(CodingAgent::Opencode).unwrap();
        for (role, source) in [
            ("Director", ComposerSource::Director(profile)),
            ("member", ComposerSource::Member),
        ] {
            for (name, words, uses_fetch) in [("five rows", 42, false), ("six rows", 57, true)] {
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
                let expected = if uses_fetch {
                    format!(
                        "{head} | fetch: cafleet message show {} --json",
                        queued.message_id
                    )
                } else {
                    format!("{head} | body: {}", body.trim_end())
                };
                assert_eq!(
                    replay.pty.written,
                    expected.as_bytes(),
                    "{role}: {name}: {reason}"
                );
                assert_eq!(
                    broker::get_message(&replay.conn, queued.message_id)
                        .unwrap()
                        .status,
                    MessageStatus::Sent,
                    "{role}: {name}"
                );
            }
        }
    }

    #[test]
    fn combined_geometry_uses_fetch_when_only_the_shorter_insert_fits() {
        let size = TerminalSize { rows: 14, cols: 80 };
        let body = "body ".repeat(87);
        let draft = "synthetic draft ".repeat(4) + "end";
        for (name, editor, uses_fetch) in [
            ("empty composer", "", false),
            ("nonempty composer", draft.as_str(), true),
        ] {
            let mut replay = Replay::new(
                CodingAgent::Codex,
                "0.177.3",
                ComposerSource::Member,
                size,
                LiteralFraming::Plain,
            );
            let queued = replay.queue(&body);
            let (_, reason) = replay.step(0, &codex_composer_frame(size, editor), false);
            let head = format!(
                "[cafleet #{} from #{}] resume your work if something was running",
                queued.message_id, queued.from_member_id
            );
            let expected = if uses_fetch {
                format!(
                    " {head} | fetch: cafleet message show {} --json",
                    queued.message_id
                )
            } else {
                format!("{head} | body: {}␠", body.trim_end())
            };
            assert_eq!(replay.pty.written, expected.as_bytes(), "{name}: {reason}");
            assert!(replay.marker.busy(), "{name}");
            assert_eq!(
                broker::get_message(&replay.conn, queued.message_id)
                    .unwrap()
                    .status,
                MessageStatus::Sent,
                "{name}"
            );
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
        let catalog = ProfileCatalog::bundled();
        let profile = catalog.director_profile(CodingAgent::Codex).unwrap();
        for (role, source) in [
            ("Director", ComposerSource::Director(profile)),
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
            occupied.step(999, b"", false);
            assert!(occupied.pty.written.is_empty(), "{role}");
            occupied.step(1, b"", false);
            assert_eq!(occupied.pty.written, occupied.plan.submit(), "{role}");
            occupied.step(600_001, b"", false);
            assert_eq!(occupied.pty.written, occupied.plan.submit(), "{role}");
        }
    }

    #[test]
    fn duplicate_size_at_the_final_write_check_preserves_the_quiet_interval() {
        let wide = TerminalSize {
            rows: 39,
            cols: 120,
        };
        let narrow = TerminalSize {
            rows: 39,
            cols: 105,
        };
        let catalog = ProfileCatalog::bundled();
        let profile = catalog.director_profile(CodingAgent::Codex).unwrap();
        for (name, source) in [
            ("Director", ComposerSource::Director(profile)),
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
            replay.step(0, &codex_composer_frame(narrow, HEADER), false);
            let (preview, deadline) = replay.drain(1000, b"");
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
