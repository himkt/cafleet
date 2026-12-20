mod attempt;
mod plan;

use std::time::{Duration, Instant};

use rusqlite::{Connection, TransactionBehavior};

use crate::broker::{self, Placement, PreviewReservation};
use crate::coding_agent::detector::{
    ComposerContext, ComposerInspection, ComposerPhase, ComposerSource,
};
use crate::coding_agent::terminal::{ComposerPlan, LiteralFraming};
use crate::coding_agent::{ComposerOperation, Detector};
use crate::db::with_database_budget;
use crate::error::CafleetError;
use crate::pane_lock::PaneLock;
use crate::time::{Clock, Deadline};

use super::marker::{Activity, Marker, MessageOwner};
use super::transport::{InputDrain, PreviewReadiness};
use super::{ByteInput, ProgrammaticWrite, PtyIo, Result, ScreenSnapshot, Transport};
use attempt::{LiteralAttempt, LiteralResult};
use plan::{Fit, PlanningResult};
pub(super) use plan::{HeadPlan, Planning};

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

pub(super) struct Continuation {
    drain: InputDrain,
    preview: Option<Preview>,
}

impl Continuation {
    pub(super) fn observe(
        drain: InputDrain,
        detector: &Detector,
        source: ComposerSource<'_>,
        transport: &Transport,
        previous_seq: u64,
    ) -> Result<Self> {
        let preview =
            if matches!(drain, InputDrain::Quiescent) && transport.screen_seq() != previous_seq {
                Some(Preview::inspect(
                    detector,
                    source,
                    transport.snapshot(),
                    false,
                )?)
            } else {
                None
            };
        Ok(Self { drain, preview })
    }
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

pub(super) struct Delivery<'a> {
    pub(super) recipient: i64,
    pub(super) pane: Option<(&'a str, &'a Placement)>,
    pub(super) marker: &'a mut Marker,
    pub(super) plan: &'a ComposerPlan,
    pub(super) framing: LiteralFraming,
    pub(super) allow_enter: bool,
    pub(super) allow_stage: bool,
    pub(super) deadline: Instant,
    pub(super) resize_pending: &'a dyn Fn() -> bool,
}

