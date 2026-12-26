mod accounting;
mod attempt;
mod plan;

use std::rc::Rc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::broker::{self, Placement, PreviewAttempt, PreviewReservation};
use crate::coding_agent::detector::{
    ComposerContext, ComposerInspection, ComposerPhase, ComposerSource,
};
use crate::coding_agent::terminal::{ComposerPlan, LiteralFraming};
use crate::coding_agent::{ComposerOperation, Detector};
use crate::db::with_database_budget;
use crate::error::CafleetError;
use crate::pane_lock::PaneLock;
use crate::time::{Clock, Deadline};

use super::director_session::{Binding, Session};
use super::marker::{
    AccountingResolution, Activity, SubmissionController, SubmissionOutcome, WriteEvidence,
    WrittenPart,
};
use super::transport::{DrainedInput, InputDrain};
use super::{ByteInput, PtyIo, Result, ScreenSnapshot, Transport};
use accounting::{Accounting, OwnedAttempt, PendingAccounting};
use attempt::{LiteralAttempt, LiteralResult};
use plan::{Fit, PlanningResult};
use plan::{HeadPlan, Planning};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MessageDeliveryState {
    AccountingPending,
    Fenced,
}

impl MessageDeliveryState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::AccountingPending => "accounting_pending",
            Self::Fenced => "fenced",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MessageDelivery {
    pub(crate) state: MessageDeliveryState,
    pub(crate) message_id: i64,
}

#[derive(Clone, PartialEq)]
pub(super) enum PreviewOwner {
    Director(Rc<Session>, Binding),
    Member(serde_json::Value, Placement),
    #[cfg(test)]
    Replay,
}

impl PreviewOwner {
    fn database_identity(&self) -> &serde_json::Value {
        match self {
            Self::Director(session, _) => session.database_identity(),
            Self::Member(identity, _) => &identity["database"],
            #[cfg(test)]
            Self::Replay => unreachable!("an in-memory replay has no database to reopen"),
        }
    }
}

#[derive(Default)]
pub(super) struct DeliveryController {
    next_delivery: Option<Instant>,
    planning: Option<Planning>,
    owner: Option<MessageOwner>,
    pending: Option<PendingAccounting>,
    standby: Option<Connection>,
    fenced_message: Option<i64>,
    fenced_attempt: Option<OwnedAttempt>,
}

struct MessageOwner {
    plan: HeadPlan,
    written: usize,
    reserved_at: String,
}

impl DeliveryController {
    pub(super) fn due(&mut self, now: Instant) -> bool {
        if self.next_delivery.is_some_and(|at| now < at) {
            return false;
        }
        self.next_delivery = Some(now + Duration::from_millis(250));
        true
    }

    #[cfg(test)]
    pub(super) fn wake(&self, now: Instant) -> Instant {
        self.next_delivery.unwrap_or(now)
    }

    pub(super) fn has_owner(&self) -> bool {
        self.owner.is_some()
    }

    pub(super) fn clear_planning(&mut self) {
        self.planning = None;
    }

    fn lose_owner(&mut self) {
        self.owner = None;
        self.clear_planning();
    }

    fn fence(&mut self, message_id: i64, attempt: Option<OwnedAttempt>) {
        self.lose_owner();
        self.fenced_message = Some(message_id);
        self.fenced_attempt = attempt;
    }

    pub(super) fn fenced(&self) -> bool {
        self.fenced_message.is_some()
    }

    pub(super) fn message_delivery(&self) -> Option<MessageDelivery> {
        if let Some(pending) = &self.pending {
            return Some(MessageDelivery {
                state: MessageDeliveryState::AccountingPending,
                message_id: pending.write.evidence.reservation.message_id,
            });
        }
        self.fenced_message.map(|message_id| MessageDelivery {
            state: MessageDeliveryState::Fenced,
            message_id,
        })
    }

    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    fn retirement(&self) -> Option<&OwnedAttempt> {
        self.pending
            .as_ref()
            .map(|pending| &pending.write)
            .or(self.fenced_attempt.as_ref())
    }

    pub(super) fn retirement_for(&self, owner: &PreviewOwner) -> Option<&PreviewAttempt> {
        self.retirement()
            .filter(|write| write.owner == *owner)
            .map(|write| &write.evidence)
    }

    pub(super) fn director_retirement(
        &self,
        session: &Session,
    ) -> Option<(&Binding, &PreviewAttempt)> {
        let write = self.retirement()?;
        match &write.owner {
            PreviewOwner::Director(original, binding) if original.as_ref() == session => {
                Some((binding, &write.evidence))
            }
            _ => None,
        }
    }

