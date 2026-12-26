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
use super::transport::{DrainedInput, InputDrain, PreviewReadiness};
use super::{ByteInput, PtyIo, Result, ScreenSnapshot, Transport};
use accounting::{Accounting, OwnedAttempt, PendingAccounting};
use attempt::{LiteralAttempt, LiteralResult};
use plan::{Fit, PlanningInput, PlanningResult};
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

enum HeadSelection {
    Empty,
    Verified(PlanningInput),
    Held(DeliveryReport),
}

fn select_head(tx: &rusqlite::Transaction<'_>, recipient: i64) -> Result<HeadSelection> {
    let Some(message) = broker::oldest_queued_message(tx, recipient)? else {
        return Ok(HeadSelection::Empty);
    };
    Ok(match broker::runtime::event_reference(tx, &message) {
        Ok(reference) => HeadSelection::Verified(PlanningInput { message, reference }),
        Err(cause) => HeadSelection::Held(DeliveryReport {
            diagnostic: Some((
                message.message_id,
                format!(
                    "runtime event association could not be verified: {}",
                    cause.message()
                ),
            )),
            ..DeliveryReport::held("storage_unavailable")
        }),
    })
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
                submission.invalidate_chat();
            }
            return Ok(DeliveryReport::held("draining"));
        };
        submission.track_observation_gaps(proof.observation_gap_count());
        let blocked = || halted() || (self.resize_pending)();
        if blocked()
            || preview.screen.screen_seq != proof.output_seq()
            || !io.transport.preview_screen_current()
            || io.transport.manual_input_pending()
        {
            submission.invalidate_chat();
            delivery.clear_planning();
            return Ok(DeliveryReport::held("draining"));
        }
        if submission.busy() && submission.requires_paste() && !io.transport.bracketed_paste() {
            submission.invalidate_chat();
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
                submission.invalidate_chat();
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
            .is_some_and(|editor| editor.admission && editor.complete && editor.text.is_empty())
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
            && let Some(report) =
                self.plan_head(turn, conn, &fit, io.clock, Activity::read(io.transport))?
        {
            return Ok(report);
        }
        let (head, written) = match &self.owner {
            Some(owner) => (&owner.plan, owner.written),
            None => (
                self.planning.as_ref().expect("planned a new head").plan(),
                0,
            ),
        };
        let literal = head.literal(written);
        if fit.insertion(&literal).is_none() {
            return Ok(DeliveryReport::held("composer_too_small"));
        }
        let frame = turn.plan.literal_stage(&literal, turn.framing)?;
        let mut attempt = LiteralAttempt::new(frame, literal, preview, io.transport, turn.framing);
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
            let planning = self.planning.take().expect("new head has a plan");
            let reserved = preview_transaction(conn, turn.deadline, valid, |tx| {
                match select_head(&tx, turn.recipient)? {
                    HeadSelection::Verified(input) if input == planning.input => {}
                    HeadSelection::Held(report) => return Ok(Err(report)),
                    _ => return Ok(Err(DeliveryReport::held("draining"))),
                }
                if blocked()
                    || !matches!(
                        io.transport
                            .preview_ready(&proof, io.outer, io.pty, turn.deadline)?,
                        PreviewReadiness::Ready
                    )
                    || blocked()
                {
                    return Ok(Err(DeliveryReport::held("draining")));
                }
                let stamp = io.clock.wall_stamp();
                reservation.reserve(&tx, &stamp)?;
                tx.commit()?;
                Ok(Ok(stamp))
            })?;
            let reserved_at = match reserved {
                Some(Ok(stamp)) => stamp,
                Some(Err(report)) => return Ok(report),
                None => return Ok(DeliveryReport::held("draining")),
            };
            self.owner = Some(MessageOwner {
                plan: planning.into_plan(),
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
    ) -> Result<Option<DeliveryReport>> {
        let deadline = Deadline::until(turn.deadline);
        let selected = preview_database(conn, deadline, |conn| {
            let tx = conn.transaction()?;
            let selected = select_head(&tx, turn.recipient)?;
            tx.commit()?;
            Ok(selected)
        })?;
        let input = match selected {
            HeadSelection::Verified(input) => input,
            HeadSelection::Empty => {
                self.clear_planning();
                return Ok(Some(DeliveryReport::held("ready")));
            }
            HeadSelection::Held(report) => {
                self.clear_planning();
                return Ok(Some(report));
            }
        };
        if self.planning.as_ref().is_none_or(|plan| {
            plan.input != input || !plan.matches(fit.inspection, fit.framing, activity)
        }) {
            self.planning = Some(Planning::new(input, fit.inspection, fit.framing, activity));
        }
        let planning = self.planning.as_mut().expect("current head has a planner");
        match planning.advance(fit, clock, turn.deadline) {
            PlanningResult::Pending => Ok(Some(DeliveryReport::held("planning"))),
            PlanningResult::TooSmall => {
                self.clear_planning();
                Ok(Some(DeliveryReport::held("composer_too_small")))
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
                        WrittenPart::Committed(attempt.insertion.clone())
                    }
                    Accounting::Pending => {
                        self.pending = Some(PendingAccounting {
                            write: owned(),
                            completed_at,
                        });
                        WrittenPart::AwaitingAccounting(attempt.insertion.clone())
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
    use crate::runtime::Transport;
    use crate::time::{Clock, test_support::TestClock};
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use std::io;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[derive(Clone)]
    pub(crate) struct BusyTape {
        events: Arc<Mutex<Vec<Value>>>,
        clock: Arc<TestClock>,
        start: Instant,
    }

    impl BusyTape {
        fn push_at(&self, mut event: Value, now: Instant) {
            let mut tape = self.events.lock().unwrap();
            event["ordinal"] = json!(tape.len());
            event["monotonic_ms"] =
                json!(now.saturating_duration_since(self.start).as_millis() as u64);
            tape.push(event);
        }

        fn push(&self, event: Value) {
            self.push_at(event, self.clock.now());
        }

        fn len(&self) -> usize {
            self.events.lock().unwrap().len()
        }

        fn since(&self, start: usize) -> Vec<Value> {
            self.events.lock().unwrap()[start..].to_vec()
        }

        pub(crate) fn reader_locked(&self) {
            self.push(json!({"kind":"reader_locked","wall_at":self.clock.wall_stamp()}));
        }

        pub(crate) fn pty(&self, bytes: &[u8], result: &io::Result<usize>, human: bool) {
            let (accepted, outcome) = match result {
                Ok(count) => (*count, "accepted"),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => (0, "no_io"),
                Err(_) => (0, "failed"),
            };
            self.push(json!({
                "kind":"pty_attempt", "target":if human {"human"} else if bytes == b"\r" {"submit"} else {"literal"},
                "bytes_hex":crate::digest::hex(bytes),
                "accepted":accepted, "result":outcome,
            }));
        }

        fn observe_sql(&self, conn: &mut Connection, message: i64) {
            use rusqlite::trace::{TraceEvent, TraceEventCodes};
            let trace = self.clone();
            conn.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(statement, _) = event {
                        let sql = statement
                            .expanded_sql()
                            .expect("SQL trace includes expanded SQL");
                        let sql = sql.trim().trim_end_matches(';');
                        let kind = match sql {
                            "BEGIN IMMEDIATE" => "begin",
                            "COMMIT" => "commit_attempt",
                            "ROLLBACK" => "rollback_attempt",
                            _ if sql.starts_with("UPDATE messages") => "message_update_attempt",
                            _ => return,
                        };
                        trace.push(json!({"kind":kind,"sql":sql}));
                    }
                }),
            )
            .unwrap();
            let trace = self.clone();
            conn.update_hook(Some(move |_, _: &str, table: &str, row| {
                if table == "messages" && row == message {
                    trace.push(json!({"kind":"message_updated","id":row,"updated_rows":1}));
                }
            }))
            .unwrap();
            let trace = self.clone();
            conn.rollback_hook(Some(move || {
                trace.push(json!({"kind":"rollback_observed"}))
            }))
            .unwrap();
        }
    }

    pub(in crate::runtime) fn advance_wall_on_next_commit(
        conn: &mut Connection,
        clock: Arc<TestClock>,
    ) {
        let mut clock = Some(clock);
        conn.commit_hook(Some(move || {
            if let Some(clock) = clock.take() {
                clock.advance_wall(Duration::from_secs(1));
            }
            false
        }))
        .unwrap();
    }

    pub(in crate::runtime) struct ReconciliationTrace {
        id: String,
        role: &'static str,
        scenario: &'static str,
        directory: std::path::PathBuf,
        tape: BusyTape,
        rows_before: Vec<Value>,
        observations: serde_json::Map<String, Value>,
    }

    impl ReconciliationTrace {
        pub(in crate::runtime) fn new(
            role: &'static str,
            scenario: &'static str,
            clock: Arc<TestClock>,
            conn: &mut Connection,
            message: &crate::broker::MessageRecord,
        ) -> Option<Self> {
            let directory = std::env::var_os("CAFLEET_RECONCILIATION_EVIDENCE")?.into();
            let rows_before = Self::rows(conn);
            let tape = BusyTape {
                events: Arc::new(Mutex::new(Vec::new())),
                start: clock.now(),
                clock,
            };
            tape.observe_sql(conn, message.message_id);
            Some(Self {
                id: format!("{role}_{scenario}"),
                role,
                scenario,
                directory,
                tape,
                rows_before,
                observations: serde_json::Map::new(),
            })
        }

        pub(in crate::runtime) fn tape(&self) -> BusyTape {
            self.tape.clone()
        }

        pub(in crate::runtime) fn share(
            role: &'static str,
            scenario: &'static str,
            tape: BusyTape,
            conn: &Connection,
        ) -> Option<Self> {
            let directory = std::env::var_os("CAFLEET_RECONCILIATION_EVIDENCE")?.into();
            Some(Self {
                id: format!("{role}_{scenario}"),
                role,
                scenario,
                directory,
                tape,
                rows_before: Self::rows(conn),
                observations: serde_json::Map::new(),
            })
        }

        pub(in crate::runtime) fn request(&self, kind: &str, detail: Value) {
            self.tape.push(json!({"kind":kind,"detail":detail}));
        }

        pub(in crate::runtime) fn transaction_phases(&self) -> Value {
            json!(
                self.tape
                    .since(0)
                    .into_iter()
                    .filter(|event| matches!(
                        event["kind"].as_str(),
                        Some(
                            "begin"
                                | "message_update_attempt"
                                | "message_updated"
                                | "commit_attempt"
                                | "rollback_attempt"
                                | "rollback_observed"
                        )
                    ))
                    .collect::<Vec<_>>()
            )
        }

        pub(in crate::runtime) fn observe(&mut self, name: &str, value: Value) {
            assert!(
                self.observations.insert(name.into(), value).is_none(),
                "{name}"
            );
        }

        pub(in crate::runtime) fn rows(writer: &Connection) -> Vec<Value> {
            let reader = Connection::open(writer.path().expect("file-backed evidence")).unwrap();
            let mut query = reader.prepare(
                "SELECT message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,
                        text,preview_total,preview_written,preview_reserved_at
                 FROM messages ORDER BY message_id",
            ).unwrap();
            query.query_map([], |row| Ok(json!({
                "id":row.get::<_,i64>(0)?, "sender":row.get::<_,i64>(1)?, "recipient":row.get::<_,i64>(2)?,
                "created_at":row.get::<_,String>(3)?, "status":row.get::<_,String>(4)?,
                "status_timestamp":row.get::<_,String>(5)?, "text":row.get::<_,String>(6)?,
                "preview_total":row.get::<_,i64>(7)?, "preview_written":row.get::<_,i64>(8)?,
                "preview_reserved_at":row.get::<_,Option<String>>(9)?,
            }))).unwrap().collect::<rusqlite::Result<_>>().unwrap()
        }

        pub(in crate::runtime) fn finish(&self, writer: &Connection, child: &[u8]) {
            self.write(&self.id, self.scenario, &self.observations, writer, child);
        }

        pub(in crate::runtime) fn finish_as(
            &self,
            scenario: &str,
            observation_names: &[&str],
            writer: &Connection,
            child: &[u8],
        ) {
            let observations = observation_names
                .iter()
                .map(|&name| (name.to_owned(), self.observations[name].clone()))
                .collect();
            self.write(
                &format!("{}_{scenario}", self.role),
                scenario,
                &observations,
                writer,
                child,
            );
        }

        fn write(
            &self,
            id: &str,
            scenario: &str,
            observations: &serde_json::Map<String, Value>,
            writer: &Connection,
            child: &[u8],
        ) {
            use std::io::Write;

            let events = self.tape.since(0);
            let mut requests = Vec::new();
            let mut attempts = Vec::new();
            let mut accepted = String::new();
            for event in events {
                let kind = event["kind"].as_str().unwrap();
                if kind == "pty_attempt" {
                    let bytes = event["bytes_hex"].as_str().unwrap();
                    let count = event["accepted"].as_u64().unwrap() as usize;
                    accepted.push_str(&bytes[..count * 2]);
                    attempts.push(json!({
                        "ordinal":event["ordinal"],"target":event["target"],
                        "bytes_hex":bytes,"accepted":count,"result":event["result"],
                    }));
                } else {
                    let detail = event.get("detail").cloned().unwrap_or(event.clone());
                    requests.push(json!({"ordinal":event["ordinal"],"kind":kind,"detail":detail}));
                }
            }
            assert_eq!(accepted, crate::digest::hex(child), "{id}");
            let record = json!({
                "id":id,"role":self.role,"scenario":scenario,"requests":requests,
                "pty_attempts":attempts,"child_bytes_hex":accepted,"rows_before":self.rows_before,
                "rows_after":Self::rows(writer),"observations":observations,
            });
            let path = self.directory.join(format!("{id}.jsonl"));
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap();
            serde_json::to_writer(&mut output, &record).unwrap();
            output.write_all(b"\n").unwrap();
        }
    }

    pub(crate) struct BusyTrace {
        role: &'static str,
        branch: &'static str,
        start: Instant,
        tape: BusyTape,
        turns: Vec<Value>,
        before: Option<Value>,
        after: Option<Value>,
        completed_at: Option<String>,
        message: i64,
        header: String,
        journal_mode: String,
        account: Option<Value>,
        frozen_initial_hex: Option<String>,
        frozen_next_hex: Option<String>,
    }

    impl BusyTrace {
        pub(crate) fn new(
            role: &'static str,
            branch: &'static str,
            clock: Arc<TestClock>,
            conn: &mut Connection,
            message: &crate::broker::MessageRecord,
        ) -> Self {
            let start = clock.now();
            let tape = BusyTape {
                events: Arc::new(Mutex::new(Vec::new())),
                clock,
                start,
            };
            conn.busy_timeout(std::time::Duration::ZERO).unwrap();
            tape.observe_sql(conn, message.message_id);
            Self {
                role,
                branch,
                start,
                tape,
                turns: Vec::new(),
                before: None,
                after: None,
                completed_at: None,
                message: message.message_id,
                header: crate::runtime::marker::notification_header(
                    message.message_id,
                    message.from_member_id,
                ),
                journal_mode: conn
                    .query_row("PRAGMA journal_mode", [], |row| row.get(0))
                    .unwrap(),
                account: None,
                frozen_initial_hex: None,
                frozen_next_hex: None,
            }
        }

        pub(crate) fn tape(&self) -> BusyTape {
            self.tape.clone()
        }

        pub(crate) fn begin_turn(&self, now: Instant) -> usize {
            let start = self.tape.len();
            self.tape.push_at(json!({"kind":"turn"}), now);
            start
        }

        pub(crate) fn observe_turn(
            &mut self,
            start: usize,
            now: Instant,
            regular_deadline: Instant,
            (transport, editor_empty): (&Transport, bool),
            pending: (bool, bool),
            writer: &Connection,
        ) {
            let events = self.tape.since(start);
            if events
                .iter()
                .any(|event| event["kind"] == "rollback_observed")
            {
                assert!(writer.is_autocommit());
                self.tape.push(json!({"kind":"rollback_autocommit"}));
            }
            let attempts: Vec<_> = events
                .iter()
                .filter(|event| event["kind"] == "pty_attempt")
                .map(|event| {
                    json!({
                        "target":event["target"],"bytes_hex":event["bytes_hex"],
                        "accepted":event["accepted"],"result":event["result"],
                    })
                })
                .collect();
            let snapshot = transport.snapshot();
            let screen = snapshot.view().contents();
            let header = screen.contains(&self.header);
            let healthy = transport.observation_complete() && transport.preview_screen_current();
            let accounts = if pending.0 || pending.1 {
                self.observed_account(&self.tape.since(start), pending.1)
                    .map(|phases| vec![phases])
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            self.turns.push(json!({
                "monotonic_ms":now.duration_since(self.start).as_millis() as u64,
                "regular_deadline_ms":regular_deadline.saturating_duration_since(self.start).as_millis() as u64,
                "ordinal":events[0]["ordinal"],"pending_before":pending.0,"pending_after":pending.1,
                "screen_seq":snapshot.screen_seq,"editor":screen,"matching_header":header,
                "verified_submit_seq":transport.verified_manual_submit().map(|(_, boundary)| boundary),
                "cleared":healthy && editor_empty,"healthy":healthy,
                "pty_attempts":attempts,"accounts":accounts,
            }));
        }

        fn observed_account(&self, events: &[Value], busy: bool) -> Option<Vec<Value>> {
            let accounting = events.iter().position(|event| {
                event["kind"] == "message_update_attempt"
                    && event["sql"]
                        .as_str()
                        .unwrap()
                        .contains("status_state=COALESCE")
            })?;
            let account = self
                .account
                .as_ref()
                .expect("accounting has retained its request");
            let sql = events[accounting]["sql"].as_str().unwrap();
            let recipient = account["recipient"].as_i64().unwrap();
            let id = account["id"].as_i64().unwrap();
            let total = account["total"].as_i64().unwrap();
            let written = account["written"].as_i64().unwrap();
            let reserved_at = account["reserved_at"].as_str().unwrap();
            let timestamp = if written + 1 == total {
                let completed_at = account["completed_at"].as_str().unwrap();
                format!("status_timestamp=COALESCE('{completed_at}',")
            } else {
                "status_timestamp=COALESCE(NULL,".to_owned()
            };
            for field in [
                format!("WHERE message_id={id} AND message_id="),
                format!("WHERE to_member_id={recipient} AND status_state='queued'"),
                format!("AND preview_total={total} AND preview_written={written}"),
                format!("AND preview_reserved_at='{reserved_at}'"),
                timestamp,
            ] {
                assert!(sql.contains(&field), "missing {field} in {sql}");
            }
            let mut before = events[..accounting].iter().rev();
            let begin = before.find(|event| event["kind"] == "begin").unwrap();
            let mut after = events[accounting + 1..].iter();
            let updated = after
                .find(|event| event["kind"] == "message_updated")
                .unwrap();
            let commit = after
                .find(|event| event["kind"] == "commit_attempt")
                .unwrap();
            let phase = |event: &Value, kind| {
                json!({
                    "monotonic_ms":event["monotonic_ms"],"ordinal":event["ordinal"],"kind":kind,
                })
            };
            let mut start = phase(begin, "begin");
            start["wait_ms"] = json!(0);
            let mut update = phase(updated, "update");
            update["rows"] = updated["updated_rows"].clone();
            if busy {
                assert!(after.any(|event| event["kind"] == "rollback_observed"));
                let rollback = events
                    .iter()
                    .find(|event| event["kind"] == "rollback_autocommit")
                    .unwrap();
                let mut failed = phase(commit, "commit_busy");
                failed["autocommit"] = json!(false);
                let mut rolled_back = phase(rollback, "rollback");
                rolled_back["autocommit"] = json!(true);
                Some(vec![start, update, failed, rolled_back])
            } else {
                assert!(!after.any(|event| event["kind"] == "rollback_observed"));
                Some(vec![start, update, phase(commit, "committed")])
            }
        }

        pub(crate) fn retain(&mut self, evidence: (Value, String, Option<String>)) {
            if let Some(previous) = &self.account {
                assert_eq!(previous, &evidence.0);
                assert_eq!(self.frozen_initial_hex.as_ref(), Some(&evidence.1));
                assert_eq!(self.frozen_next_hex, evidence.2);
            } else {
                let events = self.tape.since(0);
                let lock = events
                    .iter()
                    .find(|event| event["kind"] == "reader_locked")
                    .expect("reader acquired the lock at the first PTY write");
                let reserved_at = evidence.0["reserved_at"].as_str().unwrap();
                let attempted_at = evidence.0["attempted_at"].as_str().unwrap();
                let completed_at = evidence.0["completed_at"].as_str().unwrap();
                assert_eq!(lock["wall_at"], attempted_at);
                assert!(reserved_at < attempted_at && attempted_at < completed_at);
                self.account = Some(evidence.0);
                self.frozen_initial_hex = Some(evidence.1);
                self.frozen_next_hex = evidence.2;
            }
        }

        pub(crate) fn before_release(&mut self, reader: &Connection) {
            assert!(!reader.is_autocommit());
            self.before = Some(self.row(reader));
            self.completed_at = Some(
                self.account.as_ref().expect("retained accounting")["completed_at"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
            reader.execute_batch("ROLLBACK").unwrap();
            assert!(reader.is_autocommit());
            self.tape.push(json!({"kind":"reader_unlocked"}));
        }

        pub(crate) fn after_settlement(&mut self, writer: &Connection) {
            let reader = Connection::open(writer.path().expect("file-backed evidence")).unwrap();
            self.after = Some(self.row(&reader));
        }

        fn row(&self, reader: &Connection) -> Value {
            reader.query_row(
                "SELECT message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,
                        text,preview_total,preview_written,preview_reserved_at
                 FROM messages WHERE message_id=?1",
                [self.message],
                |row| Ok(json!({
                    "id":row.get::<_,i64>(0)?, "sender":row.get::<_,i64>(1)?, "recipient":row.get::<_,i64>(2)?,
                    "created_at":row.get::<_,String>(3)?, "status":row.get::<_,String>(4)?,
                    "status_timestamp":row.get::<_,String>(5)?, "text":row.get::<_,String>(6)?,
                    "preview_total":row.get::<_,i64>(7)?, "preview_written":row.get::<_,i64>(8)?,
                    "preview_reserved_at":row.get::<_,Option<String>>(9)?,
                })),
            ).unwrap()
        }

        pub(crate) fn finish(mut self, child: &[u8]) {
            use std::io::Write;
            let mut accepted = Vec::new();
            for event in self
                .tape
                .since(0)
                .iter()
                .filter(|event| event["kind"] == "pty_attempt")
            {
                let bytes = event["bytes_hex"].as_str().unwrap().as_bytes();
                let count = event["accepted"].as_u64().unwrap() as usize;
                let (encoded, remainder) = bytes.as_chunks::<2>();
                assert!(remainder.is_empty());
                for byte in &encoded[..count] {
                    accepted
                        .push(u8::from_str_radix(std::str::from_utf8(byte).unwrap(), 16).unwrap());
                }
            }
            assert_eq!(accepted, child);
            let Some(directory) = std::env::var_os("CAFLEET_BUSY_EVIDENCE") else {
                return;
            };
            let id = format!("{}_{}", self.role, self.branch);
            let path = std::path::Path::new(&directory).join(format!("{id}.jsonl"));
            let events = self.tape.since(0);
            let boundary = |kind| {
                let event = events.iter().find(|event| event["kind"] == kind).unwrap();
                json!({"monotonic_ms":event["monotonic_ms"],"ordinal":event["ordinal"]})
            };
            let account = self
                .account
                .expect("retained reference for each observed retry");
            for turn in &mut self.turns {
                for phases in turn["accounts"].as_array_mut().unwrap() {
                    let mut attempt = account.clone();
                    attempt["phases"] = std::mem::take(phases);
                    *phases = attempt;
                }
            }
            let mut file = std::fs::File::create(path).unwrap();
            writeln!(file, "{}", json!({
                "id":id,"role":self.role,"branch":self.branch,"file_backed":true,
                "journal_mode":self.journal_mode,"writer":1,"reader":2,
                "reader_locked":boundary("reader_locked"),"reader_unlocked":boundary("reader_unlocked"),
                "initial_hex":self.frozen_initial_hex.unwrap(),"continuation_hex":self.frozen_next_hex,
                "turns":self.turns,
                "durable_before":self.before.expect("reserved row reread on the independent reader"),
                "durable_after":self.after.expect("settled row reread before continuation"),
                "child_bytes_hex":crate::digest::hex(child),"completed_at":self.completed_at.unwrap(),
            })).unwrap();
        }
    }

    pub(in crate::runtime) fn retained_busy_account(
        delivery: &super::DeliveryController,
    ) -> Option<(Value, String, Option<String>)> {
        let pending = delivery.pending.as_ref()?;
        let reservation = &pending.write.evidence.reservation;
        let index = usize::try_from(reservation.written + 1).unwrap();
        let owner = delivery
            .owner
            .as_ref()
            .expect("pending write retains its frozen plan");
        let initial = crate::digest::hex(owner.plan.literal(index - 1).as_bytes());
        let next = (index < owner.plan.len())
            .then(|| crate::digest::hex(owner.plan.literal(index).as_bytes()));
        Some((
            json!({
                "recipient":reservation.recipient, "id":reservation.message_id, "total":reservation.total,
                "written":reservation.written, "reserved_at":pending.write.evidence.reserved_at,
                "attempted_at":pending.write.evidence.attempted_at, "completed_at":pending.completed_at,
            }),
            initial,
            next,
        ))
    }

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
                plan: agent.composer_plan(ComposerOperation::Prompt),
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
            self.marker
                .stage(42, 2, &self.transport, self.framing, HEADER);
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
    fn full_opencode_window_holds_enter_until_the_repaint_confirms_the_literal() {
        let size = TerminalSize {
            rows: 40,
            cols: 120,
        };
        let mut replay = Replay::new(CodingAgent::Opencode, size);
        replay.occupy();
        let rest = "rest ".repeat(23);
        let full = opencode_editor_frame(size.cols, &[&rest, &rest, &rest, &rest, &rest, HEADER]);
        let preview = replay.step(0, &full);
        let region = preview.inspection.editor.unwrap().editable;
        assert_eq!(region.bottom - region.top, 6);
        assert!(replay.pty.written.is_empty());
        assert!(replay.marker.busy());
        replay.step(50, &opencode_editor_frame(size.cols, &[HEADER]));
        assert_eq!(replay.pty.written, replay.plan.submit());
    }

    #[test]
    fn opencode_splits_a_short_body_if_its_projection_fills_the_editor() {
        let size = TerminalSize { rows: 40, cols: 80 };
        let empty = opencode_editor_frame(size.cols, &[""]);
        for (name, words, status) in [
            ("five rows", 57, MessageStatus::Sent),
            ("six rows", 64, MessageStatus::Queued),
        ] {
            let mut replay = Replay::new(CodingAgent::Opencode, size);
            let body = "body ".repeat(words);
            let queued = replay.queue(body.trim_end());
            replay.step(0, &empty);
            let literal = std::str::from_utf8(&replay.pty.written).unwrap();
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
            (
                "CRLF crosses the fold budget",
                format!("{}\r\n", "a".repeat(16_383)),
                true,
            ),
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
    fn interrupted_fitting_resumes_only_in_verified_empty_chat() {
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

            if !draft.is_empty() {
                replay.check_fit(250, &codex_composer_frame(size, draft), |_| {
                    panic!("occupied editor reached fitting")
                });
                assert!(replay.pty.written.is_empty(), "{name}");
            }
            let next = RefCell::new(None);
            for turn in 0..256 {
                let bytes = if turn == 0 && !draft.is_empty() {
                    empty.as_slice()
                } else {
                    b""
                };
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
            if draft.is_empty() {
                assert_ne!(next, first, "{name}");
            }
            let (payload, index, total) = test_support::multipart_payload(inserted, &message);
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