impl Delivery<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn drive<I: ByteInput, P: PtyIo>(
        mut self,
        conn: &mut Connection,
        mut io: MessagePty<'_, I, P>,
        preview: &Preview,
        plain_allowed: impl Fn(&str) -> bool,
        mut valid: impl FnMut(&Connection) -> Result<bool>,
        halted: impl Fn() -> bool,
        mut refresh: impl FnMut(&mut MessagePty<'_, I, P>, Instant, u64) -> Result<Continuation>,
    ) -> Result<DeliveryReport> {
        let result = self.advance(
            conn,
            &mut io,
            preview,
            plain_allowed,
            &mut valid,
            halted,
            &mut refresh,
        );
        match result {
            Err(cause) if cause.transient_storage() => {
                self.marker.reset_quiet();
                Ok(DeliveryReport::held("storage_unavailable"))
            }
            other => other,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn advance<I: ByteInput, P: PtyIo>(
        &mut self,
        conn: &mut Connection,
        io: &mut MessagePty<'_, I, P>,
        preview: &Preview,
        plain_allowed: impl Fn(&str) -> bool,
        valid: &mut impl FnMut(&Connection) -> Result<bool>,
        halted: impl Fn() -> bool,
        refresh: &mut impl FnMut(&mut MessagePty<'_, I, P>, Instant, u64) -> Result<Continuation>,
    ) -> Result<DeliveryReport> {
        self.marker.track(io.transport);
        let Some(proof) = io.transport.take_input_drain() else {
            if !io.transport.manual_input_pending() {
                self.marker.reset_quiet();
            }
            return Ok(DeliveryReport::held("draining"));
        };
        self.marker
            .track_observation_gaps(proof.observation_gap_count());
        let blocked = || halted() || (self.resize_pending)();
        if blocked()
            || !io.transport.preview_screen_current()
            || io.transport.manual_input_pending()
        {
            self.marker.reset_quiet();
            self.marker.planning = None;
            return Ok(DeliveryReport::held("draining"));
        }
        let editor = preview.inspection.notification();
        let requires_paste = if self.marker.busy() {
            self.marker.requires_paste()
        } else {
            self.framing == LiteralFraming::BracketedPaste
        };
        if requires_paste && !io.transport.bracketed_paste() {
            self.marker.reset_quiet();
            self.marker.planning = None;
            return Ok(DeliveryReport::held("paste_disabled"));
        }
        let enter = self
            .marker
            .observe(io.clock.now(), io.transport, &preview.screen, editor)
            && self.allow_enter;
        if self.marker.fenced() {
            return Ok(DeliveryReport::held("storage_unavailable"));
        }
        if enter {
            let pane = self.try_pane()?;
            if self.pane.is_some() && pane.is_none() {
                self.marker.reset_quiet();
                return Ok(DeliveryReport::held("pane_busy"));
            }
            let report = preview_transaction(conn, self.deadline, valid, |tx| {
                if blocked()
                    || !matches!(
                        io.transport
                            .preview_ready(&proof, io.outer, io.pty, self.deadline)?,
                        PreviewReadiness::Ready
                    )
                    || blocked()
                {
                    self.marker.reset_quiet();
                    return Ok(DeliveryReport::held("draining"));
                }
                let write =
                    io.transport
                        .write_preview(&proof, io.pty, self.plan.submit(), self.deadline);
                if matches!(write, Err(CafleetError::DeadlineExceeded)) {
                    return Ok(DeliveryReport::held("draining"));
                }
                self.marker.attempt(
                    io.transport,
                    matches!(write, Ok(ProgrammaticWrite::Pending)),
                );
                drop(tx);
                let mut report = DeliveryReport::held("ready");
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
                        self.marker
                            .message_id()
                            .expect("Enter requires a staged message"),
                        diagnostic,
                    ));
                }
                Ok(report)
            });
            if let Some(pane) = pane {
                pane.release()?;
            }
            return Ok(report?.unwrap_or_else(|| DeliveryReport::held("draining")));
        }
        if !editor.is_some_and(|editor| editor.admission) {
            self.marker.planning = None;
            return Ok(DeliveryReport::held("composer_busy"));
        }
        if self.marker.busy() || !self.allow_stage {
            self.marker.planning = None;
            return Ok(DeliveryReport::held("composer_busy"));
        }

        let fit = Fit {
            inspection: &preview.inspection,
            composer: self.plan,
            framing: self.framing,
            plain_allowed,
        };
        let new_head = self.marker.owner.is_none();
        if new_head
            && let Some(reason) =
                self.plan_head(conn, &fit, io.clock, Activity::read(io.transport))?
        {
            return Ok(DeliveryReport::held(reason));
        }
        let (head, written) = match &self.marker.owner {
            Some(owner) => (&owner.plan, owner.written),
            None => (
                self.marker
                    .planning
                    .as_ref()
                    .expect("planned a new head")
                    .plan(),
                0,
            ),
        };
        let Some(insertion) = fit.insertion(&head.literal(written)) else {
            return Ok(DeliveryReport::held("composer_too_small"));
        };
        let frame = self.plan.literal_stage(&insertion, self.framing)?;
        let mut attempt =
            LiteralAttempt::new(frame, insertion, preview, io.transport, self.framing);
        let reservation = PreviewReservation {
            recipient: self.recipient,
            message_id: head.id,
            total: i64::try_from(head.len()).expect("message parts fit a SQLite counter"),
            written: i64::try_from(written).expect("message part index fits a SQLite counter"),
        };
        let sender = head.sender;
        let pane = self.try_pane()?;
        if self.pane.is_some() && pane.is_none() {
            return Ok(DeliveryReport::held("pane_busy"));
        }
        if blocked() || io.clock.now() >= self.deadline {
            return Ok(DeliveryReport::held("draining"));
        }
        if new_head {
            let reserved = preview_transaction(conn, self.deadline, valid, |tx| {
                if broker::queued_head_id(&tx, self.recipient)? != Some(reservation.message_id)
                    || blocked()
                    || io.clock.now() >= self.deadline
                {
                    return Ok(false);
                }
                reservation.reserve(&tx, &io.clock.wall_stamp())?;
                tx.commit()?;
                Ok(true)
            })?;
            if reserved != Some(true) {
                return Ok(DeliveryReport::held("draining"));
            }
            let plan = self
                .marker
                .planning
                .take()
                .expect("reservation has a plan")
                .into_plan();
            self.marker.owner = Some(MessageOwner { plan, written: 0 });
        }
        let result = attempt.write(
            conn,
            io,
            proof.observation_gap_count(),
            &reservation,
            self.deadline,
            valid,
            blocked,
            refresh,
        );
        let report = self.finish_attempt(conn, io, &attempt, &reservation, sender, result, valid);
        if let Some(pane) = pane {
            pane.release()?;
        }
        report
    }

    fn try_pane(&self) -> Result<Option<PaneLock>> {
        match self.pane {
            Some((database, placement)) => PaneLock::try_acquire(database, placement),
            None => Ok(None),
        }
    }

    fn plan_head(
        &mut self,
        conn: &mut Connection,
        fit: &Fit<'_, impl Fn(&str) -> bool>,
        clock: &dyn Clock,
        activity: Activity,
    ) -> Result<Option<&'static str>> {
        let deadline = Deadline::until(self.deadline);
        let head = with_database_budget(conn, deadline, |conn| {
            conn.busy_handler(Some(|_| false))?;
            #[cfg(test)]
            test_support::record_head_read();
            broker::queued_head_id(conn, self.recipient)
        })?;
        let Some(id) = head else {
            self.marker.planning = None;
            return Ok(Some("ready"));
        };
        if self.marker.planning.as_ref().is_none_or(|plan| {
            plan.id() != id || !plan.matches(fit.inspection, fit.framing, activity)
        }) {
            self.marker.planning = None;
            let message = with_database_budget(conn, deadline, |conn| {
                conn.busy_handler(Some(|_| false))?;
                broker::oldest_queued_message(conn, self.recipient)
            })?;
            let Some(message) = message.filter(|message| message.message_id == id) else {
                return Ok(Some("ready"));
            };
            self.marker.planning = Some(Planning::new(
                message,
                fit.inspection,
                fit.framing,
                activity,
            ));
        }
        let planning = self
            .marker
            .planning
            .as_mut()
            .expect("current head has a planner");
        match planning.advance(fit, clock, self.deadline) {
            PlanningResult::Pending => Ok(Some("planning")),
            PlanningResult::TooSmall => {
                self.marker.planning = None;
                Ok(Some("composer_too_small"))
            }
            PlanningResult::Ready => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_attempt(
        &mut self,
        conn: &mut Connection,
        io: &mut MessagePty<'_, impl ByteInput, impl PtyIo>,
        attempt: &LiteralAttempt<'_>,
        reservation: &PreviewReservation,
        sender: i64,
        result: Result<LiteralResult>,
        valid: &mut impl FnMut(&Connection) -> Result<bool>,
    ) -> Result<DeliveryReport> {
        let id = reservation.message_id;
        if matches!(result, Ok(LiteralResult::Committed)) {
            self.marker.stage(id, sender, io.transport, self.framing);
            if reservation.written + 1 == reservation.total {
                self.marker.owner = None;
            } else {
                self.marker
                    .owner
                    .as_mut()
                    .expect("committed part has an owner")
                    .written += 1;
            }
            return Ok(DeliveryReport::held("ready"));
        }

        if !attempt.possible_write() {
            if reservation.written == 0 {
                let released =
                    settle_reservation(conn, io.clock, valid, |tx| reservation.release(tx));
                if let Err(cause) = released {
                    self.marker.fence();
                    return Ok(DeliveryReport {
                        reason: "storage_unavailable",
                        diagnostic: Some((
                            id,
                            format!(
                                "message reservation could not be released: {}",
                                cause.message()
                            ),
                        )),
                    });
                }
                self.marker.owner = None;
            }
            return match result {
                Ok(_) | Err(CafleetError::DeadlineExceeded) => Ok(DeliveryReport::held("draining")),
                Err(cause) => Err(cause),
            };
        }

        let verified_chat = (io.transport.screen_seq() == attempt.verified_chat
            && io.transport.observation_complete())
        .then_some(attempt.verified_chat);
        self.marker
            .hold_possible_write(id, sender, io.transport, self.framing, verified_chat);
        let mut report = DeliveryReport {
            reason: "ready",
            diagnostic: Some((
                id,
                format!(
                    "message literal interrupted after {} accepted bytes",
                    attempt.offset
                ),
            )),
        };
        let record = match result {
            Ok(LiteralResult::RecordingFailed(cause)) => Err(cause),
            other => {
                if let Err(cause) = other {
                    report.diagnostic = Some((
                        id,
                        format!("message literal interrupted: {}", cause.message()),
                    ));
                }
                settle_reservation(conn, io.clock, valid, |tx| {
                    reservation.uncertain(
                        tx,
                        attempt
                            .stamp
                            .as_deref()
                            .expect("possible write has an attempt timestamp"),
                    )
                })
            }
        };
        self.marker.owner = None;
        if let Err(cause) = record {
            self.marker.fence();
            report.reason = "storage_unavailable";
            report.diagnostic = Some((
                id,
                format!("message write could not be recorded: {}", cause.message()),
            ));
        }
        let cleanup = attempt.close_interrupted(io.pty, io.clock);
        cleanup.map_err(|cause| {
            let (_, diagnostic) = report
                .diagnostic
                .as_ref()
                .expect("interruption has a diagnostic");
            cause.with_diagnostic(format!("message {id}: {diagnostic}"))
        })?;
        Ok(report)
    }
}

fn preview_transaction<T>(
    conn: &mut Connection,
    deadline: Instant,
    valid: &mut impl FnMut(&Connection) -> Result<bool>,
    operation: impl FnOnce(rusqlite::Transaction<'_>) -> Result<T>,
) -> Result<Option<T>> {
    with_database_budget(conn, Deadline::until(deadline), |conn| {
        conn.busy_handler(Some(|_| false))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if valid(&tx)? {
            operation(tx).map(Some)
        } else {
            Ok(None)
        }
    })
}

fn settle_reservation(
    conn: &mut Connection,
    clock: &dyn Clock,
    valid: &mut impl FnMut(&Connection) -> Result<bool>,
    update: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<()>,
) -> Result<()> {
    let settled = preview_transaction(
        conn,
        clock.now() + Duration::from_millis(250),
        valid,
        |tx| {
            update(&tx)?;
            tx.commit()?;
            Ok(())
        },
    )?;
    settled.ok_or_else(|| super::error("message owner changed before settlement"))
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
    use crate::broker::{MessageRecord, MessageStatus};
    use crate::coding_agent::CodingAgent;
    use crate::runtime::marker::notification_header;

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
    use std::cell::{Cell, RefCell};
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
            valid: impl Fn(&Cell<bool>) -> Result<bool>,
        ) -> DeliveryReport {
            self.deliver_with_checks(preview, deadline, halted, |_| true, valid)
        }

        fn deliver_with_checks(
            &mut self,
            preview: &Preview,
            deadline: Instant,
            halted: bool,
            plain_allowed: impl Fn(&str) -> bool,
            valid: impl Fn(&Cell<bool>) -> Result<bool>,
        ) -> DeliveryReport {
            let resize_pending = &self.resize_pending;
            Delivery {
                recipient: self.recipient.unwrap_or(42),
                pane: None,
                marker: &mut self.marker,
                plan: &self.plan,
                framing: self.framing,
                allow_enter: true,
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
                plain_allowed,
                |_| valid(resize_pending),
                || halted,
                |io, deadline, previous_seq| {
                    let drain = io.transport.quiesce_for_preview_continuation(
                        io.outer,
                        io.pty,
                        &mut self.display,
                        &mut self.observer,
                        deadline,
                    )?;
                    Continuation::observe(
                        drain,
                        &self.detector,
                        self.source,
                        io.transport,
                        previous_seq,
                    )
                },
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
    fn a_wrapped_codex_follow_up_submits_with_the_post_allow_footer() {
        const BODY: &str = "CF275_PERMISSION_FOLLOW";
        const TITLE_COLOR: &str = "\x1b[38;2;203;166;247m";
        const SHORTCUTS: &str =
            "\x1b[46;3H\x1b[1m←\x1b[22m for agents · \x1b[1m?\x1b[22m for shortcuts";
        let size = TerminalSize { rows: 46, cols: 90 };
        let border = "─".repeat(usize::from(size.cols));
        for (name, continuation_color, recognizable) in [
            ("same title color above blank row", TITLE_COLOR, true),
            (
                "different title color above blank row",
                "\x1b[38;2;171;223;167m",
                false,
            ),
        ] {
            let mut replay = Replay::new(
                CodingAgent::Codex,
                "0.177.3",
                ComposerSource::Member,
                size,
                LiteralFraming::BracketedPaste,
            );
            let message = replay.queue(BODY);
            let header = notification_header(message.message_id, message.from_member_id);
            let literal_head =
                format!("{header} resume your work if something was running | body:");
            let footer = |continuation_color: &str| {
                format!(
                    "\x1b[44;3H\x1b[38;2;246;226;183mGPT-6-Luna default fast\x1b[39m · \
                 \x1b[38;2;171;223;167m/private/tmp/c275.fixture1/work\x1b[39m · \
                 {TITLE_COLOR}CF275_READY. Reply with a\x1b[45;3H\
                 {continuation_color}short word. Use no tools. Local d…\x1b[0m"
                )
            };
            let after_allow = format!(
                "\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[41;1H\x1b[38;2;128;128;128m{border}\
                 \x1b[42;1H\x1b[0;1m›\x1b[0m \x1b[2mAsk Codex to do anything\
                 \x1b[43;1H\x1b[0;38;2;128;128;128m{border}\x1b[0m\
                 {}{SHORTCUTS}\x1b[42;3H",
                footer(TITLE_COLOR),
            );
            replay.step(0, after_allow.as_bytes(), false);
            let staged = format!("\x1b[200~{literal_head} {BODY}\x1b[201~");
            assert_eq!(replay.pty.written, staged.as_bytes(), "{name}");
            assert_eq!(
                broker::get_message(&replay.conn, message.message_id)
                    .unwrap()
                    .status,
                MessageStatus::Sent,
                "{name}"
            );

            let footer = footer(continuation_color);
            let wrapped = format!(
                "\x1b[2J\x1b[40;1H\x1b[38;2;128;128;128m{border}\
                 \x1b[41;1H\x1b[0;1m›\x1b[0m {literal_head}\x1b[42;3H{BODY}\
                 \x1b[43;1H\x1b[38;2;128;128;128m{border}\x1b[0m\
                 {footer}\x1b[42;26H"
            );
            let (recognized, _) = replay.step(50, wrapped.as_bytes(), false);
            assert_eq!(replay.transport.snapshot().cursor, Some((41, 25)), "{name}");
            assert_eq!(recognized.is_some(), recognizable, "{name}");
            let expected = if recognizable {
                assert!(recognized.unwrap().starts_with(&header), "{name}");
                format!("{staged}\r")
            } else {
                staged
            };
            assert_eq!(replay.pty.written, expected.as_bytes(), "{name}");
            replay.step(600_001, b"", false);
            assert_eq!(replay.pty.written, expected.as_bytes(), "{name}");
        }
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
        let size = TerminalSize {
            rows: 20,
            cols: 120,
        };
        for (name, body, expected) in [
            ("Unicode", "日本語 🦀", "日本語 🦀"),
            ("line breaks", "a\r\nb\nc\rd", "a⏎b⏎c⏎d"),
            ("controls", "a\tb\x1b\x7f", "a␉b\\x1b\\x7f"),
            ("trailing whitespace", "two words \t ", "two words␠␉␠"),
        ] {
            let mut replay = Replay::new(
                CodingAgent::Codex,
                "0.177.3",
                ComposerSource::Member,
                size,
                LiteralFraming::Plain,
            );
            let message = replay.queue(body);
            replay.step(0, &codex_composer_frame(size, ""), false);
            let literal = format!(
                "{} resume your work if something was running | body: {expected}",
                notification_header(message.message_id, message.from_member_id)
            );
            assert_eq!(replay.pty.written, literal.as_bytes(), "{name}");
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

    #[test]
    fn a_body_over_the_frame_byte_limit_resumes_fitting_after_the_deadline() {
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
        let empty = codex_composer_frame(size, "");
        let clock = replay.clock.clone();
        let expired_probe = RefCell::new(None);
        for turn in 0..256 {
            let frame = if turn == 0 { empty.as_slice() } else { b"" };
            let (preview, deadline) = replay.drain(250, frame);
            let result = replay.deliver_with_checks(
                &preview,
                deadline,
                false,
                |literal| {
                    assert!(expired_probe.replace(Some(literal.to_owned())).is_none());
                    clock.advance(deadline.duration_since(clock.now()));
                    true
                },
                |_| Ok(true),
            );
            assert_eq!(result.reason, "planning");
            assert!(replay.pty.written.is_empty());
            assert!(!replay.marker.busy());
            assert_eq!(
                broker::get_message(&replay.conn, message.message_id).unwrap(),
                message
            );
            if expired_probe.borrow().is_some() {
                assert_eq!(clock.now(), deadline);
                break;
            }
        }
        let expired_probe = expired_probe
            .into_inner()
            .expect("the deadline interrupted fitting");

        let resumed_probe = RefCell::new(None);
        let (preview, deadline) = replay.drain(250, b"");
        replay.deliver_with_checks(
            &preview,
            deadline,
            false,
            |literal| {
                resumed_probe
                    .borrow_mut()
                    .get_or_insert_with(|| literal.to_owned());
                true
            },
            |_| Ok(true),
        );
        let resumed_probe = resumed_probe
            .into_inner()
            .expect("the next turn resumed fitting");
        assert_ne!(resumed_probe, expired_probe);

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

    #[test]
    fn an_editor_change_discards_cuts_fitted_before_the_deadline() {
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
        let body = "chunk ".repeat(720) + "last chunk";
        let message = replay.queue(&body);
        let (preview, deadline) = replay.drain(0, &codex_composer_frame(size, ""));
        let clock = replay.clock.clone();
        let fitted = Cell::new(false);
        let result = replay.deliver_with_checks(
            &preview,
            deadline,
            false,
            |literal| {
                assert!(!fitted.replace(true));
                assert!(literal.starts_with("[cafleet #"));
                assert_eq!(literal.chars().count(), 512);
                clock.advance(deadline.duration_since(clock.now()));
                true
            },
            |_| Ok(true),
        );
        assert!(fitted.get());
        assert_eq!(result.reason, "planning");
        assert!(replay.pty.written.is_empty());

        let (preview, deadline) = replay.drain(250, &codex_composer_frame(size, "operator draft"));
        let checked_new_draft = Cell::new(false);
        replay.deliver_with_checks(
            &preview,
            deadline,
            false,
            |literal| {
                if !checked_new_draft.replace(true) {
                    assert!(literal.starts_with(" [cafleet #"));
                }
                true
            },
            |_| Ok(true),
        );
        assert!(checked_new_draft.get());
        let insertion = std::str::from_utf8(&replay.pty.written).unwrap();
        assert_eq!(insertion.chars().count(), 512);
        let (payload, index, total) = test_support::multipart_payload(
            insertion
                .strip_prefix(' ')
                .expect("the changed draft needs a separator"),
            &message,
        );
        assert_eq!((index, total), (1, 10));
        assert!(body.starts_with(payload));
        assert_eq!(
            broker::get_message(&replay.conn, message.message_id).unwrap(),
            message
        );
    }
}