    pub(super) fn binding_changed(&mut self, submission: &mut SubmissionController) {
        if let Some(pending) = self.pending.take() {
            let reservation = pending.write.evidence.reservation;
            submission.resolve_accounting(part_key(reservation), AccountingResolution::Fenced);
            self.fence(reservation.message_id, Some(pending.write));
        } else {
            self.lose_owner();
            submission.cancel();
        }
    }

    pub(super) fn retry(
        &mut self,
        submission: &mut SubmissionController,
        conn: &mut Connection,
        owner: &PreviewOwner,
        database_url: &str,
        clock: &dyn Clock,
        validate: impl FnOnce(&Connection) -> Result<bool>,
    ) -> Option<(i64, String)> {
        let pending = self
            .pending
            .as_ref()
            .expect("an accounting retry requires pending evidence");
        let result = match accounting::prepare_recovery(&mut self.standby, conn) {
            Ok(timeout) => {
                let deadline = Deadline::until(clock.now() + Duration::from_millis(200));
                pending
                    .retry(conn, owner, deadline, validate)
                    .reusing_connection(
                        conn,
                        &mut self.standby,
                        Some(database_url),
                        &pending.write.owner,
                        timeout,
                    )
            }
            Err(cause) => Accounting::Fenced(cause),
        };
        if matches!(result, Accounting::Pending) {
            return None;
        }
        let pending = self
            .pending
            .take()
            .expect("accounting resolves the pending evidence");
        let reservation = pending.write.evidence.reservation;
        let id = reservation.message_id;
        match result {
            Accounting::Committed => {
                self.advance_reservation(reservation);
                submission
                    .resolve_accounting(part_key(reservation), AccountingResolution::Committed);
                None
            }
            Accounting::Fenced(cause) => {
                self.fence(id, Some(pending.write));
                submission.resolve_accounting(part_key(reservation), AccountingResolution::Fenced);
                Some((
                    id,
                    format!("message write could not be recorded: {}", cause.message()),
                ))
            }
            Accounting::Pending => unreachable!("pending accounting stays in the controller"),
        }
    }

    fn advance_reservation(&mut self, reservation: PreviewReservation) {
        if reservation.written + 1 == reservation.total {
            self.owner = None;
        } else {
            self.owner
                .as_mut()
                .expect("committed part has an owner")
                .written += 1;
        }
    }
}

fn part_key(reservation: PreviewReservation) -> (i64, usize) {
    (
        reservation.message_id,
        usize::try_from(reservation.written).expect("written count fits the part index"),
    )
}

pub(super) struct Preview {
    pub(super) screen: ScreenSnapshot,
    pub(super) inspection: ComposerInspection,
}

impl Preview {
    pub(super) fn inspect(
        detector: &Detector,
        source: ComposerSource<'_>,
        screen: ScreenSnapshot,
        occupied: bool,
    ) -> Result<Self> {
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
    written: Option<(WriteEvidence, WrittenPart)>,
}

impl DeliveryReport {
    pub(super) fn held(reason: &'static str) -> Self {
        Self {
            reason,
            diagnostic: None,
            written: None,
        }
    }
}

pub(super) struct Delivery<'a> {
    pub(super) recipient: i64,
    pub(super) owner: &'a PreviewOwner,
    pub(super) pane: Option<(&'a str, &'a Placement)>,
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
        self,
        delivery: &mut DeliveryController,
        submission: &mut SubmissionController,
        conn: &mut Connection,
        mut io: MessagePty<'_, I, P>,
        preview: &Preview,
        plain_allowed: impl Fn(&str) -> bool,
        mut valid: impl FnMut(&Connection) -> Result<bool>,
        halted: impl Fn() -> bool,
        mut refresh: impl FnMut(&mut MessagePty<'_, I, P>, Instant, u64) -> Result<Continuation>,
    ) -> Result<DeliveryReport> {
        submission.track(io.transport);
        let Some(proof) = io.transport.take_input_drain() else {
            if !io.transport.manual_input_pending() {
                submission.reset_quiet();
            }
            return Ok(DeliveryReport::held("draining"));
        };
        submission.track_observation_gaps(proof.observation_gap_count());
        let blocked = || halted() || (self.resize_pending)();
        if blocked()
            || !io.transport.preview_screen_current()
            || io.transport.manual_input_pending()
        {
            submission.reset_quiet();
            delivery.clear_planning();
            return Ok(DeliveryReport::held("draining"));
        }
        if submission.busy() && submission.requires_paste() && !io.transport.bracketed_paste() {
            submission.reset_quiet();
            return Ok(DeliveryReport::held("paste_disabled"));
        }
        let result = (|| {
            if submission.busy() {
                match submission
                    .reconcile(&self, conn, &mut io, preview, &proof, &mut valid, &blocked)?
                {
                    SubmissionOutcome::Enter(report) => return Ok(report),
                    SubmissionOutcome::Occupied => {
                        let reason = if delivery.fenced() {
                            "storage_unavailable"
                        } else {
                            "composer_busy"
                        };
                        return Ok(DeliveryReport::held(reason));
                    }
                    SubmissionOutcome::Released => {}
                }
            }
            if !self.allow_stage {
                return Ok(DeliveryReport::held("composer_busy"));
            }
            delivery.reconcile(
                &self,
                conn,
                &mut io,
                preview,
                proof,
                plain_allowed,
                &mut valid,
                &blocked,
                &mut refresh,
            )
        })();
        match result {
            Ok(mut report) => {
                if let Some((evidence, state)) = report.written.take() {
                    submission.occupy(evidence, io.transport, state);
                }
                Ok(report)
            }
            Err(cause) if cause.transient_storage() => {
                submission.reset_quiet();
                Ok(DeliveryReport::held("storage_unavailable"))
            }
            Err(cause) => Err(cause),
        }
    }

