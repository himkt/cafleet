use crate::broker::MemberKind;
use crate::broker::Placement;
use crate::broker::runtime as storage;
use crate::broker::runtime::DeferredChange;
use crate::broker::runtime::OwnerKind;
use crate::broker::runtime::RunRecord;
use crate::broker::runtime::RunStatus;
use crate::coding_agent::AnswerMatch;
use crate::coding_agent::AnswerPlan;
use crate::coding_agent::AnswerStage;
use crate::coding_agent::CodingAgent;
use crate::coding_agent::ComposerOperation;
use crate::coding_agent::StageGate;
use crate::coding_agent::coding_agent;
use crate::coding_agent::detector::{
    ComposerContext, ComposerGuard, ComposerInspection, ComposerLayout, ComposerOccupancy,
    ComposerPhase, ComposerSource, ExpectedComposer, ScreenRegion,
};
use crate::coding_agent::geometry::Headroom;
use crate::coding_agent::terminal::AnswerKey;
use crate::coding_agent::terminal::CompareOutcome;
use crate::coding_agent::terminal::{ComposerMode, LiteralFraming};
#[cfg(test)]
use crate::coding_agent::test_support::BehaviorOverride;
use crate::db::bounded_by_inherited;
use crate::db::with_database_budget;
use crate::error::CafleetError;
use crate::pane_lock::PaneLock;
use crate::runtime::preview::{
    Continuation, Delivery, DeliveryController, MessageDelivery, MessagePty, Preview, PreviewOwner,
};
use crate::runtime::*;
use crate::time::Deadline;
use cafleet_terminal::input::{PASTE_END, PASTE_START};
use rusqlite::Connection;
use rusqlite::TransactionBehavior;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io;
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

pub(crate) trait RequestTokenSource: Send {
    fn fill(&mut self, bytes: &mut [u8; 32]) -> Result<()>;
}

const RECEIPT_CACHE_CAPACITY: usize = 4096;
const STAGE_SETTLE: Duration = Duration::from_millis(500);
const STAGE_WRITE_MARGIN: Duration = Duration::from_millis(250);
const DEFERRED_ATTEMPT_BUDGET: Duration = Duration::from_secs(5);
const DEFERRED_FINALIZATION: Duration = Duration::from_secs(1);
const STALL_BOUND: Duration = Duration::from_secs(180);
const POST_SUBMIT_VERIFICATION: Duration = Duration::from_secs(2);
const BARE_CLEAR_CONFIRMATION: Duration = Duration::from_millis(50);
pub(crate) const PRE_SUBMIT_WINDOW: Duration = Duration::from_secs(1);
const PASTE_CLOSE_RESERVE: Duration = Duration::from_millis(250);
const ANSWER_ALREADY_SENT: &str = "an answer was already sent for this episode";

pub(crate) fn composer_submit_settle(backend: CodingAgent) -> Duration {
    match backend {
        CodingAgent::Codex => Duration::from_secs(1),
        _ => STAGE_SETTLE,
    }
}

#[cfg(test)]
pub(crate) enum InputBoundary {
    Reserved,
    BeforeWrite,
    AfterWrite,
    TerminalState,
}

/// Names a retained attempt: a durable prompt or exec receipt, or one of the two receipt-free
/// attempts the runner holds only in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AttemptKey {
    Receipt(i64),
    Answer,
}

impl AttemptKey {
    fn receipt(self) -> Option<i64> {
        match self {
            Self::Receipt(id) => Some(id),
            Self::Answer => None,
        }
    }
    fn receipt_id(self) -> i64 {
        self.receipt()
            .expect("only a durable receipt attempt reaches its stored row")
    }
}

#[derive(Clone, Debug, PartialEq)]
enum AttemptRecord {
    Receipt(Box<storage::InputOperation>),
    PermissionAnswer,
}

impl From<storage::InputOperation> for AttemptRecord {
    fn from(operation: storage::InputOperation) -> Self {
        Self::Receipt(Box::new(operation))
    }
}

impl AttemptRecord {
    fn state(&self) -> storage::InputState {
        match self {
            Self::Receipt(operation) => operation.state,
            Self::PermissionAnswer => storage::InputState::InProgress,
        }
    }
    fn receipt(&self) -> &storage::InputOperation {
        match self {
            Self::Receipt(operation) => operation,
            Self::PermissionAnswer => unreachable!("a permission answer has no ordinary input row"),
        }
    }
}

pub(crate) struct InputCheckpoint {
    pub(crate) stage: SubmissionStage,
    pub(crate) written_bytes: u64,
    pub(crate) output_seq: u64,
}

#[cfg(test)]
pub(crate) trait InputHooks: Send + Sync {
    fn checkpoint(
        &self,
        boundary: InputBoundary,
        state: &InputCheckpoint,
        deadline: Instant,
    ) -> Result<()>;
}

pub(crate) struct InputServices {
    #[cfg(test)]
    pub(crate) behavior: Option<BehaviorOverride>,
    pub(crate) token_source: Box<dyn RequestTokenSource>,
    pub(crate) clock: Arc<dyn crate::time::Clock>,
    #[cfg(test)]
    pub(crate) stage_settle_override: Option<Duration>,
    #[cfg(test)]
    pub(crate) hooks: Arc<dyn InputHooks>,
}

impl InputServices {
    fn composer_plan(
        &self,
        backend: CodingAgent,
        operation: ComposerOperation,
    ) -> crate::coding_agent::terminal::ComposerPlan {
        #[cfg(test)]
        if let Some(plan) = self
            .behavior
            .as_ref()
            .and_then(|behavior| behavior.composer_plan(operation))
        {
            return plan;
        }
        backend.composer_plan(operation)
    }
}

pub(crate) struct InputCoordinator {
    run: RunRecord,
    backend: CodingAgent,
    lock: Arc<RunLock>,
    services: InputServices,
    manual_generation: u64,
    pointer_generation: u64,
    manual_accounting_failed: bool,
    placement: Placement,
    operations: BTreeMap<AttemptKey, RetainedInput>,
    /// Interactions whose episode has had an answer byte written; each accepts no further answer.
    answered_interactions: BTreeSet<i64>,
    pending: Option<PendingInput>,

    marker: super::marker::SubmissionController,
    delivery: DeliveryController,

    current_request: Option<(CurrentRequest, String)>,
    input_fenced: bool,
    observation_blocker: Option<String>,
    database_url: String,
    queue: std::collections::VecDeque<QueuedInput>,
    pending_queue_admission: Option<QueueAdmission>,
    pending_queue_settlement: Option<QueueSettlement>,
    queue_resolution_failure: Option<CafleetError>,
    pending_reconciliation: Option<PendingReconciliation>,
    finalization: Option<PendingFinalization>,
    deferred_failed: bool,
    output_seq: u64,
    bracketed_paste: bool,
    stall_bound: Duration,

    blocked_wait: Option<BlockedWait>,
    diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
    /// Reads the composer text back for the pre-submit comparison.
    composer_reader: crate::coding_agent::Detector,
}

#[cfg(test)]
impl InputCoordinator {
    pub(super) fn test_run_lock(&self) -> Arc<RunLock> {
        self.lock.clone()
    }

    pub(super) fn retained_busy_account(
        &self,
    ) -> Option<(serde_json::Value, String, Option<String>)> {
        crate::runtime::preview::test_support::retained_busy_account(&self.delivery)
    }
}

/// Queued input waiting behind the run's lowest uncertain ordinary input;
/// the stall watchdog runs from `since`.
struct BlockedWait {
    blocker_input_id: i64,
    since: Instant,
    stalled: bool,
}

#[cfg(test)]
impl InputCoordinator {
    pub(super) fn message_staged(&self) -> bool {
        self.staged_message_id().is_some()
    }
}

/// A deferred input's terminal zero-byte transaction that storage prevented; it holds only
/// metadata, blocks every later ordinary input and retries on the deferred timer.
pub(crate) struct PendingFinalization {
    receipt: storage::InputOperation,
    unresolved: Option<DeferredChange>,
    reason: &'static str,
}

struct QueueAdmission {
    request: storage::NewInput,
    literal: String,
    operation: ComposerOperation,
    reason: &'static str,
    front: bool,
    prior: Option<storage::InputOperation>,
    deadline: Instant,
}

struct QueueSettlement {
    prior: storage::InputOperation,
    destination: storage::InputOperation,
}

struct PendingReconciliation {
    prior: storage::InputOperation,
    disposition: storage::InputDisposition,
    evidence_ref: String,
    next_lookup: Instant,
}

enum QueueLookupFailure {
    Unavailable,
    Identity(CafleetError),
}

impl QueueAdmission {
    fn matches(&self, receipt: &storage::InputOperation) -> bool {
        if receipt.operation_key != self.request.operation_key
            || receipt.kind != self.request.kind
            || receipt.payload_digest != self.request.payload_digest
            || receipt.state != storage::InputState::Ready
            || receipt.deferred_at.is_none()
            || receipt.defer_reason.as_deref() != Some(self.reason)
            || receipt.delivery_method.is_some()
            || receipt.delivery_reason.is_some()
        {
            return false;
        }
        self.prior.as_ref().is_none_or(|prior| {
            let mut expected = prior.clone();
            expected.state = storage::InputState::Ready;
            expected.deferred_at.clone_from(&receipt.deferred_at);
            expected.updated_at.clone_from(&receipt.updated_at);
            expected.defer_reason = Some(self.reason.into());
            expected.delivery_method = None;
            expected.delivery_reason = None;
            expected == *receipt && receipt.deferred_at.as_ref() == Some(&receipt.updated_at)
        })
    }
}

/// Runner-owned ordinary input accepted with a durable ready receipt; its literal stays in
/// memory only.
#[derive(Clone)]
pub(crate) struct QueuedInput {
    receipt: storage::InputOperation,
    stalled: bool,
    literal: String,
    operation: ComposerOperation,
    attempt_deadline: Option<Instant>,
    obstacle: &'static str,
    /// When this entry last became a head that no interaction blocks; the stall watchdog runs
    /// from here, and an attempt start or a blocking interaction clears it.
    head_since: Option<Instant>,
    /// The head's literal fit no form of the verified empty composer at its last selection,
    /// which suspends its stall wait.
    too_small: bool,
}

struct DeliverySelection {
    stages: Arc<[Arc<[u8]>; 2]>,
    require_visible_literal: bool,
}

enum DeliveryChoice {
    Ready(DeliverySelection),
    Waiting,
    PlainLimit(String),
    /// The composer verifies empty but the input fits no form of it, for the named reason.
    NoFit(&'static str),
}

struct DeferredAttempt {
    queued: QueuedInput,
    obstacle: &'static str,
    transition: Option<DeferredChange>,
    comparison_obstacle: Option<storage::StopCause>,
}

#[derive(Clone)]
pub(crate) struct CurrentRequest {
    observed: ObservedRequest,
    opening_rule_id: String,
    interaction_id: i64,
    event_id: i64,
    message_id: i64,
    manual_generation: u64,
    pointer_generation: u64,
}
impl CurrentRequest {
    fn same_request(&self, other: &Self) -> bool {
        self.observed.request_generation == other.observed.request_generation
            && self.opening_rule_id == other.opening_rule_id
            && self.interaction_id == other.interaction_id
            && self.event_id == other.event_id
            && self.message_id == other.message_id
            && self.manual_generation == other.manual_generation
            && self.pointer_generation == other.pointer_generation
            && self.observed.same_request(&other.observed)
    }
}

pub(super) fn inspection_association(
    conn: &Connection,
    run: &RunRecord,
    input: &PermissionInspectInput,
) -> Result<storage::RuntimeEventView> {
    validate_inspection_identity(run, input)?;
    let view = storage::get_event(conn, input.event_id)?;
    validate_current_event(conn, run, input, &view)?;
    Ok(view)
}

pub(super) fn validate_inspection_association(
    conn: &Connection,
    run: &RunRecord,
    input: &PermissionInspectInput,
    view: &storage::RuntimeEventView,
) -> Result<()> {
    validate_inspection_identity(run, input)?;
    validate_current_event(conn, run, input, view)
}

fn validate_inspection_identity(run: &RunRecord, input: &PermissionInspectInput) -> Result<()> {
    ensure(
        input.event_id > 0
            && input.interaction_id > 0
            && input.director_member_id == run.director_member_id,
        "permission inspection identity mismatch",
    )
}

fn validate_current_event(
    conn: &Connection,
    run: &RunRecord,
    input: &PermissionInspectInput,
    view: &storage::RuntimeEventView,
) -> Result<()> {
    ensure(
        view.event.event_id == input.event_id
            && view.event.run_id == run.run_id
            && view.event.interaction_id == Some(input.interaction_id)
            && view.event.kind == storage::RuntimeEventKind::InteractionOpened
            && view.event.notification_state == storage::NotificationState::Inbox
            && view.event.message_id.is_some_and(|id| id > 0)
            && view.interaction.as_ref().is_some_and(|i| {
                i.run_id == run.run_id
                    && matches!(
                        i.classification,
                        storage::InteractionClass::PermissionRequest
                            | storage::InteractionClass::Question
                    )
                    && i.closed_at.is_none()
            }),
        "permission inspection current event/interaction/message mismatch",
    )?;
    let director = crate::broker::get_member(conn, run.director_member_id, run.fleet_id)?
        .ok_or_else(|| error("permission Director is absent"))?;
    ensure(
        director.kind == MemberKind::Director
            && crate::broker::active_member_fleet(conn, run.director_member_id)?
                == Some(run.fleet_id),
        "permission Director is inactive",
    )?;
    let live: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM fleets WHERE fleet_id=?1 AND director_member_id=?2 AND deleted_at IS NULL)", rusqlite::params![run.fleet_id, run.director_member_id], |r| r.get(0))?;
    ensure(live, "permission fleet/Director changed")
}

/// The operation-centred facts an inspected interaction lacks; a question lacks none of them.
pub(super) fn interaction_missing_evidence(
    classification: storage::InteractionClass,
    evidence: &serde_json::Value,
) -> Result<Vec<MissingEvidence>> {
    if classification == storage::InteractionClass::Question {
        storage::validate_evidence(evidence)?;
        Ok(Vec::new())
    } else {
        inspection_missing_evidence(evidence)
    }
}

pub(super) fn inspection_missing_evidence(
    evidence: &serde_json::Value,
) -> Result<Vec<MissingEvidence>> {
    storage::validate_evidence(evidence)?;
    Ok(vec![
        MissingEvidence::Operation,
        MissingEvidence::Arguments,
        MissingEvidence::Cwd,
        MissingEvidence::Environment,
        MissingEvidence::Targets,
        MissingEvidence::Effects,
        MissingEvidence::ChoiceScope,
    ])
}

fn answered_classification(key: &AnswerKey) -> storage::InteractionClass {
    match key {
        AnswerKey::Decision(_) => storage::InteractionClass::PermissionRequest,
        AnswerKey::Choice(_) => storage::InteractionClass::Question,
    }
}

fn answer_kind_mismatch(
    classification: storage::InteractionClass,
    key: &AnswerKey,
) -> Option<&'static str> {
    let question = classification == storage::InteractionClass::Question;
    match key {
        AnswerKey::Decision(_) if question => {
            Some("decision answers apply only to permission requests")
        }
        AnswerKey::Choice(_) if !question => {
            Some("choice answers apply only to question interactions")
        }
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputPhase {
    AwaitReservation,
    AwaitBeforeWrite,
    Armed,
    Blocked,
    Suspended,
    Closing,
    Verifying,
}

struct PermissionSelection {
    request: PermissionRespondInput,
    binding: CurrentRequest,
    continuation: Option<ObservedContinuation>,
    gap_count: u64,
    plan: AnswerPlan,
}
enum StageGateProgress {
    Ready,
    Waiting,
}
// A gate still unmet this close to the response deadline fails now, so the written stages'
// uncertainty is persisted within the original budget.
const GATE_FINALIZATION_RESERVE: std::time::Duration = std::time::Duration::from_millis(100);

enum RetainedSelection {
    Composer {
        stages: Arc<[Arc<[u8]>; 2]>,
        next_stage: usize,
        offset: usize,
        closing: bool,
    },
    Permission {
        selection: Arc<PermissionSelection>,
        next_stage: usize,
    },
}

impl RetainedSelection {
    fn writes_composer_literal(&self) -> bool {
        matches!(
            self,
            Self::Composer {
                next_stage: 0,
                closing: false,
                ..
            }
        )
    }

    fn remaining<'a>(&self, stage: &'a [u8]) -> Result<&'a [u8]> {
        match self {
            Self::Composer {
                offset,
                closing: false,
                ..
            } => stage
                .get(*offset..)
                .filter(|bytes| !bytes.is_empty())
                .ok_or_else(|| error("composer offset outside selected stage")),
            Self::Composer { closing: true, .. } | Self::Permission { .. } => Ok(stage),
        }
    }
}

enum PendingReservation {
    Unreserved,
    Installed(AttemptKey),
}

enum PendingDelivery {
    Permission(Arc<PermissionSelection>),
    Composer(Box<ComposerDelivery>),
}

impl PendingDelivery {
    fn into_composer(self) -> Option<ComposerDelivery> {
        match self {
            Self::Composer(composer) => Some(*composer),
            Self::Permission(_) => None,
        }
    }
}

struct PendingInput {
    reservation: PendingReservation,
    bytes: Arc<[u8]>,
    delivery: PendingDelivery,
    deadline: Instant,
    phase: InputPhase,
}

struct ComposerDelivery {
    request: storage::NewInput,
    stages: Arc<[Arc<[u8]>; 2]>,
    written_stages: usize,
    started: bool,
    settle_until: Option<Instant>,
    stop: Option<ComposerStop>,
    stop_failure: Option<CafleetError>,
    verification: Option<PostSubmitVerification>,
    pane: Option<PaneLock>,
    literal: String,
    operation: ComposerOperation,
    deferred: Option<DeferredAttempt>,

    require_visible_literal: bool,
    evidence: Option<ComposerEvidence>,
}

#[derive(Clone, Copy)]
struct ComposerStop {
    cause: storage::StopCause,
    complete_prefix: bool,
}

struct PostSubmitVerification {
    until: Instant,
    output_seq: u64,
    episode_seq: Option<i64>,
    bare: Option<(BareClear, Instant)>,
    after: Option<ComposerEvidence>,
}

#[derive(Clone, PartialEq, Eq)]
struct BareClear {
    resize_seq: u64,
    observation_gaps: u64,
    rows: u16,
    cols: u16,
    painted_cols: u16,
    layout: ComposerLayout,
    editable: ScreenRegion,
}

#[derive(Clone, Copy)]
struct ComposerEvidence {
    layout: &'static str,
    cursor: &'static str,
    relation: &'static str,
}

impl From<&ComposerInspection> for ComposerEvidence {
    fn from(inspection: &ComposerInspection) -> Self {
        Self {
            layout: inspection.layout_name(),
            cursor: inspection.cursor_name(),
            relation: inspection.after_name(),
        }
    }
}

fn composer_stage_text(operation: ComposerOperation, literal: &[u8]) -> Result<[&str; 2]> {
    let prefix = operation.prefix();
    let body = literal
        .strip_prefix(prefix)
        .ok_or_else(|| error("composer literal stage lacks its operation prefix"))?;
    let body = body
        .strip_prefix(PASTE_START)
        .and_then(|framed| framed.strip_suffix(PASTE_END))
        .unwrap_or(body);
    let body = std::str::from_utf8(body).map_err(|_| error("composer literal is not UTF-8"))?;
    let prefix = std::str::from_utf8(prefix).expect("operation prefixes are UTF-8");
    Ok([prefix, body])
}

impl ComposerDelivery {
    fn requires_empty_composer(&self) -> bool {
        !self.started
    }
}

enum OrdinaryBlocker {
    Interaction,
    ObserverUnavailable,
}

fn ordinary_blocker(status: &ObservationStatus) -> Option<OrdinaryBlocker> {
    use GateReason;
    if matches!(
        status.visibility,
        Visibility::Visible | Visibility::Obscured
    ) || matches!(
        status.eligibility,
        InputEligibility::Hold(GateReason::Candidate | GateReason::Interaction)
    ) || status.retained_transition
    {
        return Some(OrdinaryBlocker::Interaction);
    }
    if matches!(
        status.eligibility,
        InputEligibility::Hold(GateReason::ObserverUnavailable | GateReason::Gap)
    ) || status.diagnostic.is_some()
    {
        return Some(OrdinaryBlocker::ObserverUnavailable);
    }
    None
}

fn interaction_cause(status: &ObservationStatus) -> storage::StopCause {
    if status.eligibility == InputEligibility::Hold(GateReason::Candidate) {
        storage::StopCause::InteractionCandidate
    } else {
        storage::StopCause::InteractionOpen
    }
}

/// An `input_delivery_stalled` record for the input queue head whose wait began at
/// `since`.
fn stalled_record(
    input_id: i64,
    since: Instant,
    now: Instant,
    clock: &dyn crate::time::Clock,
) -> serde_json::Value {
    serde_json::json!({
        "kind":"input_delivery_stalled", "input_id":input_id,
        "blocked_by_input_id":null, "waiting_since":waiting_since(since, now, clock),
    })
}

/// An `input_delivery_stalled` record for queued input held behind the
/// uncertain `blocker` since `since`.
fn blocked_record(
    blocker: i64,
    since: Instant,
    now: Instant,
    clock: &dyn crate::time::Clock,
) -> serde_json::Value {
    serde_json::json!({
        "kind":"input_delivery_stalled", "input_id":null,
        "blocked_by_input_id":blocker, "waiting_since":waiting_since(since, now, clock),
    })
}

fn waiting_since(since: Instant, now: Instant, clock: &dyn crate::time::Clock) -> String {
    let waiting_since = clock
        .wall_now()
        .checked_sub(now.duration_since(since))
        .expect("the bounded stall wait leaves a representable wall timestamp");
    crate::time::format_utc(waiting_since)
}

impl PendingInput {
    /// The installed receipt or in-memory record this attempt targets.
    fn attempt(&self) -> Option<AttemptKey> {
        match self.reservation {
            PendingReservation::Unreserved => None,
            PendingReservation::Installed(key) => Some(key),
        }
    }
    /// The durable receipt this attempt targets, absent for a receipt-free attempt.
    fn receipt_id(&self) -> Option<i64> {
        self.attempt().and_then(AttemptKey::receipt)
    }
    fn permission(&self) -> Option<&Arc<PermissionSelection>> {
        match &self.delivery {
            PendingDelivery::Permission(selection) => Some(selection),
            PendingDelivery::Composer(_) => None,
        }
    }
    fn composer(&self) -> Option<&ComposerDelivery> {
        match &self.delivery {
            PendingDelivery::Composer(composer) => Some(&**composer),
            PendingDelivery::Permission(_) => None,
        }
    }
    fn composer_mut(&mut self) -> Option<&mut ComposerDelivery> {
        match &mut self.delivery {
            PendingDelivery::Composer(composer) => Some(&mut **composer),
            PendingDelivery::Permission(_) => None,
        }
    }
    fn deferred(&self) -> Option<&DeferredAttempt> {
        self.composer()?.deferred.as_ref()
    }
    fn deferred_mut(&mut self) -> Option<&mut DeferredAttempt> {
        self.composer_mut()?.deferred.as_mut()
    }
}

struct RetainedInput {
    operation: AttemptRecord,
    bytes: Arc<[u8]>,
    selection: RetainedSelection,
    stage: SubmissionStage,
    written_bytes: u64,
    output_seq: u64,
    attempt_available: bool,
    leased: bool,
}