    pub(super) fn try_pane(&self) -> Result<Option<PaneLock>> {
        match self.pane {
            Some((database, placement)) => PaneLock::try_acquire(database, placement),
            None => Ok(None),
        }
    }
}

impl DeliveryController {
    #[allow(clippy::too_many_arguments)]
    fn reconcile<I: ByteInput, P: PtyIo>(
        &mut self,
        turn: &Delivery<'_>,
        conn: &mut Connection,
        io: &mut MessagePty<'_, I, P>,
        preview: &Preview,
        proof: DrainedInput,
        plain_allowed: impl Fn(&str) -> bool,
        valid: &mut impl FnMut(&Connection) -> Result<bool>,
        blocked: &impl Fn() -> bool,
        refresh: &mut impl FnMut(&mut MessagePty<'_, I, P>, Instant, u64) -> Result<Continuation>,
    ) -> Result<DeliveryReport> {
        if self.fenced() {
            return Ok(DeliveryReport::held("storage_unavailable"));
        }
        if turn.framing == LiteralFraming::BracketedPaste && !io.transport.bracketed_paste() {
            self.clear_planning();
            return Ok(DeliveryReport::held("paste_disabled"));
        }
        if !preview
            .inspection
            .notification()
            .is_some_and(|editor| editor.admission)
        {
            self.clear_planning();
            return Ok(DeliveryReport::held("composer_busy"));
        }

        let fit = Fit {
            inspection: &preview.inspection,
            composer: turn.plan,
            framing: turn.framing,
            plain_allowed,
        };
        let new_head = self.owner.is_none();
        if new_head
            && let Some(reason) =
                self.plan_head(turn, conn, &fit, io.clock, Activity::read(io.transport))?
        {
            return Ok(DeliveryReport::held(reason));
        }
        let (head, written) = match &self.owner {
            Some(owner) => (&owner.plan, owner.written),
            None => (
                self.planning.as_ref().expect("planned a new head").plan(),
                0,
            ),
        };
        let Some(insertion) = fit.insertion(&head.literal(written)) else {
            return Ok(DeliveryReport::held("composer_too_small"));
        };
        let frame = turn.plan.literal_stage(&insertion, turn.framing)?;
        let mut attempt =
            LiteralAttempt::new(frame, insertion, preview, io.transport, turn.framing);
        let reservation = PreviewReservation {
            recipient: turn.recipient,
            message_id: head.id,
            total: i64::try_from(head.len()).expect("message parts fit a SQLite counter"),
            written: i64::try_from(written).expect("message part index fits a SQLite counter"),
        };
        let sender = head.sender;
        let pane = turn.try_pane()?;
        if turn.pane.is_some() && pane.is_none() {
            return Ok(DeliveryReport::held("pane_busy"));
        }
        if blocked() || io.clock.now() >= turn.deadline {
            return Ok(DeliveryReport::held("draining"));
        }
        let busy_timeout = accounting::prepare_recovery(&mut self.standby, conn)?;
        if new_head {
            let reserved = preview_transaction(conn, turn.deadline, valid, |tx| {
                if broker::queued_head_id(&tx, turn.recipient)? != Some(reservation.message_id)
                    || blocked()
                    || io.clock.now() >= turn.deadline
                {
                    return Ok(None);
                }
                let stamp = io.clock.wall_stamp();
                reservation.reserve(&tx, &stamp)?;
                tx.commit()?;
                Ok(Some(stamp))
            })?;
            let Some(reserved_at) = reserved.flatten() else {
                return Ok(DeliveryReport::held("draining"));
            };
            let plan = self
                .planning
                .take()
                .expect("reservation has a plan")
                .into_plan();
            self.owner = Some(MessageOwner {
                plan,
                written: 0,
                reserved_at,
            });
        }
        let reserved_at = self
            .owner
            .as_ref()
            .expect("literal requires a reservation")
            .reserved_at
            .clone();
        let result = attempt.write(
            conn,
            io,
            proof,
            &reservation,
            &reserved_at,
            sender,
            turn.deadline,
            valid,
            blocked,
            refresh,
        );
        let report = self.finish_attempt(
            turn,
            conn,
            io,
            &attempt,
            reservation,
            reserved_at,
            sender,
            result,
            busy_timeout,
            valid,
        );
        if let Some(pane) = pane {
            pane.release()?;
        }
        report
    }

    fn plan_head(
        &mut self,
        turn: &Delivery<'_>,
        conn: &mut Connection,
        fit: &Fit<'_, impl Fn(&str) -> bool>,
        clock: &dyn Clock,
        activity: Activity,
    ) -> Result<Option<&'static str>> {
        let deadline = Deadline::until(turn.deadline);
        let message = preview_database(conn, deadline, |conn| {
            broker::oldest_queued_message(conn, turn.recipient)
        })?;
        let Some(message) = message else {
            self.planning = None;
            return Ok(Some("ready"));
        };
        if self.planning.as_ref().is_none_or(|plan| {
            plan.id() != message.message_id || !plan.matches(fit.inspection, fit.framing, activity)
        }) {
            self.planning = Some(Planning::new(
                message,
                fit.inspection,
                fit.framing,
                activity,
            ));
        }
        let planning = self.planning.as_mut().expect("current head has a planner");
        match planning.advance(fit, clock, turn.deadline) {
            PlanningResult::Pending => Ok(Some("planning")),
            PlanningResult::TooSmall => {
                self.planning = None;
                Ok(Some("composer_too_small"))
            }
            PlanningResult::Ready => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_attempt(
        &mut self,
        turn: &Delivery<'_>,
        conn: &mut Connection,
        io: &mut MessagePty<'_, impl ByteInput, impl PtyIo>,
        attempt: &LiteralAttempt<'_>,
        reservation: PreviewReservation,
        reserved_at: String,
        sender: i64,
        result: Result<LiteralResult>,
        busy_timeout: Duration,
        valid: &mut impl FnMut(&Connection) -> Result<bool>,
    ) -> Result<DeliveryReport> {
        let id = reservation.message_id;
        let owned = || OwnedAttempt {
            owner: turn.owner.clone(),
            evidence: PreviewAttempt {
                reservation,
                reserved_at: reserved_at.clone(),
                attempted_at: attempt
                    .stamp
                    .clone()
                    .expect("possible write has an attempt timestamp"),
            },
        };
        let result = match result {
            Ok(LiteralResult::Complete {
                evidence,
                completed_at,
                accounting,
            }) => {
                let accounting = accounting.reusing_connection(
                    conn,
                    &mut self.standby,
                    turn.pane.map(|(url, _)| url),
                    turn.owner,
                    busy_timeout,
                );
                let mut report = DeliveryReport::held("ready");
                let state = match accounting {
                    Accounting::Committed => {
                        self.advance_reservation(reservation);
                        WrittenPart::Committed
                    }
                    Accounting::Pending => {
                        self.pending = Some(PendingAccounting {
                            write: owned(),
                            completed_at,
                        });
                        WrittenPart::AwaitingAccounting
                    }
                    Accounting::Fenced(cause) => {
                        self.fence(id, Some(owned()));
                        report.reason = "storage_unavailable";
                        report.diagnostic = Some((
                            id,
                            format!("message write could not be recorded: {}", cause.message()),
                        ));
                        WrittenPart::Disarmed
                    }
                };
                report.written = Some((evidence, state));
                return Ok(report);
            }
            other => other,
        };
        if !attempt.possible_write() {
            if reservation.written == 0 {
                let released = settle_reservation(conn, io.clock, valid, |tx| {
                    reservation.release(tx, &reserved_at)
                });
                if let Err(cause) = released {
                    self.fence(id, None);
                    return Ok(DeliveryReport {
                        reason: "storage_unavailable",
                        written: None,
                        diagnostic: Some((
                            id,
                            format!(
                                "message reservation could not be released: {}",
                                cause.message()
                            ),
                        )),
                    });
                }
                self.owner = None;
            }
            return match result {
                Ok(_) | Err(CafleetError::DeadlineExceeded) => Ok(DeliveryReport::held("draining")),
                Err(cause) => Err(cause),
            };
        }

        let verified_chat = (io.transport.screen_seq() == attempt.verified_chat
            && io.transport.observation_complete())
        .then_some(attempt.verified_chat);
        let mut report = DeliveryReport {
            reason: "ready",
            written: Some((
                WriteEvidence::capture(
                    id,
                    part_key(reservation).1,
                    sender,
                    turn.framing,
                    io.transport,
                    verified_chat,
                ),
                WrittenPart::Disarmed,
            )),
            diagnostic: Some((
                id,
                format!(
                    "message literal interrupted after {} accepted bytes",
                    attempt.offset
                ),
            )),
        };
        if let Err(cause) = result {
            report.diagnostic = Some((
                id,
                format!("message literal interrupted: {}", cause.message()),
            ));
        }
        let live_attempt = owned();
        let record = settle_reservation(conn, io.clock, valid, |tx| {
            reservation.uncertain(tx, &reserved_at, &live_attempt.evidence.attempted_at)
        });
        self.owner = None;
        if let Err(cause) = record {
            self.fence(id, Some(live_attempt));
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

pub(super) fn preview_transaction<T>(
    conn: &mut Connection,
    deadline: Instant,
    valid: &mut impl FnMut(&Connection) -> Result<bool>,
    operation: impl FnOnce(rusqlite::Transaction<'_>) -> Result<T>,
) -> Result<Option<T>> {
    preview_database(conn, Deadline::until(deadline), |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if valid(&tx)? {
            operation(tx).map(Some)
        } else {
            Ok(None)
        }
    })
}

pub(super) fn preview_database<T>(
    conn: &mut Connection,
    deadline: Deadline,
    operation: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<T> {
    with_database_budget(conn, deadline, |conn| {
        conn.busy_handler(Some(|_| false))?;
        operation(conn)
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{MessageRecord, MessageStatus};
    use crate::coding_agent::CodingAgent;
    use crate::runtime::marker::notification_header;
    use crate::runtime::service::test_support::scenario::codex_composer_frame;
    use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty, Observer};
    use crate::runtime::{TerminalSize, TransportLimits};
    use crate::time::test_support::TestClock;
    use std::cell::RefCell;
    use std::sync::Arc;

    const HEADER: &str = "[cafleet #42 from #2]";

    struct Replay {
        clock: Arc<TestClock>,
        conn: Connection,
        marker: SubmissionController,
        delivery: DeliveryController,
        transport: Transport,
        pty: FakePty,
        outer: FakeInput,
        display: FakeDisplay,
        observer: Observer,
        detector: Detector,
        plan: ComposerPlan,
        source: ComposerSource<'static>,
        framing: LiteralFraming,
        sender: i64,
        recipient: i64,
    }

    impl Replay {
        fn new(agent: CodingAgent, size: TerminalSize) -> Self {
            use crate::broker::fleets::test_support::create_fleet_fixture;
            use crate::broker::members::test_support::register;
            let version = match agent {
                CodingAgent::Codex => "0.177.3",
                CodingAgent::Opencode => "2.4.5",
                CodingAgent::Claude => unreachable!(),
            };
            let mut conn = crate::db::test_support::initialized_memory_conn();
            let (fleet, sender) = create_fleet_fixture(&mut conn, "preview replay");
            let recipient = register(&mut conn, fleet, "recipient", Some("%1"));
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
            Self {
                clock,
                conn,
                marker: SubmissionController::new(),
                delivery: DeliveryController::default(),
                transport,
                pty: FakePty::new(b"", 65536),
                outer: FakeInput::default(),
                display: FakeDisplay::default(),
                observer: Observer::default(),
                detector: Detector::new(agent, Some(version)),
                plan: agent.composer_plan(ComposerOperation::Prompt).unwrap(),
                source: ComposerSource::Member,
                framing: LiteralFraming::Plain,
                sender,
                recipient,
            }
        }

        fn queue(&mut self, body: &str) -> MessageRecord {
            broker::send_message(&mut self.conn, self.sender, self.recipient, body).unwrap()
        }

        fn occupy(&mut self) {
            self.marker.stage(42, 2, &self.transport, self.framing);
        }

        fn step(&mut self, advance: u64, bytes: &[u8]) -> Preview {
            self.check_fit(advance, bytes, |_| true).0
        }

        fn check_fit(
            &mut self,
            advance: u64,
            bytes: &[u8],
            plain_allowed: impl Fn(&str) -> bool,
        ) -> (Preview, &'static str) {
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
            assert!(matches!(drain, InputDrain::Quiescent));
            let preview = Preview::inspect(
                &self.detector,
                self.source,
                self.transport.snapshot(),
                self.marker.busy(),
            )
            .unwrap();
            let report = Delivery {
                recipient: self.recipient,
                owner: &PreviewOwner::Replay,
                pane: None,
                plan: &self.plan,
                framing: self.framing,
                allow_enter: true,
                allow_stage: true,
                deadline,
                resize_pending: &|| false,
            }
            .drive(
                &mut self.delivery,
                &mut self.marker,
                &mut self.conn,
                MessagePty {
                    transport: &mut self.transport,
                    outer: &mut self.outer,
                    pty: &mut self.pty,
                    clock: self.clock.as_ref(),
                },
                &preview,
                plain_allowed,
                |_| Ok(true),
                || false,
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
            .unwrap();
            (preview, report.reason)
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
        for (name, start, quiet_ms) in [
            ("matching header", HEADER, 0),
            ("different draft", "visible continuation", 600_000),
        ] {
            let mut replay = Replay::new(CodingAgent::Opencode, size);
            replay.occupy();
            let first = format!("{start}{}", " tail".repeat((116 - start.len()) / 5));
            let rest = "rest ".repeat(23);
            let full =
                opencode_editor_frame(size.cols, &[&first, &rest, &rest, &rest, &rest, "end"]);
            let preview = replay.step(0, &full);
            let region = preview.inspection.editor.expect(name).editable;
            assert_eq!(region.bottom - region.top, 6, "{name}");
            replay.step(600_000, b"");
            assert!(replay.pty.written.is_empty(), "{name}");
            assert!(replay.marker.busy(), "{name}");

            replay.step(0, &opencode_editor_frame(size.cols, &[start]));
            if quiet_ms > 0 {
                replay.step(quiet_ms - 1, b"");
                assert!(replay.pty.written.is_empty(), "{name}");
                replay.step(1, b"");
            }
            assert_eq!(replay.pty.written, replay.plan.submit(), "{name}");
        }
    }

    #[test]
    fn opencode_splits_a_short_body_if_its_projection_fills_the_editor() {
        let size = TerminalSize { rows: 40, cols: 80 };
        let draft = "human draft ".repeat(4) + "end";
        let frame = opencode_editor_frame(size.cols, &[&draft]);
        for (name, words, status) in [
            ("five rows", 42, MessageStatus::Sent),
            ("six rows", 57, MessageStatus::Queued),
        ] {
            let mut replay = Replay::new(CodingAgent::Opencode, size);
            let body = "body ".repeat(words);
            let queued = replay.queue(body.trim_end());
            replay.step(0, &frame);
            let inserted = std::str::from_utf8(&replay.pty.written).unwrap();
            let literal = inserted.strip_prefix(' ').expect(name);
            let header = notification_header(queued.message_id, queued.from_member_id);
            let whole = format!(
                "{header} resume your work if something was running | body: {}",
                queued.text
            );
            assert!(whole.chars().count() + 1 < 512, "{name}");
            if status == MessageStatus::Queued {
                let (payload, index, total) = test_support::multipart_payload(literal, &queued);
                assert_eq!((index, total), (1, 2), "{name}");
                assert!(body.starts_with(payload), "{name}");
            } else {
                assert_eq!(literal, whole, "{name}");
            }
            let stored = broker::get_message(&replay.conn, queued.message_id).unwrap();
            assert_eq!(stored.status, status, "{name}");
        }
    }

    #[test]
    fn multipart_round_trip_keeps_boundary_spaces_and_replans_for_a_two_digit_total() {
        let size = TerminalSize {
            rows: 20,
            cols: 560,
        };
        let mut replay = Replay::new(CodingAgent::Codex, size);
        let beginning = "a ".repeat(1980);
        let body = format!("{beginning}日本語\r\n🦀\t\x1b\x7f [4/8]  ");
        let folded = format!("{beginning}日本語⏎🦀␉\\x1b\\x7f [4/8]␠␠");
        let message = replay.queue(&body);
        let empty = codex_composer_frame(size, "");
        let mut reassembled = String::new();
        let mut cut_a_space = false;
        for index in 1..=10 {
            let start = replay.pty.written.len();
            replay.step(50, &empty);
            for _ in 0..20 {
                if replay.pty.written.len() > start {
                    break;
                }
                replay.step(250, b"");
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
            replay.step(50, &codex_composer_frame(size, &literal));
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
    fn a_failed_delivery_record_fences_enter_and_later_messages() {
        let size = TerminalSize {
            rows: 17,
            cols: 103,
        };
        let mut replay = Replay::new(CodingAgent::Codex, size);
        let head = replay.queue("first");
        let next = replay.queue("second");
        replay
            .conn
            .execute_batch(
                "CREATE TEMP TRIGGER reject_delivery BEFORE UPDATE OF status_state ON messages
             WHEN NEW.status_state='sent' BEGIN SELECT RAISE(ABORT, 'failed settlement'); END;",
            )
            .unwrap();
        let empty = codex_composer_frame(size, "");
        let (_, reason) = replay.check_fit(0, &empty, |_| true);
        assert_eq!(reason, "storage_unavailable");
        let draft = format!(
            "{} resume your work if something was running | body: first",
            notification_header(head.message_id, head.from_member_id)
        );
        assert_eq!(replay.pty.written, draft.as_bytes());
        replay
            .conn
            .execute_batch("DROP TRIGGER reject_delivery")
            .unwrap();
        replay.step(50, &codex_composer_frame(size, &draft));
        replay.step(600_001, &empty);
        assert_eq!(replay.pty.written, draft.as_bytes());
        for message in [head, next] {
            assert_eq!(
                broker::get_message(&replay.conn, message.message_id)
                    .unwrap()
                    .status,
                MessageStatus::Queued
            );
        }
    }

    #[test]
    fn a_partial_paste_resumes_after_a_matching_editor_and_closes_after_a_conflict() {
        let size = TerminalSize {
            rows: 20,
            cols: 120,
        };
        for (name, contradictory) in [("matching prefix", false), ("conflicting draft", true)] {
            let mut replay = Replay::new(CodingAgent::Codex, size);
            replay.framing = LiteralFraming::BracketedPaste;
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
            replay.step(0, &empty);
            let recorded = broker::get_message(&replay.conn, message.message_id).unwrap();
            assert_eq!(recorded.text, message.text, "{name}");
            if contradictory {
                let expected = format!("\x1b[200~{prefix}\x1b[201~");
                assert_eq!(recorded.status, MessageStatus::Uncertain, "{name}");
                assert_eq!(replay.pty.written, expected.as_bytes(), "{name}");
                replay.step(600_001, &codex_composer_frame(size, &literal));
                assert_eq!(replay.pty.written, expected.as_bytes(), "{name}");
            } else {
                let staged = format!("\x1b[200~{literal}\x1b[201~");
                assert_eq!(recorded.status, MessageStatus::Sent, "{name}");
                assert_eq!(replay.pty.written, staged.as_bytes(), "{name}");
                replay.step(50, &codex_composer_frame(size, &literal));
                assert_eq!(
                    replay.pty.written,
                    format!("{staged}\r").as_bytes(),
                    "{name}"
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
        let director_pty = CodingAgent::Codex.director_pty("0.177.3").unwrap();
        for (role, source) in [
            ("Director", ComposerSource::Director(director_pty)),
            ("member", ComposerSource::Member),
        ] {
            let mut free = Replay::new(CodingAgent::Codex, size);
            free.source = source;
            let queued = free.queue("queued behind the native hint");
            free.step(0, &frame);
            free.step(600_001, b"");
            assert!(free.pty.written.is_empty(), "{role}");
            assert!(!free.marker.busy(), "{role}");
            assert_eq!(
                broker::get_message(&free.conn, queued.message_id).unwrap(),
                queued,
                "{role}"
            );

            let mut occupied = Replay::new(CodingAgent::Codex, size);
            occupied.source = source;
            occupied.occupy();
            occupied.step(0, &frame);
            assert_eq!(occupied.pty.written, occupied.plan.submit(), "{role}");
            occupied.step(600_001, b"");
            assert_eq!(occupied.pty.written, occupied.plan.submit(), "{role}");
        }
    }

    #[test]
    fn planning_finishes_crlf_and_yields_at_the_trailing_scan_budget() {
        let size = TerminalSize {
            rows: 20,
            cols: 560,
        };
        let frame = codex_composer_frame(size, "");
        for (name, body, fits_first) in [
            ("CRLF crosses the fold budget", format!("{}\r\n", "a".repeat(16_383)), true),
            ("trailing scan hits the budget", " ".repeat(16_384), false),
        ] {
            let mut replay = Replay::new(CodingAgent::Codex, size);
            let queued = replay.queue(&body);
            let clock = replay.clock.clone();
            let fitted = std::cell::Cell::new(false);
            let allow = |_: &str| {
                assert!(!fitted.replace(true), "{name}");
                clock.advance(Duration::from_millis(200));
                true
            };
            let (_, reason) = replay.check_fit(0, &frame, allow);
            assert_eq!(reason, "planning", "{name}");
            assert_eq!(fitted.get(), fits_first, "{name}");
            if !fits_first {
                let (_, reason) = replay.check_fit(250, b"", allow);
                assert_eq!(reason, "planning", "{name}");
                assert!(fitted.get(), "{name}");
            }
            assert!(replay.pty.written.is_empty(), "{name}");
            assert_eq!(
                broker::get_message(&replay.conn, queued.message_id).unwrap(),
                queued,
                "{name}"
            );
        }
    }

    #[test]
    fn interrupted_fitting_resumes_only_for_the_same_editor() {
        let size = TerminalSize {
            rows: 20,
            cols: 560,
        };
        let body = "x".repeat(ComposerPlan::MAX_PAYLOAD_BYTES + 1);
        for (name, draft) in [("resume", ""), ("refit", "operator draft")] {
            let mut replay = Replay::new(CodingAgent::Codex, size);
            let message = replay.queue(&body);
            let clock = replay.clock.clone();
            let empty = codex_composer_frame(size, "");
            let interrupted = RefCell::new(None);
            for turn in 0..256 {
                let frame = if turn == 0 { empty.as_slice() } else { b"" };
                let (_, reason) = replay.check_fit(250, frame, |literal| {
                    assert!(
                        interrupted.replace(Some(literal.to_owned())).is_none(),
                        "{name}"
                    );
                    clock.advance(Duration::from_millis(200));
                    true
                });
                assert_eq!(reason, "planning", "{name}");
                if interrupted.borrow().is_some() {
                    break;
                }
            }
            let first = interrupted.into_inner().expect(name);
            assert_eq!(first.chars().count(), 512, "{name}");
            assert!(replay.pty.written.is_empty(), "{name}");
            assert!(!replay.marker.busy(), "{name}");
            assert_eq!(
                broker::get_message(&replay.conn, message.message_id).unwrap(),
                message,
                "{name}"
            );

            let next = RefCell::new(None);
            let frame = if draft.is_empty() {
                Vec::new()
            } else {
                codex_composer_frame(size, draft)
            };
            for turn in 0..256 {
                let bytes = if turn == 0 { frame.as_slice() } else { b"" };
                replay.check_fit(250, bytes, |literal| {
                    next.borrow_mut().get_or_insert_with(|| literal.to_owned());
                    true
                });
                if !replay.pty.written.is_empty() {
                    break;
                }
            }
            let next = next.into_inner().expect(name);
            let inserted = std::str::from_utf8(&replay.pty.written).unwrap();
            assert_eq!(inserted.chars().count(), 512, "{name}");
            let literal = if draft.is_empty() {
                assert_ne!(next, first, "{name}");
                inserted
            } else {
                assert!(next.starts_with(" [cafleet #"), "{name}");
                inserted.strip_prefix(' ').expect(name)
            };
            let (payload, index, total) = test_support::multipart_payload(literal, &message);
            assert_eq!(index, 1, "{name}");
            assert!(total >= 129, "{name}");
            assert!(body.starts_with(payload), "{name}");
            assert_eq!(
                broker::get_message(&replay.conn, message.message_id).unwrap(),
                message,
                "{name}"
            );
        }
    }
}