fn selected_answer_stage(plan: &AnswerPlan, index: usize) -> Result<&AnswerStage> {
    plan.stages()
        .get(index)
        .ok_or_else(|| error("selected answer stage is absent"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardPermit {
    Fresh,
    Rejected,
    ConsumedPreIo,
    IoPossible,
    ResultRecorded,
}

pub(crate) struct InputGuard<'a> {
    retained: &'a mut RetainedInput,
    proof: Option<DrainedInput>,
    deadline: Instant,
    permit: GuardPermit,
    pub(super) deferred: bool,
    clock: Arc<dyn crate::time::Clock>,
    exclusion: std::marker::PhantomData<(&'a mut InputCoordinator, std::rc::Rc<()>)>,
}

impl InputGuard<'_> {
    pub(super) fn writes_composer_literal(&self) -> bool {
        self.retained.selection.writes_composer_literal()
    }

    pub(super) fn begin_write(
        &mut self,
        transport: &Transport,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<Instant> {
        let retained = &*self.retained;
        ensure(
            self.permit == GuardPermit::Fresh,
            "input write permit is consumed",
        )?;
        self.permit = GuardPermit::Rejected;
        self.deadline = self.deadline.min(deadline);
        check_deadline(self.clock.now(), self.deadline)?;
        let selected = retained.selection.remaining(&retained.bytes)?;
        ensure(
            std::ptr::eq(bytes, selected) || bytes == selected,
            "input bytes do not match the selected stage",
        )?;
        ensure(
            retained.operation.state() == storage::InputState::InProgress && retained.leased,
            "input write requires its retained reservation",
        )?;
        match &retained.selection {
            RetainedSelection::Composer {
                stages,
                next_stage,
                offset,
                closing,
            } => {
                if *closing {
                    ensure(
                        bytes == PASTE_END,
                        "paste cleanup writes only its closing marker",
                    )?;
                    self.permit = GuardPermit::ConsumedPreIo;
                    return Ok(self.deadline);
                }
                let proof = self
                    .proof
                    .as_ref()
                    .ok_or_else(|| error("native drain is absent"))?;
                ensure(
                    stages
                        .get(*next_stage)
                        .is_some_and(|stage| Arc::ptr_eq(stage, &retained.bytes)),
                    "composer stage selection changed",
                )?;
                if *next_stage == 0 && *offset == 0 {
                    transport.validate_input_drain(proof, self.deadline)?
                } else {
                    transport.validate_observation_drain(proof, self.deadline)?
                }
            }
            RetainedSelection::Permission {
                selection,
                next_stage,
            } => {
                let stage = selected_answer_stage(&selection.plan, *next_stage)?;
                ensure(stage.bytes() == bytes, "permission stage selection changed")?;
                transport.validate_permission(
                    self.proof
                        .as_ref()
                        .ok_or_else(|| error("native drain is absent"))?,
                    self.deadline,
                )?;
            }
        }
        self.permit = GuardPermit::ConsumedPreIo;
        Ok(self.deadline)
    }

    pub(super) fn mark_io_possible(&mut self) {
        assert!(
            self.permit == GuardPermit::ConsumedPreIo,
            "possible I/O requires a validated consumed permit"
        );
        self.permit = GuardPermit::IoPossible;
    }

    pub(super) fn record_write_result(
        &mut self,
        result: &io::Result<usize>,
        offered: usize,
    ) -> Result<()> {
        let retained = &mut *self.retained;
        ensure(
            self.permit == GuardPermit::IoPossible,
            "input result requires its possible-I/O attempt",
        )?;
        ensure(
            offered == retained.selection.remaining(&retained.bytes)?.len(),
            "input offered count does not match its selected stage",
        )?;
        match result {
            Ok(count) => {
                ensure(*count <= offered, "native input count exceeds its offer")?;
                retained.written_bytes = retained
                    .written_bytes
                    .checked_add(
                        u64::try_from(*count)
                            .map_err(|_| error("native input count exceeds range"))?,
                    )
                    .ok_or_else(|| error("native input count exhausted"))?;
                if *count == offered {
                    retained.stage = match &mut retained.selection {
                        RetainedSelection::Composer {
                            stages,
                            next_stage,
                            offset,
                            closing,
                            ..
                        } => {
                            if *closing {
                                retained.stage = SubmissionStage::Partial;
                                self.permit = GuardPermit::ResultRecorded;
                                return Ok(());
                            }
                            *offset = 0;
                            *next_stage = next_stage
                                .checked_add(1)
                                .ok_or_else(|| error("composer stage index exhausted"))?;
                            match stages.get(*next_stage) {
                                Some(stage) => {
                                    retained.bytes = stage.clone();
                                    SubmissionStage::Partial
                                }
                                None => SubmissionStage::Submitted,
                            }
                        }
                        RetainedSelection::Permission {
                            selection,
                            next_stage,
                        } => {
                            let _ = selected_answer_stage(&selection.plan, *next_stage)?;
                            *next_stage = next_stage
                                .checked_add(1)
                                .ok_or_else(|| error("answer stage index exhausted"))?;
                            if *next_stage == selection.plan.stages().len() {
                                SubmissionStage::Submitted
                            } else {
                                retained.bytes = Arc::from(
                                    selected_answer_stage(&selection.plan, *next_stage)?.bytes(),
                                );
                                SubmissionStage::Partial
                            }
                        }
                    };
                } else if *count > 0 {
                    retained.stage = SubmissionStage::Partial;
                    if let RetainedSelection::Composer {
                        stages,
                        next_stage,
                        offset,
                        closing,
                        ..
                    } = &mut retained.selection
                        && !*closing
                        && *next_stage + 1 < stages.len()
                    {
                        *offset = offset
                            .checked_add(*count)
                            .ok_or_else(|| error("composer offset exhausted"))?;
                    }
                }
            }
            Err(cause)
                if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(_) => {
                if retained.stage == SubmissionStage::ZeroBytes {
                    retained.stage = SubmissionStage::Unknown;
                }
            }
        }
        self.permit = GuardPermit::ResultRecorded;
        Ok(())
    }
}

impl Drop for InputGuard<'_> {
    fn drop(&mut self) {
        if self.permit == GuardPermit::IoPossible
            && self.retained.stage == SubmissionStage::ZeroBytes
        {
            self.retained.stage = SubmissionStage::Unknown;
        }
        self.retained.leased = false;
    }
}

#[derive(Clone, Copy)]
enum DrainRequirement {
    Observation,
    EmptyComposer,
    NoBlockingInteraction,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteValidation {
    Ready,
    Contended,
}

impl InputCoordinator {
    fn submit_settle(&self) -> Duration {
        #[cfg(test)]
        if let Some(settle) = self.services.stage_settle_override {
            return settle;
        }
        composer_submit_settle(self.backend)
    }

    pub(super) fn inspect_received(
        &mut self,
        conn: &mut Connection,
        input: PermissionInspectInput,
        live: (&ObservationController, &mut Transport),
        deadline: Instant,
    ) -> std::result::Result<InputControlReply, InputFailure> {
        let (observation, transport) = live;
        let interaction_id = Some(input.interaction_id);
        let result =
            (|| {
                let deadline = bounded_by_inherited(conn, deadline);
                check_deadline(self.services.clock.now(), deadline)?;
                let view = with_database_deadline(conn, deadline, |conn| {
                    let tx = conn.transaction()?;
                    self.validate_live_run(&tx)?;
                    let view = inspection_association(&tx, &self.run, &input)?;
                    check_deadline(self.services.clock.now(), deadline)?;
                    tx.commit()?;
                    Ok(view)
                })?;
                let interaction = view
                    .interaction
                    .expect("validated current permission interaction");
                let message_id = view.event.message_id.expect("validated inbox message");
                let opening_rule_id = view.event.payload_json["evidence"]["rule_id"]
                    .as_str()
                    .expect("validated opening event has an evidence rule");
                let evidence = observation
                    .current_evidence()
                    .ok_or_else(|| error("current inspection observation unavailable"))?
                    .clone();
                let missing_evidence =
                    interaction_missing_evidence(interaction.classification, &evidence)?;
                let fresh = match transport.take_input_drain() {
                    Some(proof) => {
                        transport.validate_permission(&proof, deadline)?;
                        true
                    }
                    None => false,
                };
                let observed = observation.current_request().filter(|observed| {
                    self.backend
                        .permission_opening_matches_live(opening_rule_id, &observed.request_rule_id)
                });
                if let Some((current, _)) = &self.current_request
                    && (current.observed.request_generation != observation.request_generation()
                        || current.manual_generation != self.manual_generation
                        || current.pointer_generation != self.pointer_generation
                        || observed.is_none())
                {
                    self.current_request = None;
                }
                let mut supported_decisions = Vec::new();
                let mut supported_choices = Vec::new();
                let mut answer_rule_id = None;
                let mut request_token = None;
                let blocker = self.permission_blocker(observation);
                let mut reason =
                    Some(blocker.clone().unwrap_or_else(|| {
                        "current executable permission request unavailable".into()
                    }));
                if fresh
                    && blocker.is_none()
                    && let Some(observed) = observed
                {
                    ensure(
                        observed.episode_seq == interaction.episode_seq
                            && observed.classification == interaction.classification,
                        "permission inspection durable episode changed",
                    )?;
                    let next = CurrentRequest {
                        observed: observed.clone(),
                        opening_rule_id: opening_rule_id.to_owned(),
                        interaction_id: interaction.interaction_id,
                        event_id: view.event.event_id,
                        message_id,
                        manual_generation: self.manual_generation,
                        pointer_generation: self.pointer_generation,
                    };
                    if !next.observed.answer_matches.is_empty() {
                        if let Some((current, _)) = &mut self.current_request
                            && current.same_request(&next)
                        {
                            current.observed.output_seq = next.observed.output_seq;
                        } else {
                            self.current_request = None;
                            let mut bytes = [0; 32];
                            self.services.token_source.fill(&mut bytes)?;
                            let token = crate::digest::hex(&bytes);
                            self.current_request = Some((next, token));
                        }
                        let (current, token) = self
                            .current_request
                            .as_ref()
                            .expect("matched current request retained");
                        let first = current.observed.answer_matches[0].plan().capability();
                        if current.observed.answer_matches.iter().all(|m| {
                            m.plan().capability().answer_rule_id() == first.answer_rule_id()
                        }) {
                            answer_rule_id = Some(first.answer_rule_id().to_owned());
                        }
                        for matched in &current.observed.answer_matches {
                            match matched.plan().capability().key() {
                                AnswerKey::Decision(decision) => {
                                    supported_decisions.push(*decision)
                                }
                                AnswerKey::Choice(choice) => supported_choices.push(
                                    crate::runtime::control::SupportedChoice {
                                        choice_id: choice.clone(),
                                        label: matched.choice_label().to_owned(),
                                        scope: matched.plan().choice_scope(),
                                    },
                                ),
                            }
                        }
                        request_token = Some(token.clone());
                        reason = None;
                    }
                } else if fresh
                    && blocker.is_none()
                    && observation.unplanned_question_episode() == Some(interaction.episode_seq)
                {
                    reason = Some("question has no tested answer".into());
                }
                check_deadline(self.services.clock.now(), deadline)?;
                Ok(InputControlReply::Inspection(Box::new(
                    PermissionInspection {
                        event_id: view.event.event_id,
                        message_id,
                        member_id: self.run.member_id,
                        fleet_id: self.run.fleet_id,
                        director_member_id: self.run.director_member_id,
                        run_id: self.run.run_id,
                        owner_epoch: self.run.owner_epoch,
                        interaction_id: interaction.interaction_id,
                        episode_seq: interaction.episode_seq,
                        classification: observation.current_classification(),
                        visibility: observation.status().visibility,
                        backend: self.run.backend.clone(),
                        native_version: self.run.native_version.clone(),
                        answer_rule_id,
                        answer_capability: if request_token.is_some() {
                            storage::Coverage::Tested
                        } else {
                            storage::Coverage::Unknown
                        },
                        capability_reason: reason,
                        supported_decisions,
                        supported_choices,
                        request_token,
                        output_seq: transport.screen_seq(),
                        evidence,
                        missing_evidence,
                    },
                )))
            })();
        result.map_err(|source| {
            self.current_request = None;
            self.run_failure(source, interaction_id, None, None)
        })
    }

    pub(super) fn gate_shutdown(&mut self) {
        self.current_request = None;
        self.input_fenced = true;
    }

    pub(super) fn retained_delivery_stage(&self, input_id: i64) -> Option<SubmissionStage> {
        self.operations
            .get(&AttemptKey::Receipt(input_id))
            .map(|retained| retained.stage)
    }

    pub(super) fn queue_resolution_failed(&self) -> bool {
        self.queue_resolution_failure.is_some()
    }

    /// Cancels queued work as `runner_stopped` and returns the settled input IDs, whose results
    /// the caller publishes before the run's exit event.
    pub(crate) fn fence(&mut self, conn: &mut Connection, deadline: Instant) -> Result<Vec<i64>> {
        self.gate_shutdown();
        if let Some(cause) = &self.queue_resolution_failure {
            return Err(cause.clone());
        }
        Self::restore_queue_autocommit(conn, deadline)?;
        let mut settled = Vec::new();
        if let Some((id, _, written)) = self.active_deferred() {
            let unresolved = self
                .pending
                .as_ref()
                .and_then(|pending| pending.deferred().and_then(|attempt| attempt.transition));
            if written {
                self.record_deferred_uncertain(
                    conn,
                    id,
                    storage::StopCause::RunnerStopped,
                    deadline,
                )?;
            } else {
                let prior = self.operations[&AttemptKey::Receipt(id)]
                    .operation
                    .receipt()
                    .clone();
                let mut finalization = PendingFinalization {
                    receipt: prior,
                    unresolved,
                    reason: "runner_stopped",
                };
                let operation = self.finalize_zero_bytes(conn, &mut finalization, deadline)?;
                let retained = self
                    .operations
                    .get_mut(&AttemptKey::Receipt(id))
                    .expect("a deferred attempt retains its receipt");
                retained.operation = AttemptRecord::from(operation);
                retained.attempt_available = false;
            }
            self.pending = None;
            settled.push(id);
        }
        loop {
            self.resolve_queue_admission(conn, deadline)?;
            self.resolve_queue_settlement(conn, deadline)?;
            Self::restore_queue_autocommit(conn, deadline)?;
            if let Some(pending) = self.finalization.as_ref() {
                let mut pending = PendingFinalization {
                    receipt: pending.receipt.clone(),
                    unresolved: pending.unresolved,
                    reason: pending.reason,
                };
                self.finalize_zero_bytes(conn, &mut pending, deadline)?;
                settled.push(pending.receipt.input_id);
                self.finalization = None;
            }
            self.settle_confirmed_shutdown_queue(conn, deadline, &mut settled)?;
            if !self.pending_queue_storage() {
                break;
            }
            let remaining = deadline.saturating_duration_since(self.services.clock.now());
            ensure(
                !remaining.is_zero(),
                "deferred receipt lookup remains pending at shutdown",
            )?;
            self.services
                .clock
                .sleep(Duration::from_millis(100).min(remaining));
        }
        check_deadline(self.services.clock.now(), deadline)?;
        Ok(settled)
    }

    fn settle_confirmed_shutdown_queue(
        &mut self,
        conn: &mut Connection,
        deadline: Instant,
        settled: &mut Vec<i64>,
    ) -> Result<()> {
        let uncertain_settlement = self
            .pending_queue_settlement
            .as_ref()
            .map(|settlement| settlement.prior.input_id);
        let mut index = 0;
        while let Some(queued) = self.queue.get(index) {
            let id = queued.receipt.input_id;
            if uncertain_settlement == Some(id) {
                index += 1;
                continue;
            }
            self.transition_receipt(
                conn,
                &queued.receipt,
                DeferredChange::Settle("runner_stopped"),
                deadline,
            )?;
            self.queue
                .remove(index)
                .expect("settled queue entry remains retained");
            settled.push(id);
        }
        Ok(())
    }
    fn permission_blocker(&self, observation: &ObservationController) -> Option<String> {
        let status = observation.status();
        if self.input_fenced {
            Some("permission input is fenced".into())
        } else if self.pending_reconciliation.is_some() {
            Some("reconciliation is awaiting its first delivery result".into())
        } else if self.pending_queue_storage() {
            Some("deferred receipt lookup is pending".into())
        } else if self.manual_accounting_failed {
            Some("manual input accounting failed".into())
        } else if let Some(reason) = &self.observation_blocker {
            Some(reason.clone())
        } else if let Some(code) = &status.diagnostic {
            Some(format!("observation degraded: {code}"))
        } else if status.retained_draft {
            Some("observation update pending".into())
        } else if status.visibility != Visibility::Visible {
            Some("permission request is not visible".into())
        } else if status.eligibility != InputEligibility::Hold(GateReason::Interaction) {
            Some("permission request is not the current interaction".into())
        } else {
            None
        }
    }
    fn validate_permission_binding(
        &self,
        selection: &PermissionSelection,
        observation: &ObservationController,
    ) -> Result<()> {
        if let Some(reason) = self.permission_blocker(observation) {
            return Err(error(format!("permission request is blocked: {reason}")));
        }
        let (current, token) = self
            .current_request
            .as_ref()
            .ok_or_else(|| error("current permission token unavailable"))?;
        let bound = &selection.binding;
        if let Some(continuation) = &selection.continuation {
            return ensure(
                token == &selection.request.request_token
                    && self.manual_generation == bound.manual_generation
                    && self.pointer_generation == bound.pointer_generation
                    && observation.gap_count() == selection.gap_count
                    && observation.request_generation() == continuation.request_generation
                    && observation
                        .current_continuation()
                        .is_some_and(|live| live.same_screen(continuation)),
                "permission continuation binding changed",
            );
        }
        let observed = observation
            .current_request()
            .ok_or_else(|| error("current permission request unavailable"))?;
        ensure(
            token == &selection.request.request_token
                && current.same_request(bound)
                && self.manual_generation == bound.manual_generation
                && self.pointer_generation == bound.pointer_generation
                && observation.request_generation() == bound.observed.request_generation
                && observed.request_generation == bound.observed.request_generation
                && observed.classification == answered_classification(&selection.request.key)
                && observed.same_request(&bound.observed),
            "permission request token or current plan binding changed",
        )?;
        ensure(
            observed.request_rule_id == selection.plan.capability().request_rule_id()
                && bound
                    .observed
                    .answer_matches
                    .iter()
                    .any(|m| m.plan() == &selection.plan),
            "selected permission plan changed",
        )?;
        Ok(())
    }

    /// Before each gated stage, holds the plan until the observation shows that stage's gate.
    /// After a complete earlier stage it accepts exactly the transition the gate names and
    /// rebinds the in-flight selection to it without minting a token.
    fn advance_stage_gate(
        &mut self,
        observation: &ObservationController,
    ) -> Result<StageGateProgress> {
        let Some(pending) = self.pending.as_ref() else {
            return Ok(StageGateProgress::Ready);
        };
        let Some(selection) = pending.permission().cloned() else {
            return Ok(StageGateProgress::Ready);
        };
        let key = pending
            .attempt()
            .ok_or_else(|| error("permission reservation absent"))?;
        let retained = self
            .operations
            .get(&key)
            .ok_or_else(|| error("retained permission selection absent"))?;
        let RetainedSelection::Permission { next_stage, .. } = &retained.selection else {
            return Err(error("permission stage target changed"));
        };
        let next_stage = *next_stage;
        let Some(gate) = selected_answer_stage(&selection.plan, next_stage)?
            .gate()
            .cloned()
        else {
            return Ok(StageGateProgress::Ready);
        };
        let bound = &selection.binding;
        let bound_match = bound
            .observed
            .answer_matches
            .iter()
            .find(|matched| matched.plan() == &selection.plan);
        let bound_focus = || bound_match.and_then(AnswerMatch::focused_choice_id);
        let holds = match (&gate, &selection.continuation) {
            (StageGate::Focus(choice), None) => bound_focus() == Some(choice.as_str()),
            (StageGate::Screen(rule), Some(continuation)) => &continuation.rule_id == rule,
            _ => false,
        };
        if holds {
            return Ok(StageGateProgress::Ready);
        }
        ensure(next_stage > 0, "the first stage's gate does not hold")?;
        ensure(
            self.manual_generation == bound.manual_generation
                && self.pointer_generation == bound.pointer_generation
                && !self.manual_accounting_failed
                && !self.input_fenced
                && self.observation_blocker.is_none()
                && observation.status().diagnostic.is_none()
                && observation.gap_count() == selection.gap_count,
            "input or observation changed between answer stages",
        )?;
        ensure(
            observation.active_episode_seq() == Some(bound.observed.episode_seq),
            "the permission episode changed between answer stages",
        )?;
        let deadline = self
            .pending
            .as_ref()
            .expect("validated pending permission")
            .deadline;
        let waiting = || {
            ensure(
                self.services.clock.now() + GATE_FINALIZATION_RESERVE < deadline,
                "the next stage's gate did not hold before the response deadline",
            )
            .map(|()| StageGateProgress::Waiting)
        };
        let generation = observation.request_generation();
        let bound_generation = selection
            .continuation
            .as_ref()
            .map_or(bound.observed.request_generation, |continuation| {
                continuation.request_generation
            });
        if generation == bound_generation {
            return waiting();
        }
        ensure(
            bound_generation.checked_add(1) == Some(generation),
            "the permission request changed more than once between answer stages",
        )?;
        let mut rebound = PermissionSelection {
            request: selection.request.clone(),
            binding: bound.clone(),
            continuation: None,
            gap_count: selection.gap_count,
            plan: selection.plan.clone(),
        };
        let output_seq = match &gate {
            StageGate::Focus(choice) => {
                let observed = observation.current_request().ok_or_else(|| {
                    error("the request changed other than to the next stage's focus")
                })?;
                let observed_match = observed
                    .answer_matches
                    .iter()
                    .find(|matched| matched.plan() == &selection.plan);
                ensure(
                    selection.continuation.is_none()
                        && observed.episode_seq == bound.observed.episode_seq
                        && observed.classification == bound.observed.classification
                        && observed.request_rule_id == bound.observed.request_rule_id
                        && observed.semantic == bound.observed.semantic
                        && observed.choices == bound.observed.choices
                        && observed_match.map(AnswerMatch::focus_capture)
                            == bound_match.map(AnswerMatch::focus_capture)
                        && observed_match.and_then(AnswerMatch::focused_choice_id)
                            == Some(choice.as_str()),
                    "the request changed other than to the next stage's focus",
                )?;
                rebound.binding.observed = observed.clone();
                observed.output_seq
            }
            StageGate::Screen(rule) => {
                let continuation = observation.current_continuation().ok_or_else(|| {
                    error("the request changed instead of opening its continuation")
                })?;
                ensure(
                    selection.continuation.is_none()
                        && &continuation.rule_id == rule
                        && continuation.episode_seq == bound.observed.episode_seq
                        && continuation.request_rule_id == bound.observed.request_rule_id,
                    "a different continuation screen appeared",
                )?;
                rebound.continuation = Some(continuation.clone());
                continuation.output_seq
            }
        };
        ensure(
            output_seq > retained.output_seq,
            "permission change lacks fresh output",
        )?;
        let rebound = Arc::new(rebound);
        if rebound.continuation.is_none() {
            let (_, token) = self
                .current_request
                .take()
                .ok_or_else(|| error("current permission token unavailable"))?;
            self.current_request = Some((rebound.binding.clone(), token));
        }
        let retained = self
            .operations
            .get_mut(&key)
            .expect("validated retained permission selection");
        let RetainedSelection::Permission { selection, .. } = &mut retained.selection else {
            unreachable!("validated permission selection");
        };
        *selection = rebound.clone();
        self.pending
            .as_mut()
            .expect("validated pending permission")
            .delivery = PendingDelivery::Permission(rebound);
        Ok(StageGateProgress::Ready)
    }

    fn validate_permission_association(
        &self,
        conn: &Connection,
        selection: &PermissionSelection,
    ) -> Result<()> {
        let request = &selection.request;
        let view = inspection_association(conn, &self.run, &request.inspection())?;
        let interaction = view
            .interaction
            .as_ref()
            .expect("validated permission interaction");
        let bound = &selection.binding;
        ensure(
            interaction.episode_seq == bound.observed.episode_seq
                && view.event.message_id == Some(bound.message_id)
                && view.event.payload_json["evidence"]["rule_id"].as_str()
                    == Some(bound.opening_rule_id.as_str())
                && request.expected_owner_epoch == self.run.owner_epoch,
            "permission response current association changed",
        )?;
        let capability = selection.plan.capability();
        ensure(
            capability.backend().name() == self.run.backend
                && capability.request_rule_id() == bound.observed.request_rule_id
                && self.backend.permission_opening_matches_live(
                    &bound.opening_rule_id,
                    &bound.observed.request_rule_id,
                )
                && capability.key() == &request.key,
            "answer capability does not match this request",
        )
    }

    fn validate_respond_identity(
        &self,
        request: &InputControlRequest,
        input: &PermissionRespondInput,
    ) -> Result<()> {
        crate::runtime::input_client::validate_respond(input)?;
        let mut expected = ControlIdentity::from_run(&self.run);
        expected.owner_epoch = input.expected_owner_epoch;
        ensure(
            request.identity == expected && input.expected_run_id == self.run.run_id,
            "permission response fixed identity mismatch",
        )
    }

    fn answered_refusal(&self, input: &PermissionRespondInput) -> Option<InputControlReply> {
        self.answered_interactions
            .contains(&input.interaction_id)
            .then(|| {
                InputControlReply::PermissionResponse(
                    self.rejected_response(input, ANSWER_ALREADY_SENT),
                )
            })
    }

    /// Refuses, with zero bytes, an answer for an episode that already has an answer byte written.
    pub(super) fn answered_episode_refusal(
        &self,
        request: &InputControlRequest,
    ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
        let InputControlOperation::PermissionRespond(input) = &request.operation else {
            unreachable!("the answered-episode check receives a response operation");
        };
        self.validate_respond_identity(request, input)
            .map(|()| self.answered_refusal(input))
            .map_err(|source| self.response_failure(source, input))
    }

    fn permission_received(
        &mut self,
        conn: &mut Connection,
        request: InputControlRequest,
        observation: &ObservationController,
        deadline: Instant,
    ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
        let InputControlOperation::PermissionRespond(input) = &request.operation else {
            unreachable!("permission response route selects its semantic operation");
        };
        let result = (|| {
            let deadline = bounded_by_inherited(conn, deadline);
            check_deadline(self.services.clock.now(), deadline)?;
            self.validate_respond_identity(&request, input)?;
            if let Some(reply) = self.answered_refusal(input) {
                return Ok(Some(reply));
            }
            request.identity.validate(&self.run)?;
            if let Some(reason) = self.permission_blocker(observation) {
                return Err(error(format!("permission request is blocked: {reason}")));
            }
            let (binding, token) = self
                .current_request
                .as_ref()
                .ok_or_else(|| error("current permission token unavailable"))?;
            ensure(
                token == &input.request_token
                    && binding.interaction_id == input.interaction_id
                    && binding.event_id == input.event_id,
                "permission response token identity changed",
            )?;
            if let Some(reason) = answer_kind_mismatch(binding.observed.classification, &input.key)
            {
                let live = observation
                    .current_request()
                    .filter(|live| {
                        live.request_generation == binding.observed.request_generation
                            && live.same_request(&binding.observed)
                    })
                    .ok_or_else(|| error("current permission request unavailable"))?;
                let mut rejected = self.rejected_response(input, reason);
                rejected.submission.output_seq = Some(live.output_seq);
                return Ok(Some(InputControlReply::PermissionResponse(rejected)));
            }
            let Some(matched) = binding
                .observed
                .answer_matches
                .iter()
                .find(|matched| matched.plan().capability().key() == &input.key)
            else {
                return match &input.key {
                    AnswerKey::Decision(_) => {
                        Err(error("selected permission decision is unsupported"))
                    }
                    AnswerKey::Choice(choice) => Ok(Some(InputControlReply::PermissionResponse(
                        self.rejected_response(
                            input,
                            format!("choice {choice} has no tested answer for this question"),
                        ),
                    ))),
                };
            };
            let selection = Arc::new(PermissionSelection {
                request: input.clone(),
                binding: binding.clone(),
                continuation: None,
                gap_count: observation.gap_count(),
                plan: matched.plan().clone(),
            });
            self.validate_permission_binding(&selection, observation)?;
            with_database_deadline(conn, deadline, |conn| {
                let tx = conn.transaction()?;
                self.validate_live(&tx)?;
                self.validate_permission_association(&tx, &selection)?;
                check_deadline(self.services.clock.now(), deadline)?;
                tx.commit().map_err(crate::error::CafleetError::from)
            })?;
            if self.pending.is_some() {
                return Ok(Some(InputControlReply::PermissionResponse(
                    self.zero_byte_response(
                        input,
                        SubmissionStatus::Held,
                        "another programmatic input is pending",
                    ),
                )));
            }
            ensure(
                self.operations.len() < RECEIPT_CACHE_CAPACITY,
                "input receipt cache is at capacity",
            )?;
            let bytes = Arc::from(selected_answer_stage(&selection.plan, 0)?.bytes());
            self.pending = Some(PendingInput {
                reservation: PendingReservation::Unreserved,
                bytes,
                delivery: PendingDelivery::Permission(selection),
                deadline,
                phase: InputPhase::AwaitReservation,
            });
            Ok(None)
        })();
        result.map_err(|source| self.response_failure(source, input))
    }

    fn permission_reply(
        &self,
        input: &PermissionRespondInput,
        submission: SubmissionResult,
    ) -> PermissionResponseResult {
        PermissionResponseResult {
            submission,
            member_id: self.run.member_id,
            run_id: self.run.run_id,
            owner_epoch: input.expected_owner_epoch,
            interaction_id: input.interaction_id,
            event_id: input.event_id,
            key: input.key.clone(),
        }
    }

    fn rejected_response(
        &self,
        input: &PermissionRespondInput,
        reason: impl Into<String>,
    ) -> PermissionResponseResult {
        self.zero_byte_response(input, SubmissionStatus::Rejected, reason)
    }

    fn zero_byte_response(
        &self,
        input: &PermissionRespondInput,
        status: SubmissionStatus,
        reason: impl Into<String>,
    ) -> PermissionResponseResult {
        self.permission_reply(
            input,
            SubmissionResult {
                status,
                input_id: None,
                stage: SubmissionStage::ZeroBytes,
                output_seq: None,
                reason: Some(reason.into()),
                delivery: None,
            },
        )
    }

    fn run_failure(
        &self,
        source: CafleetError,
        interaction_id: Option<i64>,
        input_id: Option<i64>,
        operation_key: Option<String>,
    ) -> InputFailure {
        InputContext {
            run_id: Some(self.run.run_id),
            interaction_id,
            input_id,
            operation_key,
        }
        .failure(source)
    }

    fn response_failure(
        &self,
        source: CafleetError,
        input: &PermissionRespondInput,
    ) -> InputFailure {
        self.run_failure(source, Some(input.interaction_id), None, None)
    }

    /// The pending attempt's failure context; a permission answer has no receipt, so it names
    /// only its interaction.
    fn input_context(&self) -> InputContext {
        let Some(pending) = self.pending.as_ref() else {
            return InputContext {
                run_id: Some(self.run.run_id),
                ..InputContext::default()
            };
        };
        match &pending.delivery {
            PendingDelivery::Permission(selection) => InputContext {
                run_id: Some(self.run.run_id),
                interaction_id: Some(selection.request.interaction_id),
                input_id: None,
                operation_key: None,
            },
            PendingDelivery::Composer(composer) => InputContext {
                run_id: Some(self.run.run_id),
                interaction_id: None,
                input_id: pending.receipt_id(),
                operation_key: Some(composer.request.operation_key.clone()),
            },
        }
    }

    fn failure(&self, source: CafleetError) -> InputFailure {
        self.input_context().failure(source)
    }

    fn effective_deadline(&self, conn: &Connection, deadline: Instant) -> Result<Instant> {
        let pending = self
            .pending
            .as_ref()
            .ok_or_else(|| error("input writer is absent"))?;
        let effective = bounded_by_inherited(conn, deadline.min(pending.deadline));
        check_deadline(self.services.clock.now(), effective)?;
        Ok(effective)
    }

    fn validate_live(&self, conn: &Connection) -> Result<()> {
        ensure(
            !self.manual_accounting_failed && !self.input_fenced,
            "manual accounting failure fenced input",
        )?;
        self.validate_live_run(conn)
    }

    fn validate_live_run(&self, conn: &Connection) -> Result<()> {
        Self::validate_run_binding(conn, &self.run, &self.placement, &self.lock)
    }

    fn validate_run_binding(
        conn: &Connection,
        run: &RunRecord,
        placement: &Placement,
        lock: &RunLock,
    ) -> Result<()> {
        let current = crate::runtime::input_client::revalidate_run_snapshot(
            conn,
            run,
            placement,
            crate::runtime::input_client::SnapshotPolicy::Live,
            crate::runtime::input_client::SnapshotMessages {
                run_changed: "input coordinator current run changed",
                placement_changed: "input member placement changed",
            },
        )?;
        lock.validate(conn, &current.owner())
    }

    fn validate_receipt_owner(&self, conn: &Connection) -> Result<()> {
        let current = storage::validate_owner(conn, &self.run.owner())?;
        ensure(
            stable_run_identity(&current) == stable_run_identity(&self.run),
            "receipt current run identity changed",
        )?;
        self.lock.validate(conn, &current.owner())
    }

    pub(super) fn validate_preview_teardown(&self, conn: &Connection) -> Result<()> {
        let member = crate::broker::get_member(conn, self.run.member_id, self.run.fleet_id)?;
        ensure(
            member.is_some_and(|member| member.placement == self.placement),
            "preview member placement changed",
        )
    }

    fn validate_receipt_cache(&self, input: &storage::InputOperation) -> Result<()> {
        ensure(
            input.run_id == self.run.run_id,
            "receipt for this run required",
        )?;
        if let Some(retained) = self.operations.get(&AttemptKey::Receipt(input.input_id)) {
            ensure(
                retained.operation.receipt().same_identity(input),
                "receipt cache identity changed",
            )?;
        }
        Ok(())
    }

    fn receipt_projection(&self, operation: &storage::InputOperation) -> Result<SubmissionResult> {
        self.validate_receipt_cache(operation)?;
        let mut result = self.result(operation);
        if self
            .operations
            .contains_key(&AttemptKey::Receipt(operation.input_id))
        {
            result.stage = self
                .retained_checkpoint(AttemptKey::Receipt(operation.input_id))?
                .stage;
        } else if operation.state == storage::InputState::Settled
            && operation.disposition != Some(storage::InputDisposition::Submitted)
        {
            result.stage = SubmissionStage::Unknown;
        }
        Ok(result)
    }

    fn receipt_received(
        &mut self,
        conn: &mut Connection,
        action: &ReceiptAction,
        deadline: Instant,
        pinned: Option<&storage::InputOperation>,
    ) -> Result<Option<InputControlReply>> {
        use ReceiptAction;
        use ReceiptReply;
        if let ReceiptAction::Retire { input_id } = action {
            return self.retire_received(conn, *input_id, deadline).map(Some);
        }
        let deadline = bounded_by_inherited(conn, deadline);
        check_deadline(self.services.clock.now(), deadline)?;
        let mut input_id = None;
        let mut operation_key = None;
        let result = (|| match action {
            ReceiptAction::Query { operation_key: key } => {
                operation_key = Some(key.clone());
                validate_operation_key(key)?;
                with_database_deadline(conn, deadline, |conn| {
                    let tx = conn.transaction()?;
                    self.validate_receipt_owner(&tx)?;
                    let reply = if let Some(input) = storage::find_input(&tx, self.run.run_id, key)?
                    {
                        input_id = Some(input.input_id);
                        InputControlReply::Receipt(ReceiptReply::Present {
                            input_id: input.input_id,
                            submission: self.receipt_projection(&input)?,
                        })
                    } else {
                        ensure(
                            !self.operations.iter().any(|(attempt, retained)| {
                                matches!(attempt, AttemptKey::Receipt(_))
                                    && retained.operation.receipt().operation_key == *key
                            }),
                            "retained input has no durable reservation",
                        )?;
                        InputControlReply::Receipt(ReceiptReply::Missing)
                    };
                    check_deadline(self.services.clock.now(), deadline)?;
                    tx.commit()?;
                    Ok(Some(reply))
                })
            }
            ReceiptAction::Reconcile {
                input_id: id,
                expected,
                disposition,
                evidence_ref,
            } => {
                input_id = Some(*id);
                ensure(*id > 0, "positive reconciliation input ID required")?;
                ensure(
                    !evidence_ref.trim().is_empty(),
                    "nonempty reconciliation evidence required",
                )?;
                ensure(
                    self.pending_queue_settlement.is_none(),
                    "deferred settlement lookup is pending",
                )?;
                ensure(
                    self.pending_queue_admission
                        .as_ref()
                        .is_none_or(|admission| {
                            admission
                                .prior
                                .as_ref()
                                .is_some_and(|prior| prior.input_id == *id)
                        }),
                    "deferred reservation lookup is pending",
                )?;
                let mut candidate = None;
                let mut committed = None;
                let mut waiting = None;
                let settlement = with_database_deadline(conn, deadline, |conn| {
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    self.validate_receipt_owner(&tx)?;
                    let input = storage::get_input(&tx, *id)?;
                    operation_key = Some(input.operation_key.clone());
                    self.validate_receipt_cache(&input)?;
                    ensure(
                        pinned.is_none_or(|prior| prior == &input),
                        "accepted input changed while waiting for its first result",
                    )?;
                    ensure(
                        self.pending.is_none()
                            && self
                                .finalization
                                .as_ref()
                                .is_none_or(|pending| pending.receipt.input_id != *id),
                        "reconciliation requires no active input writer",
                    )?;
                    if let Some(retained) = self.operations.get(&AttemptKey::Receipt(*id)) {
                        ensure(
                            !retained.leased && !retained.attempt_available,
                            "reconciliation requires an unleased consumed attempt",
                        )?;
                    }
                    ensure(input.state == *expected, "input state changed")?;
                    if storage::needs_submitted_result(&input, *disposition)
                        && !storage::submitted_result_committed(&tx, &input)?
                    {
                        waiting = Some(input);
                        return Ok(());
                    }
                    let settled = if input.state == storage::InputState::Settled {
                        ensure(
                            input.disposition == Some(*disposition),
                            "settled input disposition changed",
                        )?;
                        input
                    } else {
                        let settled = storage::settle_owned_input_in_transaction(
                            &tx,
                            &self.run.owner(),
                            &input,
                            *disposition,
                            evidence_ref,
                        )?;
                        candidate = Some(QueueSettlement {
                            prior: input,
                            destination: settled.clone(),
                        });
                        settled
                    };
                    check_deadline(self.services.clock.now(), deadline)?;
                    tx.commit()?;
                    committed = Some(settled);
                    Ok(())
                });
                if let Some(settled) = committed {
                    self.apply_queue_settlement(settled);
                } else if let (Some(candidate), Err(primary)) = (candidate, &settlement) {
                    self.pending_queue_settlement = Some(candidate);
                    if let Err(cause) = self.resolve_queue_settlement(conn, deadline) {
                        return Err(primary.clone().with_diagnostic(cause.message()));
                    }
                }
                settlement?;
                check_deadline(self.services.clock.now(), deadline)?;
                if let Some(prior) = waiting {
                    self.pending_reconciliation = Some(PendingReconciliation {
                        prior,
                        disposition: *disposition,
                        evidence_ref: evidence_ref.clone(),
                        next_lookup: self.services.clock.now(),
                    });
                    return Ok(None);
                }
                Ok(Some(InputControlReply::Receipt(ReceiptReply::Settled {
                    input_id: *id,
                })))
            }
            ReceiptAction::Retire { .. } => {
                unreachable!("retirement handled before receipt transaction")
            }
        })();
        result.map_err(|source| {
            CafleetError::from(self.run_failure(source, None, input_id, operation_key))
        })
    }

    pub(super) fn reconciliation_input(&self) -> Option<i64> {
        self.pending_reconciliation
            .as_ref()
            .map(|waiting| waiting.prior.input_id)
    }

    pub(super) fn continue_reconciliation(
        &mut self,
        conn: &mut Connection,
        deadline: Instant,
        writer_failure: Option<&str>,
    ) -> Result<Option<InputControlReply>> {
        let mut waiting = self
            .pending_reconciliation
            .take()
            .expect("reconciliation is pending");
        let id = waiting.prior.input_id;
        let result = (|| {
            let now = self.services.clock.now();
            check_deadline(now, deadline)?;
            if now < waiting.next_lookup && writer_failure.is_none() {
                return Ok(None);
            }
            waiting.next_lookup = now + Duration::from_millis(100);
            let lookup_until = deadline.min(now + Duration::from_millis(25));
            let published = with_database_deadline(conn, lookup_until, |conn| {
                let tx = conn.transaction()?;
                self.validate_receipt_owner(&tx)?;
                let current = storage::get_input(&tx, id)?;
                ensure(
                    current == waiting.prior,
                    "accepted input changed while waiting for its first result",
                )?;
                storage::submitted_result_committed(&tx, &current)
            });
            match published {
                Ok(true) => {
                    let action = ReceiptAction::Reconcile {
                        input_id: id,
                        expected: storage::InputState::Accepted,
                        disposition: waiting.disposition,
                        evidence_ref: waiting.evidence_ref.clone(),
                    };
                    self.receipt_received(conn, &action, deadline, Some(&waiting.prior))
                        .map(Some)
                }
                Ok(false) => {
                    if let Some(failure) = writer_failure {
                        return Err(error(failure));
                    }
                    Ok(None)
                }
                Err(cause) if cause.transient_storage() && writer_failure.is_none() => Ok(None),
                Err(cause) => Err(cause),
            }
        })();
        match result {
            Ok(Some(reply)) => Ok(reply),
            Ok(None) => {
                self.pending_reconciliation = Some(waiting);
                Ok(None)
            }
            Err(cause) => Err(CafleetError::from(self.run_failure(
                cause,
                None,
                Some(id),
                Some(waiting.prior.operation_key),
            ))),
        }
    }

    fn retire_received(
        &mut self,
        conn: &mut Connection,
        input_id: i64,
        deadline: Instant,
    ) -> Result<InputControlReply> {
        let deadline = bounded_by_inherited(conn, deadline);
        check_deadline(self.services.clock.now(), deadline)?;
        let mut operation_key = None;
        let result = (|| {
            ensure(input_id > 0, "positive retirement input ID required")?;
            with_database_deadline(conn, deadline, |conn| {
                let tx = conn.transaction()?;
                self.validate_receipt_owner(&tx)?;
                let input = storage::get_input(&tx, input_id)?;
                operation_key = Some(input.operation_key.clone());
                self.validate_receipt_cache(&input)?;
                ensure(
                    input.state == storage::InputState::Settled,
                    "retirement requires this run's settled input",
                )?;
                ensure(
                    self.pending.is_none(),
                    "retirement requires no active input writer",
                )?;
                if let Some(retained) = self.operations.get(&AttemptKey::Receipt(input_id)) {
                    ensure(
                        !retained.leased && !retained.attempt_available,
                        "retirement requires an unleased consumed attempt",
                    )?;
                }
                check_deadline(self.services.clock.now(), deadline)?;
                tx.commit().map_err(crate::error::CafleetError::from)
            })?;
            check_deadline(self.services.clock.now(), deadline)?;
            self.operations.remove(&AttemptKey::Receipt(input_id));
            Ok(InputControlReply::Receipt(ReceiptReply::Retired {
                input_id,
            }))
        })();
        result.map_err(|source| {
            CafleetError::from(self.run_failure(source, None, Some(input_id), operation_key))
        })
    }

    fn composer_eligible(observation: &ObservationController) -> bool {
        let status = observation.status();
        status.eligibility == InputEligibility::ComposerEmpty
            && status.visibility == Visibility::NotVisible
            && !status.retained_draft
            && status.diagnostic.is_none()
    }

    pub(super) fn configure_transport(
        #[cfg(test)] behavior: Option<&BehaviorOverride>,
        run: &RunRecord,
        transport: &mut Transport,
    ) -> Result<()> {
        let backend =
            coding_agent(&run.backend).ok_or_else(|| error("member run backend is unknown"))?;
        let plan = backend.composer_plan(ComposerOperation::Prompt);
        #[cfg(test)]
        let plan = behavior
            .and_then(|behavior| behavior.composer_plan(ComposerOperation::Prompt))
            .unwrap_or(plan);
        transport.set_preview_submit(plan.submit());
        Ok(())
    }

    fn attempt_requirement(&self) -> Duration {
        self.submit_settle() + STAGE_WRITE_MARGIN + POST_SUBMIT_VERIFICATION
    }

    /// The FIFO is stopped while any prompt or exec of the run is in progress or uncertain.
    fn unresolved_ordinary(&self, conn: &Connection) -> Result<bool> {
        storage::has_unresolved_ordinary_attempt(conn, self.run.run_id)
    }

    fn result(&self, operation: &storage::InputOperation) -> SubmissionResult {
        use storage::InputState;
        let (status, mut stage, reason) = crate::runtime::input_client::durable_outcome(operation)
            .unwrap_or_else(|| {
                (
                    SubmissionStatus::Held,
                    SubmissionStage::ZeroBytes,
                    Some("input requires live proven-zero revalidation".into()),
                )
            });
        let retained = self
            .operations
            .get(&AttemptKey::Receipt(operation.input_id))
            .map(|_| {
                self.retained_checkpoint(AttemptKey::Receipt(operation.input_id))
                    .expect("present input cache supplies its checkpoint")
            });
        if matches!(
            operation.state,
            InputState::InProgress | InputState::Uncertain
        ) && let Some(retained) = retained.as_ref()
            && retained.stage != SubmissionStage::ZeroBytes
        {
            stage = retained.stage;
        }
        SubmissionResult {
            status,
            input_id: operation.input_id.into(),
            stage,
            output_seq: retained.map(|point| point.output_seq),
            reason,
            delivery: Some(operation.delivery()),
        }
    }

    pub(super) fn handle_received(
        &mut self,
        conn: &mut Connection,
        request: InputControlRequest,
        observation: &ObservationController,
        deadline: Instant,
    ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
        self.receive(conn, request, observation, deadline)
    }

    fn receive(
        &mut self,
        conn: &mut Connection,
        request: InputControlRequest,
        observation: &ObservationController,
        deadline: Instant,
    ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
        if matches!(
            &request.operation,
            InputControlOperation::PermissionRespond(_)
        ) {
            return self.permission_received(conn, request, observation, deadline);
        }
        let mut known_input_id = None;
        let mut known_key = None;
        let result = (|| {
            check_deadline(self.services.clock.now(), deadline)?;
            let mut expected = ControlIdentity::from_run(&self.run);
            ensure(
                request.identity.owner_epoch > 0,
                "positive input owner epoch required",
            )?;
            expected.owner_epoch = request.identity.owner_epoch;
            ensure(
                request.identity == expected,
                "input request fixed identity mismatch",
            )?;
            if let InputControlOperation::Receipt(action) = &request.operation {
                match action {
                    ReceiptAction::Query { operation_key } => {
                        known_key = Some(operation_key.clone())
                    }
                    ReceiptAction::Retire { input_id }
                    | ReceiptAction::Reconcile { input_id, .. } => known_input_id = Some(*input_id),
                }
                request.identity.validate(&self.run)?;
                ensure(
                    !matches!(action, ReceiptAction::Reconcile { .. })
                        || self.pending_reconciliation.is_none(),
                    "another reconciliation is awaiting its first delivery result",
                )?;
                return self.receipt_received(conn, action, deadline, None);
            }
            let (input, composer_operation) = match request.operation {
                InputControlOperation::SubmitPrompt(input) => (input, ComposerOperation::Prompt),
                InputControlOperation::SubmitExec(input) => (input, ComposerOperation::Exec),
                _ => unreachable!("serve_input routes only prompt and exec submissions here"),
            };
            known_key = Some(input.operation_key.clone());
            ensure(
                matches!(
                    (composer_operation, input.input_kind),
                    (ComposerOperation::Prompt, storage::InputKind::Prompt)
                        | (ComposerOperation::Exec, storage::InputKind::Exec)
                ),
                "composer submission operation and kind mismatch",
            )?;
            validate_operation_key(&input.operation_key)?;
            ensure(
                crate::pane_lock::valid_input(&input.literal),
                "composer submission requires one nonempty line without control characters",
            )?;
            let digest = storage::input_payload_digest(self.run.run_id, &input);
            if let Some(cause) = &self.queue_resolution_failure {
                return Err(cause.clone());
            }
            if let Some(admission) = &self.pending_queue_admission {
                request.identity.validate(&self.run)?;
                if admission.request.operation_key == input.operation_key {
                    known_input_id = admission.prior.as_ref().map(|row| row.input_id);
                    ensure(
                        admission.request.kind == input.input_kind
                            && admission.request.payload_digest == digest,
                        "conflicting input operation key reuse",
                    )?;
                    return Err(error("deferred reservation lookup is pending"));
                }
                return Ok(Some(InputControlReply::Submission(SubmissionResult::held(
                    "earlier_input",
                ))));
            }
            if self.pending_queue_settlement.is_some() {
                return Ok(Some(InputControlReply::Submission(SubmissionResult::held(
                    "earlier_input",
                ))));
            }
            let retained = with_database_deadline(conn, deadline, |conn| {
                ensure(
                    storage::database_identity(conn)? == self.run.database_identity_json,
                    "input database identity changed",
                )?;
                storage::find_input(conn, self.run.run_id, &input.operation_key)
            })?;
            if let Some(retained) = retained {
                known_input_id = Some(retained.input_id);
                ensure(
                    retained.kind == input.input_kind && retained.payload_digest == digest,
                    "conflicting input operation key reuse",
                )?;
                return Ok(Some(InputControlReply::Submission(self.result(&retained))));
            }
            request.identity.validate(&self.run)?;
            let unresolved_deferred =
                with_database_deadline(conn, deadline, |conn| self.unresolved_ordinary(conn))?;
            let status = observation.status();
            let admission = match ordinary_blocker(&status) {
                Some(OrdinaryBlocker::ObserverUnavailable) => {
                    return Ok(Some(InputControlReply::Submission(SubmissionResult::held(
                        "observer_unavailable",
                    ))));
                }
                Some(OrdinaryBlocker::Interaction) => Err(interaction_cause(&status).as_str()),
                None if self.message_blocks_explicit()
                    || self.pending.is_some()
                    || self.pending_reconciliation.is_some()
                    || !self.queue.is_empty()
                    || self.finalization.is_some()
                    || unresolved_deferred =>
                {
                    Err("earlier_input")
                }
                None => {
                    let selection =
                        self.select_delivery(observation, composer_operation, &input.literal)?;
                    match selection {
                        DeliveryChoice::Waiting => Err("composer_busy"),
                        DeliveryChoice::NoFit(reason) => Err(reason),
                        DeliveryChoice::PlainLimit(cause) => {
                            return Ok(Some(InputControlReply::Submission(
                                SubmissionResult::rejected_before_write(cause),
                            )));
                        }
                        DeliveryChoice::Ready(_)
                            if deadline.saturating_duration_since(self.services.clock.now())
                                < self.attempt_requirement() =>
                        {
                            Err("delivery_budget_exhausted")
                        }
                        DeliveryChoice::Ready(selection) => Ok(selection),
                    }
                }
            };
            let new_input = storage::NewInput {
                operation_key: input.operation_key.clone(),
                kind: input.input_kind,
                payload_digest: digest,
            };
            let selection = match admission {
                Ok(selection) => selection,
                Err(defer_reason) => {
                    let admission = QueueAdmission {
                        request: new_input,
                        literal: input.literal,
                        operation: composer_operation,
                        reason: defer_reason,
                        front: false,
                        prior: None,
                        deadline,
                    };
                    let submission = self.admit_queue(conn, admission, &mut known_input_id)?;
                    return Ok(Some(InputControlReply::Submission(submission)));
                }
            };
            ensure(
                self.operations.len() < RECEIPT_CACHE_CAPACITY,
                "input receipt cache is at capacity",
            )?;
            with_database_deadline(conn, deadline, |conn| self.validate_live(conn))?;
            let DeliverySelection {
                stages,
                require_visible_literal,
            } = selection;
            self.pending = Some(PendingInput {
                reservation: PendingReservation::Unreserved,
                bytes: stages[0].clone(),
                delivery: PendingDelivery::Composer(Box::new(ComposerDelivery {
                    request: new_input,
                    stages,
                    written_stages: 0,
                    started: false,
                    settle_until: None,
                    stop: None,
                    stop_failure: None,
                    verification: None,
                    pane: None,
                    literal: input.literal,
                    operation: composer_operation,
                    deferred: None,

                    evidence: None,
                    require_visible_literal,
                })),
                deadline,
                phase: InputPhase::AwaitReservation,
            });
            Ok(None)
        })();
        result.map_err(|source| self.run_failure(source, None, known_input_id, known_key))
    }

    fn select_delivery(
        &self,
        observation: &ObservationController,
        operation: ComposerOperation,
        literal: &str,
    ) -> Result<DeliveryChoice> {
        if !Self::composer_eligible(observation) {
            if observation.status().eligibility == InputEligibility::Hold(GateReason::Geometry) {
                return Ok(DeliveryChoice::NoFit("composer_too_small"));
            }
            return Ok(DeliveryChoice::Waiting);
        }
        let plan = self.services.composer_plan(self.backend, operation);
        let framing = if self.bracketed_paste {
            plan.literal_framing()
        } else {
            crate::coding_agent::terminal::LiteralFraming::Plain
        };
        let bracketed = framing == crate::coding_agent::terminal::LiteralFraming::BracketedPaste;
        let require_visible_literal = observation.require_visible_literal();
        if !bracketed && !plan.plain_literal_allowed(literal) {
            return Ok(DeliveryChoice::PlainLimit(
                plan.plain_limit_refusal(literal, &self.run.backend),
            ));
        }
        let Some(live) = observation.live_composer() else {
            return Ok(DeliveryChoice::NoFit("composer_geometry_unavailable"));
        };
        let prefix = std::str::from_utf8(operation.prefix()).expect("operation prefixes are UTF-8");
        let staged = format!("{prefix}{literal}");
        let fits = if require_visible_literal {
            live.fits_visible(&staged, framing, Headroom::Transient)
        } else {
            live.fits(&staged, framing, Headroom::Transient)
        };
        if !fits {
            return Ok(DeliveryChoice::NoFit("composer_too_small"));
        }
        let [literal, submit] = plan.stages(literal, framing)?;
        Ok(DeliveryChoice::Ready(DeliverySelection {
            stages: Arc::new([Arc::from(literal), Arc::from(submit)]),
            require_visible_literal,
        }))
    }

    /// A started deferred attempt holds the pane and advances its stages on every tick.
    pub(super) fn deferred_attempt_writing(&self) -> bool {
        self.pending
            .as_ref()
            .and_then(|pending| pending.composer())
            .is_some_and(|composer| {
                composer
                    .deferred
                    .as_ref()
                    .is_some_and(|deferred| deferred.transition.is_none())
                    && composer.pane.is_some()
            })
    }

    pub(super) fn finalizing_deferred(&self) -> bool {
        self.finalization.is_some()
    }

    /// A deferred terminal transaction failed permanently: ordinary input is fenced and the runner
    /// must stop, so fenced recovery settles and publishes the receipt.
    pub(super) fn deferred_failed(&self) -> bool {
        self.deferred_failed
    }

    pub(super) fn invalidate_message_chat(&mut self) {
        self.marker.invalidate_chat();
    }

    #[cfg(test)]
    pub(super) fn staged_message_id(&self) -> Option<i64> {
        self.marker.message_id()
    }

    pub(super) fn preview_due(&mut self, now: Instant, inbox_enabled: bool) -> (bool, bool) {
        let inbox = inbox_enabled && self.delivery.due(now);
        let draft = self.marker.due(now);
        if draft {
            self.marker.release_saved_clearance();
        }
        (inbox, draft)
    }

    pub(super) fn message_occupied(&self) -> bool {
        self.marker.busy()
    }

    pub(crate) fn message_delivery(&self) -> Option<MessageDelivery> {
        self.delivery.message_delivery()
    }

    fn preview_owner(&self) -> PreviewOwner {
        PreviewOwner::Member(stable_run_identity(&self.run), self.placement.clone())
    }

    pub(super) fn message_accounting_pending(&self) -> bool {
        self.delivery.pending()
    }

    pub(super) fn retry_message_accounting(&mut self, conn: &mut Connection) {
        let owner = self.preview_owner();
        if let Some((id, diagnostic)) = self.delivery.retry(
            &mut self.marker,
            conn,
            &owner,
            &self.database_url,
            self.services.clock.as_ref(),
            |tx| {
                Self::validate_run_binding(tx, &self.run, &self.placement, &self.lock)?;
                Ok(true)
            },
        ) {
            self.record_diagnostic(
                storage::RunnerDiagnosticSource::PreviewSweep,
                &format!("message {id}: {diagnostic}"),
            );
        }
    }

    pub(super) fn preview_retirement(
        &self,
        conn: &Connection,
    ) -> Result<Option<&crate::broker::PreviewAttempt>> {
        let attempt = self.delivery.retirement_for(&self.preview_owner());
        if attempt.is_some() {
            self.validate_receipt_owner(conn)?;
            self.validate_preview_teardown(conn)?;
        }
        Ok(attempt)
    }

    fn message_blocks_explicit(&self) -> bool {
        self.marker.busy() || self.delivery.has_owner()
    }

    #[cfg(test)]
    pub(super) fn preview_wakes(&self, now: Instant, inbox_enabled: bool) -> [Option<Instant>; 2] {
        [
            inbox_enabled.then(|| self.delivery.wake(now)),
            self.marker.wake(now),
        ]
    }

    pub(super) fn track_message_eligibility(
        &mut self,
        observation: &ObservationController,
        halted: bool,
    ) {
        if self.input_fenced {
            self.marker.cancel();
        }
        if halted
            || self.pending.is_some()
            || self.finalization.is_some()
            || !Self::preview_observation_eligible(observation)
        {
            self.marker.invalidate_chat();
            self.delivery.clear_planning();
        }
    }

    fn preview_observation_eligible(observation: &ObservationController) -> bool {
        let status = observation.status();
        ordinary_blocker(&status).is_none() && !status.retained_draft
    }

    pub(super) fn message_pane(&mut self, allow_stage: bool) -> bool {
        let observe = self.marker.busy() || allow_stage && self.can_stage_message();
        if !observe {
            self.marker.invalidate_chat();
            self.delivery.clear_planning();
        }
        observe
    }

    fn can_enter_message(&self) -> bool {
        self.pending.is_none()
            && !self.pending_queue_storage()
            && self.finalization.is_none()
            && !self.input_fenced
            && !self.delivery.fenced()
    }

    fn can_stage_message(&self) -> bool {
        self.can_enter_message() && (self.delivery.has_owner() || self.queue.is_empty())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn advance_message(
        &mut self,
        conn: &mut Connection,
        transport: &mut Transport,
        outer: &mut impl ByteInput,
        pty: &mut impl PtyIo,
        display: &mut impl Display,
        observation: &mut ObservationController,
        writer: &EventWriter,
        allow_stage: bool,
        deadline: Instant,
        halted: impl Fn() -> bool,
        resize_pending: impl Fn() -> bool,
    ) -> Result<()> {
        let clock = self.services.clock.clone();
        let screen = transport.snapshot();
        self.marker.track(transport);
        if halted() || !Self::preview_observation_eligible(observation) {
            self.marker.invalidate_chat();
            self.delivery.clear_planning();
            return Ok(());
        }
        let preview = Preview::inspect(
            &self.composer_reader,
            ComposerSource::Member,
            screen,
            self.marker.busy(),
        )?;
        let explicit_literal_blocks =
            transport.explicit_literal_blocks_preview(preview.verified_empty(), None);
        let plan = self
            .services
            .composer_plan(self.backend, ComposerOperation::Prompt);
        let before = transport.human_generation();
        let before_pointer = transport.pointer_generation();
        let allow_enter = self.can_enter_message();
        let allow_stage = allow_stage && self.can_stage_message() && !explicit_literal_blocks;
        let owner = self.preview_owner();
        let result = Delivery {
            recipient: self.run.member_id,
            owner: &owner,
            pane: Some((&self.database_url, &self.placement)),
            plan: &plan,
            framing: if transport.bracketed_paste() {
                plan.literal_framing()
            } else {
                LiteralFraming::Plain
            },
            allow_enter,
            allow_stage,
            deadline,
            resize_pending: &resize_pending,
        }
        .drive(
            &mut self.delivery,
            &mut self.marker,
            conn,
            MessagePty {
                transport,
                outer,
                pty,
                clock: clock.as_ref(),
            },
            &preview,
            |literal| plan.plain_literal_allowed(literal),
            |tx| {
                Self::validate_run_binding(tx, &self.run, &self.placement, &self.lock)?;
                Ok(!self.manual_accounting_failed
                    && !storage::has_unresolved_ordinary_attempt(tx, self.run.run_id)?)
            },
            halted,
            |io, deadline, previous_seq| {
                let drain = io.transport.quiesce_for_preview_continuation(
                    io.outer,
                    io.pty,
                    display,
                    &mut observation.observer(writer, io.clock),
                    deadline,
                )?;
                let drain = if Self::preview_observation_eligible(observation) {
                    drain
                } else {
                    InputDrain::Pending
                };
                Continuation::observe(
                    drain,
                    &self.composer_reader,
                    ComposerSource::Member,
                    io.transport,
                    previous_seq,
                )
            },
        );
        let accounting = self.account_manual(transport, before, before_pointer);
        let report = combine_manual_progress(result, accounting)?;
        if let Some((id, diagnostic)) = report.diagnostic {
            self.record_diagnostic(
                storage::RunnerDiagnosticSource::PreviewSweep,
                &format!("message {id}: {diagnostic}"),
            );
        }
        Ok(())
    }

    pub(super) fn pending_deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|pending| pending.deadline)
    }

    pub(super) fn verification_deadline(&self) -> Option<Instant> {
        let pending = self.pending.as_ref()?;
        if pending.phase != InputPhase::Verifying {
            return None;
        }
        let verification = pending.composer()?.verification.as_ref()?;
        Some(verification.until.min(pending.deadline))
    }

    pub(super) fn has_deferred_work(&self) -> bool {
        self.pending_queue_storage()
            || !self.queue.is_empty()
            || self.finalization.is_some()
            || self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.deferred().is_some())
    }

    /// The attempt's current record: the stored row for prompt and exec, and the in-memory
    /// record of a permission answer.
    fn current_input(&self, conn: &Connection, key: AttemptKey) -> Result<AttemptRecord> {
        match key {
            AttemptKey::Receipt(id) => storage::get_input(conn, id).map(AttemptRecord::from),
            AttemptKey::Answer => Ok(self
                .operations
                .get(&key)
                .expect("a receipt-free attempt retains its in-memory record")
                .operation
                .clone()),
        }
    }

    fn record_state(
        &self,
        conn: &mut Connection,
        key: AttemptKey,
        expected: storage::InputState,
        next: storage::InputState,
    ) -> Result<AttemptRecord> {
        storage::record_input_state(conn, &self.run.owner(), key.receipt_id(), expected, next)
            .map(AttemptRecord::from)
    }

    fn record_uncertain(
        &self,
        conn: &mut Connection,
        key: AttemptKey,
        cause: storage::StopCause,
    ) -> Result<AttemptRecord> {
        storage::record_input_uncertain(conn, &self.run.owner(), key.receipt_id(), cause)
            .map(AttemptRecord::from)
    }

    fn publish_result(
        observation: &ObservationController,
        receipt: &storage::InputOperation,
        stage: SubmissionStage,
    ) -> Result<()> {
        if let Some(result) = storage::first_delivery_result(receipt, Some(stage.as_str()))? {
            observation.publish_delivery_result(storage::input_delivery_result_cause(
                receipt.input_id,
                result.stage,
                result.cause,
            ));
        }
        Ok(())
    }

    fn observed_transition(
        &self,
        conn: &mut Connection,
        prior: &storage::InputOperation,
        change: DeferredChange,
        deadline: Instant,
    ) -> Result<storage::InputOperation> {
        with_database_deadline(conn, deadline, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            self.validate_receipt_owner(&tx)?;
            let current = storage::get_input(&tx, prior.input_id)?;
            ensure(
                current == *prior || change.matches(prior, &current),
                "deferred receipt conflicts with its pending transition",
            )?;
            tx.commit()?;
            Ok(current)
        })
    }

    fn transition_receipt(
        &self,
        conn: &mut Connection,
        prior: &storage::InputOperation,
        change: DeferredChange,
        deadline: Instant,
    ) -> Result<storage::InputOperation> {
        let current = self.observed_transition(conn, prior, change, deadline)?;
        if current != *prior {
            return Ok(current);
        }
        // The deadline wrapper can lose the result after the guarded transaction commits.
        let mut committed = None;
        let result = with_database_deadline(conn, deadline, |conn| {
            committed = Some(change.apply(conn, &self.run.owner(), prior)?);
            Ok(())
        });
        match (result, committed) {
            (Ok(()) | Err(CafleetError::DeadlineExceeded), Some(row)) => Ok(row),
            (Err(cause), _) => Err(cause),
            (Ok(()), None) => unreachable!("a successful deferred transition returns its receipt"),
        }
    }

    fn finalize_zero_bytes(
        &self,
        conn: &mut Connection,
        pending: &mut PendingFinalization,
        deadline: Instant,
    ) -> Result<storage::InputOperation> {
        if let Some(change) = pending.unresolved {
            pending.receipt = self.observed_transition(conn, &pending.receipt, change, deadline)?;
            pending.unresolved = None;
        }
        self.transition_receipt(
            conn,
            &pending.receipt,
            DeferredChange::Settle(pending.reason),
            deadline,
        )
    }

    fn retry_finalization(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
    ) -> Result<()> {
        let mut pending = self
            .finalization
            .take()
            .expect("a zero-byte finalization is pending");
        let deadline = self.services.clock.now() + DEFERRED_FINALIZATION;
        match self.finalize_zero_bytes(conn, &mut pending, deadline) {
            Ok(operation) => {
                let id = operation.input_id;
                if let Some(retained) = self.operations.get_mut(&AttemptKey::Receipt(id)) {
                    retained.operation = AttemptRecord::from(operation.clone());
                    retained.attempt_available = false;
                }
                Self::publish_result(observation, &operation, SubmissionStage::ZeroBytes)
            }
            Err(cause) if cause.transient_storage() => {
                self.record_diagnostic(
                    storage::RunnerDiagnosticSource::InputResult,
                    &format!(
                        "input {} result is pending storage: {}",
                        pending.receipt.input_id,
                        cause.message()
                    ),
                );
                self.finalization = Some(pending);
                Ok(())
            }
            Err(cause) => {
                self.input_fenced = true;
                self.deferred_failed = true;
                Err(cause)
            }
        }
    }

    fn cancel_deferred(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        prior: storage::InputOperation,
        unresolved: Option<DeferredChange>,
        reason: &'static str,
    ) -> Result<()> {
        assert!(
            self.finalization.is_none(),
            "the FIFO has only one pending finalization"
        );
        self.finalization = Some(PendingFinalization {
            receipt: prior,
            unresolved,
            reason,
        });
        self.retry_finalization(conn, observation)
    }

    fn cancel_head(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        reason: &'static str,
    ) -> Result<()> {
        let head = self
            .queue
            .pop_front()
            .expect("a queued head is being cancelled");
        self.cancel_deferred(conn, observation, head.receipt, None, reason)
    }

    /// Classifies the queued head's target before its first byte: `None` keeps it live, and a
    /// reason settles it. Ownership loss and storage failures return an error.
    fn deferred_target(&self, conn: &Connection) -> Result<Option<&'static str>> {
        ensure(
            !self.manual_accounting_failed && !self.input_fenced,
            "manual accounting failure fenced input",
        )?;
        let current = storage::validate_owner(conn, &self.run.owner())?;
        ensure(
            current.status == RunStatus::Running && current.owner_kind == OwnerKind::Runner,
            "input coordinator no longer owns a running run",
        )?;
        if stable_run_identity(&current) != stable_run_identity(&self.run)
            || current.native_version != self.run.native_version
        {
            return Ok(Some("target_changed"));
        }
        if crate::broker::active_member_fleet(conn, self.run.member_id)? != Some(self.run.fleet_id)
        {
            return Ok(Some("target_inactive"));
        }
        let Some(member) = crate::broker::get_member(conn, self.run.member_id, self.run.fleet_id)?
        else {
            return Ok(Some("target_inactive"));
        };
        if member.kind != MemberKind::Member || member.placement != self.placement {
            return Ok(Some("target_changed"));
        }
        self.lock.validate(conn, &current.owner())?;
        Ok(None)
    }

    /// Cancels a queued head whose target was removed, from one read transaction and
    /// independently of every queue-turn gate.
    pub(crate) fn queue_housekeeping(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
    ) -> Result<()> {
        if self.input_fenced || self.pending_queue_storage() {
            return Ok(());
        }
        self.watch_blocked(conn, observation)?;
        let active_zero = self
            .active_deferred()
            .is_some_and(|(_, _, written)| !written);
        if (self.queue.is_empty() && !active_zero) || self.finalization.is_some() {
            return Ok(());
        }
        let read = with_database_deadline(
            conn,
            self.services.clock.now() + DEFERRED_FINALIZATION,
            |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
                let changed = storage::first_changed_queued_input(
                    &tx,
                    self.queue.iter().map(|queued| queued.receipt.input_id),
                )?;
                let target = self.deferred_target(&tx)?;
                tx.commit()?;
                Ok((changed, target))
            },
        );
        let (changed, target) = match read {
            Ok(read) => read,
            Err(cause) if cause.transient_storage() => {
                self.watch_head(observation);
                return Ok(());
            }
            Err(cause) => return Err(cause),
        };
        if let Some((input_id, state)) = changed {
            self.input_fenced = true;
            self.deferred_failed = true;
            return Err(error(format!(
                "queued input {input_id} changed to {} outside the runner queue",
                state.as_str()
            )));
        }
        if let Some(reason) = target {
            if active_zero {
                return self.cancel_active_zero(conn, observation, reason);
            }
            if self.active_deferred().is_none() {
                return self.cancel_head(conn, observation, reason);
            }
        }
        self.watch_head(observation);
        Ok(())
    }

    /// Tracks queued input waiting behind the run's lowest uncertain ordinary
    /// input, and publishes one blocked `input_delivery_stalled` once that wait lasts the stall
    /// bound. A transient storage failure skips the pass and keeps the wait.
    fn watch_blocked(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
    ) -> Result<()> {
        if self.queue.is_empty() {
            self.blocked_wait = None;
            return Ok(());
        }
        let run_id = self.run.run_id;
        let read = with_database_deadline(
            conn,
            self.services.clock.now() + DEFERRED_FINALIZATION,
            |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
                let blocker = storage::first_uncertain_ordinary_input(&tx, run_id)?;
                tx.commit()?;
                Ok(blocker)
            },
        );
        let blocker = match read {
            Ok(read) => read,
            Err(cause) if cause.transient_storage() => return Ok(()),
            Err(cause) => return Err(cause),
        };
        let Some(blocker) = blocker else {
            self.blocked_wait = None;
            return Ok(());
        };
        let now = self.services.clock.now();
        if self
            .blocked_wait
            .as_ref()
            .is_none_or(|wait| wait.blocker_input_id != blocker)
        {
            self.blocked_wait = Some(BlockedWait {
                blocker_input_id: blocker,
                since: now,
                stalled: false,
            });
        }
        let wait = self
            .blocked_wait
            .as_mut()
            .expect("the blocked wait is recorded");
        if wait.stalled || now.duration_since(wait.since) < self.stall_bound {
            return Ok(());
        }
        wait.stalled = true;
        observation.publish_delivery_stalled(blocked_record(
            blocker,
            wait.since,
            now,
            self.services.clock.as_ref(),
        ));
        Ok(())
    }

    /// Publishes one `input_delivery_stalled` for a head that has started no attempt within the
    /// stall bound of becoming the head; time an interaction or an uncertain blocker holds it
    /// does not count.
    fn watch_head(&mut self, observation: &ObservationController) {
        let now = self.services.clock.now();
        let interaction = matches!(
            ordinary_blocker(&observation.status()),
            Some(OrdinaryBlocker::Interaction)
        );
        let blocked = self.blocked_wait.is_some();
        let below_minimum = observation.below_minimum();
        let stall_bound = self.stall_bound;
        let Some(head) = self.queue.front_mut() else {
            return;
        };
        if interaction || blocked || below_minimum || head.too_small {
            head.head_since = None;
            head.stalled = false;
            return;
        }
        let since = *head.head_since.get_or_insert(now);
        if head.stalled || now.duration_since(since) < stall_bound {
            return;
        }
        head.stalled = true;
        observation.publish_delivery_stalled(stalled_record(
            head.receipt.input_id,
            since,
            now,
            self.services.clock.as_ref(),
        ));
        let input_id = head.receipt.input_id;
        self.record_composer_hold(observation, input_id);
    }

    fn record_composer_hold(&self, observation: &ObservationController, id: i64) {
        if ordinary_blocker(&observation.status()).is_some() || observation.below_minimum() {
            return;
        }
        let Some(inspection) = observation.composer_inspection() else {
            return;
        };
        let after = inspection.after_name();
        if !matches!(after, "unsupported_layout" | "ambiguous_layout") {
            return;
        }
        let backend = self.backend.name();
        let mux = self.diagnostic_mux();
        let layout = inspection.layout_name();
        let cursor = inspection.cursor_name();
        let settle_ms = composer_submit_settle(self.backend).as_millis();
        self.record_diagnostic(
            storage::RunnerDiagnosticSource::Observation,
            &format!(
                "composer input={id} role=member backend={backend} mux={mux} phase=admission stage=zero_bytes layout={layout} cursor={cursor} before=unknown after={after} framing=unknown settle_ms={settle_ms} cause=composer_busy"
            ),
        );
    }

    fn diagnostic_mux(&self) -> &'static str {
        match self.placement.backend.as_str() {
            "tmux" => "tmux",
            "herdr" => "herdr",
            _ => "unknown",
        }
    }

    fn record_composer_stop(&self, key: AttemptKey, cause: storage::StopCause) -> Result<()> {
        let composer = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .expect("stopped composer remains");
        let (phase, stage, after) = match cause {
            storage::StopCause::SubmitUnconfirmed => (
                "verify",
                "submitted",
                composer
                    .verification
                    .as_ref()
                    .expect("unconfirmed submit has a baseline")
                    .after,
            ),
            storage::StopCause::LiteralMismatch
            | storage::StopCause::ComposerUnreadable
            | storage::StopCause::ComposerClipped
                if composer.written_stages + 1 == composer.stages.len() =>
            {
                ("pre_submit", "partial", composer.evidence)
            }
            _ => return Ok(()),
        };
        let id = key.receipt_id();
        let backend = self.backend.name();
        let mux = self.diagnostic_mux();
        let layout = after
            .filter(|evidence| evidence.layout != "unknown")
            .or(composer.evidence)
            .map_or("unknown", |evidence| evidence.layout);
        let cursor = after.map_or("unknown", |evidence| evidence.cursor);
        let before = if phase == "verify" {
            "literal_complete"
        } else {
            "unknown"
        };
        let after = after.map_or("unknown", |evidence| evidence.relation);
        let staged = &composer.stages[0];
        let chunks = composer_stage_text(composer.operation, staged)?;
        let framing = if staged[composer.operation.prefix().len()..].starts_with(PASTE_START) {
            "bracketed_paste"
        } else {
            "plain"
        };
        let bytes = chunks.iter().map(|chunk| chunk.len()).sum::<usize>();
        let scalars = chunks
            .iter()
            .map(|chunk| chunk.chars().count())
            .sum::<usize>();
        let settle_ms = composer_submit_settle(self.backend).as_millis();
        let cause = cause.as_str();
        self.record_diagnostic(
            storage::RunnerDiagnosticSource::Observation,
            &format!(
                "composer input={id} role=member backend={backend} mux={mux} phase={phase} stage={stage} layout={layout} cursor={cursor} before={before} after={after} framing={framing} bytes={bytes} scalars={scalars} settle_ms={settle_ms} cause={cause}"
            ),
        );
        Ok(())
    }

    /// Starts the queued head once no interaction blocks it, or settles it when its attempt
    /// budget expires.
    fn start_deferred(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        deadline: Instant,
    ) -> Result<()> {
        if self.input_fenced || self.message_blocks_explicit() {
            return Ok(());
        }
        let Some(head) = self.queue.front() else {
            return Ok(());
        };
        let now = self.services.clock.now();
        let target = with_database_deadline(conn, now + DEFERRED_FINALIZATION, |conn| {
            self.deferred_target(conn)
        });
        match target {
            Ok(Some(reason)) => {
                return self.cancel_head(conn, observation, reason);
            }
            Ok(None) => {}
            Err(cause) if cause.transient_storage() => {
                self.note_head_obstacle("storage_unavailable");
                return Ok(());
            }
            Err(cause) => return Err(cause),
        }
        match with_database_deadline(conn, now + DEFERRED_FINALIZATION, |conn| {
            self.unresolved_ordinary(conn)
        }) {
            Ok(false) => {}
            Ok(true) => return Ok(()),
            Err(cause) if cause.transient_storage() => {
                self.note_head_obstacle("storage_unavailable");
                return Ok(());
            }
            Err(cause) => return Err(cause),
        }
        let blocker = ordinary_blocker(&observation.status());
        if blocker.is_none() {
            match self.select_delivery(observation, head.operation, &head.literal)? {
                DeliveryChoice::Ready(selection) => {
                    return self.attempt_deferred(conn, observation, deadline, now, selection);
                }
                DeliveryChoice::PlainLimit(_) => {
                    return self.cancel_head(conn, observation, "plain_limit_exceeded");
                }
                waiting @ (DeliveryChoice::Waiting | DeliveryChoice::NoFit(_)) => {
                    let head = self
                        .queue
                        .front_mut()
                        .expect("the waiting queue head remains");
                    head.too_small = matches!(waiting, DeliveryChoice::NoFit("composer_too_small"));
                    head.attempt_deadline = None;
                    return Ok(());
                }
            }
        }
        let head = self
            .queue
            .front_mut()
            .expect("the blocked queue head remains");
        if matches!(blocker, Some(OrdinaryBlocker::Interaction)) {
            head.attempt_deadline = None;
            return Ok(());
        }
        head.obstacle = "observer_unavailable";
        let attempt_deadline = *head
            .attempt_deadline
            .get_or_insert((now + DEFERRED_ATTEMPT_BUDGET).min(deadline));
        if now >= attempt_deadline {
            return self.cancel_head(conn, observation, "observer_unavailable");
        }
        Ok(())
    }

    /// Starts the selected attempt for the queued head within its five-second budget.
    fn attempt_deferred(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        deadline: Instant,
        now: Instant,
        selection: DeliverySelection,
    ) -> Result<()> {
        let head = self.queue.front_mut().expect("queued head remains");
        let attempt_deadline = *head
            .attempt_deadline
            .get_or_insert((now + DEFERRED_ATTEMPT_BUDGET).min(deadline));
        let input_id = head.receipt.input_id;
        if now >= attempt_deadline {
            let obstacle = head.obstacle;
            return self.cancel_head(conn, observation, obstacle);
        }
        let target = match with_database_deadline(conn, now + DEFERRED_FINALIZATION, |conn| {
            self.deferred_target(conn)
        }) {
            Ok(target) => target,
            Err(cause) if cause.transient_storage() => {
                self.note_head_obstacle("storage_unavailable");
                return Ok(());
            }
            Err(cause) => return Err(cause),
        };
        if let Some(reason) = target {
            return self.cancel_head(conn, observation, reason);
        }
        let Some(pane) = PaneLock::try_acquire(&self.database_url, &self.placement)? else {
            self.note_head_obstacle("pane_input_busy");
            return Ok(());
        };
        let requirement = self.attempt_requirement();
        if attempt_deadline.saturating_duration_since(now) < requirement {
            self.note_head_obstacle("delivery_budget_exhausted");
            return Ok(());
        }
        let DeliverySelection {
            stages,
            require_visible_literal,
        } = selection;
        let head = self.queue.pop_front().expect("queued head remains");
        let key = AttemptKey::Receipt(input_id);
        self.operations.insert(
            key,
            RetainedInput {
                operation: AttemptRecord::from(head.receipt.clone()),
                bytes: stages[0].clone(),
                selection: RetainedSelection::Composer {
                    stages: stages.clone(),
                    next_stage: 0,
                    offset: 0,
                    closing: false,
                },
                stage: SubmissionStage::ZeroBytes,
                written_bytes: 0,
                output_seq: 0,
                attempt_available: false,
                leased: false,
            },
        );
        self.pending = Some(PendingInput {
            reservation: PendingReservation::Installed(key),
            bytes: stages[0].clone(),
            delivery: PendingDelivery::Composer(Box::new(ComposerDelivery {
                request: storage::NewInput {
                    operation_key: head.receipt.operation_key.clone(),
                    kind: head.receipt.kind,
                    payload_digest: head.receipt.payload_digest.clone(),
                },
                stages,
                written_stages: 0,
                started: false,
                settle_until: None,
                stop: None,
                stop_failure: None,
                verification: None,
                pane: Some(pane),
                literal: head.literal.clone(),
                operation: head.operation,
                deferred: Some(DeferredAttempt {
                    queued: head,
                    obstacle: "delivery_budget_exhausted",
                    transition: Some(DeferredChange::Begin),
                    comparison_obstacle: Some(storage::StopCause::ComposerUnreadable),
                }),

                evidence: None,
                require_visible_literal,
            })),
            deadline: attempt_deadline,
            phase: InputPhase::AwaitBeforeWrite,
        });
        self.deferred_preflight(conn, observation).map(|_| ())
    }

    fn deferred_boundary(&self) -> Option<(Instant, storage::StopCause)> {
        use storage::StopCause::*;
        let pending = self.pending.as_ref()?;
        let deferred = pending.deferred()?;
        let composer = pending.composer().expect("deferred composer");
        let deadline = pending.deadline;
        if pending.phase == InputPhase::Closing {
            return Some((deadline, WriteFailed));
        }
        if let Some(verification) = &composer.verification {
            return Some((verification.until.min(deadline), SubmitUnconfirmed));
        }
        let submit = composer.written_stages + 1 == composer.stages.len();
        if submit {
            let margin = deadline - (POST_SUBMIT_VERIFICATION + STAGE_WRITE_MARGIN);
            let compare = composer
                .settle_until
                .expect("submit follows the literal settle")
                + PRE_SUBMIT_WINDOW;
            if compare < margin
                && let Some(cause) = deferred.comparison_obstacle
            {
                return Some((compare, cause));
            }
            return Some((margin, DeadlineExpired));
        }
        Some((deadline - PASTE_CLOSE_RESERVE, DeadlineExpired))
    }

    pub(super) fn deferred_drain_deadline(&self, deadline: Instant) -> Instant {
        self.deferred_boundary().map_or_else(
            || {
                self.queue
                    .front()
                    .and_then(|head| head.attempt_deadline)
                    .map_or(deadline, |head| head.min(deadline))
            },
            |(boundary, _)| boundary.min(deadline),
        )
    }

    pub(super) fn deferred_closing(&self) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            pending.phase == InputPhase::Closing && pending.deferred().is_some()
        })
    }

    fn cancel_active_zero(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        reason: &'static str,
    ) -> Result<()> {
        let pending = self
            .pending
            .take()
            .expect("a zero-byte deferred attempt is pending");
        let id = pending
            .attempt()
            .expect("a deferred attempt owns a receipt");
        let unresolved = pending.deferred().expect("a deferred attempt").transition;
        drop(pending);
        let operation = self
            .operations
            .remove(&id)
            .expect("the zero-byte receipt is retained")
            .operation;
        let AttemptRecord::Receipt(prior) = operation else {
            unreachable!("a deferred attempt owns a receipt")
        };
        self.cancel_deferred(conn, observation, *prior, unresolved, reason)
    }

    pub(super) fn deferred_preflight(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
    ) -> Result<bool> {
        if self.pending_queue_storage() {
            let deadline = self.services.clock.now() + DEFERRED_FINALIZATION;
            self.resolve_queue_admission(conn, deadline)?;
            self.resolve_queue_settlement(conn, deadline)?;
            return Ok(true);
        }
        if self.finalization.is_some() {
            self.retry_finalization(conn, observation)?;
            return Ok(true);
        }
        let now = self.services.clock.now();
        let Some((id, _, written)) = self.active_deferred() else {
            if self.pending.is_none()
                && let Some(head) = self.queue.front_mut()
            {
                let blocker = ordinary_blocker(&observation.status());
                let waiting_for_composer =
                    blocker.is_none() && !Self::composer_eligible(observation);
                if matches!(blocker, Some(OrdinaryBlocker::Interaction)) || waiting_for_composer {
                    head.attempt_deadline = None;
                } else if head
                    .attempt_deadline
                    .is_some_and(|deadline| now >= deadline)
                {
                    let reason = head.obstacle;
                    self.cancel_head(conn, observation, reason)?;
                    return Ok(true);
                }
            }
            return Ok(false);
        };
        if !written
            && self
                .pending
                .as_ref()
                .and_then(PendingInput::deferred)
                .is_some_and(|attempt| attempt.transition.is_none())
        {
            self.note_observer_obstacle(observation);
        }
        let key = AttemptKey::Receipt(id);
        let pending = self.pending.as_ref().expect("active deferred input");
        let deadline = pending.deadline;
        let deferred = pending.deferred().expect("active deferred attempt");
        let (boundary, cause) = self.deferred_boundary().expect("active deferred phase");
        if written {
            if now < boundary {
                return Ok(false);
            }
            let result = if pending.phase == InputPhase::Closing {
                self.finish_composer_stop(
                    conn,
                    key,
                    observation,
                    deadline,
                    ComposerStop {
                        cause,
                        complete_prefix: false,
                    },
                )
            } else {
                self.interrupt_composer(conn, key, observation, deadline, cause)
            };
            if let Err(error) = result {
                self.retire_failed_deferred(conn, observation);
                return Err(error);
            }
            return Ok(!self.deferred_closing());
        }
        if now >= deadline {
            self.cancel_active_zero(conn, observation, deferred.obstacle)?;
            return Ok(true);
        }
        let busy = match ordinary_blocker(&observation.status()) {
            Some(OrdinaryBlocker::Interaction) => true,
            Some(OrdinaryBlocker::ObserverUnavailable) => false,
            None => {
                pending
                    .composer()
                    .expect("active composer")
                    .requires_empty_composer()
                    && !Self::composer_eligible(observation)
            }
        };
        let suspended = busy || pending.phase == InputPhase::Suspended;
        let Some(change) = deferred
            .transition
            .or(suspended.then_some(DeferredChange::Requeue))
        else {
            return Ok(now >= boundary);
        };
        self.advance_zero_transition(conn, observation, key, change, suspended)?;
        Ok(true)
    }

    fn advance_zero_transition(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        key: AttemptKey,
        change: DeferredChange,
        suspended: bool,
    ) -> Result<()> {
        let pending = self.pending.as_mut().expect("active deferred input");
        let deadline = pending.deadline;
        if suspended {
            pending.phase = InputPhase::Suspended;
            pending.composer_mut().expect("deferred composer").pane = None;
        }
        pending
            .deferred_mut()
            .expect("active deferred attempt")
            .transition = Some(change);
        let prior = self.operations[&key].operation.receipt();
        let storage_deadline = deadline.min(self.services.clock.now() + DEFERRED_FINALIZATION);
        let transition = if suspended && matches!(change, DeferredChange::Begin) {
            self.observed_transition(conn, prior, change, storage_deadline)
        } else {
            self.transition_receipt(conn, prior, change, storage_deadline)
        };
        let operation = match transition {
            Ok(row) => row,
            Err(cause) if cause.transient_storage() => {
                self.note_deferred_obstacle("storage_unavailable");
                return Ok(());
            }
            Err(cause) => {
                self.input_fenced = true;
                self.deferred_failed = true;
                return Err(cause);
            }
        };
        self.operations
            .get_mut(&key)
            .expect("active receipt")
            .operation = AttemptRecord::from(operation.clone());
        let deferred = self
            .pending
            .as_mut()
            .and_then(PendingInput::deferred_mut)
            .expect("active deferred attempt");
        deferred.transition = None;
        if self.services.clock.now() >= deadline {
            let obstacle = deferred.obstacle;
            return self.cancel_active_zero(conn, observation, obstacle);
        }
        match operation.state {
            storage::InputState::InProgress if suspended => {
                deferred.transition = Some(DeferredChange::Requeue);
            }
            storage::InputState::InProgress => {
                self.checkpoint(
                    key,
                    #[cfg(test)]
                    InputBoundary::Reserved,
                    deadline,
                )?;
            }
            storage::InputState::Ready => {
                let composer = self
                    .pending
                    .take()
                    .expect("pending requeue")
                    .delivery
                    .into_composer()
                    .expect("active composer");
                let mut queued = composer.deferred.expect("pending requeue").queued;
                queued.attempt_deadline = None;
                queued.head_since = None;
                queued.receipt = operation;
                self.operations.remove(&key);
                self.queue.push_front(queued);
            }
            _ => unreachable!("a confirmed begin or requeue returns an active or ready receipt"),
        }
        Ok(())
    }

    /// Queues an immediate ordinary request that has written zero bytes once an interaction or a
    /// composer that is not verified empty supersedes its selected method, replying `queued`.
    fn immediate_preflight(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        deadline: Instant,
    ) -> Result<Option<InputControlReply>> {
        let Some(pending) = self.pending.as_ref() else {
            return Ok(None);
        };
        let Some(composer) = pending.composer() else {
            return Ok(None);
        };
        let zero_bytes = composer.written_stages == 0
            && pending.attempt().is_none_or(|key| {
                self.operations
                    .get(&key)
                    .is_some_and(|retained| retained.stage == SubmissionStage::ZeroBytes)
            });
        if composer.deferred.is_some() || pending.permission().is_some() || !zero_bytes {
            return Ok(None);
        }
        let status = observation.status();
        let insufficient_budget = pending
            .deadline
            .saturating_duration_since(self.services.clock.now())
            < self.attempt_requirement();
        let defer_reason = match ordinary_blocker(&status) {
            Some(OrdinaryBlocker::Interaction) => interaction_cause(&status).as_str(),
            None if composer.requires_empty_composer() && !Self::composer_eligible(observation) => {
                "composer_busy"
            }
            None if insufficient_budget => "delivery_budget_exhausted",
            _ => return Ok(None),
        };
        self.requeue_immediate_zero(conn, deadline, defer_reason)
            .map(|result| Some(InputControlReply::Submission(result)))
    }

    fn requeue_immediate_zero(
        &mut self,
        conn: &mut Connection,
        deadline: Instant,
        defer_reason: &'static str,
    ) -> Result<SubmissionResult> {
        let pending = self.pending.take().expect("immediate pending input");
        let mut input_id = pending.receipt_id();
        let prior = input_id.map(|id| {
            let retained = self
                .operations
                .get_mut(&AttemptKey::Receipt(id))
                .expect("a reserved immediate input retains its attempt");
            assert!(
                !retained.leased
                    && retained.stage == SubmissionStage::ZeroBytes
                    && retained.written_bytes == 0,
                "requeue requires exclusive zero-byte evidence"
            );
            retained.attempt_available = false;
            retained.operation.receipt().clone()
        });
        let composer = pending
            .delivery
            .into_composer()
            .expect("immediate composer delivery");
        let admission = QueueAdmission {
            request: composer.request,
            literal: composer.literal,
            operation: composer.operation,
            reason: defer_reason,
            front: true,
            prior,
            deadline: deadline.min(pending.deadline),
        };
        self.admit_queue(conn, admission, &mut input_id)
    }

    fn admit_queue(
        &mut self,
        conn: &mut Connection,
        admission: QueueAdmission,
        input_id: &mut Option<i64>,
    ) -> Result<SubmissionResult> {
        let deadline = admission.deadline;
        let mut attempted = false;
        let mut committed = None;
        let result = with_database_deadline(conn, deadline, |conn| {
            self.validate_live(conn)?;
            attempted = true;
            let reservation = if let Some(prior) = &admission.prior {
                storage::InputReservation::Inserted(storage::requeue_zero_byte_immediate(
                    conn,
                    &self.run.owner(),
                    prior,
                    admission.reason,
                )?)
            } else {
                storage::reserve_input_with_provenance(
                    conn,
                    &self.run.owner(),
                    &admission.request,
                    Some(admission.reason),
                )?
            };
            committed = Some(reservation);
            Ok(())
        });
        if let Some(reservation) = committed {
            let receipt = match reservation {
                storage::InputReservation::Inserted(receipt) => {
                    self.enqueue_admission(admission, &receipt);
                    receipt
                }
                storage::InputReservation::Existing(receipt) => receipt,
            };
            *input_id = Some(receipt.input_id);
            result.map_err(|cause| self.queue_inspection(cause, *input_id))?;
            return Ok(self.result(&receipt));
        }
        let cause = result.expect_err("successful queue admission returns its reservation");
        if !attempted && admission.prior.is_none() {
            return Err(cause);
        }
        assert!(self.pending_queue_admission.is_none());
        self.pending_queue_admission = Some(admission);
        match self.resolve_queue_admission(conn, deadline) {
            Ok(resolved) => {
                if let Some(id) = resolved {
                    *input_id = Some(id);
                }
                if self.pending_queue_admission.is_some() {
                    return Err(self.queue_inspection(
                        cause.with_diagnostic("deferred reservation lookup is pending"),
                        *input_id,
                    ));
                }
                Err(self.queue_inspection(cause, *input_id))
            }
            Err(identity) => {
                Err(self.queue_inspection(cause.with_diagnostic(identity.message()), *input_id))
            }
        }
    }

    fn queue_inspection(&self, cause: CafleetError, input_id: Option<i64>) -> CafleetError {
        let database = crate::cli::database_option(Some(&self.database_url));
        let target = match input_id {
            Some(id) => format!("input show {id}"),
            None => format!("member show {}", self.run.member_id),
        };
        cause.with_diagnostic(format!("Inspect with cafleet {target} --json{database}"))
    }

    fn enqueue_admission(
        &mut self,
        admission: QueueAdmission,
        operation: &storage::InputOperation,
    ) {
        if let Some(prior) = &admission.prior {
            self.operations
                .remove(&AttemptKey::Receipt(prior.input_id))
                .expect("requeued immediate input retains its old attempt");
        }
        let queued = QueuedInput {
            receipt: operation.clone(),
            stalled: false,
            literal: admission.literal,
            operation: admission.operation,
            attempt_deadline: None,
            obstacle: if admission.front {
                admission.reason
            } else {
                "delivery_budget_exhausted"
            },
            head_since: None,
            too_small: admission.reason == "composer_too_small",
        };
        if admission.front {
            self.queue.push_front(queued);
        } else {
            self.queue.push_back(queued);
        }
    }

    fn resolve_queue_admission(
        &mut self,
        conn: &mut Connection,
        deadline: Instant,
    ) -> Result<Option<i64>> {
        let Some(admission) = &self.pending_queue_admission else {
            return Ok(None);
        };
        let lookup = self.lookup_queue_receipt(conn, &admission.request.operation_key, deadline);
        let receipt = match lookup {
            Ok(receipt) => receipt,
            Err(QueueLookupFailure::Unavailable) => return Ok(None),
            Err(QueueLookupFailure::Identity(cause)) => {
                return Err(self.fence_queue_resolution(cause));
            }
        };
        if receipt.as_ref() == admission.prior.as_ref() {
            if let Some(prior) = receipt {
                let retry_deadline = deadline.min(admission.deadline);
                if self.input_fenced || self.services.clock.now() >= retry_deadline {
                    return Ok(None);
                }
                let mut committed = None;
                let result = with_database_deadline(conn, retry_deadline, |conn| {
                    self.validate_live(conn)?;
                    committed = Some(storage::requeue_zero_byte_immediate(
                        conn,
                        &self.run.owner(),
                        &prior,
                        admission.reason,
                    )?);
                    Ok(())
                });
                if let Some(row) = committed {
                    let admission = self
                        .pending_queue_admission
                        .take()
                        .expect("queue admission retained");
                    self.enqueue_admission(admission, &row);
                    return Ok(Some(row.input_id));
                }
                debug_assert!(result.is_err());
            } else {
                self.pending_queue_admission = None;
            }
            return Ok(None);
        }
        let Some(receipt) = receipt.filter(|receipt| admission.matches(receipt)) else {
            return Err(self.fence_queue_resolution(error(
                "deferred reservation lookup conflicts with the pending request",
            )));
        };
        let admission = self
            .pending_queue_admission
            .take()
            .expect("queue admission retained");
        self.enqueue_admission(admission, &receipt);
        Ok(Some(receipt.input_id))
    }

    fn pending_queue_storage(&self) -> bool {
        self.pending_queue_admission.is_some() || self.pending_queue_settlement.is_some()
    }

    fn fence_queue_resolution(&mut self, cause: CafleetError) -> CafleetError {
        self.input_fenced = true;
        self.deferred_failed = true;
        self.pending_queue_admission = None;
        self.pending_queue_settlement = None;
        self.queue_resolution_failure = Some(cause.clone());
        cause
    }

    fn restore_queue_autocommit(conn: &mut Connection, deadline: Instant) -> Result<()> {
        if conn.is_autocommit() {
            return Ok(());
        }
        // A transaction's drop cannot report a failed rollback. A fresh snapshot requires
        // resolving that transaction on the same connection before interpreting absence.
        with_database_deadline(conn, deadline, |conn| {
            conn.execute_batch("ROLLBACK")?;
            ensure(
                conn.is_autocommit(),
                "deferred receipt rollback left a transaction active",
            )
        })
    }

    fn lookup_queue_receipt(
        &self,
        conn: &mut Connection,
        key: &str,
        deadline: Instant,
    ) -> std::result::Result<Option<storage::InputOperation>, QueueLookupFailure> {
        let deadline = deadline.min(self.services.clock.now() + DEFERRED_FINALIZATION);
        Self::restore_queue_autocommit(conn, deadline)
            .map_err(|_| QueueLookupFailure::Unavailable)?;
        let mut identity_failure = None;
        let lookup = with_database_deadline(conn, deadline, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let current = storage::validate_owner(&tx, &self.run.owner())?;
            let binding = ensure(
                stable_run_identity(&current) == stable_run_identity(&self.run),
                "receipt current run identity changed",
            )
            .and_then(|()| self.lock.validate(&tx, &current.owner()));
            if let Err(cause) = binding {
                if !cause.transient_storage() && !cause.interrupted() {
                    identity_failure = Some(cause.clone());
                }
                return Err(cause);
            }
            let receipt = storage::find_input(&tx, self.run.run_id, key)?;
            tx.commit()?;
            Ok(receipt)
        });
        if let Some(cause) = identity_failure {
            return Err(QueueLookupFailure::Identity(cause));
        }
        match lookup {
            Ok(receipt) => Ok(receipt),
            Err(cause @ CafleetError::InvalidStoredValue { .. }) => {
                Err(QueueLookupFailure::Identity(cause))
            }
            Err(_) => Err(QueueLookupFailure::Unavailable),
        }
    }

    fn resolve_queue_settlement(&mut self, conn: &mut Connection, deadline: Instant) -> Result<()> {
        let Some(settlement) = &self.pending_queue_settlement else {
            return Ok(());
        };
        match self.lookup_queue_receipt(conn, &settlement.prior.operation_key, deadline) {
            Err(QueueLookupFailure::Unavailable) => return Ok(()),
            Ok(Some(row)) if row == settlement.prior => {}
            Ok(Some(row)) if row == settlement.destination => {
                self.apply_queue_settlement(row);
            }
            Err(QueueLookupFailure::Identity(cause)) => {
                return Err(self.fence_queue_resolution(cause));
            }
            Ok(_) => {
                return Err(self.fence_queue_resolution(error(
                    "deferred settlement lookup conflicts with the pinned transition",
                )));
            }
        }
        self.pending_queue_settlement = None;
        Ok(())
    }

    fn apply_queue_settlement(&mut self, settled: storage::InputOperation) {
        let id = settled.input_id;
        if let Some(retained) = self.operations.get_mut(&AttemptKey::Receipt(id)) {
            retained.operation = AttemptRecord::from(settled);
        }
        self.queue.retain(|queued| queued.receipt.input_id != id);
        if self
            .pending_queue_admission
            .as_ref()
            .is_some_and(|admission| {
                admission
                    .prior
                    .as_ref()
                    .is_some_and(|prior| prior.input_id == id)
            })
        {
            self.pending_queue_admission = None;
        }
    }

    fn finish_deferred(
        &mut self,
        observation: &ObservationController,
        operation: &storage::InputOperation,
    ) -> Result<()> {
        let stage = self
            .operations
            .get(&AttemptKey::Receipt(operation.input_id))
            .map_or(SubmissionStage::Unknown, |retained| retained.stage);
        Self::publish_result(observation, operation, stage)
    }

    fn retained_checkpoint(&self, attempt: AttemptKey) -> Result<InputCheckpoint> {
        let retained = self
            .operations
            .get(&attempt)
            .ok_or_else(|| error("retained input operation is absent"))?;
        Ok(InputCheckpoint {
            stage: retained.stage,
            written_bytes: retained.written_bytes,
            output_seq: retained.output_seq,
        })
    }

    fn checkpoint(
        &mut self,
        attempt: AttemptKey,
        #[cfg(test)] boundary: InputBoundary,

        deadline: Instant,
    ) -> Result<()> {
        let _checkpoint = self.retained_checkpoint(attempt)?;
        #[cfg(test)]
        let result = (|| -> Result<()> {
            #[cfg(test)]
            self.services
                .hooks
                .checkpoint(boundary, &_checkpoint, deadline)?;

            check_deadline(self.services.clock.now(), deadline)
        })();
        #[cfg(not(test))]
        let result = check_deadline(self.services.clock.now(), deadline);
        if result.is_err()
            && let Some(pending) = &mut self.pending
        {
            pending.phase = InputPhase::Blocked;
        }
        result
    }

    fn drain_requirement(&self) -> DrainRequirement {
        let pending = self.pending.as_ref();
        if pending.and_then(|p| p.permission()).is_some() {
            DrainRequirement::Observation
        } else if pending
            .and_then(|p| p.composer())
            .is_some_and(|composer| !composer.requires_empty_composer())
        {
            DrainRequirement::NoBlockingInteraction
        } else {
            DrainRequirement::EmptyComposer
        }
    }

    fn fresh_drain(
        &mut self,
        transport: &mut Transport,
        observation: &ObservationController,
        deadline: Instant,
    ) -> Result<Option<u64>> {
        let permission = self.pending.as_ref().and_then(|p| p.permission());
        if let Some(permission) = permission {
            self.validate_permission_binding(permission, observation)?;
        }
        let requirement = self.drain_requirement();
        let Some(proof) = transport.take_input_drain() else {
            return Ok(None);
        };
        if !Self::validate_taken_drain(transport, &proof, observation, requirement, deadline)? {
            self.note_observer_obstacle(observation);
            return Ok(None);
        }
        self.current_drain_seq(&proof, "input manual generation changed")
            .map(Some)
    }

    fn note_head_obstacle(&mut self, obstacle: &'static str) {
        let head = self.queue.front_mut().expect("queued head remains");
        head.obstacle = obstacle;
    }

    /// Records the zero-byte obstacle a started deferred attempt last met, which its expiry
    /// reports.
    fn note_deferred_obstacle(&mut self, obstacle: &'static str) {
        if let Some(deferred) = self
            .pending
            .as_mut()
            .and_then(|pending| pending.deferred_mut())
        {
            deferred.obstacle = obstacle;
        }
    }

    fn note_observer_obstacle(&mut self, observation: &ObservationController) {
        if matches!(
            ordinary_blocker(&observation.status()),
            Some(OrdinaryBlocker::ObserverUnavailable)
        ) {
            self.note_deferred_obstacle("observer_unavailable");
        }
    }

    /// Reports `false` when the observed state does not yet permit the drain's requirement.
    fn validate_taken_drain(
        transport: &Transport,
        proof: &DrainedInput,
        observation: &ObservationController,
        requirement: DrainRequirement,
        deadline: Instant,
    ) -> Result<bool> {
        match requirement {
            DrainRequirement::Observation => {
                transport.validate_permission(proof, deadline)?;
                Ok(true)
            }
            DrainRequirement::EmptyComposer => {
                transport.validate_input_drain(proof, deadline)?;
                Ok(Self::composer_eligible(observation))
            }
            DrainRequirement::NoBlockingInteraction => {
                transport.validate_observation_drain(proof, deadline)?;
                Ok(ordinary_blocker(&observation.status()).is_none())
            }
        }
    }

    fn current_drain_seq(&self, proof: &DrainedInput, message: &str) -> Result<u64> {
        ensure(
            proof.human_generation() == self.manual_generation && !self.manual_accounting_failed,
            message,
        )?;
        Ok(proof.output_seq())
    }

    fn validate_write_now(
        &self,
        conn: &mut Connection,
        operation: &PendingInput,
        deadline: Instant,
    ) -> Result<WriteValidation> {
        let effective = self.effective_deadline(conn, deadline)?;
        ensure(
            conn.is_autocommit(),
            "final input validation requires autocommit",
        )?;
        let result = with_database_budget(conn, Deadline::until(effective), |conn| {
            conn.busy_handler(Some(|_| false))?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            self.validate_live(&tx)?;
            let key = operation
                .attempt()
                .ok_or_else(|| error("input reservation is absent"))?;
            let retained = self
                .operations
                .get(&key)
                .ok_or_else(|| error("retained input reservation is absent"))?;
            let current = self.current_input(&tx, key)?;
            ensure(
                current == retained.operation && current.state() == storage::InputState::InProgress,
                "input reservation changed before write",
            )?;
            match (&current, &operation.delivery) {
                (AttemptRecord::Receipt(stored), PendingDelivery::Composer(composer)) => {
                    let request = &composer.request;
                    ensure(
                        stored.run_id == self.run.run_id
                            && stored.operation_key == request.operation_key
                            && stored.payload_digest == request.payload_digest
                            && stored.kind == request.kind,
                        "input reservation changed before write",
                    )?;
                }
                (AttemptRecord::PermissionAnswer, PendingDelivery::Permission(selection)) => {
                    self.validate_permission_association(&tx, selection)?;
                }
                _ => return Err(error("input reservation changed before write")),
            }
            check_deadline(self.services.clock.now(), effective)?;
            tx.rollback().map_err(crate::error::CafleetError::from)
        });
        match result {
            Ok(()) => {
                check_deadline(self.services.clock.now(), effective)?;
                Ok(WriteValidation::Ready)
            }
            Err(CafleetError::DatabaseBusy(_)) => {
                check_deadline(self.services.clock.now(), effective)?;
                Ok(WriteValidation::Contended)
            }
            Err(cause) => Err(cause),
        }
    }

    /// Holds the concrete pane-input lock for a composer write; `false` while another writer
    /// holds it, so the attempt writes nothing and retries.
    fn hold_composer_pane(&mut self) -> Result<bool> {
        let Some(composer) = self.pending.as_mut().and_then(|p| p.composer_mut()) else {
            return Ok(true);
        };
        if let Some(pane) = &composer.pane {
            pane.validate_binding(&self.database_url, &self.placement)?;
            return Ok(true);
        }
        composer.pane = PaneLock::try_acquire(&self.database_url, &self.placement)?;
        if composer.pane.is_none()
            && let Some(deferred) = composer.deferred.as_mut()
        {
            deferred.obstacle = "pane_input_busy";
        }
        Ok(composer.pane.is_some())
    }

    fn acquire_write_guard<'a>(
        &'a mut self,
        conn: &mut Connection,
        transport: &mut Transport,
        observation: &ObservationController,
        deadline: Instant,
    ) -> Result<Option<InputGuard<'a>>> {
        let result = (|| {
            if self
                .pending
                .as_ref()
                .is_none_or(|p| p.phase != InputPhase::Armed)
            {
                return Ok(None);
            }
            let effective = self.effective_deadline(conn, deadline)?;
            if !self.hold_composer_pane()? {
                return Ok(None);
            }
            let requirement = self.drain_requirement();
            let pending = self.pending.as_ref().expect("armed pending input");
            let Some(proof) = transport.take_input_drain() else {
                return Ok(None);
            };
            if let Some(permission) = &pending.permission() {
                self.validate_permission_binding(permission, observation)?;
            }
            if !Self::validate_taken_drain(transport, &proof, observation, requirement, effective)?
            {
                self.note_observer_obstacle(observation);
                return Ok(None);
            }
            if let Some(permission) = &pending.permission() {
                let retained = self
                    .operations
                    .get(
                        &pending
                            .attempt()
                            .ok_or_else(|| error("permission reservation absent"))?,
                    )
                    .ok_or_else(|| error("retained permission selection absent"))?;
                let RetainedSelection::Permission {
                    selection,
                    next_stage,
                } = &retained.selection
                else {
                    return Err(error("permission stage target changed"));
                };
                ensure(
                    Arc::ptr_eq(selection, permission),
                    "permission retained selection changed",
                )?;
                selected_answer_stage(&selection.plan, *next_stage)?;
                ensure(
                    selection.plan.capability().request_rule_id()
                        == selection.binding.observed.request_rule_id,
                    "permission stage rule or choice changed",
                )?;
            }
            let output_seq = self.current_drain_seq(&proof, "input manual generation changed")?;
            let id = pending
                .attempt()
                .ok_or_else(|| error("armed input has no reservation"))?;
            let retained = self
                .operations
                .get(&id)
                .ok_or_else(|| error("armed input reservation is absent"))?;
            ensure(
                retained.attempt_available && !retained.leased,
                "input attempt permit is consumed",
            )?;
            if self.validate_write_now(conn, pending, effective)? == WriteValidation::Contended {
                self.note_deferred_obstacle("storage_unavailable");
                return Ok(None);
            }
            check_deadline(self.services.clock.now(), effective)?;
            Ok(Some((id, proof, effective, output_seq)))
        })()?;
        let Some((id, proof, deadline, output_seq)) = result else {
            return Ok(None);
        };
        let retained = self
            .operations
            .get_mut(&id)
            .expect("validated input remains retained");
        retained.output_seq = output_seq;
        retained.attempt_available = false;
        retained.leased = true;
        Ok(Some(InputGuard {
            retained,
            proof: Some(proof),
            deferred: self
                .pending
                .as_ref()
                .expect("guarded input is pending")
                .deferred()
                .is_some(),
            deadline,
            permit: GuardPermit::Fresh,
            clock: self.services.clock.clone(),
            exclusion: std::marker::PhantomData,
        }))
    }

    pub(crate) fn advance(
        &mut self,
        conn: &mut Connection,
        transport: &mut Transport,
        _outer: &mut impl ByteInput,
        pty: &mut impl PtyIo,
        observation: &ObservationController,
        deadline: Instant,
    ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
        self.output_seq = transport.screen_seq();
        let context = self.input_context();
        let before = transport.human_generation();
        let before_pointer = transport.pointer_generation();
        let mut terminal_bookkeeping = false;
        let result = (|| {
            let immediate = self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.deferred().is_none());
            if !immediate && self.deferred_preflight(conn, observation)? {
                return Ok(None);
            }
            if immediate && self.finalization.is_none() && !self.queue.is_empty() {
                let reason = with_database_deadline(
                    conn,
                    self.services.clock.now() + DEFERRED_FINALIZATION,
                    |conn| self.deferred_target(conn),
                );
                match reason {
                    Ok(Some(reason)) => {
                        self.cancel_head(conn, observation, reason)?;
                    }
                    Ok(None) => {}
                    Err(cause) if cause.transient_storage() => {
                        self.note_head_obstacle("storage_unavailable")
                    }
                    Err(cause) => return Err(cause),
                }
            }
            if self.pending.is_none() {
                self.start_deferred(conn, observation, deadline)?;
                return Ok(None);
            }
            if let Some(reply) = self.immediate_preflight(conn, observation, deadline)? {
                return Ok(Some(reply));
            }
            if let Some(reply) = self.refresh_zero_delivery(conn, observation)? {
                return Ok(Some(InputControlReply::Submission(reply)));
            }
            if self.pending.is_none() {
                return Ok(None);
            }
            let deferred = self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.deferred().is_some());
            let deadline = if deferred {
                deadline.min(self.pending.as_ref().expect("pending input").deadline)
            } else {
                deadline
            };
            let pending = self
                .pending
                .as_ref()
                .expect("pending input survives preflight");
            if pending.phase == InputPhase::Verifying
                && let Some(until) = self.verification_deadline()
                && self.services.clock.now() >= until
            {
                terminal_bookkeeping = true;
                return self.stop_composer_stages(
                    conn,
                    self.reserved_attempt()?,
                    observation,
                    until,
                    ComposerStop {
                        cause: storage::StopCause::SubmitUnconfirmed,
                        complete_prefix: true,
                    },
                );
            }
            let effective = self.effective_deadline(conn, deadline)?;
            match pending.phase {
                InputPhase::Blocked | InputPhase::Suspended => Ok(None),
                InputPhase::Closing => {
                    self.write_close_stage(conn, transport, pty, observation, effective)
                }
                InputPhase::Verifying => {
                    self.verify_submit(conn, transport, observation, effective)
                }
                InputPhase::AwaitReservation => {
                    self.reserve_pending(conn, transport, observation, effective)
                }
                InputPhase::AwaitBeforeWrite => self.arm_pending(
                    conn,
                    (transport, observation),
                    effective,
                    &mut terminal_bookkeeping,
                ),
                InputPhase::Armed => self.write_pending_stage(
                    conn,
                    (transport, observation),
                    pty,
                    effective,
                    &mut terminal_bookkeeping,
                ),
            }
        })();
        let result = combine_manual_progress(
            result,
            self.account_manual(transport, before, before_pointer),
        );
        let source = match result {
            Ok(reply) => return Ok(reply),
            Err(source) => source,
        };
        let source = match self
            .pending
            .as_mut()
            .and_then(PendingInput::composer_mut)
            .and_then(|composer| composer.stop_failure.take())
        {
            Some(primary) => primary.with_diagnostic(source.message()),
            None => source,
        };
        if let Some(composer) = self.pending.as_mut().and_then(|p| p.composer_mut()) {
            composer.pane = None;
        }
        self.retire_failed_deferred(conn, observation);
        let source = if terminal_bookkeeping {
            source
        } else {
            let source = match self.answer_failure(source) {
                Ok(reply) => return Ok(Some(reply)),
                Err(source) => source,
            };
            self.record_immediate_write_failure(conn, observation, deadline, source)
        };
        Err(if self.pending.is_some() {
            self.failure(source)
        } else {
            context.failure(source)
        })
    }

    fn reserved_attempt(&self) -> Result<AttemptKey> {
        self.pending
            .as_ref()
            .and_then(|pending| pending.attempt())
            .ok_or_else(|| error("input writer has no reservation"))
    }

    fn refresh_zero_delivery(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
    ) -> Result<Option<SubmissionResult>> {
        let pending = self.pending.as_ref().expect("a pending input remains");
        let Some(composer) = pending.composer() else {
            return Ok(None);
        };
        if composer.started || pending.phase == InputPhase::Blocked {
            return Ok(None);
        }
        let deadline = pending.deadline;
        let id = pending.attempt();
        let deferred = composer.deferred.is_some();
        let choice = self.select_delivery(observation, composer.operation, &composer.literal)?;
        let selection = match choice {
            DeliveryChoice::Waiting | DeliveryChoice::NoFit(_) => {
                if matches!(
                    ordinary_blocker(&observation.status()),
                    Some(OrdinaryBlocker::ObserverUnavailable)
                ) {
                    return Ok(None);
                }
                let reason = match choice {
                    DeliveryChoice::Waiting => "composer_busy",
                    DeliveryChoice::NoFit(reason) => reason,
                    _ => unreachable!("held zero-byte delivery"),
                };
                if deferred {
                    let key = id.expect("a deferred delivery has a receipt");
                    self.pending
                        .as_mut()
                        .and_then(PendingInput::deferred_mut)
                        .expect("a deferred delivery has queued state")
                        .queued
                        .too_small = reason == "composer_too_small";
                    self.advance_zero_transition(
                        conn,
                        observation,
                        key,
                        DeferredChange::Requeue,
                        true,
                    )?;
                    return Ok(None);
                }
                return self
                    .requeue_immediate_zero(conn, deadline, reason)
                    .map(Some);
            }
            DeliveryChoice::PlainLimit(cause) => {
                let mut rejection = SubmissionResult::rejected_before_write(cause);
                if let Some(id) = id {
                    let retained = self
                        .operations
                        .get(&id)
                        .expect("a zero-byte input retains its receipt");
                    ensure(
                        retained.stage == SubmissionStage::ZeroBytes
                            && retained.written_bytes == 0
                            && !retained.leased,
                        "pre-write rejection requires its recorded writer exclusion",
                    )?;
                    if deferred {
                        self.cancel_active_zero(conn, observation, "plain_limit_exceeded")?;
                        return Ok(None);
                    }
                    let operation = with_database_deadline(conn, deadline, |conn| {
                        self.record_state(
                            conn,
                            id,
                            storage::InputState::InProgress,
                            storage::InputState::Ready,
                        )
                    })?;
                    let retained = self
                        .operations
                        .get_mut(&id)
                        .expect("a zero-byte input retains its receipt");
                    retained.operation = operation;
                    retained.attempt_available = false;
                    rejection.input_id = Some(id.receipt_id());
                    rejection.delivery = Some(retained.operation.receipt().delivery());
                }
                self.pending = None;
                return Ok(Some(rejection));
            }
            DeliveryChoice::Ready(selection) => selection,
        };
        let DeliverySelection {
            stages,
            require_visible_literal,
        } = selection;
        if let Some(id) = id {
            let retained = self
                .operations
                .get_mut(&id)
                .expect("zero-byte receipt remains");
            ensure(
                retained.stage == SubmissionStage::ZeroBytes
                    && retained.written_bytes == 0
                    && !retained.leased,
                "zero-byte selection requires its recorded writer exclusion",
            )?;
            retained.bytes = stages[0].clone();
            retained.selection = RetainedSelection::Composer {
                stages: stages.clone(),
                next_stage: 0,
                offset: 0,
                closing: false,
            };
        }
        let pending = self
            .pending
            .as_mut()
            .expect("zero-byte pending input remains");
        pending.bytes = stages[0].clone();
        let composer = pending.composer_mut().expect("zero-byte composer remains");
        composer.stages = stages;
        composer.require_visible_literal = require_visible_literal;
        Ok(None)
    }

    fn reserve_pending(
        &mut self,
        conn: &mut Connection,
        transport: &mut Transport,
        observation: &ObservationController,
        effective: Instant,
    ) -> Result<Option<InputControlReply>> {
        let Some(output_seq) = self.fresh_drain(transport, observation, effective)? else {
            return Ok(None);
        };
        let pending = self.pending.as_ref().expect("retained pending input");
        let (id, operation) = match &pending.delivery {
            PendingDelivery::Permission(selection) => {
                with_database_deadline(conn, effective, |conn| {
                    let tx = conn.transaction()?;
                    self.validate_live(&tx)?;
                    self.validate_permission_association(&tx, selection)?;
                    check_deadline(self.services.clock.now(), effective)?;
                    tx.commit().map_err(crate::error::CafleetError::from)
                })?;
                (AttemptKey::Answer, AttemptRecord::PermissionAnswer)
            }
            PendingDelivery::Composer(composer) => {
                let reservation = with_database_deadline(conn, effective, |conn| {
                    self.validate_live(conn)?;
                    storage::reserve_input_with_provenance(
                        conn,
                        &self.run.owner(),
                        &composer.request,
                        None,
                    )
                })?;
                match reservation {
                    storage::InputReservation::Inserted(operation) => (
                        AttemptKey::Receipt(operation.input_id),
                        AttemptRecord::from(operation),
                    ),
                    storage::InputReservation::Existing(operation) => {
                        let reply = InputControlReply::Submission(self.result(&operation));
                        self.pending = None;
                        return Ok(Some(reply));
                    }
                }
            }
        };
        ensure(
            operation.state() == storage::InputState::InProgress,
            "ordinary input reservation is not writable",
        )?;
        let pending = self.pending.as_ref().expect("reserved pending input");
        self.operations.insert(
            id,
            RetainedInput {
                operation,
                bytes: pending.bytes.clone(),
                selection: match &pending.delivery {
                    PendingDelivery::Permission(selection) => RetainedSelection::Permission {
                        selection: selection.clone(),
                        next_stage: 0,
                    },
                    PendingDelivery::Composer(composer) => RetainedSelection::Composer {
                        stages: composer.stages.clone(),
                        next_stage: 0,
                        offset: 0,
                        closing: false,
                    },
                },
                stage: SubmissionStage::ZeroBytes,
                written_bytes: 0,
                output_seq,
                attempt_available: false,
                leased: false,
            },
        );
        let pending = self.pending.as_mut().expect("reserved pending input");
        pending.reservation = PendingReservation::Installed(id);
        pending.phase = InputPhase::AwaitBeforeWrite;
        self.checkpoint(
            id,
            #[cfg(test)]
            InputBoundary::Reserved,
            effective,
        )?;
        Ok(None)
    }

    fn submit_inspection(
        &self,
        id: AttemptKey,
        transport: &Transport,
    ) -> Result<Option<(u64, ComposerInspection)>> {
        let Some(composer) = self.pending.as_ref().and_then(PendingInput::composer) else {
            return Ok(None);
        };
        let retained = self.operations.get(&id).expect("pending receipt remains");
        let RetainedSelection::Composer {
            stages, next_stage, ..
        } = &retained.selection
        else {
            return Err(error("ordinary writer selection changed"));
        };
        if *next_stage + 1 != stages.len() || *next_stage == 0 {
            return Ok(None);
        }
        let screen = transport.snapshot();
        let inspection =
            self.inspect_staged_composer(composer, &screen, ComposerPhase::PreSubmit)?;
        Ok(Some((screen.screen_seq, inspection)))
    }

    fn inspect_staged_composer(
        &self,
        composer: &ComposerDelivery,
        screen: &ScreenSnapshot,
        phase: ComposerPhase,
    ) -> Result<ComposerInspection> {
        let chunks = composer_stage_text(composer.operation, &composer.stages[0])?;
        let chunks = if chunks[0].is_empty() {
            &chunks[1..]
        } else {
            &chunks[..]
        };
        self.composer_reader.inspect_composer(
            screen,
            ComposerContext {
                source: ComposerSource::Member,
                phase,
                operation: composer.operation,
                fit_cols: screen.cols,
                expected: Some(ExpectedComposer {
                    chunks,
                    require_visible_literal: composer.require_visible_literal,
                }),
            },
        )
    }

    fn comparison_stop(inspection: &ComposerInspection) -> Option<storage::StopCause> {
        if inspection.guard != ComposerGuard::Clear {
            return Some(storage::StopCause::ComposerUnreadable);
        }
        match inspection.comparison {
            CompareOutcome::Complete => None,
            CompareOutcome::Partial => Some(storage::StopCause::ComposerClipped),
            CompareOutcome::TrailingNewline | CompareOutcome::Contradicts => {
                Some(storage::StopCause::LiteralMismatch)
            }
            CompareOutcome::Unreadable => Some(storage::StopCause::ComposerUnreadable),
        }
    }

    fn composer_mismatch(
        &mut self,
        id: AttemptKey,
        transport: &Transport,
    ) -> Result<Option<storage::StopCause>> {
        let Some((_, inspection)) = self.submit_inspection(id, transport)? else {
            return Ok(None);
        };
        self.pending
            .as_mut()
            .and_then(PendingInput::composer_mut)
            .expect("compared composer remains")
            .evidence = Some(ComposerEvidence::from(&inspection));
        Ok(Self::comparison_stop(&inspection))
    }

    /// A literal can render after the settle ends, so the composer is re-observed until the
    /// pre-submit window after the settle closes; the attempt deadline closes it earlier, and
    /// `arm_pending` then records the cause of the last comparison.
    fn pre_submit_window_open(&self) -> bool {
        self.pending
            .as_ref()
            .and_then(PendingInput::composer)
            .and_then(|composer| composer.settle_until)
            .is_some_and(|until| self.services.clock.now() < until + PRE_SUBMIT_WINDOW)
    }

    fn composer_interruption(
        &self,
        id: AttemptKey,
        observation: &ObservationController,
    ) -> Result<Option<storage::StopCause>> {
        let pending = self.pending.as_ref().expect("pending write remains");
        let Some(composer) = pending.composer() else {
            return Ok(None);
        };
        if !composer.started {
            return Ok(None);
        }
        let retained = self.operations.get(&id).expect("pending receipt remains");
        let RetainedSelection::Composer {
            stages, next_stage, ..
        } = &retained.selection
        else {
            return Err(error("ordinary writer selection changed"));
        };
        let status = observation.status();
        if let Some(OrdinaryBlocker::Interaction) = ordinary_blocker(&status) {
            return Ok(Some(interaction_cause(&status)));
        }
        if observation
            .composer_inspection()
            .is_some_and(|inspection| inspection.guard == ComposerGuard::Menu)
        {
            return Ok(Some(storage::StopCause::ComposerUnreadable));
        }
        let remaining = pending
            .deadline
            .saturating_duration_since(self.services.clock.now());
        if (retained.selection.writes_composer_literal() && remaining <= PASTE_CLOSE_RESERVE)
            || (*next_stage + 1 == stages.len()
                && remaining < POST_SUBMIT_VERIFICATION + STAGE_WRITE_MARGIN)
        {
            return Ok(Some(storage::StopCause::DeadlineExpired));
        }
        Ok(None)
    }

    fn arm_pending(
        &mut self,
        conn: &mut Connection,
        (transport, observation): (&mut Transport, &ObservationController),
        effective: Instant,
        terminal_bookkeeping: &mut bool,
    ) -> Result<Option<InputControlReply>> {
        let id = self.reserved_attempt()?;
        if let StageGateProgress::Waiting = self.advance_stage_gate(observation)? {
            return Ok(None);
        }
        if let Some(cause) = self.composer_interruption(id, observation)? {
            let cause = match cause {
                storage::StopCause::DeadlineExpired => {
                    self.composer_mismatch(id, transport)?.unwrap_or(cause)
                }
                cause => cause,
            };
            *terminal_bookkeeping = true;
            return self.interrupt_composer(conn, id, observation, effective, cause);
        }
        if self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .and_then(|composer| composer.settle_until)
            .is_some_and(|until| self.services.clock.now() < until)
        {
            return Ok(None);
        }
        let fresh = self.fresh_drain(transport, observation, effective)?;
        let mismatch = self.composer_mismatch(id, transport)?;
        if fresh.is_some()
            && let Some(composer) = self.pending.as_mut().and_then(PendingInput::composer_mut)
            && composer.written_stages + 1 == composer.stages.len()
            && let Some(deferred) = composer.deferred.as_mut()
        {
            deferred.comparison_obstacle = mismatch;
        }
        if let Some(cause) = mismatch {
            if self.pre_submit_window_open() {
                return Ok(None);
            }
            *terminal_bookkeeping = true;
            return self.interrupt_composer(conn, id, observation, effective, cause);
        }
        let Some(output_seq) = fresh else {
            return Ok(None);
        };
        let retained = self
            .operations
            .get_mut(&id)
            .expect("reserved input remains retained");
        retained.output_seq = output_seq;
        retained.attempt_available = true;
        self.pending.as_mut().expect("pending input").phase = InputPhase::Armed;
        self.checkpoint(
            id,
            #[cfg(test)]
            InputBoundary::BeforeWrite,
            effective,
        )?;
        Ok(None)
    }

    fn interrupt_composer(
        &mut self,
        conn: &mut Connection,
        id: AttemptKey,
        observation: &ObservationController,
        effective: Instant,
        cause: storage::StopCause,
    ) -> Result<Option<InputControlReply>> {
        let (mut stop, needs_close) = self.composer_stop(id, cause)?;
        if !stop.complete_prefix && cause.is_check_stop() {
            stop.cause = storage::StopCause::ShortWrite;
        }
        if needs_close {
            self.prepare_paste_close(id, stop)?;
            return Ok(None);
        }
        self.stop_composer_stages(conn, id, observation, effective, stop)
    }

    fn prepare_paste_close(&mut self, id: AttemptKey, stop: ComposerStop) -> Result<()> {
        let pending = self.pending.as_mut().expect("stopped composer remains");
        pending.composer_mut().expect("ordinary composer").stop = Some(stop);
        pending.bytes = Arc::from(PASTE_END);
        pending.phase = InputPhase::Closing;
        let retained = self.operations.get_mut(&id).expect("stopped input remains");
        let RetainedSelection::Composer { closing, .. } = &mut retained.selection else {
            return Err(error("paste cleanup requires ordinary input"));
        };
        *closing = true;
        retained.bytes = pending.bytes.clone();
        retained.attempt_available = false;
        Ok(())
    }

    fn finish_composer_stop(
        &mut self,
        conn: &mut Connection,
        id: AttemptKey,
        observation: &ObservationController,
        effective: Instant,
        stop: ComposerStop,
    ) -> Result<Option<InputControlReply>> {
        let failure = self
            .pending
            .as_mut()
            .and_then(PendingInput::composer_mut)
            .expect("stopped composer remains")
            .stop_failure
            .take();
        let settled = self.stop_composer_stages(conn, id, observation, effective, stop);
        match (failure, settled) {
            (Some(primary), Ok(_)) => Err(primary),
            (Some(primary), Err(bookkeeping)) => {
                Err(primary.with_diagnostic(bookkeeping.message()))
            }
            (None, result) => result,
        }
    }

    fn composer_stop(
        &self,
        id: AttemptKey,
        cause: storage::StopCause,
    ) -> Result<(ComposerStop, bool)> {
        let retained = self
            .operations
            .get(&id)
            .ok_or_else(|| error("stopped input is absent"))?;
        let composer = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .ok_or_else(|| error("stopped composer is absent"))?;
        let RetainedSelection::Composer {
            stages,
            next_stage,
            offset,
            ..
        } = &retained.selection
        else {
            return Err(error("ordinary stop requires a composer selection"));
        };
        let literal = &stages[0];
        let written = if *next_stage == 0 {
            *offset
        } else {
            literal.len()
        };
        let prefix = composer.operation.prefix().len();
        let bracketed = literal
            .get(prefix..)
            .is_some_and(|bytes| bytes.starts_with(PASTE_START));
        let complete_prefix = std::str::from_utf8(&literal[..written]).is_ok()
            && (!bracketed
                || written <= prefix
                || (written >= prefix + PASTE_START.len()
                    && written <= literal.len() - PASTE_END.len())
                || written == literal.len());
        let needs_close =
            bracketed && written >= prefix + PASTE_START.len() && written < literal.len();
        Ok((
            ComposerStop {
                cause,
                complete_prefix,
            },
            needs_close,
        ))
    }

    fn write_pending_stage(
        &mut self,
        conn: &mut Connection,
        (transport, observation): (&mut Transport, &ObservationController),
        pty: &mut impl PtyIo,
        effective: Instant,
        terminal_bookkeeping: &mut bool,
    ) -> Result<Option<InputControlReply>> {
        let id = self.reserved_attempt()?;
        if let Some(cause) = self.composer_interruption(id, observation)? {
            *terminal_bookkeeping = true;
            return self.interrupt_composer(conn, id, observation, effective, cause);
        }
        if !self.hold_composer_pane()? {
            return Ok(None);
        }
        let inspection = self.submit_inspection(id, transport)?;
        if let Some((_, inspection)) = &inspection {
            let pending = self.pending.as_mut().expect("armed composer remains");
            let composer = pending.composer_mut().expect("verified composer");
            composer.evidence = Some(ComposerEvidence::from(inspection));
            if let Some(cause) = Self::comparison_stop(inspection) {
                if let Some(deferred) = &mut composer.deferred {
                    deferred.comparison_obstacle = Some(cause);
                }
                pending.phase = InputPhase::AwaitBeforeWrite;
                return Ok(None);
            }
        }
        let pending = self.pending.as_ref().expect("armed pending input");
        let stage = pending.bytes.clone();
        let boundary = self.deferred_boundary();
        let retained = self
            .operations
            .get(&id)
            .expect("armed input remains retained");
        let literal_cutoff = (boundary.is_none() && retained.selection.writes_composer_literal())
            .then(|| pending.deadline - PASTE_CLOSE_RESERVE)
            .filter(|cutoff| *cutoff < effective);
        let write_deadline = boundary
            .map(|(until, _)| until)
            .or(literal_cutoff)
            .map_or(effective, |until| effective.min(until));
        let clock = self.services.clock.clone();
        let literal_cutoff_reached = || literal_cutoff.is_some_and(|cutoff| clock.now() >= cutoff);
        let mut guard = match self.acquire_write_guard(conn, transport, observation, write_deadline)
        {
            Ok(Some(guard)) => guard,
            Ok(None) => return Ok(None),
            Err(CafleetError::DeadlineExceeded)
                if boundary.is_some() || literal_cutoff_reached() =>
            {
                return Ok(None);
            }
            Err(cause) => return Err(cause),
        };
        let before_stage = guard.retained.stage;
        let before_count = guard.retained.written_bytes;
        let literal_stage = guard.writes_composer_literal();
        let bytes = guard.retained.selection.remaining(&stage)?;
        let write = transport.write_programmatic(pty, bytes, &mut guard, effective);
        let attempted = matches!(
            guard.permit,
            GuardPermit::IoPossible | GuardPermit::ResultRecorded
        );
        if matches!(write, Err(CafleetError::DeadlineExceeded))
            && (guard.deferred || (!attempted && literal_cutoff_reached()))
        {
            return Ok(None);
        }
        drop(guard);
        let wrote_at = self.services.clock.now();
        let effective = if boundary.is_some() {
            wrote_at + DEFERRED_FINALIZATION
        } else {
            effective
        };
        self.note_answer_written(id);
        let after = if attempted {
            self.checkpoint(
                id,
                #[cfg(test)]
                InputBoundary::AfterWrite,
                effective,
            )
        } else {
            Ok(())
        };
        let advanced = |count: usize| -> Result<u64> {
            before_count
                .checked_add(
                    u64::try_from(count).map_err(|_| error("native input count exceeds range"))?,
                )
                .ok_or_else(|| error("native input count exhausted"))
        };
        let write = combine_manual_progress(write, after).and_then(|outcome| {
            let point = self.retained_checkpoint(id)?;
            match &outcome {
                ProgrammaticWrite::Complete { bytes: count } => ensure(
                    *count == bytes.len()
                        && matches!(
                            point.stage,
                            SubmissionStage::Partial | SubmissionStage::Submitted
                        )
                        && point.written_bytes == advanced(*count)?,
                    "complete native result conflicts with retained evidence",
                )?,
                ProgrammaticWrite::Partial { bytes: count } => ensure(
                    *count > 0
                        && *count < bytes.len()
                        && point.stage == SubmissionStage::Partial
                        && point.written_bytes == advanced(*count)?,
                    "partial native result conflicts with retained evidence",
                )?,
                ProgrammaticWrite::Pending => ensure(
                    point.stage == before_stage && point.written_bytes == before_count,
                    "pending native result conflicts with retained evidence",
                )?,
            }
            Ok(outcome)
        });
        let point = self.retained_checkpoint(id)?;
        if point.written_bytes > 0
            && let Some(composer) = self.pending.as_mut().and_then(PendingInput::composer_mut)
        {
            composer.started = true;
        }
        if matches!(&write, Ok(ProgrammaticWrite::Partial { .. })) && literal_stage {
            let pending = self.pending.as_mut().expect("partial literal remains");
            pending.phase = InputPhase::AwaitBeforeWrite;
            return Ok(None);
        }
        if matches!(&write, Ok(ProgrammaticWrite::Complete { .. }))
            && self
                .operations
                .get(&id)
                .expect("actual stage remains retained")
                .stage
                == SubmissionStage::Partial
        {
            let next_bytes = self
                .operations
                .get(&id)
                .expect("next stage retained")
                .bytes
                .clone();
            let settle_until = self.services.clock.now() + self.submit_settle();
            let pending = self.pending.as_mut().expect("pending multistage response");
            if let Some(composer) = pending.composer_mut() {
                composer.written_stages += 1;
                composer.settle_until = Some(settle_until);
            }
            pending.bytes = next_bytes;
            pending.phase = InputPhase::AwaitBeforeWrite;
            return Ok(None);
        }
        if matches!(&write, Ok(ProgrammaticWrite::Complete { .. }))
            && point.stage == SubmissionStage::Submitted
            && let Some((output_seq, _)) = inspection
        {
            let verification = PostSubmitVerification {
                until: wrote_at + POST_SUBMIT_VERIFICATION,
                output_seq,
                episode_seq: observation.active_episode_seq(),
                bare: None,
                after: None,
            };
            let pending = self.pending.as_mut().expect("submitted input remains");
            pending
                .composer_mut()
                .expect("verified composer")
                .verification = Some(verification);
            pending.phase = InputPhase::Verifying;
            return Ok(None);
        }
        if matches!(&write, Ok(ProgrammaticWrite::Pending)) {
            self.pending
                .as_mut()
                .expect("pending zero-byte attempt")
                .phase = InputPhase::AwaitBeforeWrite;
            return Ok(None);
        }
        let stage = self
            .operations
            .get(&id)
            .expect("actual input outcome retained")
            .stage;
        let stop_cause = storage::StopCause::WriteFailed;
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.composer().is_some())
            && stage != SubmissionStage::ZeroBytes
            && (!matches!(&write, Ok(ProgrammaticWrite::Complete { .. }))
                || stage != SubmissionStage::Submitted)
        {
            *terminal_bookkeeping = true;
            let (mut stop, needs_close) = self.composer_stop(id, stop_cause)?;
            stop.complete_prefix = false;
            self.pending
                .as_mut()
                .and_then(PendingInput::composer_mut)
                .expect("failed composer remains")
                .stop_failure = write.err();
            if needs_close {
                self.prepare_paste_close(id, stop)?;
                return Ok(None);
            }
            return self.finish_composer_stop(conn, id, observation, effective, stop);
        }
        *terminal_bookkeeping = true;
        if let Some(selection) = self
            .pending
            .as_ref()
            .and_then(PendingInput::permission)
            .cloned()
        {
            return self.finish_answer(&selection, id, write, effective);
        }
        let persisted = with_database_deadline(conn, effective, |conn| {
            self.validate_live(conn)?;
            let next = match stage {
                SubmissionStage::Submitted => storage::InputState::Accepted,
                SubmissionStage::ZeroBytes => storage::InputState::Ready,
                SubmissionStage::Partial | SubmissionStage::Unknown => {
                    return self.record_uncertain(conn, id, stop_cause);
                }
            };
            self.record_state(conn, id, storage::InputState::InProgress, next)
        });
        if let Ok(operation) = &persisted {
            self.operations
                .get_mut(&id)
                .expect("input retained")
                .operation = operation.clone();
        }
        let completed = match (write, persisted) {
            (Ok(_), Ok(operation)) => Ok(operation),
            (Err(primary), Ok(_)) | (Ok(_), Err(primary)) => Err(primary),
            (Err(primary), Err(bookkeeping)) => Err(primary.with_diagnostic(bookkeeping.message())),
        };
        self.pending.as_mut().expect("completed input").phase = InputPhase::Blocked;
        let operation = completed?;
        self.checkpoint(
            id,
            #[cfg(test)]
            InputBoundary::TerminalState,
            effective,
        )?;
        let pending = self.pending.as_ref().expect("completed input retained");
        if pending.deferred().is_some() {
            self.finish_deferred(observation, operation.receipt())?;
            self.pending = None;
            return Ok(None);
        }
        let reply = InputControlReply::Submission(self.result(operation.receipt()));
        self.pending = None;
        Ok(Some(reply))
    }

    /// Records that the pending answer's episode accepts no further answer once a write may have
    /// sent one of its bytes.
    fn note_answer_written(&mut self, id: AttemptKey) {
        let (Some(selection), Some(retained)) = (
            self.pending.as_ref().and_then(PendingInput::permission),
            self.operations.get(&id),
        ) else {
            return;
        };
        if retained.stage != SubmissionStage::ZeroBytes || retained.written_bytes > 0 {
            self.answered_interactions
                .insert(selection.request.interaction_id);
        }
    }

    /// Why a written answer lost its authority: positive manual input or failed manual-input
    /// accounting since the answer was bound, then a positive short stage write, and otherwise a
    /// failed write.
    fn answer_stop_reason(
        &self,
        selection: &PermissionSelection,
        short_write: bool,
    ) -> &'static str {
        let binding = &selection.binding;
        if self.manual_accounting_failed
            || self.manual_generation != binding.manual_generation
            || self.pointer_generation != binding.pointer_generation
        {
            "manual_input"
        } else if short_write {
            storage::StopCause::ShortWrite.as_str()
        } else {
            storage::StopCause::WriteFailed.as_str()
        }
    }

    fn answer_reply(
        &self,
        selection: &PermissionSelection,
        id: AttemptKey,
        status: SubmissionStatus,
        reason: Option<&str>,
    ) -> Result<InputControlReply> {
        let point = self.retained_checkpoint(id)?;
        Ok(InputControlReply::PermissionResponse(
            self.permission_reply(
                &selection.request,
                SubmissionResult {
                    status,
                    input_id: None,
                    stage: point.stage,
                    output_seq: Some(point.output_seq),
                    reason: reason.map(str::to_owned),
                    delivery: None,
                },
            ),
        ))
    }

    fn end_answer(&mut self) {
        self.pending = None;
        self.operations.remove(&AttemptKey::Answer);
    }

    /// Replies to an answer whose stages ended: `accepted` once its final stage is completely
    /// written and `uncertain` after any other written byte. A failure before any byte stays an
    /// error and leaves the episode answerable.
    fn finish_answer(
        &mut self,
        selection: &PermissionSelection,
        id: AttemptKey,
        write: Result<ProgrammaticWrite>,
        effective: Instant,
    ) -> Result<Option<InputControlReply>> {
        self.pending.as_mut().expect("completed answer").phase = InputPhase::Blocked;
        let stage = self.retained_checkpoint(id)?.stage;
        let reply = match (write, stage) {
            (Ok(_), SubmissionStage::Submitted) => {
                self.answer_reply(selection, id, SubmissionStatus::Accepted, None)?
            }
            (Ok(_), SubmissionStage::ZeroBytes) => {
                unreachable!("a completed answer write records its written bytes")
            }
            (Err(cause), SubmissionStage::ZeroBytes) => return Err(cause),
            (write, _) => {
                let short_write = matches!(write, Ok(ProgrammaticWrite::Partial { .. }));
                if let Err(cause) = write {
                    self.log_answer_failure(selection, &cause);
                }
                let reason = self.answer_stop_reason(selection, short_write);
                self.answer_reply(selection, id, SubmissionStatus::Uncertain, Some(reason))?
            }
        };
        self.checkpoint(
            id,
            #[cfg(test)]
            InputBoundary::TerminalState,
            effective,
        )?;
        self.end_answer();
        Ok(Some(reply))
    }

    fn log_answer_failure(&self, selection: &PermissionSelection, cause: &CafleetError) {
        self.record_diagnostic(
            storage::RunnerDiagnosticSource::PermissionAnswer,
            &format!(
                "permission answer for interaction {} is uncertain: {}",
                selection.request.interaction_id,
                cause.message()
            ),
        );
    }

    /// Turns a failure of the pending answer after a written byte into its `uncertain` reply; any
    /// other failure is returned unchanged.
    fn answer_failure(
        &mut self,
        source: CafleetError,
    ) -> std::result::Result<InputControlReply, CafleetError> {
        let Some(pending) = self.pending.as_mut() else {
            return Err(source);
        };
        let Some(selection) = pending.permission().cloned() else {
            return Err(source);
        };
        pending.phase = InputPhase::Blocked;
        let Some(id) = pending.attempt() else {
            return Err(source);
        };
        let retained = self
            .operations
            .get_mut(&id)
            .expect("pending answer record retained");
        assert!(!retained.leased, "failed attempt has released its guard");
        retained.attempt_available = false;
        if retained.stage == SubmissionStage::ZeroBytes && retained.written_bytes == 0 {
            return Err(source);
        }
        self.log_answer_failure(&selection, &source);
        let reason = self.answer_stop_reason(&selection, false);
        let reply = self
            .answer_reply(&selection, id, SubmissionStatus::Uncertain, Some(reason))
            .map_err(|bookkeeping| source.with_diagnostic(bookkeeping.message()))?;
        self.end_answer();
        Ok(reply)
    }

    /// The started deferred attempt's input and whether it may have written a child byte.
    fn active_deferred(&self) -> Option<(i64, SubmissionStage, bool)> {
        let pending = self.pending.as_ref()?;
        pending.deferred()?;
        let key = pending
            .attempt()
            .expect("a deferred attempt has its receipt");
        let stage = self
            .operations
            .get(&key)
            .expect("a deferred attempt retains its receipt")
            .stage;
        let written = pending
            .composer()
            .as_ref()
            .is_some_and(|composer| composer.written_stages > 0);
        Some((
            key.receipt_id(),
            stage,
            stage != SubmissionStage::ZeroBytes || written,
        ))
    }

    /// Records a still-`in_progress` deferred receipt as uncertain after a possible write and
    /// returns the receipt as stored.
    fn record_deferred_uncertain(
        &mut self,
        conn: &mut Connection,
        id: i64,
        cause: storage::StopCause,
        deadline: Instant,
    ) -> Result<storage::InputOperation> {
        let current = with_database_deadline(conn, deadline, |conn| storage::get_input(conn, id))?;
        let operation = if current.state == storage::InputState::InProgress {
            with_database_deadline(conn, deadline, |conn| {
                storage::record_input_uncertain(conn, &self.run.owner(), id, cause)
            })?
        } else {
            current
        };
        let retained = self
            .operations
            .get_mut(&AttemptKey::Receipt(id))
            .expect("a deferred attempt retains its receipt");
        retained.operation = AttemptRecord::from(operation.clone());
        retained.attempt_available = false;
        Ok(operation)
    }

    /// Ends a deferred attempt that failed after a possible write: its receipt becomes uncertain,
    /// its result is published once and the queue waits for reconciliation. Without a durable
    /// uncertain receipt, recovery publishes the result instead.
    fn retire_failed_deferred(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
    ) {
        let Some((id, stage, written)) = self.active_deferred() else {
            return;
        };
        if !written {
            return;
        }
        self.pending = None;
        match self.record_deferred_uncertain(
            conn,
            id,
            storage::StopCause::WriteFailed,
            self.services.clock.now() + DEFERRED_FINALIZATION,
        ) {
            Ok(operation) if operation.state == storage::InputState::Uncertain => {
                if let Err(cause) = Self::publish_result(observation, &operation, stage) {
                    self.record_pending_recovery(id, &cause);
                }
            }
            Ok(operation) => {
                if let Err(cause) = self.finish_deferred(observation, &operation) {
                    self.record_pending_recovery(id, &cause);
                }
            }
            Err(cause) => {
                self.input_fenced = true;
                self.deferred_failed = true;
                self.record_pending_recovery(id, &cause);
            }
        }
    }

    pub(super) fn deferred_transport_failed(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
    ) {
        self.retire_failed_deferred(conn, observation);
        self.input_fenced = true;
        self.deferred_failed = true;
    }

    fn stop_composer_stages(
        &mut self,
        conn: &mut Connection,
        id: AttemptKey,
        observation: &ObservationController,
        effective: Instant,
        stop: ComposerStop,
    ) -> Result<Option<InputControlReply>> {
        let pending = self.pending.as_mut().expect("stopped composer remains");
        pending.phase = InputPhase::Blocked;
        let deferred = pending
            .composer()
            .expect("ordinary composer")
            .deferred
            .is_some();
        let bookkeeping = if effective > self.services.clock.now() {
            effective
        } else {
            self.services.clock.now() + DEFERRED_FINALIZATION
        };
        let result = with_database_deadline(conn, bookkeeping, |conn| {
            self.validate_live_run(conn)?;
            self.record_uncertain(conn, id, stop.cause)
        });
        if deferred && let Err(cause) = &result {
            self.pending = None;
            self.input_fenced = true;
            self.deferred_failed = true;
            self.record_pending_recovery(id.receipt_id(), cause);
        }
        let operation = result?;
        let retained = self
            .operations
            .get_mut(&id)
            .expect("stopped receipt remains");
        retained.operation = operation.clone();
        retained.attempt_available = false;
        let stage = retained.stage;
        self.checkpoint(
            id,
            #[cfg(test)]
            InputBoundary::TerminalState,
            bookkeeping,
        )?;
        Self::publish_result(observation, operation.receipt(), stage)?;
        self.record_composer_stop(id, stop.cause)?;
        let reply = self.result(operation.receipt());
        self.pending = None;
        Ok((!deferred).then_some(InputControlReply::Submission(reply)))
    }

    fn write_close_stage(
        &mut self,
        conn: &mut Connection,
        transport: &mut Transport,
        pty: &mut impl PtyIo,
        observation: &ObservationController,
        effective: Instant,
    ) -> Result<Option<InputControlReply>> {
        let id = self.reserved_attempt()?;
        if !self.hold_composer_pane()? {
            return Ok(None);
        }
        with_database_deadline(conn, effective, |conn| {
            self.validate_live_run(conn)?;
            self.lock.validate(conn, &self.run.owner())?;
            let retained = self.operations.get(&id).expect("closing input remains");
            ensure(
                self.current_input(conn, id)? == retained.operation,
                "paste cleanup receipt changed",
            )
        })?;
        let retained = self.operations.get_mut(&id).expect("closing input remains");
        ensure(
            !retained.leased,
            "paste cleanup requires exclusive input authority",
        )?;
        retained.leased = true;
        let deferred = self
            .pending
            .as_ref()
            .expect("closing input remains")
            .deferred()
            .is_some();
        let mut guard = InputGuard {
            deferred,
            retained,
            proof: None,
            deadline: effective,
            permit: GuardPermit::Fresh,
            clock: self.services.clock.clone(),
            exclusion: std::marker::PhantomData,
        };
        let written = transport.write_programmatic(pty, PASTE_END, &mut guard, effective);
        drop(guard);
        let effective = if deferred {
            self.services.clock.now() + DEFERRED_FINALIZATION
        } else {
            effective
        };
        let after = self.checkpoint(
            id,
            #[cfg(test)]
            InputBoundary::AfterWrite,
            effective,
        );
        let written = combine_manual_progress(written, after);
        if matches!(written, Ok(ProgrammaticWrite::Pending)) {
            return Ok(None);
        }
        let mut stop = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .and_then(|composer| composer.stop)
            .expect("closing input has its stopped outcome");
        if !matches!(written, Ok(ProgrammaticWrite::Complete { .. })) {
            stop.cause = storage::StopCause::WriteFailed;
            stop.complete_prefix = false;
        }
        if let Err(cause) = written {
            let failure = &mut self
                .pending
                .as_mut()
                .and_then(PendingInput::composer_mut)
                .expect("closing composer remains")
                .stop_failure;
            *failure = Some(match failure.take() {
                Some(primary) => primary.with_diagnostic(cause.message()),
                None => cause,
            });
        } else if !matches!(written, Ok(ProgrammaticWrite::Complete { .. })) {
            let failure = &mut self
                .pending
                .as_mut()
                .and_then(PendingInput::composer_mut)
                .expect("closing composer remains")
                .stop_failure;
            if let Some(primary) = failure.take() {
                *failure = Some(
                    primary.with_diagnostic("paste closing marker was not completely written"),
                );
            }
        }
        self.finish_composer_stop(conn, id, observation, effective, stop)
    }

    fn verify_submit(
        &mut self,
        conn: &mut Connection,
        transport: &mut Transport,
        observation: &ObservationController,
        effective: Instant,
    ) -> Result<Option<InputControlReply>> {
        let id = self.reserved_attempt()?;
        let composer = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .expect("verified composer remains");
        let verification = composer
            .verification
            .as_ref()
            .expect("active verification is required");
        let verify_by = verification.until.min(effective);
        let mut confirmed = false;
        let mut bare = verification
            .bare
            .as_ref()
            .map(|(clear, since)| (clear.clone(), *since));
        let mut after = verification.after;
        if self.services.clock.now() < verify_by
            && let Some(proof) = transport.take_input_drain()
        {
            transport.validate_ordinary(&proof, effective)?;
            if proof.observes_child_output_after(verification.output_seq) {
                let screen = transport.snapshot();
                let inspection =
                    self.inspect_staged_composer(composer, &screen, ComposerPhase::Verify)?;
                let evidence = ComposerEvidence::from(&inspection);
                if evidence.relation == "literal_with_trailing_newline"
                    || after.is_none_or(|prior| prior.relation != "literal_with_trailing_newline")
                {
                    after = Some(evidence);
                }
                let now = self.services.clock.now();
                let status = observation.status();
                let retained = status.retained_draft
                    || inspection.occupancy == ComposerOccupancy::Draft
                    || matches!(
                        inspection.comparison,
                        CompareOutcome::Complete
                            | CompareOutcome::TrailingNewline
                            | CompareOutcome::Partial
                    );
                let editor = inspection.editor.as_ref().filter(|editor| {
                    editor.mode == ComposerMode::Chat && !editor.clipped && !editor.scrolled
                });
                let suggestion = inspection.occupancy == ComposerOccupancy::Suggestion;
                let empty = inspection.occupancy == ComposerOccupancy::Empty;
                let block = ordinary_blocker(&status);
                let new_interaction = matches!(block, Some(OrdinaryBlocker::Interaction))
                    && observation.active_episode_seq().is_some_and(|episode| {
                        verification
                            .episode_seq
                            .is_none_or(|before| episode > before)
                    })
                    && status.eligibility != InputEligibility::Hold(GateReason::Candidate)
                    && inspection.guard == ComposerGuard::Interaction
                    && editor.is_some_and(|editor| {
                        inspection.observation.matched_region.is_some_and(|region| {
                            region.bottom <= editor.editable.top
                                || editor.editable.bottom <= region.top
                        })
                    });
                let bare_clear = inspection.structural_bare_clear();
                if !retained
                    && Self::composer_eligible(observation)
                    && inspection
                        .notification()
                        .is_some_and(|editor| editor.complete && editor.text.is_empty())
                {
                    transport.explicit_literal_blocks_preview(true, Some(&proof));
                }
                if !retained
                    && now < verify_by
                    && let Some(editor) = editor
                {
                    confirmed = (new_interaction && (empty || suggestion))
                        || (block.is_none()
                            && inspection.guard == ComposerGuard::Clear
                            && suggestion
                            && Self::composer_eligible(observation));
                    if !confirmed && bare_clear && empty && Self::composer_eligible(observation) {
                        let now_clear = BareClear {
                            resize_seq: proof.resize_seq(),
                            observation_gaps: observation.gap_count(),
                            rows: screen.rows,
                            cols: screen.cols,
                            painted_cols: screen.painted_cols,
                            layout: editor.layout,
                            editable: editor.editable,
                        };
                        if let Some((prior, since)) = &bare
                            && *prior == now_clear
                        {
                            confirmed = now.duration_since(*since) >= BARE_CLEAR_CONFIRMATION;
                        } else {
                            bare = Some((now_clear, now));
                        }
                    } else {
                        bare = None;
                    }
                } else {
                    bare = None;
                }
            } else {
                bare = None;
            }
        }
        let verification = self
            .pending
            .as_mut()
            .and_then(PendingInput::composer_mut)
            .and_then(|composer| composer.verification.as_mut())
            .expect("active verification remains");
        verification.after = after;
        verification.bare = bare;
        let operation = if confirmed && self.services.clock.now() < verify_by {
            match with_database_budget(conn, Deadline::until(verify_by), |conn| {
                self.validate_live(conn)?;
                check_deadline(self.services.clock.now(), verify_by)?;
                self.record_state(
                    conn,
                    id,
                    storage::InputState::InProgress,
                    storage::InputState::Accepted,
                )
            }) {
                Ok(operation) => Some(operation),
                Err(CafleetError::DatabaseBusy(_) | CafleetError::DeadlineExceeded) => None,
                Err(cause) => return Err(cause),
            }
        } else {
            None
        };
        if let Some(operation) = operation {
            self.operations
                .get_mut(&id)
                .expect("verified input remains")
                .operation = operation.clone();
            let deferred = self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.deferred().is_some());
            if deferred {
                self.finish_deferred(observation, operation.receipt())?;
                self.pending = None;
                return Ok(None);
            }
            let reply = self.result(operation.receipt());
            self.pending = None;
            return Ok(Some(InputControlReply::Submission(reply)));
        }
        if self.services.clock.now() >= verify_by {
            let stop = ComposerStop {
                cause: storage::StopCause::SubmitUnconfirmed,
                complete_prefix: true,
            };
            return self.stop_composer_stages(conn, id, observation, effective, stop);
        }
        Ok(None)
    }

    /// Ends the in-flight immediate attempt whose completion failed before the runner replies: a
    /// written answer replies `uncertain`, a written prompt or exec records
    /// `uncertain/write_failed`, and every other failure returns to the client.
    pub(crate) fn pending_attempt_failed(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        failure: InputFailure,
    ) -> std::result::Result<InputControlReply, InputFailure> {
        let InputFailure { source, context } = failure;
        if matches!(source, CafleetError::DeadlineExceeded)
            && let Some(until) = self.verification_deadline()
            && self.services.clock.now() >= until
        {
            let finalized = self.reserved_attempt().and_then(|id| {
                self.stop_composer_stages(
                    conn,
                    id,
                    observation,
                    until,
                    ComposerStop {
                        cause: storage::StopCause::SubmitUnconfirmed,
                        complete_prefix: true,
                    },
                )
            });
            return finalized
                .map(|reply| reply.expect("immediate verification returns its reply"))
                .map_err(|source| InputFailure { source, context });
        }
        let source = match self.answer_failure(source) {
            Ok(reply) => return Ok(reply),
            Err(source) => source,
        };
        let source = self.record_immediate_write_failure(
            conn,
            observation,
            self.services.clock.now(),
            source,
        );
        Err(InputFailure { source, context })
    }

    fn record_immediate_write_failure(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        deadline: Instant,
        source: CafleetError,
    ) -> CafleetError {
        let Some(pending) = self.pending.as_mut() else {
            return source;
        };
        let Some(composer) = pending.composer() else {
            return source;
        };
        if composer.deferred.is_some() {
            return source;
        }
        let written_stages = composer.written_stages;
        let Some(id) = pending.attempt() else {
            return source;
        };
        let retained = self
            .operations
            .get(&id)
            .expect("pending composer receipt retained");
        let written = retained.stage != SubmissionStage::ZeroBytes
            || retained.written_bytes > 0
            || written_stages > 0;
        if !written || retained.operation.state() != storage::InputState::InProgress {
            return source;
        }
        pending.phase = InputPhase::Blocked;
        let stage = retained.stage;
        let bookkeeping = match self.effective_deadline(conn, deadline) {
            Ok(effective) if effective > self.services.clock.now() => effective,
            _ => self.services.clock.now() + DEFERRED_FINALIZATION,
        };
        let persisted = with_database_deadline(conn, bookkeeping, |conn| {
            self.validate_live_run(conn)?;
            self.record_uncertain(conn, id, storage::StopCause::WriteFailed)
        });
        let retained = self
            .operations
            .get_mut(&id)
            .expect("pending composer receipt retained");
        retained.attempt_available = false;
        match persisted {
            Ok(operation) => {
                retained.operation = operation;
                match Self::publish_result(observation, retained.operation.receipt(), stage) {
                    Ok(()) => source,
                    Err(publication) => source.with_diagnostic(publication.message()),
                }
            }
            Err(bookkeeping) => source.with_diagnostic(bookkeeping.message()),
        }
    }

    /// Retires the pending immediate attempt; a started deferred attempt stays for `fence`,
    /// which settles it by its written bytes.
    pub(super) fn finish_pending_attempt(&mut self) {
        if self.active_deferred().is_some() {
            return;
        }
        if let Some(id) = self.pending.as_ref().and_then(PendingInput::attempt) {
            let retained = self
                .operations
                .get_mut(&id)
                .expect("pending input reservation remains retained");
            assert!(
                !retained.leased,
                "completed input has no active guard lease"
            );
            retained.attempt_available = false;
        }
        self.operations.remove(&AttemptKey::Answer);
        self.pending = None;
    }

    pub(crate) fn new(
        conn: &mut Connection,
        run: &RunRecord,
        lock: Arc<RunLock>,
        services: InputServices,
        deadline: Instant,
    ) -> Result<Self> {
        let run = with_database_deadline(conn, deadline, |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let current = storage::validate_owner(&tx, &run.owner())?;
            ensure(
                stable_run_identity(&current) == stable_run_identity(run),
                "input coordinator run identity changed",
            )?;
            ensure(
                current.owner_kind == OwnerKind::Runner && current.status == RunStatus::Running,
                "input coordinator requires a running runner owner",
            )?;
            let process = ProcessIdentity::current()?;
            ensure(
                current.owner_pid == process.pid
                    && current.owner_start_identity == process.start_identity
                    && current.runner_pid == Some(process.pid)
                    && current.runner_start_identity.as_deref()
                        == Some(process.start_identity.as_str()),
                "input coordinator runner generation mismatch",
            )?;
            lock.validate(&tx, &current.owner())?;
            check_deadline(services.clock.now(), deadline)?;
            tx.commit()?;
            Ok(current)
        })?;
        let database_url = format!(
            "sqlite:///{}",
            conn.path()
                .ok_or_else(|| error("input coordinator database has no file path"))?
        );
        let placement = with_database_deadline(conn, deadline, |conn| {
            let member = crate::broker::get_member(conn, run.member_id, run.fleet_id)?
                .ok_or_else(|| error("input coordinator member is absent"))?;
            ensure(
                member.kind == MemberKind::Member,
                "input coordinator requires an ordinary member",
            )?;
            Ok(member.placement)
        })?;
        let backend = coding_agent(&run.backend).ok_or_else(|| error("unknown input backend"))?;
        let composer_reader = crate::coding_agent::Detector::new(backend, None);
        #[cfg(test)]
        let composer_reader = if let Some(behavior) = &services.behavior {
            composer_reader.with_test_behavior(behavior.clone())
        } else {
            composer_reader
        };
        Ok(Self {
            composer_reader,
            placement,
            operations: BTreeMap::new(),
            answered_interactions: BTreeSet::new(),
            pending: None,

            marker: super::marker::SubmissionController::new(),
            delivery: DeliveryController::default(),

            run,
            backend,
            lock,
            services,
            manual_generation: 0,
            pointer_generation: 0,
            manual_accounting_failed: false,
            current_request: None,
            input_fenced: false,
            observation_blocker: None,
            database_url,
            queue: std::collections::VecDeque::new(),
            pending_queue_admission: None,
            pending_queue_settlement: None,
            queue_resolution_failure: None,
            pending_reconciliation: None,
            finalization: None,
            deferred_failed: false,
            output_seq: 0,
            bracketed_paste: false,
            stall_bound: STALL_BOUND,

            blocked_wait: None,
            diagnostics: crate::runtime::diagnostics::RunnerDiagnostics::default(),
        })
    }
    /// Records input diagnostics into the runner's shared buffer, which the event writer flushes.
    pub(crate) fn share_diagnostics(
        &mut self,
        diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
    ) {
        self.diagnostics = diagnostics;
    }
    pub(crate) fn record_diagnostic(&self, source: storage::RunnerDiagnosticSource, message: &str) {
        self.diagnostics
            .record(source, message, &self.services.clock.wall_stamp());
    }
    fn record_pending_recovery(&self, input_id: i64, cause: &CafleetError) {
        self.record_diagnostic(
            storage::RunnerDiagnosticSource::InputResult,
            &format!(
                "input {input_id} result is pending recovery: {}",
                cause.message()
            ),
        );
    }

    pub(super) fn progress_with_manual<T>(
        &mut self,
        transport: &mut Transport,
        step: impl FnOnce(&mut Transport) -> Result<T>,
    ) -> std::result::Result<T, InputFailure> {
        let before = transport.human_generation();
        let before_pointer = transport.pointer_generation();
        let progress = step(transport);
        let accounting = self.account_manual(transport, before, before_pointer);
        combine_manual_progress(progress, accounting).map_err(|source| self.failure(source))
    }

    fn account_manual(
        &mut self,
        transport: &Transport,
        before: u64,
        before_pointer: u64,
    ) -> Result<()> {
        self.output_seq = transport.screen_seq();
        self.bracketed_paste = transport.bracketed_paste();
        self.marker.track(transport);
        self.observation_blocker = transport.drain_blocker().map(str::to_owned);
        let accounting = transport
            .human_generation()
            .checked_sub(before)
            .ok_or_else(|| error("manual input generation decreased"))
            .and_then(|count| {
                usize::try_from(count).map_err(|_| error("manual input delta exceeds count range"))
            })
            .and_then(|count| self.observe_manual(count));
        let pointer_accounting = transport
            .pointer_generation()
            .checked_sub(before_pointer)
            .ok_or_else(|| error("pointer input generation decreased"))
            .and_then(|count| {
                if count > 0 {
                    self.current_request = None;
                }
                self.pointer_generation = self
                    .pointer_generation
                    .checked_add(count)
                    .ok_or_else(|| error("pointer input generation exhausted"))?;
                Ok(())
            });
        let accounting = combine_manual_progress(accounting, pointer_accounting);
        if accounting.is_err() {
            self.manual_accounting_failed = true;
        }
        accounting
    }

    fn observe_manual(&mut self, count: usize) -> Result<()> {
        if count > 0 {
            self.current_request = None;
        }
        let next = u64::try_from(count)
            .map_err(|_| error("manual input count exceeds generation range"))
            .and_then(|count| {
                self.manual_generation
                    .checked_add(count)
                    .ok_or_else(|| error("manual input generation exhausted"))
            });
        match next {
            Ok(next) => {
                self.manual_generation = next;
                Ok(())
            }
            Err(cause) => {
                self.manual_accounting_failed = true;
                Err(cause)
            }
        }
    }
}

fn combine_manual_progress<T>(progress: Result<T>, accounting: Result<()>) -> Result<T> {
    match (progress, accounting) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(cause), Ok(())) | (Ok(_), Err(cause)) => Err(cause),
        (Err(primary), Err(accounting)) => Err(primary.with_diagnostic(accounting.message())),
    }
}

pub(crate) struct InputExpiration(u64);
impl InputExpiration {
    pub(crate) fn capture(deadline: Instant, clock: &dyn crate::time::Clock) -> Result<Self> {
        let sample = clock.monotonic_sample()?;
        sample.validate()?;
        let remaining = deadline
            .checked_duration_since(sample.after)
            .filter(|duration| !duration.is_zero())
            .ok_or(CafleetError::DeadlineExceeded)?;
        let remaining_ns = u64::try_from(remaining.as_nanos())
            .map_err(|_| error("input deadline duration exceeds monotonic nanoseconds"))?;
        let expiration = sample
            .monotonic_ns
            .checked_add(remaining_ns)
            .ok_or_else(|| error("input expiration overflows monotonic nanoseconds"))?;
        Ok(Self(expiration))
    }

    pub(crate) fn receive(
        &self,
        admitted_at: Instant,
        clock: &dyn crate::time::Clock,
    ) -> Result<Instant> {
        let sample = clock.monotonic_sample()?;
        sample.validate()?;
        let remaining_ns = self
            .0
            .checked_sub(sample.monotonic_ns)
            .filter(|remaining| *remaining > 0)
            .ok_or(CafleetError::DeadlineExceeded)?;
        let expiration = sample
            .before
            .checked_add(Duration::from_nanos(remaining_ns))
            .ok_or_else(|| error("input expiration exceeds the local clock range"))?;
        let admission = admitted_at
            .checked_add(Duration::from_secs(5))
            .ok_or_else(|| error("input admission exceeds the local clock range"))?;
        let deadline = expiration.min(admission);
        check_deadline(sample.after, deadline)?;
        Ok(deadline)
    }

    pub(crate) fn monotonic_ns(&self) -> u64 {
        self.0
    }
}

pub(super) fn receive_input_expiration(
    expires_at_mono_ns: u64,
    admitted_at: Instant,
    clock: &dyn crate::time::Clock,
) -> Result<Instant> {
    InputExpiration(expires_at_mono_ns).receive(admitted_at, clock)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_disarmed_partial_message_releases_queued_input_after_manual_submit() {
        use crate::broker::MessageStatus::Uncertain;
        use crate::runtime::service::test_support::scenario::{Paint, Runner, Step};
        use std::time::Duration;

        const BODY: &str = "partially typed notification";
        const PROMPT: &str = "explicit prompt after clearance";
        let mut runner = Runner::message_runner(Paint::Empty);
        runner.child.write_limit = Some(20);
        runner.child.write_stop_after = Some(20);
        runner.step(Step::Message(BODY));
        runner.run_for(Duration::from_secs(1));
        let literal = runner.message_line(BODY);
        let prefix = &literal.as_bytes()[..20];
        assert_eq!(runner.child.written, prefix);
        assert_eq!(runner.message_status(BODY), Uncertain);

        runner.child.write_limit = None;
        runner.child.write_stop_after = None;
        runner.step(Step::Prompt {
            key: "prompt:after-disarmed-message",
            literal: PROMPT,
        });
        runner.repaint(Paint::Empty);
        runner.run_for(Duration::from_secs(2));
        assert_eq!(runner.child.written, prefix);

        runner.set_paint(Paint::Whole);
        runner.step(Step::Type(b"\r"));
        runner.run_for(Duration::from_secs(3));
        assert_eq!(
            runner.child.written,
            [prefix, b"\r", PROMPT.as_bytes(), b"\r"].concat()
        );
        assert_eq!(runner.message_status(BODY), Uncertain);
    }

    #[test]
    fn staged_bracketed_message_submits_on_the_first_inspection_after_paste_mode_returns() {
        use crate::broker::MessageStatus::Sent;
        use crate::coding_agent::terminal::LiteralFraming;
        use crate::runtime::TerminalSize;
        use crate::runtime::service::test_support::scenario::{Paint, Runner, Step};
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::Duration;

        const BODY: &str = "preserve bracketed framing";
        let mut runner = Runner::synthetic_with(Rc::new(Cell::new(Paint::Whole)), |composer| {
            composer.prompt.framing = LiteralFraming::BracketedPaste;
        });
        runner
            .transport
            .resize(
                &mut runner.child,
                TerminalSize {
                    rows: 24,
                    cols: 160,
                },
            )
            .unwrap();
        runner.clear_synthetic_screen();
        runner.child.draw(b"\x1b[?2004h".to_vec());
        runner.settle();
        runner.step(Step::Message(BODY));
        for _ in 0..400 {
            runner.clock.advance(Duration::from_millis(5));
            runner.turn();
            if runner.message_status(BODY) == Sent {
                break;
            }
        }
        let literal = runner.message_line(BODY);
        let framed = format!("\x1b[200~{literal}\x1b[201~").into_bytes();
        assert_eq!(runner.child.written, framed);
        runner.child.draw(b"\x1b[?2004l".to_vec());
        runner.run_for(Duration::from_secs(2));
        assert_eq!(runner.child.written, framed);

        runner.child.draw(b"\x1b[?2004h".to_vec());
        runner.run_for(Duration::from_millis(100));
        assert_eq!(runner.child.written, [framed.as_slice(), b"\r"].concat());
        assert_eq!(runner.message_status(BODY), Sent);
    }

    mod ordinary_prompt {
        use crate::broker::runtime::{InputDisposition, InputKind, InputState, StopCause};
        use crate::coding_agent::geometry::ReservedRows;
        use crate::coding_agent::test_support::{
            ComposerCase, PermissionScenario, PlainLimitCase, SYNTHETIC_VERSION,
            synthetic_composer_echo,
        };
        use crate::runtime::input::*;
        use crate::runtime::service::test_support::input_service::{FORM, SYNTHETIC_EMPTY};
        use crate::runtime::service::test_support::scenario::{
            NativeScreen, Runner, Step, codex_composer_frame,
        };
        use crate::time::Clock;
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

        const TEXT: &str = "ordinary fixture λ";
        const DRAFT: &[u8] = b"\x1b[2J\x1b[23;1HSynthetic draft\r\nDraft end";
        const SECOND: Duration = Duration::from_secs(1);

        fn configured(change: impl FnOnce(&mut ComposerCase)) -> Runner {
            configured_with_clock_lead(crate::runtime::test_support::VIRTUAL_LEAD, change)
        }

        fn configured_with_clock_lead(
            clock_lead: Duration,
            change: impl FnOnce(&mut ComposerCase),
        ) -> Runner {
            let mut composer = ComposerCase::default();
            change(&mut composer);
            let behavior = BehaviorOverride {
                permission: Some(PermissionScenario::Inspection),
                composer: Some(composer),
            };
            let mut r = Runner::build(
                Some(behavior),
                NativeScreen {
                    backend: CodingAgent::Codex,
                    version: SYNTHETIC_VERSION.into(),
                    size: TerminalSize { rows: 24, cols: 80 },
                },
                SYNTHETIC_EMPTY.to_vec(),
                Some(Box::new(synthetic_composer_echo)),
                Some(SYNTHETIC_EMPTY.to_vec()),
                clock_lead,
            );
            r.settle();
            assert_eq!(r.eligibility(), InputEligibility::ComposerEmpty);
            r
        }

        fn runner() -> Runner {
            configured(|_| {})
        }

        fn drain(r: &mut Runner) {
            let clock = r.clock.as_ref();
            for _ in 0..256 {
                r.await_writer();
                r.controller
                    .poll(&r.transport.snapshot(), &r.writer, clock)
                    .unwrap();
                let drained = r
                    .coordinator
                    .progress_with_manual(&mut r.transport, |transport| {
                        transport.quiesce_for_input(
                            &mut r.human,
                            &mut r.child,
                            &mut r.display,
                            &mut r.controller.observer(&r.writer, clock),
                            clock.now() + SECOND,
                        )
                    })
                    .unwrap();
                if drained == InputDrain::Quiescent {
                    return;
                }
                clock.sleep(Duration::from_millis(1));
            }
            panic!("input did not quiesce");
        }

        fn until(r: &mut Runner, done: impl Fn(&Runner) -> bool) {
            for _ in 0..512 {
                if done(r) {
                    return;
                }
                r.turn();
                r.clock.advance(Duration::from_millis(10));
            }
            panic!("input did not progress, child bytes {:?}", r.child.written);
        }

        fn reply(r: &mut Runner) -> SubmissionResult {
            until(r, |r| !r.replies.is_empty());
            let InputControlReply::Submission(reply) = r.replies.pop().unwrap().unwrap() else {
                panic!("expected a submission result");
            };
            reply
        }

        fn prompt(key: &str, literal: &str) -> SubmitInput {
            SubmitInput {
                operation_key: key.into(),
                input_kind: InputKind::Prompt,
                literal: literal.into(),
            }
        }

        fn start(r: &mut Runner) {
            r.submit(InputControlOperation::SubmitPrompt(prompt(
                "prompt:test",
                TEXT,
            )));
            assert!(r.replies.is_empty());
        }

        fn row(r: &Runner, id: i64) -> storage::InputOperation {
            storage::get_input(&r.fixture.conn, id).unwrap()
        }

        fn pending_id(r: &Runner) -> i64 {
            r.coordinator
                .pending
                .as_ref()
                .unwrap()
                .receipt_id()
                .unwrap()
        }

        fn armed(r: &Runner) -> bool {
            r.coordinator
                .pending
                .as_ref()
                .is_some_and(|p| p.phase == InputPhase::Armed)
        }

        fn uncertain(r: &mut Runner, cause: StopCause, stage: SubmissionStage) {
            let result = reply(r);
            assert_eq!(result.status, SubmissionStatus::Uncertain, "{cause:?}");
            assert_eq!(result.stage, stage, "{cause:?}");
            let stored = row(r, result.input_id.unwrap());
            assert_eq!(stored.state, InputState::Uncertain, "{cause:?}");
            assert_eq!(stored.stop_cause, Some(cause));
        }

        fn independent(r: &Runner) -> Connection {
            crate::db::connect(&r.coordinator.database_url).unwrap()
        }

        #[test]
        fn an_uncommitted_first_request_leaves_its_key_available_to_a_changed_prompt() {
            const KEY: &str = "prompt:unbound";
            const REPLACEMENT: &str = "changed prompt";
            let cases = [
                ("observer hold", true, false),
                ("rolled back immediate insert", false, false),
                ("rolled back deferred insert", false, true),
            ];
            for (name, held, deferred) in cases {
                let mut r = runner();
                if deferred {
                    form(&mut r, true);
                }
                if held {
                    r.controller
                        .observer_failed(
                            crate::runtime::observation::ObservationFailure::Detector,
                            r.clock.as_ref(),
                        )
                        .unwrap();
                } else {
                    r.fixture.conn.execute_batch(
                        "CREATE TRIGGER veto_first_insert AFTER INSERT ON member_input_operations
                         BEGIN SELECT RAISE(ABORT, 'first insertion rolled back'); END",
                    ).unwrap();
                }
                r.submit(InputControlOperation::SubmitPrompt(prompt(KEY, TEXT)));
                if held {
                    let result = reply(&mut r);
                    assert_eq!(result.status, SubmissionStatus::Held, "{name}");
                    assert_eq!(result.stage, SubmissionStage::ZeroBytes, "{name}");
                    assert_eq!(result.input_id, None, "{name}");
                } else {
                    until(&mut r, |r| !r.replies.is_empty());
                    let Err(error) = r.replies.pop().unwrap() else {
                        panic!("the insertion trigger aborted the first request");
                    };
                    assert!(error.message().contains("first insertion rolled back"));
                    r.fixture
                        .conn
                        .execute_batch("DROP TRIGGER veto_first_insert")
                        .unwrap();
                }
                assert_eq!(
                    storage::find_input(&r.fixture.conn, r.fixture.run.run_id, KEY).unwrap(),
                    None,
                    "{name}"
                );
                assert!(r.child.written.is_empty(), "{name}");
                if !deferred {
                    r.clear_synthetic_screen();
                }
                r.settle();
                assert_eq!(
                    storage::find_input(&r.fixture.conn, r.fixture.run.run_id, KEY).unwrap(),
                    None,
                    "{name}"
                );
                assert!(r.child.written.is_empty(), "{name}");
                let request = prompt(KEY, REPLACEMENT);
                let digest = storage::input_payload_digest(r.fixture.run.run_id, &request);
                r.submit(InputControlOperation::SubmitPrompt(request));
                let result = reply(&mut r);
                let id = result.input_id.unwrap();
                if deferred {
                    assert_eq!(result.status, SubmissionStatus::Queued, "{name}");
                    assert_eq!(row(&r, id).state, InputState::Ready, "{name}");
                    r.clear_synthetic_screen();
                    until(&mut r, |r| row(r, id).state == InputState::Accepted);
                } else {
                    assert_eq!(result.status, SubmissionStatus::Accepted, "{name}");
                }
                let stored = row(&r, id);
                assert_eq!(stored.payload_digest, digest, "{name}");
                assert_eq!(stored.state, InputState::Accepted, "{name}");
                assert_eq!(
                    r.child.written,
                    format!("{REPLACEMENT}\r").as_bytes(),
                    "{name}"
                );
            }
        }

        #[test]
        fn a_competing_reservation_returns_the_original_receipt_without_write_authority() {
            let mut r = runner();
            start(&mut r);
            let input = prompt("prompt:test", TEXT);
            let mut other = independent(&r);
            let original = storage::test_support::reserve_input(
                &mut other,
                &r.fixture.run.owner(),
                &storage::NewInput {
                    payload_digest: storage::input_payload_digest(r.fixture.run.run_id, &input),
                    operation_key: input.operation_key,
                    kind: input.input_kind,
                },
            )
            .unwrap();
            let result = reply(&mut r);
            assert_eq!(result.input_id, Some(original.input_id));
            assert_eq!(result.status, SubmissionStatus::Uncertain);
            assert_eq!(result.stage, SubmissionStage::Unknown);
            r.submit(InputControlOperation::SubmitPrompt(prompt(
                "prompt:test",
                "changed prompt",
            )));
            let Err(error) = r.replies.pop().unwrap() else {
                panic!("the existing reservation binds the original prompt");
            };
            assert!(
                error
                    .message()
                    .contains("conflicting input operation key reuse")
            );
            assert_eq!(row(&r, original.input_id), original);
            assert!(r.child.written.is_empty());
        }

        fn reserved() -> Runner {
            let mut r = runner();
            start(&mut r);
            until(&mut r, armed);
            drain(&mut r);
            assert!(r.child.written.is_empty());
            r
        }

        #[test]
        fn a_guard_consumes_the_selected_stage_once_and_only_possible_io_projects_unknown() {
            for (case, expected) in [
                ("wrong bytes", SubmissionStage::ZeroBytes),
                ("before I/O", SubmissionStage::ZeroBytes),
                ("possible I/O", SubmissionStage::Unknown),
            ] {
                let mut r = reserved();
                let id = pending_id(&r);
                let before = row(&r, id);
                let deadline = r.clock.now() + SECOND;
                let mut guard = r
                    .coordinator
                    .acquire_write_guard(
                        &mut r.fixture.conn,
                        &mut r.transport,
                        &r.controller,
                        deadline,
                    )
                    .unwrap()
                    .unwrap();
                if case == "wrong bytes" {
                    assert!(
                        r.transport
                            .write_programmatic(&mut r.child, b"unselected", &mut guard, deadline,)
                            .is_err(),
                        "{case}"
                    );
                } else {
                    guard
                        .begin_write(&r.transport, TEXT.as_bytes(), deadline)
                        .unwrap();
                    if case == "possible I/O" {
                        guard.mark_io_possible();
                    }
                }
                assert!(
                    guard
                        .begin_write(&r.transport, TEXT.as_bytes(), deadline)
                        .is_err(),
                    "{case}"
                );
                drop(guard);
                let point = r
                    .coordinator
                    .retained_checkpoint(AttemptKey::Receipt(id))
                    .unwrap();
                assert_eq!(point.stage, expected, "{case}");
                assert_eq!(point.written_bytes, 0, "{case}");
                assert!(r.child.written.is_empty(), "{case}");
                assert_eq!(row(&r, id), before, "{case}");
            }
        }

        mod sql {
            use super::*;
            use std::sync::atomic::{AtomicBool, Ordering};

            #[test]
            fn contention_consumes_the_drain_without_waiting_and_manual_input_precedes_retry() {
                let mut r = reserved();
                let id = pending_id(&r);
                let blocker = independent(&r);
                r.fixture
                    .conn
                    .busy_timeout(Duration::from_millis(600))
                    .unwrap();
                blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
                let deadline = r.clock.now() + SECOND * 10;
                let started = Instant::now();
                with_database_budget(&mut r.fixture.conn, Deadline::until(deadline), |conn| {
                    let pending = r
                        .coordinator
                        .advance(
                            conn,
                            &mut r.transport,
                            &mut r.human,
                            &mut r.child,
                            &r.controller,
                            deadline,
                        )
                        .map_err(CafleetError::from)?;
                    assert!(pending.is_none());
                    assert!(conn.is_autocommit());
                    Ok(())
                })
                .unwrap();
                assert!(started.elapsed() < Duration::from_millis(200));
                assert!(r.child.written.is_empty());
                assert_eq!(row(&r, id).state, InputState::InProgress);
                let sequence = r.transport.snapshot().screen_seq;
                r.step(Step::Type(b"human"));
                r.clear_synthetic_screen();
                drain(&mut r);
                assert!(r.transport.snapshot().screen_seq > sequence);
                assert_eq!(r.coordinator.manual_generation, 5);
                assert_eq!(r.child.written, b"human");
                assert!(
                    r.coordinator
                        .acquire_write_guard(
                            &mut r.fixture.conn,
                            &mut r.transport,
                            &r.controller,
                            deadline,
                        )
                        .unwrap()
                        .is_none()
                );
                blocker.execute_batch("ROLLBACK").unwrap();
                assert!(
                    r.coordinator
                        .acquire_write_guard(
                            &mut r.fixture.conn,
                            &mut r.transport,
                            &r.controller,
                            deadline,
                        )
                        .unwrap()
                        .is_none()
                );
                let result = reply(&mut r);
                assert_eq!(result.status, SubmissionStatus::Accepted);
                assert_eq!(result.input_id, Some(id));
                assert_eq!(r.child.written, format!("human{TEXT}\r").as_bytes());
                assert_eq!(r.coordinator.manual_generation, 5);
            }

            #[test]
            fn inherited_expiry_before_or_during_run_validation_denies_the_guard() {
                for during in [false, true] {
                    let mut r = reserved();
                    let id = pending_id(&r);
                    let clock = r.clock.clone();
                    let deadline = clock.now() + SECOND * 10;
                    let outer = Deadline::until(clock.now() + SECOND);
                    let read = Arc::new(AtomicBool::new(false));
                    let observed = read.clone();
                    r.fixture
                        .conn
                        .authorizer(Some(move |context: AuthContext<'_>| {
                            if matches!(
                                context.action,
                                AuthAction::Read {
                                    table_name: "member_runs",
                                    ..
                                }
                            ) && !observed.swap(true, Ordering::SeqCst)
                            {
                                clock.advance(SECOND);
                            }
                            Authorization::Allow
                        }))
                        .unwrap();
                    let result = with_database_budget(&mut r.fixture.conn, outer, |conn| {
                        if !during {
                            r.clock.advance(SECOND);
                        }
                        r.coordinator
                            .acquire_write_guard(conn, &mut r.transport, &r.controller, deadline)
                            .map(|guard| guard.is_some())
                    });
                    assert!(
                        matches!(result, Err(CafleetError::DeadlineExceeded)),
                        "during={during}"
                    );
                    assert_eq!(read.load(Ordering::SeqCst), during);
                    assert!(r.child.written.is_empty(), "during={during}");
                    assert_eq!(row(&r, id).state, InputState::InProgress, "during={during}");
                }
            }

            #[test]
            fn the_guard_preserves_inherited_expiry_after_restoring_the_connection() {
                let mut r = reserved();
                let id = pending_id(&r);
                let before = row(&r, id);
                r.fixture
                    .conn
                    .busy_timeout(Duration::from_millis(321))
                    .unwrap();
                let deadline = r.clock.now() + SECOND * 10;
                let outer = Deadline::until(r.clock.now() + SECOND);
                let mut guard = with_database_budget(&mut r.fixture.conn, outer, |conn| {
                    r.coordinator.acquire_write_guard(
                        conn,
                        &mut r.transport,
                        &r.controller,
                        deadline,
                    )
                })
                .unwrap()
                .unwrap();
                let timeout: i64 = r
                    .fixture
                    .conn
                    .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(timeout, 321);
                r.clock.advance(SECOND);
                let result = r.transport.write_programmatic(
                    &mut r.child,
                    TEXT.as_bytes(),
                    &mut guard,
                    deadline,
                );
                assert!(matches!(result, Err(CafleetError::DeadlineExceeded)));
                drop(guard);
                assert!(r.child.written.is_empty());
                assert_eq!(row(&r, id), before);
            }
        }

        mod verification {
            use super::*;

            const PROGRAM: &[u8] = b"! echo test259\r";
            const SIZE: TerminalSize = TerminalSize {
                rows: 40,
                cols: 120,
            };
            const IDLE: &str = "codex-0.177.3-composer-259-tmux-member-clear-120";

            fn armed_exec() -> Runner {
                let mut r = Runner::new(IDLE, None);
                r.settle();
                r.step(Step::Exec {
                    key: "exec:verify",
                    literal: "echo test259",
                });
                until(&mut r, |r| armed(r) && !r.child.written.is_empty());
                assert_eq!(r.child.written, b"! echo test259");
                r
            }

            fn submitted_exec() -> Runner {
                let mut r = armed_exec();
                let submitted_at = r.clock.now();
                r.turn_before_idle_sleep().unwrap();
                assert_eq!(r.clock.now(), submitted_at);
                assert_eq!(r.child.written, PROGRAM);
                assert!(r.replies.is_empty());
                r
            }

            #[test]
            fn immediate_and_deferred_enter_share_comparison_cutoff_and_write_margin() {
                const KEY: &str = "prompt:submit-window";
                const DRAFT: &str = "codex-0.177.3-composer-259-tmux-member-draft-120";
                for (label, deferred) in [("immediate", false), ("deferred", true)] {
                    for (at, deadline, stop) in [
                        (2099, 5000, None),
                        (2100, 5000, Some(StopCause::ComposerUnreadable)),
                        (2500, 5000, Some(StopCause::ComposerUnreadable)),
                        (1500, 3750, None),
                        (1500, 3749, Some(StopCause::DeadlineExpired)),
                    ] {
                        let mut r = Runner::new(if deferred { DRAFT } else { IDLE }, Some(IDLE));
                        r.settle();
                        r.step(Step::Prompt {
                            key: KEY,
                            literal: TEXT,
                        });
                        if deferred {
                            assert_eq!(reply(&mut r).status, SubmissionStatus::Queued);
                            r.step(Step::Screen(IDLE));
                        }
                        until(&mut r, armed);
                        let id = pending_id(&r);
                        let start = r.clock.now() - Duration::from_millis(100);
                        let at_ms = |ms| start + Duration::from_millis(ms);
                        r.coordinator.pending.as_mut().unwrap().deadline = at_ms(deadline);
                        r.turn_before_idle_sleep().unwrap();
                        assert_eq!(r.child.written, TEXT.as_bytes(), "{label} {at}/{deadline}");
                        r.clock.advance(at_ms(1100) - r.clock.now());
                        r.turn_before_idle_sleep().unwrap();
                        assert!(armed(&r), "{label} {at}/{deadline}");
                        r.clock.advance(at_ms(at) - r.clock.now());
                        r.turn_before_idle_sleep().unwrap();
                        let expected = if stop.is_some() {
                            TEXT.into()
                        } else {
                            format!("{TEXT}\r")
                        };
                        assert_eq!(
                            r.child.written,
                            expected.as_bytes(),
                            "{label} {at}/{deadline}"
                        );
                        until(&mut r, |r| {
                            matches!(
                                row(r, id).state,
                                InputState::Accepted | InputState::Uncertain
                            )
                        });
                        let stored = row(&r, id);
                        assert_eq!(stored.stop_cause, stop, "{label} {at}/{deadline}");
                        assert_eq!(
                            stored.state,
                            if stop.is_some() {
                                InputState::Uncertain
                            } else {
                                InputState::Accepted
                            },
                            "{label} {at}/{deadline}"
                        );
                        if !deferred {
                            let result = reply(&mut r);
                            assert_eq!(result.input_id, Some(id), "{label} {at}/{deadline}");
                            assert_eq!(
                                result.stage,
                                if stop.is_some() {
                                    SubmissionStage::Partial
                                } else {
                                    SubmissionStage::Submitted
                                },
                                "{label} {at}/{deadline}"
                            );
                        }
                        assert_eq!(
                            r.child.written,
                            expected.as_bytes(),
                            "{label} {at}/{deadline}"
                        );
                    }
                }
            }

            #[test]
            fn verified_exec_releases_the_pane_at_both_sides_of_the_write_margin() {
                for (remaining, submits) in [(2250, true), (2249, false)] {
                    let mut r = armed_exec();
                    let id = pending_id(&r);
                    let url = r.coordinator.database_url.clone();
                    let placement = r.coordinator.placement.clone();
                    assert!(PaneLock::try_acquire(&url, &placement).unwrap().is_none());
                    r.coordinator.pending.as_mut().unwrap().deadline =
                        r.clock.now() + Duration::from_millis(remaining);
                    r.turn_before_idle_sleep().unwrap();
                    if submits {
                        assert_eq!(r.child.written, PROGRAM);
                        assert_eq!(row(&r, id).state, InputState::InProgress);
                        bare(&mut r);
                        r.clock.advance(Duration::from_millis(50));
                        observe(&mut r, frame("", 3));
                        assert_eq!(reply(&mut r).input_id, Some(id));
                        let stored = row(&r, id);
                        assert_eq!(stored.state, InputState::Accepted);
                        assert_eq!(
                            stored.delivery_method,
                            Some(storage::DeliveryMethod::Profile)
                        );
                        assert_eq!(stored.delivery_reason, None);
                    } else {
                        uncertain(&mut r, StopCause::DeadlineExpired, SubmissionStage::Partial);
                        assert_eq!(r.child.written, b"! echo test259");
                        assert_eq!(row(&r, id).state, InputState::Uncertain);
                    }
                    assert!(
                        PaneLock::acquire_released(&url, &placement)
                            .unwrap()
                            .is_some(),
                        "{remaining}"
                    );
                }
            }

            fn frame(content: &str, cursor: usize) -> Vec<u8> {
                frame_at_size(SIZE, content, cursor)
            }

            fn frame_at_size(size: TerminalSize, content: &str, cursor: usize) -> Vec<u8> {
                let border = "─".repeat(usize::from(size.cols));
                let cursor_row = size.rows - 3;
                let top = cursor_row - if content.contains('\n') { 2 } else { 1 };
                format!(
                    "\x1b[2J\x1b[{top};1H{border}\r\n\x1b[1m›\x1b[0m {content}\r\n{border}\r\n  GPT-6\x1b[{cursor_row};{cursor}H"
                ).into_bytes()
            }

            fn observe(r: &mut Runner, screen: Vec<u8>) {
                let seq = r.transport.snapshot().screen_seq;
                r.child.draw(screen);
                r.turn_before_idle_sleep().unwrap();
                assert!(r.transport.snapshot().screen_seq > seq);
                assert_eq!(r.child.written, PROGRAM);
            }

            fn verification(r: &Runner) -> &PostSubmitVerification {
                assert!(r.replies.is_empty());
                let composer = r.coordinator.pending.as_ref().unwrap().composer().unwrap();
                composer.verification.as_ref().unwrap()
            }

            fn bare(r: &mut Runner) -> Instant {
                observe(r, frame("", 3));
                assert_eq!(r.eligibility(), InputEligibility::ComposerEmpty);
                verification(r).bare.as_ref().unwrap().1
            }

            #[test]
            fn retained_drafts_interrupt_bare_clear_confirmation_until_the_original_cutoff() {
                let mut r = submitted_exec();
                let cutoff = r.clock.now() + Duration::from_secs(2);
                assert_eq!(verification(&r).until, cutoff);
                let cases = [
                    ("! echo test259", 17, CompareOutcome::Complete),
                    ("! echo test259\r\n  ", 3, CompareOutcome::TrailingNewline),
                    ("! echo\x1b[120G\x1b[2m↓\x1b[0m", 9, CompareOutcome::Partial),
                    ("other draft", 14, CompareOutcome::Contradicts),
                ];
                for (content, cursor, expected) in cases {
                    observe(&mut r, frame(content, cursor));
                    let composer = r.coordinator.pending.as_ref().unwrap().composer().unwrap();
                    let inspection = r
                        .coordinator
                        .inspect_staged_composer(
                            composer,
                            &r.transport.snapshot(),
                            ComposerPhase::Verify,
                        )
                        .unwrap();
                    assert_eq!(inspection.comparison, expected, "{content}");
                    assert_eq!(inspection.occupancy, ComposerOccupancy::Draft, "{content}");
                    assert_eq!(verification(&r).until, cutoff, "{content}");
                }
                let first = bare(&mut r);
                r.clock.advance(Duration::from_millis(25));
                observe(&mut r, codex_composer_frame(SIZE, "draft"));
                assert!(verification(&r).bare.is_none());
                r.clock.advance(Duration::from_millis(25));
                assert_eq!(bare(&mut r), first + Duration::from_millis(50));
                r.clock.advance(cutoff.duration_since(r.clock.now()));
                r.turn_before_idle_sleep().unwrap();
                assert_eq!(r.clock.now(), cutoff);
                assert_eq!(r.replies.len(), 1);
                uncertain(
                    &mut r,
                    StopCause::SubmitUnconfirmed,
                    SubmissionStage::Submitted,
                );
                assert_eq!(r.child.written, PROGRAM);
            }

            #[test]
            fn fresh_consistent_bare_clears_confirm_at_fifty_milliseconds() {
                let mut r = submitted_exec();
                let first = bare(&mut r);
                r.clock.advance(Duration::from_millis(49));
                assert_eq!(bare(&mut r), first);
                r.clock.advance(Duration::from_millis(1));
                observe(&mut r, frame("", 3));
                assert_eq!(r.replies.len(), 1);
                let result = reply(&mut r);
                assert_eq!(result.status, SubmissionStatus::Accepted);
                assert_eq!(
                    row(&r, result.input_id.unwrap()).state,
                    InputState::Accepted
                );
            }

            #[test]
            fn a_changed_editor_restarts_bare_confirmation_and_a_missing_drain_preserves_it() {
                let mut r = submitted_exec();
                let first = bare(&mut r);
                let resized = TerminalSize {
                    rows: SIZE.rows + 1,
                    cols: SIZE.cols,
                };
                r.transport.resize(&mut r.child, resized).unwrap();
                let moved = frame_at_size(resized, "", 3);
                r.clock.advance(Duration::from_millis(50));
                observe(&mut r, moved.clone());
                let second = verification(&r).bare.as_ref().unwrap().1;
                assert_eq!(second, first + Duration::from_millis(50));
                let id = pending_id(&r);
                assert_eq!(row(&r, id).state, InputState::InProgress);

                r.clock.advance(Duration::from_millis(50));
                let effective = r.coordinator.pending_deadline().unwrap();
                assert!(
                    r.coordinator
                        .verify_submit(
                            &mut r.fixture.conn,
                            &mut r.transport,
                            &r.controller,
                            effective,
                        )
                        .unwrap()
                        .is_none()
                );
                assert_eq!(verification(&r).bare.as_ref().unwrap().1, second);

                observe(&mut r, moved);
                let result = reply(&mut r);
                assert_eq!(result.input_id, Some(id));
                assert_eq!(result.status, SubmissionStatus::Accepted);
                assert_eq!(row(&r, id).state, InputState::Accepted);
            }

            #[test]
            fn a_clear_drained_before_the_cutoff_cannot_confirm_at_the_cutoff() {
                let mut r = submitted_exec();
                let id = pending_id(&r);
                let cutoff = verification(&r).until;
                bare(&mut r);
                r.clock
                    .advance(cutoff - Duration::from_millis(1) - r.clock.now());
                let seq = r.transport.snapshot().screen_seq;
                r.child.draw(frame("", 3));
                drain(&mut r);
                assert!(r.transport.snapshot().screen_seq > seq);
                assert_eq!(r.eligibility(), InputEligibility::ComposerEmpty);
                assert!(r.clock.now() < cutoff);
                r.clock.advance(cutoff - r.clock.now());
                let effective = r.coordinator.pending_deadline().unwrap();
                let result = r
                    .coordinator
                    .verify_submit(
                        &mut r.fixture.conn,
                        &mut r.transport,
                        &r.controller,
                        effective,
                    )
                    .unwrap()
                    .unwrap();
                let InputControlReply::Submission(result) = result else {
                    panic!("verification settles the original submission");
                };
                assert_eq!(result.input_id, Some(id));
                assert_eq!(result.status, SubmissionStatus::Uncertain);
                assert_eq!(result.stage, SubmissionStage::Submitted);
                let stored = row(&r, id);
                assert_eq!(stored.state, InputState::Uncertain);
                assert_eq!(stored.stop_cause, Some(StopCause::SubmitUnconfirmed));
                assert_eq!(r.child.written, PROGRAM);
            }
        }

        #[test]
        fn short_writes_resume_the_exact_suffix_only_with_readable_composer_evidence() {
            let prefix = &TEXT.as_bytes()[..TEXT.len() - 1];
            for readable in [true, false] {
                let mut r = runner();
                r.child.write_limit = Some(prefix.len());
                start(&mut r);
                until(&mut r, |r| !r.child.written.is_empty());
                assert_eq!(r.child.written, prefix, "{readable}");
                if readable {
                    let first = r.clock.now();
                    r.child.before_next_write =
                        Some(Box::new(|| Err(ErrorKind::Interrupted.into())));
                    until(&mut r, |r| r.child.written.len() >= TEXT.len());
                    assert!(r.clock.now() - first < STAGE_SETTLE);
                    assert_eq!(r.child.written, TEXT.as_bytes());
                    assert_eq!(reply(&mut r).status, SubmissionStatus::Accepted);
                    assert_eq!(r.child.written, format!("{TEXT}\r").as_bytes());
                } else {
                    r.child.draw(b"\x1b[2J\x1b[H".to_vec());
                    uncertain(
                        &mut r,
                        StopCause::ComposerUnreadable,
                        SubmissionStage::Partial,
                    );
                    assert_eq!(r.child.written, prefix);
                }
            }
        }

        fn limited() -> Runner {
            configured(|composer| {
                let plan = &mut composer.prompt;
                plan.framing = LiteralFraming::BracketedPaste;
                plan.plain_limit = Some(PlainLimitCase::Bytes(1));
            })
        }

        fn paste_enabled() -> Runner {
            let mut r = limited();
            r.child.draw(b"\x1b[?2004h".to_vec());
            drain(&mut r);
            assert!(r.transport.bracketed_paste());
            r
        }

        #[test]
        fn losing_paste_mode_before_writing_returns_the_reserved_receipt_ready() {
            let mut r = limited();
            r.submit(InputControlOperation::SubmitPrompt(prompt(
                "prompt:limit",
                TEXT,
            )));
            let rejected = reply(&mut r);
            assert_eq!(rejected.status, SubmissionStatus::Rejected);
            assert_eq!(rejected.input_id, None);
            assert!(
                storage::find_input(&r.fixture.conn, r.fixture.run.run_id, "prompt:limit")
                    .unwrap()
                    .is_none()
            );
            assert!(r.child.written.is_empty());

            let mut r = paste_enabled();
            start(&mut r);
            until(&mut r, armed);
            let id = pending_id(&r);
            assert_eq!(row(&r, id).state, InputState::InProgress);
            r.child.draw(b"\x1b[?2004l".to_vec());
            let result = reply(&mut r);
            assert_eq!(result.status, SubmissionStatus::Rejected);
            assert_eq!(result.stage, SubmissionStage::ZeroBytes);
            assert_eq!(result.input_id, Some(id));
            assert_eq!(result.reason, rejected.reason);
            let stored = row(&r, id);
            assert_eq!(stored.state, InputState::Ready);
            assert_eq!(result.delivery, Some(stored.delivery()));
            assert!(r.child.written.is_empty());
        }

        fn fail_next_write(r: &mut Runner) {
            r.child.before_next_write = Some(Box::new(|| {
                Err(io::Error::new(
                    ErrorKind::BrokenPipe,
                    "literal write failed",
                ))
            }));
        }

        #[test]
        fn a_state_check_after_a_split_closer_rewrites_the_full_prompt_closer() {
            for (name, refuse_close) in [("close succeeds", false), ("close fails", true)] {
                let mut r = paste_enabled();
                let prefix = format!("\x1b[200~{TEXT}\x1b[");
                r.child.write_limit = Some(prefix.len());
                start(&mut r);
                until(&mut r, |r| !r.child.written.is_empty());
                assert_eq!(r.child.written, prefix.as_bytes(), "{name}");
                let deadline = r.coordinator.pending_deadline().unwrap();
                form(&mut r, true);
                r.clock
                    .advance(deadline - Duration::from_millis(200) - r.clock.now());
                r.child.write_limit = None;
                r.child.refuse_paste_close = refuse_close;
                let (suffix, cause) = if refuse_close {
                    ("", StopCause::WriteFailed)
                } else {
                    ("\x1b[201~", StopCause::ShortWrite)
                };
                if refuse_close {
                    let id = pending_id(&r);
                    until(&mut r, |r| !r.replies.is_empty());
                    let Err(error) = r.replies.pop().unwrap() else {
                        panic!("the close stage failed");
                    };
                    assert!(
                        error
                            .message()
                            .contains("native input write returned zero bytes")
                    );
                    let stored = row(&r, id);
                    assert_eq!(stored.state, InputState::Uncertain, "{name}");
                    assert_eq!(stored.stop_cause, Some(cause), "{name}");
                } else {
                    uncertain(&mut r, cause, SubmissionStage::Partial);
                }
                assert_eq!(
                    r.child.written,
                    format!("{prefix}{suffix}").as_bytes(),
                    "{name}"
                );
            }
        }

        #[test]
        fn an_open_paste_is_closed_after_a_hard_failure_without_losing_the_original_error() {
            for refuse_close in [false, true] {
                let mut r = paste_enabled();
                r.child.write_limit = Some(9);
                start(&mut r);
                until(&mut r, |r| !r.child.written.is_empty());
                let id = pending_id(&r);
                r.child.refuse_paste_close = refuse_close;
                fail_next_write(&mut r);
                until(&mut r, |r| !r.replies.is_empty());
                let Err(failure) = r.replies.pop().unwrap() else {
                    panic!("expected a failed write");
                };
                assert!(
                    failure.message().contains("literal write failed"),
                    "{failure:?}"
                );
                let end = if refuse_close { "" } else { "\x1b[201~" };
                assert_eq!(r.child.written, format!("\x1b[200~ord{end}").as_bytes());
                let stored = row(&r, id);
                assert_eq!(
                    stored.state,
                    InputState::Uncertain,
                    "refuse_close={refuse_close}"
                );
                assert_eq!(
                    stored.stop_cause,
                    Some(StopCause::WriteFailed),
                    "refuse_close={refuse_close}"
                );
            }
        }

        fn after_literal() -> Runner {
            let mut r = runner();
            start(&mut r);
            until(&mut r, |r| !r.child.written.is_empty());
            assert_eq!(r.child.written, TEXT.as_bytes());
            r
        }

        #[test]
        fn a_fatal_drain_retains_the_remaining_immediate_bookkeeping_budget() {
            let mut r = after_literal();
            let id = pending_id(&r);
            let deadline = r.clock.now() + Duration::from_secs(3);
            r.coordinator.pending.as_mut().unwrap().deadline = deadline;
            let clock = r.clock.clone();
            r.fixture
                .conn
                .update_hook(Some(move |_, _: &str, table: &str, row| {
                    if table == "member_input_operations" && row == id {
                        clock.advance(Duration::from_millis(1250));
                    }
                }))
                .unwrap();
            let mut reads = crate::db::test_support::record_read_budgets(
                &mut r.fixture.conn,
                "member_input_operations",
            );
            let failure = InputContext::default().failure(error("fixture fatal drain"));
            let result =
                r.coordinator
                    .pending_attempt_failed(&mut reads, &r.controller, deadline, failure);
            assert_eq!(
                result.err().unwrap().source.message(),
                "fixture fatal drain"
            );
            assert!(reads.take().contains(&deadline));
            drop(reads);
            r.fixture
                .conn
                .update_hook(None::<fn(rusqlite::hooks::Action, &str, &str, i64)>)
                .unwrap();
            let row = storage::get_input(&independent(&r), id).unwrap();
            assert_eq!(
                (row.state, row.stop_cause),
                (InputState::Uncertain, Some(StopCause::WriteFailed))
            );
            assert_eq!(r.child.written, TEXT.as_bytes());
        }

        #[test]
        fn enter_requires_time_for_the_entire_verification_window() {
            let mut r = after_literal();
            r.coordinator.pending.as_mut().unwrap().deadline = r.clock.now() + SECOND;
            uncertain(&mut r, StopCause::DeadlineExpired, SubmissionStage::Partial);
            assert_eq!(r.child.written, TEXT.as_bytes());
        }

        #[test]
        fn a_late_complete_echo_during_the_pre_submit_window_allows_enter() {
            let mut r = after_literal();
            r.child.draw(b"\x1b[2J\x1b[1;1Htransient output".to_vec());
            r.clock.advance(SECOND + PRE_SUBMIT_WINDOW / 2);
            r.turn();
            assert_eq!(r.child.written, TEXT.as_bytes());
            assert!(r.replies.is_empty());
            r.child.draw(synthetic_composer_echo(TEXT));
            assert_eq!(reply(&mut r).status, SubmissionStatus::Accepted);
            assert_eq!(r.child.written, format!("{TEXT}\r").as_bytes());
        }

        #[test]
        fn the_final_drain_stops_enter_on_clipping_unreadable_output_or_a_human_edit() {
            let cases: &[(StopCause, &[u8])] = &[
                (
                    StopCause::ComposerClipped,
                    b"\x1b[2J\x1b[24;1HSynthetic input: ordinary fix",
                ),
                (
                    StopCause::ComposerUnreadable,
                    b"\x1b[2J\x1b[1;1Hunrelated output",
                ),
                (StopCause::LiteralMismatch, b"x"),
            ];
            for &(cause, bytes) in cases {
                let mut r = after_literal();
                until(&mut r, armed);
                let mut expected = TEXT.as_bytes().to_vec();
                if cause == StopCause::LiteralMismatch {
                    r.step(Step::Type(bytes));
                    expected.extend_from_slice(bytes);
                } else {
                    r.child.draw(bytes.to_vec());
                }
                uncertain(&mut r, cause, SubmissionStage::Partial);
                assert_eq!(r.child.written, expected, "{cause:?}");
            }
        }

        fn form(r: &mut Runner, open: bool) {
            r.child.draw(FORM.to_vec());
            drain(r);
            assert_eq!(
                r.eligibility(),
                InputEligibility::Hold(GateReason::Candidate)
            );
            if open {
                for _ in 0..50 {
                    r.clock.advance(Duration::from_millis(10));
                    drain(r);
                    if r.controller.current_request().is_some() {
                        r.await_writer();
                        assert_eq!(r.payloads("interaction_opened").len(), 1);
                        return;
                    }
                }
                panic!("permission request did not open");
            }
        }

        #[test]
        fn candidate_and_open_interactions_veto_an_armed_enter() {
            for (open, cause) in [
                (false, StopCause::InteractionCandidate),
                (true, StopCause::InteractionOpen),
            ] {
                let mut r = after_literal();
                until(&mut r, armed);
                form(&mut r, open);
                uncertain(&mut r, cause, SubmissionStage::Partial);
                assert_eq!(r.child.written, TEXT.as_bytes(), "{cause:?}");
            }
        }

        #[test]
        fn a_structural_menu_preserves_the_cause_of_a_retained_interaction() {
            const MENU: &[u8] = b"\x1b[2J\x1b[22;1H\x1b[1mSelect Model and Effort\x1b[0m";

            for (name, retained, visibility, cause) in [
                (
                    "structural menu alone",
                    false,
                    Visibility::NotVisible,
                    StopCause::ComposerUnreadable,
                ),
                (
                    "menu obscures an opened interaction",
                    true,
                    Visibility::Obscured,
                    StopCause::InteractionOpen,
                ),
            ] {
                let mut r = after_literal();
                until(&mut r, armed);
                if retained {
                    form(&mut r, true);
                }
                r.child.draw(MENU.to_vec());
                drain(&mut r);
                let inspection = r.controller.composer_inspection().unwrap();
                assert_eq!(inspection.guard, ComposerGuard::Menu, "{name}");
                assert_eq!(
                    inspection.observation.kind,
                    crate::coding_agent::ObservationKind::Unknown,
                    "{name}"
                );
                assert_eq!(
                    r.controller.active_episode_seq().is_some(),
                    retained,
                    "{name}"
                );
                assert_eq!(r.controller.status().visibility, visibility, "{name}");
                uncertain(&mut r, cause, SubmissionStage::Partial);
                assert_eq!(r.child.written, TEXT.as_bytes(), "{name}");
            }
        }

        #[test]
        fn open_manual_paste_blocks_the_profile_literal_until_closed() {
            let mut r = runner();
            r.step(Step::Type(b"\x1b[200~draft"));
            r.turn();
            let manual = b"\x1b[200~draft";
            assert_eq!(r.child.written, manual);
            r.step(Step::Exec {
                key: "exec:manual-paste",
                literal: "true",
            });
            r.run_for(SECOND);
            assert_eq!(r.child.written, manual);

            r.step(Step::Type(b"\x1b[201~"));
            let expected = b"\x1b[200~draft\x1b[201~! true";
            until(&mut r, |r| r.child.written.len() >= expected.len());
            assert!(
                r.child.written.starts_with(expected),
                "{:?}",
                r.child.written
            );
        }

        mod queue {
            use super::*;

            fn queued(r: &mut Runner, key: &str, literal: &str) -> i64 {
                r.submit(InputControlOperation::SubmitPrompt(prompt(key, literal)));
                let result = reply(r);
                assert_eq!(result.status, SubmissionStatus::Queued, "{key}");
                assert_eq!(result.stage, SubmissionStage::ZeroBytes, "{key}");
                let id = result.input_id.unwrap();
                assert_eq!(row(r, id).state, InputState::Ready, "{key}");
                id
            }

            fn waiting() -> (Runner, i64) {
                let mut r = runner();
                form(&mut r, true);
                let id = queued(&mut r, "prompt:first", TEXT);
                (r, id)
            }

            fn reconcile(
                r: &mut Runner,
                input_id: i64,
                expected: InputState,
                disposition: InputDisposition,
            ) {
                r.submit(InputControlOperation::Receipt(ReceiptAction::Reconcile {
                    input_id,
                    expected,
                    disposition,
                    evidence_ref: "audit:reviewed-pane".into(),
                }));
                assert!(matches!(
                    r.replies.pop().unwrap().unwrap(),
                    InputControlReply::Receipt(ReceiptReply::Settled { input_id: settled }) if settled == input_id
                ));
                assert_eq!(row(r, input_id).disposition, Some(disposition));
            }

            fn results(r: &Runner) -> Vec<i64> {
                r.payloads("input_delivery_result")
                    .iter()
                    .map(|payload| payload["input_id"].as_i64().unwrap())
                    .collect()
            }

            fn not_submitted(r: &Runner, id: i64, reason: &str) {
                let input = row(r, id);
                assert_eq!(input.state, InputState::Settled, "{reason}");
                assert_eq!(
                    input.disposition,
                    Some(InputDisposition::NotSubmitted),
                    "{reason}"
                );
                assert_eq!(input.delivery_reason.as_deref(), Some(reason));
                assert_eq!(input.delivery_method, None, "{reason}");
            }

            #[test]
            fn open_interaction_keeps_private_idempotent_receipts_and_drains_only_survivors() {
                let (mut r, first) = waiting();
                let middle = queued(&mut r, "prompt:middle", "private middle");
                let last = queued(&mut r, "prompt:last", "private tail");
                assert_eq!(queued(&mut r, "prompt:first", TEXT), first);
                r.submit(InputControlOperation::SubmitPrompt(prompt(
                    "prompt:first",
                    "conflict",
                )));
                let Err(error) = r.replies.pop().unwrap() else {
                    panic!("the digest changed");
                };
                assert!(
                    error
                        .message()
                        .contains("conflicting input operation key reuse")
                );
                assert_eq!(r.coordinator.queue.len(), 3);
                for id in [first, middle, last] {
                    assert_eq!(
                        row(&r, id).defer_reason.as_deref(),
                        Some("interaction_open"),
                        "{id}"
                    );
                }
                for table in crate::db::test_support::table_snapshot(&r.fixture.conn, |_| true) {
                    for value in table.rows.iter().flatten() {
                        if let rusqlite::types::Value::Text(text) = value {
                            for literal in [TEXT, "private middle", "private tail"] {
                                assert!(!text.contains(literal), "{}: {literal}", table.name);
                            }
                        }
                    }
                }
                reconcile(
                    &mut r,
                    middle,
                    InputState::Ready,
                    InputDisposition::NotSubmitted,
                );
                r.run_for(SECOND);
                assert!(r.child.written.is_empty());
                assert!(results(&r).is_empty());
                r.clear_synthetic_screen();
                until(&mut r, |r| row(r, last).state == InputState::Accepted);
                r.run_for(SECOND);
                assert_eq!(row(&r, first).state, InputState::Accepted);
                assert_eq!(row(&r, middle).state, InputState::Settled);
                assert_eq!(
                    r.child.written,
                    format!("{TEXT}\rprivate tail\r").as_bytes()
                );
                assert_eq!(results(&r), [first, last]);
            }

            fn expire_after_next_commit(conn: &mut Connection) {
                let mode: String = conn
                    .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(mode, "wal");
                let mut first_commit = true;
                conn.wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _| {
                    if std::mem::take(&mut first_commit) {
                        let deadline = crate::time::Deadline::inherited_or_new().instant();
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        assert!(remaining < Duration::from_secs(6));
                        std::thread::sleep(remaining + Duration::from_millis(1));
                    }
                    Ok(())
                }))
                .unwrap();
            }

            #[test]
            fn a_deferred_admission_keeps_fifo_ownership_when_commit_returns_after_expiry() {
                let mut r = configured_with_clock_lead(Duration::ZERO, |_| {});
                form(&mut r, true);
                let first = queued(&mut r, "prompt:head", "head");
                expire_after_next_commit(&mut r.fixture.conn);
                let key = "prompt:late-commit";
                let deadline = r.clock.now() + SECOND;
                r.submit_expiring_at(
                    InputControlOperation::SubmitPrompt(prompt(key, TEXT)),
                    deadline,
                );
                let failure = r.replies.pop().unwrap().err().expect("expired admission");
                assert_eq!(
                    failure.message().lines().next(),
                    Some(CafleetError::DeadlineExceeded.message().as_ref())
                );
                let committed = storage::find_input(&r.fixture.conn, r.fixture.run.run_id, key)
                    .unwrap()
                    .expect("committed deferred reservation");
                assert_eq!(committed.state, InputState::Ready);
                let last = queued(&mut r, "prompt:tail", "tail");
                assert_eq!(queued(&mut r, key, TEXT), committed.input_id);
                r.submit(InputControlOperation::SubmitPrompt(prompt(key, "changed")));
                let failure = r.replies.pop().unwrap().err().expect("conflicting reuse");
                assert!(
                    failure
                        .message()
                        .contains("conflicting input operation key reuse")
                );
                assert!(r.child.written.is_empty());

                r.clear_synthetic_screen();
                until(&mut r, |r| row(r, last).state == InputState::Accepted);
                r.run_for(SECOND);
                assert_eq!(r.child.written, format!("head\r{TEXT}\rtail\r").as_bytes());
                assert_eq!(results(&r), [first, committed.input_id, last]);
            }

            #[test]
            fn a_late_committed_cancellation_releases_the_fifo_head() {
                let mut r = configured_with_clock_lead(Duration::ZERO, |_| {});
                form(&mut r, true);
                let cancelled = queued(&mut r, "prompt:cancelled", TEXT);
                let tail = queued(&mut r, "prompt:tail", "tail");
                expire_after_next_commit(&mut r.fixture.conn);
                let deadline = r.clock.now() + SECOND;
                r.submit_expiring_at(
                    InputControlOperation::Receipt(ReceiptAction::Reconcile {
                        input_id: cancelled,
                        expected: InputState::Ready,
                        disposition: InputDisposition::NotSubmitted,
                        evidence_ref: "audit:ready-entry".into(),
                    }),
                    deadline,
                );
                let failure = r
                    .replies
                    .pop()
                    .unwrap()
                    .err()
                    .expect("expired cancellation");
                assert_eq!(
                    failure.message().lines().next(),
                    Some(CafleetError::DeadlineExceeded.message().as_ref())
                );
                assert_eq!(row(&r, cancelled).state, InputState::Settled);
                assert!(r.child.written.is_empty());
                r.clear_synthetic_screen();
                until(&mut r, |r| row(r, tail).state == InputState::Accepted);
                r.run_for(SECOND);
                assert_eq!(r.child.written, b"tail\r");
            }

            #[test]
            fn an_ambiguous_reservation_uses_read_only_resolution_before_dispatch() {
                use rusqlite::hooks::TransactionOperation;
                use std::sync::Arc;
                use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

                let cases = [
                    ("lookup recovers", false, false),
                    ("lookup outlasts expiry", true, false),
                    ("shutdown waits for rollback", false, true),
                ];
                for (name, outlast_expiry, shutdown) in cases {
                    let mut r = runner();
                    form(&mut r, true);
                    let mode: String = r
                        .fixture
                        .conn
                        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                        .unwrap();
                    assert_eq!(mode, "wal", "{name}");
                    let unavailable = Arc::new(AtomicBool::new(false));
                    let denied_reads = Arc::new(AtomicUsize::new(0));
                    let inserts = Arc::new(AtomicUsize::new(0));
                    let refuse_rollback = Arc::new(AtomicBool::new(false));
                    let deny = unavailable.clone();
                    let reads = denied_reads.clone();
                    let count = inserts.clone();
                    let rollback = refuse_rollback.clone();
                    r.fixture
                        .conn
                        .authorizer(Some(move |context: AuthContext<'_>| match context.action {
                            AuthAction::Read {
                                table_name: "member_input_operations",
                                column_name: "operation_key",
                            } if deny.load(Ordering::SeqCst) => {
                                reads.fetch_add(1, Ordering::SeqCst);
                                Authorization::Deny
                            }
                            AuthAction::Insert {
                                table_name: "member_input_operations",
                            } => {
                                count.fetch_add(1, Ordering::SeqCst);
                                Authorization::Allow
                            }
                            AuthAction::Transaction {
                                operation: TransactionOperation::Rollback,
                            } if rollback.load(Ordering::SeqCst) => Authorization::Deny,
                            _ => Authorization::Allow,
                        }))
                        .unwrap();
                    let deny = unavailable.clone();
                    let mut first_commit = true;
                    r.fixture
                        .conn
                        .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _| {
                            if std::mem::take(&mut first_commit) {
                                deny.store(true, Ordering::SeqCst);
                                return Err(rusqlite::Error::SqliteFailure(
                                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
                                    None,
                                ));
                            }
                            Ok(())
                        }))
                        .unwrap();

                    let key = "prompt:unknown-commit";
                    let deadline = r.clock.now() + SECOND;
                    r.submit_expiring_at(
                        InputControlOperation::SubmitPrompt(prompt(key, TEXT)),
                        deadline,
                    );
                    let failure = r.replies.pop().unwrap().err().expect(name);
                    assert!(failure.message().contains(key), "{name}: {failure}");
                    assert!(unavailable.load(Ordering::SeqCst), "{name}");
                    assert!(denied_reads.load(Ordering::SeqCst) > 0, "{name}");
                    let url = format!("sqlite:///{}", r.fixture.conn.path().unwrap());
                    let observer = crate::db::connect(&url).unwrap();
                    let committed = storage::find_input(&observer, r.fixture.run.run_id, key)
                        .unwrap()
                        .expect(name);
                    r.submit(InputControlOperation::SubmitPrompt(prompt(key, TEXT)));
                    let pending = r.replies.pop().unwrap().err().expect(name);
                    assert!(pending.message().contains("lookup is pending"), "{name}");

                    if shutdown {
                        r.fixture.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
                        refuse_rollback.store(true, Ordering::SeqCst);
                        unavailable.store(false, Ordering::SeqCst);
                        let result = r
                            .coordinator
                            .fence(&mut r.fixture.conn, r.clock.now() + SECOND);
                        assert!(result.is_err(), "{name}");
                        assert!(!r.fixture.conn.is_autocommit(), "{name}");
                        assert_eq!(
                            storage::get_input(&observer, committed.input_id).unwrap(),
                            committed,
                            "{name}"
                        );
                        refuse_rollback.store(false, Ordering::SeqCst);
                        let stopped = r
                            .coordinator
                            .fence(&mut r.fixture.conn, r.clock.now() + SECOND)
                            .unwrap();
                        assert!(r.fixture.conn.is_autocommit(), "{name}");
                        assert_eq!(stopped, [committed.input_id], "{name}");
                        not_submitted(&r, committed.input_id, "runner_stopped");
                        assert_eq!(inserts.load(Ordering::SeqCst), 1, "{name}");
                        assert!(r.child.written.is_empty(), "{name}");
                        continue;
                    }
                    if outlast_expiry {
                        r.submit(InputControlOperation::SubmitPrompt(prompt(
                            "prompt:later",
                            "later",
                        )));
                        let held = reply(&mut r);
                        assert_eq!(held.status, SubmissionStatus::Held, "{name}");
                        assert!(
                            storage::find_input(&observer, r.fixture.run.run_id, "prompt:later")
                                .unwrap()
                                .is_none(),
                            "{name}"
                        );
                        r.clear_synthetic_screen();
                        r.run_for(Duration::from_secs(2));
                        assert!(r.clock.now() > deadline, "{name}");
                        assert!(denied_reads.load(Ordering::SeqCst) > 1, "{name}");
                        assert!(r.child.written.is_empty(), "{name}");
                        assert_eq!(
                            storage::get_input(&observer, committed.input_id)
                                .unwrap()
                                .state,
                            InputState::Ready,
                            "{name}"
                        );
                    } else {
                        let failure = {
                            r.submit(InputControlOperation::SubmitPrompt(prompt(key, "changed")));
                            r.replies.pop().unwrap().err().expect(name)
                        };
                        assert!(
                            failure.message().contains("conflicting"),
                            "{name}: {failure}"
                        );
                    }
                    assert_eq!(inserts.load(Ordering::SeqCst), 1, "{name}");
                    unavailable.store(false, Ordering::SeqCst);
                    r.clear_synthetic_screen();
                    until(&mut r, |_| {
                        storage::get_input(&observer, committed.input_id)
                            .unwrap()
                            .state
                            == InputState::Accepted
                    });
                    r.run_for(SECOND);
                    assert_eq!(inserts.load(Ordering::SeqCst), 1, "{name}");
                    assert_eq!(r.child.written, format!("{TEXT}\r").as_bytes(), "{name}");
                    assert_eq!(results(&r), [committed.input_id], "{name}");
                }
            }

            #[test]
            fn a_short_immediate_budget_queues_for_a_fresh_attempt() {
                let mut r = runner();
                let deadline = r.clock.now() + SECOND;
                let request = InputControlRequest {
                    identity: ControlIdentity::from_run(&r.fixture.run),
                    expires_at_mono_ns: InputExpiration::capture(deadline, r.clock.as_ref())
                        .unwrap()
                        .monotonic_ns(),
                    operation: InputControlOperation::SubmitPrompt(prompt("prompt:short", TEXT)),
                };
                let Some(InputControlReply::Submission(result)) = r
                    .coordinator
                    .handle_received(&mut r.fixture.conn, request, &r.controller, deadline)
                    .unwrap()
                else {
                    panic!("expected immediate queue admission");
                };
                let id = result.input_id.unwrap();
                assert_eq!(result.status, SubmissionStatus::Queued);
                assert_eq!(result.stage, SubmissionStage::ZeroBytes);
                assert_eq!(
                    row(&r, id).defer_reason.as_deref(),
                    Some("delivery_budget_exhausted")
                );
                assert!(r.child.written.is_empty());
                r.clock.advance(SECOND);
                until(&mut r, |r| row(r, id).state == InputState::Accepted);
                assert_eq!(r.child.written, format!("{TEXT}\r").as_bytes());
            }

            #[test]
            fn changing_an_accepted_disposition_waits_for_the_original_submitted_result() {
                let cases = [
                    ("not submitted", InputDisposition::NotSubmitted),
                    ("abandoned", InputDisposition::AbandonedUncertain),
                ];
                for (name, disposition) in cases {
                    let mut r = runner();
                    let run = r.fixture.run.clone();
                    let owner = run.owner();
                    let request = prompt("prompt:accepted", TEXT);
                    let storage::InputReservation::Inserted(queued) =
                        storage::reserve_input_with_provenance(
                            &mut r.fixture.conn,
                            &owner,
                            &storage::NewInput {
                                operation_key: request.operation_key.clone(),
                                kind: request.input_kind,
                                payload_digest: storage::input_payload_digest(run.run_id, &request),
                            },
                            Some("composer_busy"),
                        )
                        .unwrap()
                    else {
                        panic!("{name}: expected a new receipt");
                    };
                    let id = queued.input_id;
                    storage::begin_deferred_attempt(&mut r.fixture.conn, &owner, id).unwrap();
                    let accepted = storage::record_input_state(
                        &mut r.fixture.conn,
                        &owner,
                        id,
                        InputState::InProgress,
                        InputState::Accepted,
                    )
                    .unwrap();
                    let evidence = "audit:later-pane-review";
                    let reconcile = || {
                        InputControlOperation::Receipt(ReceiptAction::Reconcile {
                            input_id: id,
                            expected: InputState::Accepted,
                            disposition,
                            evidence_ref: evidence.into(),
                        })
                    };
                    let deadline = r.clock.now() + SECOND;
                    r.submit_expiring_at(reconcile(), deadline);
                    assert!(r.replies.is_empty(), "{name}");
                    r.run_for(Duration::from_millis(250));
                    assert!(r.replies.is_empty(), "{name}");
                    assert_eq!(row(&r, id), accepted, "{name}");
                    assert!(results(&r).is_empty(), "{name}");
                    r.clock.advance(SECOND);
                    until(&mut r, |r| !r.replies.is_empty());
                    let failure = r.replies.pop().unwrap().err().expect(name);
                    assert!(
                        failure.message().contains(&format!("input_id={id}")),
                        "{name}: {failure}"
                    );
                    assert_eq!(row(&r, id), accepted, "{name}");

                    r.submit_expiring_at(reconcile(), r.clock.now() + Duration::from_secs(4));
                    assert!(r.replies.is_empty(), "{name}");
                    r.controller
                        .publish_delivery_result(storage::input_delivery_result_cause(
                            id,
                            "submitted",
                            None,
                        ));
                    until(&mut r, |r| !r.replies.is_empty());
                    assert!(
                        matches!(
                            r.replies.pop().unwrap().unwrap(),
                            InputControlReply::Receipt(ReceiptReply::Settled { input_id }) if input_id == id
                        ),
                        "{name}"
                    );
                    let input = row(&r, id);
                    assert_eq!(input.disposition, Some(disposition), "{name}");
                    assert_eq!(input.evidence_ref.as_deref(), Some(evidence), "{name}");
                    storage::test_support::assert_one_inbox_result(&r.fixture.conn, &run, id);
                    let payload = r.payloads("input_delivery_result").pop().expect(name);
                    assert_eq!(payload["stage"], "submitted", "{name}");
                    assert_eq!(payload["cause"], serde_json::Value::Null, "{name}");
                    assert_eq!(
                        payload["delivery"],
                        serde_json::json!({"status":"submitted","method":"profile","reason":null}),
                        "{name}"
                    );
                }
            }

            #[test]
            fn a_queued_over_limit_literal_settles_and_releases_the_next_input() {
                let mut r = limited();
                form(&mut r, true);
                let id = queued(&mut r, "prompt:long", TEXT);
                let next = queued(&mut r, "prompt:short", "x");
                r.clear_synthetic_screen();
                until(&mut r, |r| row(r, next).state == InputState::Accepted);
                not_submitted(&r, id, "plain_limit_exceeded");
                assert_eq!(r.child.written, b"x\r");
            }

            #[test]
            fn composer_hold_reasons_survive_admission_and_zero_byte_refresh() {
                for (reason, frame) in [
                    ("composer_busy", DRAFT),
                    ("composer_geometry_unavailable", b"\x1b[2J\x1b[H".as_slice()),
                ] {
                    for fresh in [true, false] {
                        let mut r = runner();
                        if fresh {
                            r.child.draw(frame.to_vec());
                            drain(&mut r);
                            r.submit(InputControlOperation::SubmitPrompt(prompt(
                                "prompt:test",
                                TEXT,
                            )));
                        } else {
                            start(&mut r);
                            r.child.draw(frame.to_vec());
                        }
                        let result = reply(&mut r);
                        assert_eq!(
                            (result.status, result.stage),
                            (SubmissionStatus::Queued, SubmissionStage::ZeroBytes),
                            "{reason} {fresh}"
                        );
                        let first = result.input_id.unwrap();
                        assert_eq!(result.reason.as_deref(), Some(reason), "{reason} {fresh}");
                        assert_eq!(
                            row(&r, first).defer_reason.as_deref(),
                            Some(reason),
                            "{reason} {fresh}"
                        );
                        let last = queued(&mut r, "prompt:last", "later");
                        r.clear_synthetic_screen();
                        until(&mut r, |r| row(r, first).state == InputState::InProgress);
                        r.child.draw(frame.to_vec());
                        until(&mut r, |r| row(r, first).state == InputState::Ready);
                        assert_eq!(
                            row(&r, first).defer_reason.as_deref(),
                            Some(reason),
                            "{reason} {fresh}"
                        );
                        assert_eq!(row(&r, last).state, InputState::Ready);
                        assert!(r.child.written.is_empty());
                        r.clear_synthetic_screen();
                        until(&mut r, |r| row(r, last).state == InputState::Accepted);
                        assert_eq!(r.child.written, format!("{TEXT}\rlater\r").as_bytes());
                    }
                }
            }

            #[test]
            fn late_immediate_requeue_keeps_the_literal_ahead_of_later_input() {
                let cases = [("new deferred receipt", false), ("existing receipt", true)];
                for (name, reserve_first) in cases {
                    let mut r = configured_with_clock_lead(Duration::ZERO, |_| {});
                    let key = "prompt:requeue";
                    let deadline = r.clock.now() + Duration::from_secs(4);
                    r.submit_expiring_at(
                        InputControlOperation::SubmitPrompt(prompt(key, TEXT)),
                        deadline,
                    );
                    assert!(r.replies.is_empty(), "{name}");
                    let reserved = if reserve_first {
                        until(&mut r, armed);
                        Some(pending_id(&r))
                    } else {
                        None
                    };
                    let tail = queued(&mut r, "prompt:tail", "tail");
                    assert!(r.child.written.is_empty(), "{name}");
                    expire_after_next_commit(&mut r.fixture.conn);
                    r.child.draw(DRAFT.to_vec());
                    until(&mut r, |r| !r.replies.is_empty());
                    let failure = r.replies.pop().unwrap().err().expect(name);
                    assert_eq!(
                        failure.message().lines().next(),
                        Some(CafleetError::DeadlineExceeded.message().as_ref()),
                        "{name}"
                    );
                    let requeued = storage::find_input(&r.fixture.conn, r.fixture.run.run_id, key)
                        .unwrap()
                        .expect(name);
                    assert_eq!(requeued.state, InputState::Ready, "{name}");
                    assert_eq!(requeued.delivery_method, None, "{name}");
                    assert_eq!(requeued.delivery_reason, None, "{name}");
                    if let Some(id) = reserved {
                        assert_eq!(requeued.input_id, id, "{name}");
                    }
                    assert_eq!(queued(&mut r, key, TEXT), requeued.input_id, "{name}");
                    assert!(r.child.written.is_empty(), "{name}");

                    r.clear_synthetic_screen();
                    until(&mut r, |r| row(r, tail).state == InputState::Accepted);
                    r.run_for(SECOND);
                    assert_eq!(
                        r.child.written,
                        format!("{TEXT}\rtail\r").as_bytes(),
                        "{name}"
                    );
                    assert_eq!(results(&r), [requeued.input_id, tail], "{name}");
                }
            }

            #[test]
            fn insufficient_geometry_holds_the_head_without_stalling_until_a_resize() {
                let mut r = configured(|composer| {
                    composer.geometry.margin_columns = 70;
                    composer.geometry.reserved_rows = ReservedRows::Fixed(23);
                });
                let id = queued(&mut r, "prompt:geometry", TEXT);
                assert_eq!(
                    row(&r, id).defer_reason.as_deref(),
                    Some("composer_too_small")
                );
                r.run_for(SECOND);
                r.clock.advance(STALL_BOUND);
                r.run_for(SECOND);
                assert_eq!(row(&r, id).state, InputState::Ready);
                assert!(r.payloads("input_delivery_stalled").is_empty());
                assert!(r.child.written.is_empty());
                r.transport
                    .resize(&mut r.child, TerminalSize { rows: 27, cols: 80 })
                    .unwrap();
                r.clear_synthetic_screen();
                until(&mut r, |r| row(r, id).state == InputState::Accepted);
                assert_eq!(r.child.written, format!("{TEXT}\r").as_bytes());
            }

            #[test]
            fn a_busy_pane_expires_after_one_attempt_and_publishes_once() {
                let (mut r, id) = waiting();
                r.step(Step::HoldPane);
                let start = r.clock.now();
                r.clear_synthetic_screen();
                until(&mut r, |r| row(r, id).state == InputState::Settled);
                assert!(r.clock.now() - start >= DEFERRED_ATTEMPT_BUDGET);
                not_submitted(&r, id, "pane_input_busy");
                r.step(Step::ReleasePane);
                r.run_for(SECOND);
                assert!(r.child.written.is_empty());
                assert_eq!(results(&r), [id]);
            }

            #[test]
            fn an_observer_outage_settles_the_head_at_the_attempt_deadline() {
                let mut r = runner();
                r.child.draw(DRAFT.to_vec());
                drain(&mut r);
                let id = queued(&mut r, "prompt:outage", TEXT);
                r.clear_synthetic_screen();
                drain(&mut r);
                let start = r.clock.now();
                for elapsed in [Duration::ZERO, DEFERRED_ATTEMPT_BUDGET] {
                    r.clock.advance(elapsed);
                    r.controller
                        .observer_failed(
                            crate::runtime::observation::ObservationFailure::Detector,
                            r.clock.as_ref(),
                        )
                        .unwrap();
                    let reply = r
                        .coordinator
                        .advance(
                            &mut r.fixture.conn,
                            &mut r.transport,
                            &mut r.human,
                            &mut r.child,
                            &r.controller,
                            r.clock.now() + DEFERRED_ATTEMPT_BUDGET,
                        )
                        .unwrap();
                    assert!(reply.is_none(), "{elapsed:?}");
                    if elapsed.is_zero() {
                        let head = r.coordinator.queue.front().unwrap();
                        assert_eq!(head.attempt_deadline, Some(start + DEFERRED_ATTEMPT_BUDGET));
                    }
                }
                not_submitted(&r, id, "observer_unavailable");
                assert!(r.child.written.is_empty());
            }

            #[test]
            fn external_settlement_of_a_nonhead_receipt_fences_the_queue() {
                let (mut r, _) = waiting();
                let tail = queued(&mut r, "prompt:tail", "next");
                storage::settle_zero_byte_deferred(
                    &mut r.fixture.conn,
                    &r.fixture.run.owner(),
                    tail,
                    InputState::Ready,
                    "target_inactive",
                )
                .unwrap();
                let failure = r
                    .coordinator
                    .queue_housekeeping(&mut r.fixture.conn, &r.controller)
                    .unwrap_err();
                assert!(
                    failure
                        .message()
                        .contains(&format!("queued input {tail} changed to settled"))
                );
                assert!(r.coordinator.input_fenced && r.coordinator.deferred_failed());
                assert!(r.child.written.is_empty());
            }

            const MOVE: &str =
                "UPDATE member_placements SET mux_session='other' WHERE member_id=?1";

            #[test]
            fn a_moved_or_deregistered_member_cancels_the_head_before_writing() {
                let inactive = "UPDATE members SET status='deregistered' WHERE member_id=?1";
                for (sql, reason) in [(MOVE, "target_changed"), (inactive, "target_inactive")] {
                    let (mut r, id) = waiting();
                    if sql == inactive {
                        r.clear_synthetic_screen();
                        until(&mut r, |r| r.coordinator.active_deferred().is_some());
                    }
                    r.fixture
                        .conn
                        .execute(sql, [r.fixture.run.member_id])
                        .unwrap();
                    r.coordinator
                        .queue_housekeeping(&mut r.fixture.conn, &r.controller)
                        .unwrap();
                    not_submitted(&r, id, reason);
                    assert!(r.child.written.is_empty(), "{reason}");
                }
            }

            #[test]
            fn permanent_settlement_failure_fences_followers() {
                let (mut r, id) = waiting();
                let later = queued(&mut r, "prompt:later", "next");
                r.fixture
                    .conn
                    .execute(MOVE, [r.fixture.run.member_id])
                    .unwrap();
                r.fixture
                    .conn
                    .authorizer(Some(|context: AuthContext<'_>| {
                        if matches!(
                            context.action,
                            AuthAction::Update {
                                table_name: "member_input_operations",
                                ..
                            }
                        ) {
                            Authorization::Deny
                        } else {
                            Authorization::Allow
                        }
                    }))
                    .unwrap();
                let error = r
                    .coordinator
                    .queue_housekeeping(&mut r.fixture.conn, &r.controller)
                    .unwrap_err();
                assert!(error.message().contains("not authorized"), "{error:?}");
                assert!(r.coordinator.input_fenced && r.coordinator.deferred_failed());
                assert!(r.coordinator.finalization.is_none());
                r.fixture
                    .conn
                    .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
                    .unwrap();
                r.clear_synthetic_screen();
                r.run_for(SECOND);
                assert_eq!(row(&r, id).state, InputState::Ready);
                assert_eq!(row(&r, later).state, InputState::Ready);
                assert!(r.child.written.is_empty());
            }

            #[test]
            fn shutdown_distinguishes_active_zero_byte_and_written_attempts() {
                for written in [false, true] {
                    let (mut r, id) = waiting();
                    r.clear_synthetic_screen();
                    until(&mut r, |r| row(r, id).state == InputState::InProgress);
                    if written {
                        until(&mut r, |r| !r.child.written.is_empty());
                    }
                    assert_eq!(
                        r.coordinator
                            .fence(&mut r.fixture.conn, r.clock.now() + SECOND)
                            .unwrap(),
                        [id],
                        "written={written}"
                    );
                    if written {
                        assert_eq!(r.child.written, TEXT.as_bytes());
                        let stored = row(&r, id);
                        assert_eq!(stored.state, InputState::Uncertain);
                        assert_eq!(stored.stop_cause, Some(StopCause::RunnerStopped));
                    } else {
                        assert!(r.child.written.is_empty());
                        not_submitted(&r, id, "runner_stopped");
                    }
                }
            }

            #[test]
            fn an_uncertain_write_stalls_only_the_blocker_until_reconciliation() {
                let (mut r, id) = waiting();
                let later = queued(&mut r, "prompt:next", "next");
                r.clear_synthetic_screen();
                until(&mut r, |r| !r.child.written.is_empty());
                fail_next_write(&mut r);
                until(&mut r, |r| row(r, id).state == InputState::Uncertain);
                let cause = row(&r, id).stop_cause.unwrap();
                assert_eq!(cause, StopCause::WriteFailed);
                r.clear_synthetic_screen();
                r.run_for(SECOND);
                assert_eq!(r.eligibility(), InputEligibility::ComposerEmpty);
                assert_eq!(results(&r), [id]);
                assert_eq!(
                    r.payloads("input_delivery_result")[0]["cause"],
                    serde_json::json!({"kind": cause.as_str()})
                );
                assert!(r.payloads("input_delivery_stalled").is_empty());
                r.clock.advance(STALL_BOUND);
                r.run_for(SECOND);
                let stalls = r.payloads("input_delivery_stalled");
                assert_eq!(stalls.len(), 1);
                assert_eq!(stalls[0]["blocked_by_input_id"], id);
                assert!(stalls[0]["input_id"].is_null());
                assert_eq!(
                    stalls[0]["director_action"]["kind"],
                    "reconcile_uncertain_input"
                );
                assert_eq!(row(&r, later).state, InputState::Ready);
                assert_eq!(r.child.written, TEXT.as_bytes());
                reconcile(
                    &mut r,
                    id,
                    InputState::Uncertain,
                    InputDisposition::AbandonedUncertain,
                );
                until(&mut r, |r| r.child.written.len() > TEXT.len());
                r.child.draw(synthetic_composer_echo("next"));
                until(&mut r, |r| row(r, later).state == InputState::Accepted);
                r.run_for(SECOND);
                assert_eq!(r.child.written, format!("{TEXT}next\r").as_bytes());
                assert_eq!(results(&r), [id, later]);
            }
        }
    }

    mod live_input {
        use crate::broker::runtime::PermissionDecision::{self, Allow, Deny};
        use crate::coding_agent::test_support::{
            ComposerCase, PermissionScenario, SYNTHETIC_VERSION, gated_fixture_form,
            gated_reason_dialog, inspection_fixture_form, question_fixture_form,
        };
        use crate::runtime::input::*;
        use crate::runtime::service::test_support::input_service::SYNTHETIC_EMPTY;
        use crate::runtime::service::test_support::scenario::{NativeScreen, Runner, screen_bytes};
        use crate::runtime::test_support::VIRTUAL_LEAD;
        use crate::time::Clock as _;

        const PRIVATE: &str = "PRIVATE_INSPECTION_OPERATION";
        type Opening = (i64, i64, i64, i64);

        fn synthetic(permission: PermissionScenario) -> Runner {
            let mut r = Runner::build(
                Some(BehaviorOverride {
                    permission: Some(permission),
                    composer: Some(ComposerCase::default()),
                }),
                NativeScreen {
                    backend: CodingAgent::Codex,
                    version: SYNTHETIC_VERSION.into(),
                    size: TerminalSize { rows: 24, cols: 80 },
                },
                SYNTHETIC_EMPTY.to_vec(),
                None,
                None,
                VIRTUAL_LEAD,
            );
            r.turn();
            r
        }

        fn drain(r: &mut Runner) -> std::result::Result<InputDrain, InputFailure> {
            let until = r.clock.now() + Duration::from_secs(5);
            r.coordinator.progress_with_manual(&mut r.transport, |t| {
                t.quiesce_for_input(
                    &mut r.human,
                    &mut r.child,
                    &mut r.display,
                    &mut r.controller.observer(&r.writer, r.clock.as_ref()),
                    until,
                )
            })
        }

        fn quiet(r: &mut Runner) {
            for _ in 0..50 {
                r.await_writer();
                r.controller
                    .poll(&r.transport.snapshot(), &r.writer, r.clock.as_ref())
                    .unwrap();
                if matches!(drain(r).unwrap(), InputDrain::Quiescent) {
                    return;
                }
                r.clock.advance(Duration::from_millis(2));
            }
            panic!("input did not quiesce");
        }

        fn open(r: &mut Runner, frame: Vec<u8>) -> Opening {
            r.child.draw(frame);
            opening(r)
        }

        fn opening(r: &mut Runner) -> Opening {
            quiet(r);
            r.clock.advance(Duration::from_millis(300));
            quiet(r);
            r.await_writer();
            r.fixture
                .conn
                .query_row(
                    "SELECT e.event_id,e.interaction_id,e.message_id,i.episode_seq
                 FROM member_runtime_events e JOIN member_interactions i USING(interaction_id)
                 WHERE e.kind='interaction_opened' AND i.closed_at IS NULL AND e.run_id=?1",
                    [r.fixture.run.run_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .unwrap()
        }

        fn inspect_received(
            r: &mut Runner,
            ids: Opening,
            deadline: Instant,
        ) -> std::result::Result<PermissionInspection, InputFailure> {
            let input = PermissionInspectInput {
                event_id: ids.0,
                interaction_id: ids.1,
                director_member_id: r.fixture.run.director_member_id,
            };
            let reply = r.coordinator.inspect_received(
                &mut r.fixture.conn,
                input,
                (&r.controller, &mut r.transport),
                deadline,
            )?;
            let InputControlReply::Inspection(view) = reply else {
                panic!("inspection reply required");
            };
            Ok(*view)
        }

        fn inspect(r: &mut Runner, ids: Opening) -> PermissionInspection {
            quiet(r);
            let view = inspect_received(r, ids, r.clock.now() + Duration::from_secs(5)).unwrap();
            assert_eq!(
                (
                    view.event_id,
                    view.interaction_id,
                    view.message_id,
                    view.episode_seq
                ),
                ids
            );
            view
        }

        fn answer(view: &PermissionInspection, key: AnswerKey) -> PermissionRespondInput {
            PermissionRespondInput {
                event_id: view.event_id,
                interaction_id: view.interaction_id,
                director_member_id: view.director_member_id,
                expected_run_id: view.run_id,
                expected_owner_epoch: view.owner_epoch,
                request_token: view.request_token.clone().expect("tested answer"),
                key,
            }
        }

        fn respond(r: &mut Runner, input: &PermissionRespondInput) {
            assert!(r.replies.is_empty());
            quiet(r);
            r.submit(InputControlOperation::PermissionRespond(input.clone()));
        }

        fn until(r: &mut Runner, done: impl Fn(&Runner) -> bool) {
            for _ in 0..4000 {
                if done(r) {
                    return;
                }
                assert!(r.replies.is_empty(), "reply before expected progress");
                r.turn();
            }
            panic!("input did not progress within the turn budget");
        }

        fn written(r: &mut Runner, expected: &[u8]) {
            until(r, |r| r.child.written.len() >= expected.len());
            assert_eq!(r.child.written, expected);
        }

        fn reply(r: &mut Runner) -> Result<InputControlReply> {
            until(r, |r| !r.replies.is_empty());
            assert_eq!(r.replies.len(), 1);
            r.replies.pop().unwrap()
        }

        fn no_receipts(r: &Runner) {
            let count: i64 = r
                .fixture
                .conn
                .query_row("SELECT COUNT(*) FROM member_input_operations", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0);
        }

        fn response(r: &mut Runner, status: SubmissionStatus) -> PermissionResponseResult {
            let InputControlReply::PermissionResponse(result) = reply(r).unwrap() else {
                panic!("response reply required");
            };
            let stage = match status {
                SubmissionStatus::Accepted => SubmissionStage::Submitted,
                SubmissionStatus::Uncertain => SubmissionStage::Partial,
                SubmissionStatus::Rejected => SubmissionStage::ZeroBytes,
                _ => panic!("unexpected answer status"),
            };
            assert_eq!(result.submission.status, status);
            assert_eq!(result.submission.stage, stage);
            assert_eq!(result.submission.input_id, None);
            no_receipts(r);
            result
        }

        fn refused(r: &mut Runner, input: &PermissionRespondInput) {
            let before = r.child.written.clone();
            respond(r, input);
            assert!(reply(r).is_err());
            assert_eq!(r.child.written, before);
            no_receipts(r);
        }

        fn rejected(r: &mut Runner, input: &PermissionRespondInput, reason: &str) {
            let before = r.child.written.clone();
            respond(r, input);
            let result = response(r, SubmissionStatus::Rejected);
            assert_eq!(result.key, input.key);
            assert_eq!(result.submission.reason.as_deref(), Some(reason));
            assert_eq!(r.child.written, before);
        }

        fn permission(r: &mut Runner) -> Opening {
            open(r, inspection_fixture_form(PRIVATE, "synthetic-only"))
        }

        fn allow(r: &mut Runner) -> PermissionRespondInput {
            let ids = permission(r);
            answer(&inspect(r, ids), AnswerKey::Decision(Allow))
        }

        fn arm(r: &mut Runner, key: &str) -> i64 {
            r.submit(prompt(key));
            until(r, |r| {
                r.coordinator
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.phase == InputPhase::Armed)
            });
            let id = r.coordinator.reserved_attempt().unwrap().receipt_id();
            assert_eq!(
                storage::get_input(&r.fixture.conn, id).unwrap().state,
                storage::InputState::InProgress
            );
            id
        }

        fn prompt(key: &str) -> InputControlOperation {
            InputControlOperation::SubmitPrompt(SubmitInput {
                operation_key: key.into(),
                input_kind: storage::InputKind::Prompt,
                literal: "ordinary fixture".into(),
            })
        }

        #[test]
        fn inspection_preserves_the_armed_writer_and_keeps_sensitive_data_private() {
            let mut r = synthetic(PermissionScenario::Inspection);
            let id = arm(&mut r, "prompt:armed");
            let row = storage::get_input(&r.fixture.conn, id).unwrap();
            let ids = permission(&mut r);
            let view = inspect(&mut r, ids);
            let run = &r.fixture.run;
            assert_eq!(
                (view.run_id, view.owner_epoch),
                (run.run_id, run.owner_epoch)
            );
            assert_eq!(
                (view.member_id, view.fleet_id),
                (run.member_id, run.fleet_id)
            );
            assert_eq!(view.director_member_id, run.director_member_id);
            assert_eq!(
                view.classification,
                Some(storage::InteractionClass::PermissionRequest)
            );
            assert_eq!(view.supported_decisions, [Allow, Deny]);
            assert_eq!(view.answer_capability, storage::Coverage::Tested);
            let token = view.request_token.unwrap();
            assert_eq!(token.len(), 64);
            let event = storage::get_event(&r.fixture.conn, ids.0).unwrap().event;
            for evidence in [&event.payload_json["evidence"], &view.evidence] {
                for field in ["operation", "choices", "excerpt"] {
                    assert!(evidence[field].is_null(), "{field}");
                }
            }
            let stored: String = r
                .fixture
                .conn
                .query_row(
                    "SELECT evidence_json FROM member_interactions WHERE interaction_id=?1",
                    [ids.1],
                    |row| row.get(0),
                )
                .unwrap();
            let message = crate::broker::get_message(&r.fixture.conn, ids.2).unwrap();
            for text in [
                stored,
                message.text,
                view.evidence.to_string(),
                event.payload_json.to_string(),
            ] {
                assert!(!text.contains(&token) && !text.contains(PRIVATE));
            }
            let deadline = r.clock.now() + Duration::from_secs(1);
            let stale = inspect_received(&mut r, ids, deadline).unwrap();
            assert!(stale.request_token.is_none() && stale.supported_decisions.is_empty());
            assert_eq!(inspect(&mut r, ids).request_token.unwrap(), token);
            assert_eq!(storage::get_input(&r.fixture.conn, id).unwrap(), row);
            assert!(
                r.coordinator
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.phase == InputPhase::Armed)
            );
            assert!(r.child.written.is_empty());
        }

        #[test]
        fn incompatible_frames_cannot_revive_an_old_token() {
            let mut r = synthetic(PermissionScenario::Inspection);
            let ids = permission(&mut r);
            let first = answer(&inspect(&mut r, ids), AnswerKey::Decision(Allow));
            r.child
                .draw(inspection_fixture_form(PRIVATE, "missing-focus"));
            quiet(&mut r);
            assert!(r.controller.current_request().is_none());
            r.child
                .draw(inspection_fixture_form(PRIVATE, "synthetic-only"));
            refused(&mut r, &first);
            let next = inspect(&mut r, ids);
            assert_ne!(next.request_token.as_ref().unwrap(), &first.request_token);
            r.child
                .draw(inspection_fixture_form(PRIVATE, "synthetic-alt"));
            let changed = inspect(&mut r, ids);
            assert!(changed.request_token.is_none());
            assert!(changed.supported_decisions.is_empty());
            r.clear_synthetic_screen();
            quiet(&mut r);
            r.clock.advance(Duration::from_millis(300));
            quiet(&mut r);
            let replacement = open(&mut r, inspection_fixture_form(PRIVATE, "synthetic-alt"));
            assert_ne!(replacement, ids);
            let changed = inspect(&mut r, replacement);
            assert!(changed.request_token.is_some());
            assert_ne!(next.request_token, changed.request_token);
            assert_eq!(changed.supported_decisions, [Allow]);
            assert_eq!(
                changed.answer_rule_id.as_deref(),
                Some("inspection-alternate-allow")
            );
            assert!(r.child.written.is_empty());
        }

        #[test]
        fn expired_or_closed_requests_provide_no_authority() {
            let mut r = synthetic(PermissionScenario::Inspection);
            let ids = permission(&mut r);
            let input = answer(&inspect(&mut r, ids), AnswerKey::Decision(Allow));
            let mut stale = input.clone();
            stale.expected_owner_epoch += 1;
            refused(&mut r, &stale);
            quiet(&mut r);
            let now = r.clock.now();
            assert!(inspect_received(&mut r, ids, now).is_err());
            let fresh = answer(&inspect(&mut r, ids), AnswerKey::Decision(Allow));
            refused(&mut r, &input);
            r.fixture.conn.execute(
                "UPDATE member_interactions SET closed_at=?1,close_reason='not_visible' WHERE interaction_id=?2",
                rusqlite::params![r.clock.wall_stamp(), ids.1],
            ).unwrap();
            refused(&mut r, &fresh);
            quiet(&mut r);
            let deadline = now + Duration::from_secs(1);
            assert!(inspect_received(&mut r, ids, deadline).is_err());
        }

        #[test]
        fn failed_entropy_issues_no_token() {
            struct NoEntropy;
            impl RequestTokenSource for NoEntropy {
                fn fill(&mut self, _: &mut [u8; 32]) -> Result<()> {
                    Err(error("entropy unavailable"))
                }
            }
            let mut r = synthetic(PermissionScenario::Inspection);
            let ids = permission(&mut r);
            r.coordinator.services.token_source = Box::new(NoEntropy);
            let deadline = r.clock.now() + Duration::from_secs(1);
            let failure = inspect_received(&mut r, ids, deadline).err().unwrap();
            assert!(failure.source.message().contains("entropy unavailable"));
            assert!(r.coordinator.current_request.is_none());
            assert!(r.child.written.is_empty());
        }

        #[test]
        fn losing_the_owner_inode_revokes_the_token_even_after_restoration() {
            let mut r = synthetic(PermissionScenario::Inspection);
            let ids = permission(&mut r);
            let first = answer(&inspect(&mut r, ids), AnswerKey::Decision(Allow));
            let run = &r.fixture.run;
            let lock = RuntimePaths::for_run(&run.database_identity_json, run.run_id)
                .unwrap()
                .owner_lock;
            let backup = lock.with_extension("backup");
            quiet(&mut r);
            std::fs::rename(&lock, &backup).unwrap();
            let deadline = r.clock.now() + Duration::from_secs(1);
            let lost = inspect_received(&mut r, ids, deadline);
            std::fs::rename(backup, lock).unwrap();
            assert!(lost.is_err());
            refused(&mut r, &first);
        }

        #[test]
        fn observation_gap_revokes_the_original_token() {
            let mut r = synthetic(PermissionScenario::Inspection);
            let first = allow(&mut r);
            r.controller
                .observer_failed(ObservationFailure::Parser, r.clock.as_ref())
                .unwrap();
            assert!(r.controller.current_request().is_none());
            drain(&mut r).unwrap();
            r.submit(InputControlOperation::PermissionRespond(first.clone()));
            assert!(reply(&mut r).is_err());
            assert!(r.child.written.is_empty());
            assert_ne!(allow(&mut r).request_token, first.request_token);
        }

        #[test]
        fn permission_inspection_current_authority_has_no_debug_or_serialized_representation() {
            assert_not_impl!(CurrentRequest: std::fmt::Debug, serde::Serialize);
        }

        #[test]
        fn claude_cursor_transit_keeps_authority_until_a_form_row_changes() {
            let mut r = Runner::new("claude-2.1.302-idle-composer-1", None);
            r.turn();
            let ids = open(&mut r, screen_bytes("claude-2.1.302-default-permission-1"));
            let first = inspect(&mut r, ids);
            let generation = r.controller.request_generation();
            let blink = |row| {
                format!("\x1b[H\r\x1b[{row}B\x1b[38;5;246m●\x1b[39m\x1b[80;1H\x1b[23;2H")
                    .into_bytes()
            };
            r.child.draw(blink(9));
            assert_eq!(inspect(&mut r, ids).request_token, first.request_token);
            assert_eq!(r.controller.request_generation(), generation);
            r.child.draw(blink(21));
            refused(&mut r, &answer(&first, AnswerKey::Decision(Allow)));
            assert!(r.controller.request_generation() > generation);
        }

        #[test]
        fn claude_inspection_refuses_a_different_opening_rule_with_the_same_live_choices() {
            let mut r = Runner::new("claude-2.1.302-default-permission-1", None);
            let ids = opening(&mut r);
            let input = answer(&inspect(&mut r, ids), AnswerKey::Decision(Allow));
            let conn = &r.fixture.conn;
            let mut payload = storage::get_event(conn, ids.0).unwrap().event.payload_json;
            let mut evidence = payload["evidence"].clone();
            evidence["rule_id"] = "claude-read-file-permission".into();
            let evidence = storage::metadata_evidence(&evidence).unwrap();
            payload["evidence"] = evidence.clone();
            let payload = payload.to_string();
            conn.execute(
                "UPDATE member_runtime_events SET payload_json=?2 WHERE event_id=?1",
                rusqlite::params![ids.0, payload],
            )
            .unwrap();
            conn.execute(
                "UPDATE messages SET text=?2 WHERE message_id=?1",
                rusqlite::params![ids.2, payload],
            )
            .unwrap();
            conn.execute(
                "UPDATE member_interactions SET evidence_json=?2, evidence_digest=?3 WHERE interaction_id=?1",
                rusqlite::params![ids.1, evidence.to_string(), evidence["evidence_digest"].as_str().unwrap()],
            ).unwrap();
            let view = inspect(&mut r, ids);
            assert!(view.request_token.is_none());
            assert!(view.supported_decisions.is_empty() && view.supported_choices.is_empty());
            refused(&mut r, &input);
        }

        #[test]
        fn complete_codex_approvals_offer_authority_until_the_footer_is_clipped() {
            use crate::coding_agent::detector::test_support::{bundled_screen, fixture_bytes};

            for (id, footer) in [
                ("codex-0.177.3-exec-approval-tmux-130", 46),
                ("codex-0.177.3-exec-approval-herdr-232", 43),
                ("codex-0.177.3-exec-approval-wrapped-resized-tmux-90", 46),
            ] {
                let mut r = Runner::new(id, None);
                let capture = serde_json::from_str(&bundled_screen(id)).unwrap();
                let frame = fixture_bytes(&capture, |_| {}, true, Some((footer - 1, 2)));
                let ids = open(&mut r, frame);
                let view = inspect(&mut r, ids);
                assert!(view.request_token.is_some(), "{id}");
                assert_eq!(view.supported_decisions, [Allow, Deny], "{id}");
                r.child
                    .draw(format!("\x1b[{footer};1H\x1b[2K").into_bytes());
                let view = inspect(&mut r, ids);
                assert!(view.request_token.is_none(), "{id}");
                assert!(view.supported_decisions.is_empty(), "{id}");
                assert!(r.child.written.is_empty(), "{id}");
            }
        }

        #[test]
        fn pending_output_blocks_admission_until_a_fresh_drain() {
            let mut r = synthetic(PermissionScenario::Inspection);
            let input = allow(&mut r);
            let mut bytes = b"\x1b[".to_vec();
            bytes.extend(b"0;".repeat(8500));
            bytes.push(b'm');
            r.child.draw(bytes);
            assert!(matches!(drain(&mut r).unwrap(), InputDrain::Pending));
            r.submit(InputControlOperation::PermissionRespond(input.clone()));
            let err = reply(&mut r).err().unwrap();
            assert!(err.message().contains("terminal output still arriving"));
            no_receipts(&r);
            assert!(r.child.written.is_empty());
            respond(&mut r, &input);
            assert!(r.replies.is_empty() && r.coordinator.pending.is_some());
        }

        #[test]
        fn manual_input_revokes_tokens_even_when_forwarding_fails() {
            let mut r = synthetic(PermissionScenario::Inspection);
            let first = allow(&mut r);
            r.human.chunks.push_back(b"x".to_vec());
            r.child.before_next_write = Some(Box::new(|| Err(ErrorKind::BrokenPipe.into())));
            assert!(drain(&mut r).is_err());
            assert_eq!(r.coordinator.manual_generation, 1);
            assert!(r.coordinator.current_request.is_none());
            assert!(r.child.written.is_empty());
            quiet(&mut r);
            assert_eq!(r.child.written, b"x");
            refused(&mut r, &first);

            let next = allow(&mut r);
            let pointer = b"\x1b[<0;10;20M";
            r.human.chunks.push_back(pointer.to_vec());
            quiet(&mut r);
            assert_eq!(r.transport.human_generation(), 1);
            assert_eq!(r.transport.pointer_generation(), pointer.len() as u64);
            refused(&mut r, &next);
            assert_eq!(r.child.written, b"x\x1b[<0;10;20M");
        }

        #[test]
        fn untouched_answer_stage_retries_without_repeating_the_first_byte() {
            for (name, invalidate) in [("fresh validation", false), ("manual input", true)] {
                let mut r = synthetic(PermissionScenario::Inspection);
                let input = allow(&mut r);
                respond(&mut r, &input);
                written(&mut r, b"y");
                let deadline = r.coordinator.pending.as_ref().unwrap().deadline;
                r.child.before_next_write = Some(Box::new(|| Err(ErrorKind::WouldBlock.into())));
                until(&mut r, |r| r.child.before_next_write.is_none());
                assert_eq!(
                    r.coordinator.pending.as_ref().unwrap().deadline,
                    deadline,
                    "{name}"
                );
                assert_eq!(r.child.written, b"y", "{name}");
                if invalidate {
                    r.human.chunks.push_back(b"x".to_vec());
                    response(&mut r, SubmissionStatus::Uncertain);
                    assert_eq!(r.child.written, b"yx", "{name}");
                } else {
                    response(&mut r, SubmissionStatus::Accepted);
                    assert_eq!(r.child.written, b"y\r", "{name}");
                }
                no_receipts(&r);
            }
        }

        #[test]
        fn positive_short_answer_never_writes_the_tail_or_permits_a_repeat() {
            let mut r = synthetic(PermissionScenario::InspectionShortFinal);
            let input = allow(&mut r);
            respond(&mut r, &input);
            written(&mut r, b"y");
            r.child.write_limit = Some(1);
            let result = response(&mut r, SubmissionStatus::Uncertain);
            assert_eq!(result.submission.reason.as_deref(), Some("short_write"));
            rejected(
                &mut r,
                &input,
                "an answer was already sent for this episode",
            );
            r.turn();
            assert_eq!(r.child.written, b"yo");
        }

        #[test]
        fn untested_claude_question_has_no_token_or_choices() {
            let mut r = Runner::new("claude-2.1.322-ask-single-tmux-120-1", None);
            let ids = opening(&mut r);
            let view = inspect(&mut r, ids);
            assert_eq!(
                view.classification,
                Some(storage::InteractionClass::Question)
            );
            assert_eq!(view.answer_capability, storage::Coverage::Unknown);
            assert_eq!(
                view.capability_reason.as_deref(),
                Some("question has no tested answer")
            );
            assert!(view.supported_choices.is_empty() && view.request_token.is_none());
        }

        fn choice(id: &str) -> AnswerKey {
            AnswerKey::Choice(id.into())
        }

        fn prime_alternate(r: &mut Runner, frame: &[u8]) {
            r.child
                .draw([b"\x1b[?47h".as_slice(), frame, b"\x1b[?47l"].concat());
        }

        #[test]
        fn question_lists_tested_choices_and_accepts_one_ungated_answer() {
            let mut r = synthetic(PermissionScenario::Question);
            let ids = open(&mut r, question_fixture_form(&["accept"]));
            let view = inspect(&mut r, ids);
            assert_eq!(
                serde_json::to_value(&view.supported_choices).unwrap(),
                serde_json::json!([
                    {"choice_id":"decline","label":"Keep current","scope":"persistent"},
                    {"choice_id":"later","label":"Ask later","scope":"persistent"}
                ])
            );
            rejected(
                &mut r,
                &answer(&view, AnswerKey::Decision(Allow)),
                "decision answers apply only to permission requests",
            );
            rejected(
                &mut r,
                &answer(&view, choice("accept")),
                "choice accept has no tested answer for this question",
            );
            let input = answer(&view, choice("later"));
            respond(&mut r, &input);
            assert_eq!(
                response(&mut r, SubmissionStatus::Accepted).key,
                choice("later")
            );
            rejected(
                &mut r,
                &input,
                "an answer was already sent for this episode",
            );
            assert_eq!(r.child.written, b"3");
        }

        #[test]
        fn gated_choice_enters_only_after_matching_focus() {
            for (blank, status, expected) in [
                (false, SubmissionStatus::Accepted, b"\x0e\r".as_slice()),
                (true, SubmissionStatus::Uncertain, b"\x0e"),
            ] {
                let mut r = synthetic(PermissionScenario::Question);
                prime_alternate(&mut r, &question_fixture_form(&["decline"]));
                let ids = open(&mut r, question_fixture_form(&["accept"]));
                let input = answer(&inspect(&mut r, ids), choice("decline"));
                respond(&mut r, &input);
                written(&mut r, b"\x0e");
                r.turn();
                assert_eq!(r.child.written, b"\x0e", "{blank}");
                if blank {
                    r.child.draw(b"\x1b[2J".to_vec());
                }
                r.child.draw(b"\x1b[?47h".to_vec());
                response(&mut r, status);
                assert_eq!(r.child.written, expected, "{blank}");
            }
        }

        #[test]
        fn claude_check_stops_after_ctrl_n_if_the_screen_was_blank() {
            let mut r = Runner::new("claude-2.1.346-auto-check-no-tmux-130", None);
            let ids = opening(&mut r);
            let input = answer(&inspect(&mut r, ids), AnswerKey::Decision(Allow));
            respond(&mut r, &input);
            written(&mut r, b"\x0e");
            r.child.draw(b"\x1b[2J".to_vec());
            r.child
                .draw(screen_bytes("claude-2.1.346-auto-check-yes-tmux-130"));
            response(&mut r, SubmissionStatus::Uncertain);
            rejected(
                &mut r,
                &input,
                "an answer was already sent for this episode",
            );
            assert_eq!(r.child.written, b"\x0e");
        }

        #[test]
        fn a_choice_cannot_answer_a_permission_request() {
            let mut r = synthetic(PermissionScenario::Question);
            let ids = permission(&mut r);
            let input = answer(&inspect(&mut r, ids), choice("decline"));
            respond(&mut r, &input);
            let result = response(&mut r, SubmissionStatus::Rejected);
            assert_eq!(result.key, input.key);
            assert_eq!(
                result.submission.reason.as_deref(),
                Some("choice answers apply only to question interactions")
            );
            assert_eq!(result.submission.output_seq, Some(r.transport.screen_seq()));
            assert!(r.child.written.is_empty());
        }

        fn gated(focus: &str, decision: PermissionDecision) -> Runner {
            let mut r = synthetic(PermissionScenario::Gated);
            let ids = open(&mut r, gated_fixture_form(PRIVATE, focus));
            let input = answer(&inspect(&mut r, ids), AnswerKey::Decision(decision));
            respond(&mut r, &input);
            r
        }

        #[test]
        fn unmet_first_gate_refuses_before_writing() {
            let mut r = gated("deny", Allow);
            assert!(reply(&mut r).is_err());
            assert!(r.child.written.is_empty());
            no_receipts(&r);
        }

        #[test]
        fn unchanged_focus_waits_until_the_response_deadline() {
            let mut r = gated("allow", Deny);
            written(&mut r, b"h");
            let deadline = r.coordinator.pending.as_ref().unwrap().deadline;
            r.clock
                .advance(deadline - r.clock.now() - Duration::from_millis(150));
            r.turn();
            assert!(r.replies.is_empty());
            response(&mut r, SubmissionStatus::Uncertain);
            assert_eq!(r.child.written, b"h");
        }

        #[test]
        fn unexpected_focus_stops_the_answer_before_enter() {
            let mut r = gated("allow", Deny);
            written(&mut r, b"h");
            r.child.draw(gated_fixture_form(PRIVATE, "always"));
            response(&mut r, SubmissionStatus::Uncertain);
            assert_eq!(r.child.written, b"h");
        }

        #[test]
        fn continuation_requires_the_same_episode_and_no_intervening_input() {
            for case in ["new episode", "manual input", "nonempty reason", "blank"] {
                let mut r = synthetic(PermissionScenario::Gated);
                prime_alternate(&mut r, &gated_fixture_form(PRIVATE, "deny"));
                let ids = open(&mut r, gated_fixture_form(PRIVATE, "allow"));
                let input = answer(&inspect(&mut r, ids), AnswerKey::Decision(Deny));
                respond(&mut r, &input);
                written(&mut r, b"h");
                r.child.draw(b"\x1b[?47h".to_vec());
                written(&mut r, b"h\r");
                if case == "new episode" {
                    let old = r.controller.active_episode_seq().unwrap();
                    open(&mut r, gated_fixture_form("OTHER", "deny"));
                    assert_ne!(r.controller.active_episode_seq(), Some(old), "{case}");
                }
                if case == "manual input" {
                    r.human.chunks.push_back(b"x".to_vec());
                }
                if case == "blank" {
                    r.child.draw(b"\x1b[2J".to_vec());
                }
                r.child.draw(gated_reason_dialog(
                    (case == "nonempty reason").then_some("reason"),
                ));
                response(&mut r, SubmissionStatus::Uncertain);
                let expected: &[u8] = if case == "manual input" {
                    b"h\rx"
                } else {
                    b"h\r"
                };
                assert_eq!(r.child.written, expected, "{case}");
            }
        }

        fn opencode_resize_prompt(
            cols: u16,
            compact: bool,
            focused: PermissionDecision,
        ) -> Vec<u8> {
            const COMMAND: &str = "/usr/bin/touch CF275_ALLOW.executed";
            const MENU: &str = "\x1b[48;2;32;32;32m";
            const FOCUS: &str = "\x1b[48;2;35;52;75m";
            let inset = if compact { "" } else { "  " };
            let heading = if compact {
                "# Shell command"
            } else {
                "   # Shell command"
            };
            let box_width = usize::from(cols) - if compact { 1 } else { 4 };
            let boxed = |label: &str| {
                format!("\x1b[48;2;20;20;20m{label:<box_width$}\x1b[38;2;32;32;32m█\x1b[0m")
            };
            let controls = if compact {
                "  pgup/pgdn scroll"
            } else {
                "  ⇆ select  enter confirm  esc reject"
            };
            let (allow, reject) = match focused {
                PermissionDecision::Allow => (FOCUS, MENU),
                PermissionDecision::Deny => (MENU, FOCUS),
            };
            format!(
                "\x1b[2J\x1b[15;1H{inset}△ Permission required\r\n{}\r\n{}\r\n{}\r\n\
                 {MENU}{inset} {allow}Allow once{MENU}   Always allow   {reject}Reject{MENU}{controls}\x1b[0m",
                boxed(heading),
                boxed(&format!("{inset}$ {COMMAND}")),
                boxed(""),
            )
            .into_bytes()
        }

        #[test]
        fn resized_denial_keeps_the_opening_and_requires_compact_empty_confirmation() {
            const COMPACT_REASON: &str = "\x1b[8;1H△ Reject permission\r\n\r\nTell OpenCode what to do differently\r\n\r\nenter reject esc back";
            const WIDE_REASON: &str = "\x1b[8;1H  △ Reject permission\r\n\r\n  Tell OpenCode what to do differently\r\n\r\n  Tell OpenCode what to do differently\r\n  enter confirm  esc cancel";
            let wide = TerminalSize {
                rows: 43,
                cols: 114,
            };
            let narrow = TerminalSize { rows: 43, cols: 53 };
            for (name, reason, redraw_focus, redraw_confirmation, status, bytes) in [
                (
                    "wide reason",
                    WIDE_REASON,
                    false,
                    false,
                    SubmissionStatus::Uncertain,
                    b"h\r".as_slice(),
                ),
                (
                    "compact reason",
                    COMPACT_REASON,
                    false,
                    false,
                    SubmissionStatus::Accepted,
                    b"h\r\r",
                ),
                (
                    "focus redraw",
                    COMPACT_REASON,
                    true,
                    false,
                    SubmissionStatus::Uncertain,
                    b"h",
                ),
                (
                    "reason redraw",
                    COMPACT_REASON,
                    false,
                    true,
                    SubmissionStatus::Uncertain,
                    b"h\r",
                ),
            ] {
                let mut r = Runner::build(
                    None,
                    NativeScreen {
                        backend: CodingAgent::Opencode,
                        version: "2.4.5".into(),
                        size: wide,
                    },
                    opencode_resize_prompt(wide.cols, false, Allow),
                    None,
                    None,
                    VIRTUAL_LEAD,
                );
                let ids = opening(&mut r);
                let opening = storage::get_event(&r.fixture.conn, ids.0).unwrap().event;
                let stale = answer(&inspect(&mut r, ids), AnswerKey::Decision(Deny));
                r.transport.resize(&mut r.child, narrow).unwrap();
                assert_eq!(
                    open(&mut r, opencode_resize_prompt(narrow.cols, true, Allow)),
                    ids,
                    "{name}"
                );
                let fresh = answer(&inspect(&mut r, ids), AnswerKey::Decision(Deny));
                assert_ne!(fresh.request_token, stale.request_token, "{name}");
                refused(&mut r, &stale);
                respond(&mut r, &fresh);
                written(&mut r, b"h");
                let focus = opencode_resize_prompt(narrow.cols, true, Deny);
                if redraw_focus {
                    r.child.draw(focus);
                } else {
                    let row = focus.rsplit(|&byte| byte == b'\n').next().unwrap();
                    r.child
                        .draw([b"\x1b[40;1H".as_slice(), row, b"\x1b[19;1H\x1b[21M"].concat());
                    written(&mut r, b"h\r");
                    let transition = if redraw_confirmation {
                        format!("\x1b[2J{reason}")
                    } else {
                        let (top, bottom) = reason.rsplit_once("\r\n\r\n").unwrap();
                        format!("{top}\x1b[20;1H{bottom}\x1b[15;1H\x1b[5M")
                    };
                    r.child.draw(transition.into_bytes());
                }
                let result = response(&mut r, status);
                assert_eq!(
                    (result.event_id, result.interaction_id),
                    (ids.0, ids.1),
                    "{name}"
                );
                assert_eq!(r.child.written, bytes, "{name}");
                assert_eq!(
                    storage::get_event(&r.fixture.conn, ids.0).unwrap().event,
                    opening,
                    "{name}"
                );
            }
        }

        fn receipt(r: &mut Runner, action: ReceiptAction) -> Result<ReceiptReply> {
            r.submit(InputControlOperation::Receipt(action));
            assert_eq!(r.replies.len(), 1, "receipt action replies immediately");
            let InputControlReply::Receipt(result) = reply(r)? else {
                panic!("receipt reply required");
            };
            Ok(result)
        }

        fn query(key: &str) -> ReceiptAction {
            ReceiptAction::Query {
                operation_key: key.into(),
            }
        }

        fn present(r: &mut Runner, key: &str, id: i64) -> SubmissionResult {
            let ReceiptReply::Present {
                input_id,
                submission,
            } = receipt(r, query(key)).unwrap()
            else {
                panic!("receipt must remain present");
            };
            assert_eq!(input_id, id);
            assert_eq!(submission.input_id, Some(id));
            submission
        }

        #[test]
        fn live_query_preserves_the_armed_checkpoint_and_rejects_changed_identity() {
            let mut r = synthetic(PermissionScenario::Inspection);
            let key = "prompt:live-query";
            let id = arm(&mut r, key);
            let attempt = AttemptKey::Receipt(id);
            let seq = r
                .coordinator
                .retained_checkpoint(attempt)
                .unwrap()
                .output_seq;
            r.child.draw(b"\x1b[2J\x1b[HLater output".to_vec());
            quiet(&mut r);
            assert!(r.transport.snapshot().screen_seq > seq);
            let changes = r.fixture.conn.total_changes();
            let submission = present(&mut r, key, id);
            assert_eq!(submission.status, SubmissionStatus::Uncertain);
            assert_eq!(submission.stage, SubmissionStage::ZeroBytes);
            assert_eq!(submission.output_seq, None);
            assert_eq!(
                r.coordinator
                    .retained_checkpoint(attempt)
                    .unwrap()
                    .output_seq,
                seq
            );
            let action = ReceiptAction::Reconcile {
                input_id: id,
                expected: storage::InputState::InProgress,
                disposition: storage::InputDisposition::NotSubmitted,
                evidence_ref: "fixture:active".into(),
            };
            assert!(receipt(&mut r, action).is_err());
            assert_eq!(r.fixture.conn.total_changes(), changes);
            assert!(r.coordinator.operations[&attempt].attempt_available);
            assert!(
                r.coordinator
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.phase == InputPhase::Armed)
            );
            r.fixture.conn.execute(
                "UPDATE member_input_operations SET created_at='2000-01-02T03:04:05.000000+00:00' WHERE input_id=?1",
                [id],
            ).unwrap();
            let changed = receipt(&mut r, query(key)).err().unwrap();
            assert!(changed.message().contains("receipt cache identity changed"));
            assert!(r.child.written.is_empty());
        }

        #[test]
        fn partial_receipt_survives_rollback_and_replays_from_storage_after_retirement() {
            use storage::InputState::{Accepted, Settled, Uncertain};
            let mut r = synthetic(PermissionScenario::Inspection);
            let key = "prompt:partial";
            let id = arm(&mut r, key);
            r.child.write_limit = Some(3);
            written(&mut r, b"ord");
            r.child.before_next_write = Some(Box::new(|| Err(ErrorKind::BrokenPipe.into())));
            assert!(reply(&mut r).is_err());
            let original = storage::get_input(&r.fixture.conn, id).unwrap();
            assert_eq!(original.state, Uncertain);
            assert_eq!(original.stop_cause, Some(storage::StopCause::WriteFailed));
            let attempt = AttemptKey::Receipt(id);
            let point = r.coordinator.retained_checkpoint(attempt).unwrap();
            assert_eq!(
                (point.stage, point.written_bytes),
                (SubmissionStage::Partial, 3)
            );
            let action = |expected| ReceiptAction::Reconcile {
                input_id: id,
                expected,
                disposition: storage::InputDisposition::AbandonedUncertain,
                evidence_ref: "fixture:partial".into(),
            };
            let stale = receipt(&mut r, action(Accepted)).err().unwrap();
            assert!(stale.message().contains("state changed"));
            r.fixture
                .conn
                .execute_batch(
                    "CREATE TRIGGER veto BEFORE UPDATE OF state ON member_input_operations
                 WHEN NEW.state='settled' BEGIN SELECT RAISE(ABORT,'settlement fault'); END",
                )
                .unwrap();
            let failed = receipt(&mut r, action(Uncertain)).err().unwrap();
            assert!(failed.to_string().contains("settlement fault"));
            r.fixture.conn.execute_batch("DROP TRIGGER veto").unwrap();
            assert_eq!(storage::get_input(&r.fixture.conn, id).unwrap(), original);
            assert!(matches!(
                receipt(&mut r, action(Uncertain)).unwrap(),
                ReceiptReply::Settled { input_id } if input_id == id
            ));
            let settled = storage::get_input(&r.fixture.conn, id).unwrap();
            assert_eq!(settled.state, Settled);
            assert_eq!(settled.evidence_ref.as_deref(), Some("fixture:partial"));
            r.coordinator.pending_queue_settlement = Some(QueueSettlement {
                prior: original,
                destination: settled.clone(),
            });
            let changes = r.fixture.conn.total_changes();
            assert!(
                receipt(&mut r, action(Uncertain))
                    .err()
                    .unwrap()
                    .message()
                    .contains("settlement lookup is pending")
            );
            r.coordinator.pending_queue_settlement = None;
            assert!(
                matches!(receipt(&mut r, action(Uncertain)).unwrap(), ReceiptReply::Settled { input_id } if input_id == id)
            );
            assert!(
                receipt(
                    &mut r,
                    ReceiptAction::Reconcile {
                        input_id: id,
                        expected: Uncertain,
                        disposition: storage::InputDisposition::NotSubmitted,
                        evidence_ref: "fixture:different-disposition".into(),
                    }
                )
                .err()
                .unwrap()
                .message()
                .contains("settled input disposition changed")
            );
            assert_eq!(r.fixture.conn.total_changes(), changes);
            assert_eq!(storage::get_input(&r.fixture.conn, id).unwrap(), settled);
            let live = present(&mut r, key, id);
            assert_eq!(live.status, SubmissionStatus::Rejected);
            assert_eq!(live.stage, SubmissionStage::Partial);
            assert_eq!(live.output_seq, Some(point.output_seq));
            let conflict = |r: &mut Runner| {
                let mut changed = prompt(key);
                let InputControlOperation::SubmitPrompt(ref mut request) = changed else {
                    panic!("expected an ordinary prompt");
                };
                request.literal = "changed prompt".into();
                r.submit(changed);
                let Err(error) = reply(r) else {
                    panic!("the settled key remains bound to the original prompt");
                };
                assert!(
                    error
                        .message()
                        .contains("conflicting input operation key reuse")
                );
                assert_eq!(storage::get_input(&r.fixture.conn, id).unwrap(), settled);
                assert_eq!(r.child.written, b"ord");
            };
            conflict(&mut r);
            assert!(matches!(
                receipt(&mut r, ReceiptAction::Retire { input_id: id }).unwrap(),
                ReceiptReply::Retired { input_id } if input_id == id
            ));
            assert!(r.coordinator.operations.is_empty());
            conflict(&mut r);
            let history = present(&mut r, key, id);
            assert_eq!(history.status, SubmissionStatus::Rejected);
            assert_eq!(history.stage, SubmissionStage::Unknown);
            assert_eq!(history.output_seq, None);
            r.submit(prompt(key));
            let InputControlReply::Submission(replay) = reply(&mut r).unwrap() else {
                panic!("settled key returns its submission");
            };
            assert_eq!(replay.status, SubmissionStatus::Rejected);
            assert_eq!(replay.stage, SubmissionStage::ZeroBytes);
            assert_eq!(storage::get_input(&r.fixture.conn, id).unwrap(), settled);
            assert_ne!(arm(&mut r, "prompt:fresh"), id);
            assert_eq!(r.coordinator.operations.len(), 1);
            assert_eq!(r.child.written, b"ord");
        }
    }

    use crate::runtime::InputExpiration;
    use crate::runtime::input::test_support::*;
    use std::time::Duration;
    use std::time::Instant;

    const EXPIRATION: u64 = 10_000_000_000;

    fn ns(origin: Instant, nanos: u64) -> Instant {
        origin
            .checked_add(Duration::from_nanos(nanos))
            .expect("the platform represents the fixed nanosecond fixture offset")
    }
    fn captured(deadline: Instant, clock: &ScriptClock, expected: u64) -> InputExpiration {
        let expiration = InputExpiration::capture(deadline, clock).unwrap();
        assert_eq!(expiration.monotonic_ns(), expected);
        clock.consumed(1, 0);
        expiration
    }
    fn expiration(origin: Instant) -> InputExpiration {
        captured(
            ms(origin, 1000),
            &ScriptClock::one(sample(origin, 9_000_000_000, origin)),
            EXPIRATION,
        )
    }
    fn received(
        expiration: &InputExpiration,
        admitted_at: Instant,
        clock: &ScriptClock,
        expected: Instant,
    ) {
        assert_eq!(expiration.receive(admitted_at, clock).unwrap(), expected);
        clock.consumed(1, 0);
    }

    #[test]
    fn clock_capture_uses_later_instant_remaining_without_bracket_extension() {
        let t = anchor();
        let clock = ScriptClock::one(sample(ms(t, 10), 1_000_000_000, ms(t, 30)));
        captured(ms(t, 100), &clock, 1_070_000_000);
    }

    #[test]
    fn clock_capture_rejects_unsigned_expiration_overflow() {
        let t = anchor();
        let clock = ScriptClock::one(sample(t, u64::MAX - 5, t));
        one_failure(InputExpiration::capture(ns(t, 6), &clock), &clock, 0);
    }

    #[test]
    fn clock_capture_rejects_equal_or_expired_deadline_without_resampling() {
        for after_ms in [100, 101] {
            let t = anchor();
            let clock = ScriptClock::new(vec![
                Ok(sample(ms(t, 90), 1_000_000_000, ms(t, after_ms))),
                Ok(sample(t, 1_000_000_000, t)),
            ]);
            one_failure(InputExpiration::capture(ms(t, 100), &clock), &clock, 1);
        }
    }

    #[test]
    fn clock_receive_uses_earlier_instant_for_conservative_deadline() {
        let t = anchor();
        let expiration = expiration(t);
        let clock = ScriptClock::one(sample(ms(t, 1000), EXPIRATION - 2_000_000_000, ms(t, 1100)));
        received(&expiration, t, &clock, ms(t, 3000));
    }

    #[test]
    fn clock_receive_rejects_bracket_delay_equal_to_or_past_projected_deadline() {
        for (before_ms, after_ms) in [(1000, 3000), (1000, 4000), (6000, 6100)] {
            let t = anchor();
            let expiration = expiration(t);
            let clock = ScriptClock::one(sample(
                ms(t, before_ms),
                EXPIRATION - 2_000_000_000,
                ms(t, after_ms),
            ));
            one_failure(expiration.receive(t, &clock), &clock, 0);
        }
    }

    #[test]
    fn clock_receive_source_failure_consumes_one_sample_without_fallback() {
        let t = anchor();
        let expiration = expiration(t);
        let clock = ScriptClock::new(vec![
            Err(unavailable()),
            Ok(sample(ms(t, 1000), EXPIRATION - 2_000_000_000, ms(t, 1100))),
        ]);
        one_failure(expiration.receive(t, &clock), &clock, 1);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::error::Result;
    use crate::runtime::input::{InputBoundary, InputCheckpoint, InputHooks};
    use std::sync::Arc;
    use std::time::Instant;
    struct DefaultInputHooks;
    impl InputHooks for DefaultInputHooks {
        fn checkpoint(&self, _: InputBoundary, _: &InputCheckpoint, _: Instant) -> Result<()> {
            Ok(())
        }
    }
    pub(in crate::runtime) fn default_input_hooks() -> Arc<dyn InputHooks> {
        Arc::new(DefaultInputHooks)
    }

    use crate::runtime::input::*;
    use std::collections::VecDeque;

    pub(crate) struct ScriptClock {
        samples: std::sync::Mutex<VecDeque<Result<crate::time::MonotonicSample>>>,
        calls: std::sync::atomic::AtomicUsize,
    }
    impl ScriptClock {
        pub(crate) fn new(samples: Vec<Result<crate::time::MonotonicSample>>) -> Self {
            Self {
                samples: std::sync::Mutex::new(samples.into()),
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }
        pub(crate) fn one(sample: crate::time::MonotonicSample) -> Self {
            Self::new(vec![Ok(sample)])
        }
        pub(crate) fn consumed(&self, calls: usize, remaining: usize) {
            assert_eq!(self.calls.load(std::sync::atomic::Ordering::SeqCst), calls);
            assert_eq!(self.samples.lock().unwrap().len(), remaining);
        }
    }
    impl crate::time::Clock for ScriptClock {
        fn now(&self) -> Instant {
            panic!("input expiration reads only paired monotonic samples")
        }
        fn wall_now(&self) -> jiff::Timestamp {
            panic!("input expiration reads only paired monotonic samples")
        }
        fn monotonic_sample(&self) -> Result<crate::time::MonotonicSample> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.samples
                .lock()
                .unwrap()
                .pop_front()
                .expect("the operation consumes only its specified paired clock samples")
        }
        fn sleep(&self, _: Duration) {
            panic!("input expiration never sleeps")
        }
        fn shutdown_unit(&self) -> Duration {
            crate::time::SHUTDOWN_UNIT
        }
        fn kind(&self) -> crate::time::ClockKind {
            crate::time::ClockKind::Deterministic
        }
    }
    pub(crate) fn anchor() -> Instant {
        Instant::now()
            .checked_add(Duration::from_secs(60))
            .expect("the platform represents the fixed future clock anchor")
    }
    pub(crate) fn ms(origin: Instant, millis: u64) -> Instant {
        origin
            .checked_add(Duration::from_millis(millis))
            .expect("the platform represents the fixed millisecond fixture offset")
    }
    pub(crate) fn sample(
        before: Instant,
        monotonic_ns: u64,
        after: Instant,
    ) -> crate::time::MonotonicSample {
        crate::time::MonotonicSample {
            before,
            monotonic_ns,
            after,
        }
    }
    pub(crate) fn unavailable() -> CafleetError {
        CafleetError::App("fixture clock unavailable".into())
    }
    pub(crate) fn one_failure<T>(result: Result<T>, clock: &ScriptClock, remaining: usize) {
        assert!(
            result.is_err(),
            "the invalid clock operation returns an error"
        );
        clock.consumed(1, remaining);
    }
}
