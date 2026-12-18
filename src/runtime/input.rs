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
use crate::coding_agent::ProfileCatalog;
use crate::coding_agent::StageGate;
use crate::coding_agent::catalog::AnswerKey;
use crate::coding_agent::catalog::CompareOutcome;
use crate::coding_agent::catalog::ComposerMode;
use crate::coding_agent::coding_agent;
use crate::coding_agent::detector::{
    ComposerContext, ComposerGuard, ComposerInspection, ComposerLayout, ComposerOccupancy,
    ComposerPhase, ComposerSource, DirectorQueueEvidence, ExpectedComposer, ScreenRegion,
};
use crate::coding_agent::geometry::Headroom;
use crate::db::bounded_by_inherited;
use crate::db::with_database_budget;
use crate::error::CafleetError;
use crate::pane_lock::PaneLock;
use crate::runtime::preview::RungSelection;
use crate::runtime::*;
use crate::time::Deadline;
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
const PASTE_OPEN: &[u8] = b"\x1b[200~";
const PASTE_CLOSE: &[u8] = b"\x1b[201~";
const FALLBACK_ESCAPE: u8 = 0x1b;
const FALLBACK_ENTER: u8 = 0x0d;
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
    SweepPreview,
    Answer,
}

impl AttemptKey {
    fn receipt(self) -> Option<i64> {
        match self {
            Self::Receipt(id) => Some(id),
            Self::SweepPreview | Self::Answer => None,
        }
    }
    fn receipt_id(self) -> i64 {
        self.receipt()
            .expect("only a durable receipt attempt reaches its stored row")
    }
}

/// The progress record of a retained attempt: the stored row of a receipt, or the in-memory
/// state of a receipt-free attempt.
#[derive(Clone, Debug, PartialEq)]
enum AttemptRecord {
    Receipt(storage::InputOperation),
    ReceiptFree(ReceiptFreeRecord),
}

#[derive(Clone, Debug, PartialEq)]
struct ReceiptFreeRecord {
    state: storage::InputState,
    delivery_method: Option<storage::DeliveryMethod>,
    delivery_reason: Option<String>,
    stop_cause: Option<storage::StopCause>,
}

impl AttemptRecord {
    fn state(&self) -> storage::InputState {
        match self {
            Self::Receipt(operation) => operation.state,
            Self::ReceiptFree(record) => record.state,
        }
    }
    fn delivery_method(&self) -> Option<storage::DeliveryMethod> {
        match self {
            Self::Receipt(operation) => operation.delivery_method,
            Self::ReceiptFree(record) => record.delivery_method,
        }
    }
    fn delivery_reason(&self) -> Option<&str> {
        match self {
            Self::Receipt(operation) => operation.delivery_reason.as_deref(),
            Self::ReceiptFree(record) => record.delivery_reason.as_deref(),
        }
    }
    fn stop_cause(&self) -> Option<storage::StopCause> {
        match self {
            Self::Receipt(operation) => operation.stop_cause,
            Self::ReceiptFree(record) => record.stop_cause,
        }
    }
    fn receipt(&self) -> &storage::InputOperation {
        match self {
            Self::Receipt(operation) => operation,
            Self::ReceiptFree(_) => unreachable!("a receipt-free attempt has no stored row"),
        }
    }
}

pub(crate) struct InputCheckpoint {
    #[cfg(test)]
    pub(crate) attempt: AttemptKey,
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
    pub(crate) catalog: ProfileCatalog,
    pub(crate) token_source: Box<dyn RequestTokenSource>,
    pub(crate) clock: Arc<dyn crate::time::Clock>,
    #[cfg(test)]
    pub(crate) stage_settle_override: Option<Duration>,
    #[cfg(test)]
    pub(crate) hooks: Arc<dyn InputHooks>,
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
    current_request: Option<(CurrentRequest, String)>,
    input_fenced: bool,
    observation_blocker: Option<String>,
    database_url: String,
    queue: std::collections::VecDeque<QueuedInput>,
    finalization: Option<PendingFinalization>,
    deferred_failed: bool,
    output_seq: u64,
    bracketed_paste: bool,
    stall_bound: Duration,
    preview_wait: Option<PreviewWait>,
    /// The sweep preview held for its composer fit at its last selection, with the reason its
    /// diagnostic named, so a continuous hold records one diagnostic.
    preview_hold: Option<(i64, &'static str)>,
    blocked_wait: Option<BlockedWait>,
    diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
    /// Reads the composer text back for the pre-submit comparison.
    composer_reader: crate::coding_agent::Detector,
}

/// The sweep's selected preview while the composer holds it; the stall watchdog runs from `since`.
struct PreviewWait {
    message_id: i64,
    since: Instant,
    stalled: bool,
}

/// Queued input or a pending preview waiting behind the run's lowest uncertain ordinary input;
/// the stall watchdog runs from `since`.
struct BlockedWait {
    blocker_input_id: i64,
    since: Instant,
    stalled: bool,
}

#[cfg(test)]
impl InputCoordinator {
    pub(super) fn set_stall_bound(&mut self, stall_bound: Duration) {
        self.stall_bound = stall_bound;
    }
}

/// A deferred input's terminal zero-byte transaction that storage prevented; it holds only
/// metadata, blocks every later ordinary input and retries on the deferred timer.
pub(crate) struct PendingFinalization {
    receipt: storage::InputOperation,
    unresolved: Option<DeferredChange>,
    reason: &'static str,
}

/// What a runner attempt delivers; only prompt and exec attempts reserve a durable receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttemptKind {
    Preview { message_id: i64 },
    Prompt,
    Exec,
    Answer,
}

impl AttemptKind {
    fn receipt(kind: storage::InputKind) -> Self {
        match kind {
            storage::InputKind::Prompt => Self::Prompt,
            storage::InputKind::Exec => Self::Exec,
        }
    }

    fn receipt_kind(self) -> Option<storage::InputKind> {
        match self {
            Self::Prompt => Some(storage::InputKind::Prompt),
            Self::Exec => Some(storage::InputKind::Exec),
            Self::Preview { .. } | Self::Answer => None,
        }
    }
}

/// An attempt's identity in runner memory.
#[derive(Debug, Clone)]
pub(crate) struct AttemptRequest {
    operation_key: String,
    kind: AttemptKind,
    payload_digest: String,
}

impl AttemptRequest {
    fn receipt(input: &storage::NewInput) -> Self {
        Self {
            operation_key: input.operation_key.clone(),
            kind: AttemptKind::receipt(input.kind),
            payload_digest: input.payload_digest.clone(),
        }
    }

    /// The durable receipt request of a prompt or exec attempt.
    fn new_input(&self) -> storage::NewInput {
        storage::NewInput {
            operation_key: self.operation_key.clone(),
            kind: self
                .kind
                .receipt_kind()
                .expect("only prompt and exec attempts reserve a receipt"),
            payload_digest: self.payload_digest.clone(),
        }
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
    method: storage::DeliveryMethod,
    reason: Option<&'static str>,
    stages: Arc<[Arc<[u8]>]>,
    stamp: storage::PreviewStamp,
    require_visible_literal: bool,
}

enum DeliveryChoice {
    Ready(DeliverySelection),
    Waiting,
    PlainLimit(String),
    /// The composer verifies empty but the input fits no form of it, for the named reason.
    NoFit(&'static str),
}

struct ComposerInput<'a> {
    operation: ComposerOperation,
    kind: AttemptKind,
    literal: &'a str,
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
    interaction_id: i64,
    event_id: i64,
    message_id: i64,
    manual_generation: u64,
    pointer_generation: u64,
}
impl CurrentRequest {
    fn same_request(&self, other: &Self) -> bool {
        self.observed.request_generation == other.observed.request_generation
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
    ensure(
        input.event_id > 0
            && input.interaction_id > 0
            && input.director_member_id == run.director_member_id,
        "permission inspection identity mismatch",
    )?;
    let view = storage::get_event(conn, input.event_id)?;
    ensure(
        view.event.run_id == run.run_id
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
    ensure(live, "permission fleet/Director changed")?;
    Ok(view)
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
    /// A typed preview waits, without the pane lock, for its whole literal to show.
    Parked,
}

/// How long a typed preview whose literal the pane clips waits for the literal to show whole.
pub(crate) const LATE_SUBMISSION_WINDOW: Duration = Duration::from_secs(120);
const LATE_SUBMISSION_CHECK: Duration = Duration::from_secs(1);
const LATE_SUBMISSION_ATTEMPT: Duration = Duration::from_secs(5);

/// The outcome of counting a sweep preview's typing before its first literal byte.
enum TypingCount {
    /// Counted now or earlier, or not a sweep preview.
    Counted,
    /// Another writer holds the pane lock; the count waits for a later pass.
    LockBusy,
    /// The typing is refused and the attempt ended with zero bytes.
    Refused(InputControlReply),
}

/// A preview's late-submission park: its stop cause and window, kept across a resumed attempt
/// so a renewed park keeps the original window.
#[derive(Clone)]
struct LateSubmission {
    cause: storage::StopCause,
    until: Instant,
    next_check: Instant,
    reservation: storage::PreviewReservation,
}

impl LateSubmission {
    fn wall_until(&self) -> jiff::Timestamp {
        self.reservation
            .parked_until
            .parse()
            .expect("the park records a canonical UTC expiry")
    }

    fn expired(&self, clock: &dyn crate::time::Clock) -> bool {
        clock.now() >= self.until || clock.wall_now() >= self.wall_until()
    }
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
        method: storage::DeliveryMethod,
        stages: Arc<[Arc<[u8]>]>,
        next_stage: usize,
        offset: usize,
        closing: bool,
    },
    Permission {
        selection: Arc<PermissionSelection>,
        next_stage: usize,
    },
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
    request: AttemptRequest,
    bytes: Arc<[u8]>,
    delivery: PendingDelivery,
    deadline: Instant,
    phase: InputPhase,
}

struct ComposerDelivery {
    method: storage::DeliveryMethod,
    reason: Option<&'static str>,
    stages: Arc<[Arc<[u8]>]>,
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
    late: Option<LateSubmission>,
    /// A sweep preview's typing count once this attempt counted its typing.
    typing: Option<u8>,
    stamp: storage::PreviewStamp,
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
    baseline: ComposerInspection,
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
        .strip_prefix(PASTE_OPEN)
        .and_then(|framed| framed.strip_suffix(PASTE_CLOSE))
        .unwrap_or(body);
    let body = std::str::from_utf8(body).map_err(|_| error("composer literal is not UTF-8"))?;
    let prefix = std::str::from_utf8(prefix).expect("operation prefixes are UTF-8");
    Ok([prefix, body])
}

impl ComposerDelivery {
    fn requires_empty_composer(&self) -> bool {
        self.method == storage::DeliveryMethod::Profile && !self.started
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

/// An `input_delivery_stalled` record for exactly one waiting head or preview whose wait began at
/// `since`.
fn stalled_record(
    input_id: Option<i64>,
    message_id: Option<i64>,
    since: Instant,
    now: Instant,
    clock: &dyn crate::time::Clock,
) -> serde_json::Value {
    serde_json::json!({
        "kind":"input_delivery_stalled", "input_id":input_id, "message_id":message_id,
        "blocked_by_input_id":null, "waiting_since":waiting_since(since, now, clock),
    })
}

/// An `input_delivery_stalled` record for queued input or a pending preview held behind the
/// uncertain `blocker` since `since`.
fn blocked_record(
    blocker: i64,
    since: Instant,
    now: Instant,
    clock: &dyn crate::time::Clock,
) -> serde_json::Value {
    serde_json::json!({
        "kind":"input_delivery_stalled", "input_id":null, "message_id":null,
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

/// The in-progress in-memory record of a receipt-free attempt with its selected delivery.
fn receipt_free_record(
    selection: Option<(storage::DeliveryMethod, Option<&str>)>,
) -> AttemptRecord {
    AttemptRecord::ReceiptFree(ReceiptFreeRecord {
        state: storage::InputState::InProgress,
        delivery_method: selection.map(|(method, _)| method),
        delivery_reason: selection.and_then(|(_, reason)| reason.map(str::to_owned)),
        stop_cause: None,
    })
}

fn fallback_stages(prefix: &[u8], literal: &str) -> Result<Arc<[Arc<[u8]>]>> {
    let size = prefix
        .len()
        .checked_add(literal.len())
        .and_then(|size| size.checked_add(1))
        .filter(|size| *size <= 65536)
        .ok_or_else(|| error("native composer payload exceeds 65536 bytes"))?;
    let mut text = Vec::with_capacity(size);
    text.extend_from_slice(prefix);
    text.extend_from_slice(literal.as_bytes());
    Ok(Arc::from(vec![
        Arc::from(&[FALLBACK_ESCAPE][..]),
        Arc::from(text),
        Arc::from(&[FALLBACK_ENTER][..]),
    ]))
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
    retained: Option<&'a mut RetainedInput>,
    proof: Option<DrainedInput>,
    deadline: Instant,
    parked_until: Option<jiff::Timestamp>,
    permit: GuardPermit,
    pub(super) deferred: bool,
    clock: Arc<dyn crate::time::Clock>,
    exclusion: std::marker::PhantomData<(&'a mut InputCoordinator, std::rc::Rc<()>)>,
}

impl InputGuard<'_> {
    pub(super) fn check_park_expiry(&self) -> Result<()> {
        if self
            .parked_until
            .is_some_and(|until| self.clock.wall_now() >= until)
        {
            return Err(CafleetError::DeadlineExceeded);
        }
        Ok(())
    }

    pub(super) fn begin_write(
        &mut self,
        transport: &Transport,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<Instant> {
        let retained = self
            .retained
            .as_mut()
            .ok_or_else(|| error("native writer is absent"))?;
        ensure(
            self.permit == GuardPermit::Fresh,
            "input write permit is consumed",
        )?;
        self.permit = GuardPermit::Rejected;
        self.deadline = self.deadline.min(deadline);
        check_deadline(self.clock.now(), self.deadline)?;
        ensure(
            bytes == retained.bytes.as_ref(),
            "input bytes do not match the selected stage",
        )?;
        ensure(
            retained.operation.state() == storage::InputState::InProgress && retained.leased,
            "input write requires its retained reservation",
        )?;
        match &retained.selection {
            RetainedSelection::Composer {
                method,
                stages,
                next_stage,
                offset,
                closing,
            } => {
                if *closing {
                    ensure(
                        bytes == PASTE_CLOSE,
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
                        .is_some_and(|stage| stage.get(*offset..) == Some(bytes)),
                    "composer stage selection changed",
                )?;
                if *method == storage::DeliveryMethod::Profile && *next_stage == 0 && *offset == 0 {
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
        let retained = self
            .retained
            .as_mut()
            .ok_or_else(|| error("native writer is absent"))?;
        ensure(
            self.permit == GuardPermit::IoPossible,
            "input result requires its possible-I/O attempt",
        )?;
        ensure(
            offered == retained.bytes.len(),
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
                        retained.bytes = Arc::from(&stages[*next_stage][*offset..]);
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
        if let Some(retained) = self.retained.as_mut() {
            if self.permit == GuardPermit::IoPossible
                && retained.stage == SubmissionStage::ZeroBytes
            {
                retained.stage = SubmissionStage::Unknown;
            }
            retained.leased = false;
        }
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

#[cfg(test)]
impl InputCoordinator {
    fn set_post_submit_verification_until(&mut self, until: Instant) {
        self.pending
            .as_mut()
            .and_then(PendingInput::composer_mut)
            .and_then(|composer| composer.verification.as_mut())
            .expect("an active post-submit verification is required")
            .until = until;
    }
}

impl InputCoordinator {
    fn stage_settle(&self, before_submit: bool) -> Duration {
        #[cfg(test)]
        if let Some(settle) = self.services.stage_settle_override {
            return settle;
        }
        if before_submit {
            composer_submit_settle(self.backend)
        } else {
            STAGE_SETTLE
        }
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
                let observed = observation.current_request();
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

    /// Cancels queued work as `runner_stopped` and returns the settled input IDs, whose results
    /// the caller publishes before the run's exit event.
    pub(crate) fn fence(&mut self, deadline: Instant) -> Result<Vec<i64>> {
        self.current_request = None;
        self.input_fenced = true;
        let mut settled = Vec::new();
        if let Some((id, _, written)) = self.active_deferred() {
            let unresolved = self
                .pending
                .take()
                .and_then(|pending| pending.deferred().and_then(|attempt| attempt.transition));
            let mut conn = crate::db::connect(&self.database_url)?;
            if written {
                self.record_deferred_uncertain(
                    &mut conn,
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
                let operation = self.finalize_zero_bytes(&mut conn, &mut finalization, deadline)?;
                let retained = self
                    .operations
                    .get_mut(&AttemptKey::Receipt(id))
                    .expect("a deferred attempt retains its receipt");
                retained.operation = AttemptRecord::Receipt(operation);
                retained.attempt_available = false;
            }
            settled.push(id);
        }
        if !self.queue.is_empty() || self.finalization.is_some() {
            let mut conn = crate::db::connect(&self.database_url)?;
            if let Some(mut pending) = self.finalization.take() {
                self.finalize_zero_bytes(&mut conn, &mut pending, deadline)?;
                settled.push(pending.receipt.input_id);
            }
            while let Some(queued) = self.queue.pop_front() {
                self.transition_receipt(
                    &mut conn,
                    &queued.receipt,
                    DeferredChange::Settle("runner_stopped"),
                    deadline,
                )?;
                settled.push(queued.receipt.input_id);
            }
        }
        check_deadline(self.services.clock.now(), deadline)?;
        Ok(settled)
    }
    fn permission_blocker(&self, observation: &ObservationController) -> Option<String> {
        let status = observation.status();
        if self.input_fenced {
            Some("permission input is fenced".into())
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
                    && observation.current_continuation() == Some(continuation),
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
            bound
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
        let RetainedSelection::Permission { next_stage, .. } = &self
            .operations
            .get(&key)
            .ok_or_else(|| error("retained permission selection absent"))?
            .selection
        else {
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
        let observed = observation.current_request();
        let unchanged = observed.is_some_and(|observed| {
            selection.continuation.is_none()
                && observed.request_generation == bound.observed.request_generation
                && observed.focus == bound.observed.focus
        });
        let rebound = match &gate {
            StageGate::Focus(choice) => {
                ensure(
                    observation.current_continuation().is_none(),
                    "an unexpected continuation screen appeared between answer stages",
                )?;
                let Some(observed) = observed.filter(|_| !unchanged) else {
                    return waiting();
                };
                let observed_match = observed
                    .answer_matches
                    .iter()
                    .find(|matched| matched.plan() == &selection.plan);
                ensure(
                    observed.episode_seq == bound.observed.episode_seq
                        && observed.request_rule_id == bound.observed.request_rule_id
                        && observed.semantic == bound.observed.semantic
                        && observed.choices == bound.observed.choices
                        && observed_match.map(AnswerMatch::focus_capture)
                            == bound_match.map(AnswerMatch::focus_capture)
                        && observed_match.and_then(AnswerMatch::focused_choice_id)
                            == Some(choice.as_str()),
                    "the request changed other than to the next stage's focus",
                )?;
                PermissionSelection {
                    request: selection.request.clone(),
                    binding: CurrentRequest {
                        observed: ObservedRequest {
                            request_generation: observed.request_generation,
                            focus: observed.focus.clone(),
                            output_seq: observed.output_seq,
                            answer_matches: observed.answer_matches.clone(),
                            ..bound.observed.clone()
                        },
                        ..bound.clone()
                    },
                    continuation: None,
                    gap_count: selection.gap_count,
                    plan: selection.plan.clone(),
                }
            }
            StageGate::Screen(rule) => {
                let Some(continuation) = observation.current_continuation() else {
                    ensure(
                        observed.is_none() || unchanged,
                        "the request changed instead of opening its continuation",
                    )?;
                    return waiting();
                };
                ensure(
                    &continuation.rule_id == rule
                        && continuation.episode_seq == bound.observed.episode_seq,
                    "a different continuation screen appeared",
                )?;
                PermissionSelection {
                    request: selection.request.clone(),
                    binding: bound.clone(),
                    continuation: Some(continuation.clone()),
                    gap_count: selection.gap_count,
                    plan: selection.plan.clone(),
                }
            }
        };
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
        ensure(
            interaction.episode_seq == selection.binding.observed.episode_seq
                && view.event.message_id == Some(selection.binding.message_id)
                && request.expected_owner_epoch == self.run.owner_epoch,
            "permission response current association changed",
        )?;
        let capability = selection.plan.capability();
        ensure(
            capability.backend().name() == self.run.backend
                && view.event.payload_json["evidence"]["rule_id"].as_str()
                    == Some(capability.request_rule_id())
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
                return Ok(Some(InputControlReply::PermissionResponse(
                    self.rejected_response(input, reason),
                )));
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
            let answer = crate::digest::canonical_json(
                &serde_json::to_value(input).expect("a permission answer serializes"),
            );
            self.pending = Some(PendingInput {
                reservation: PendingReservation::Unreserved,
                request: AttemptRequest {
                    operation_key: format!("answer:{}:{}", self.run.run_id, input.interaction_id),
                    kind: AttemptKind::Answer,
                    payload_digest: crate::digest::sha256_hex(answer.as_bytes()),
                },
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
        match pending.permission() {
            Some(selection) => InputContext {
                run_id: Some(self.run.run_id),
                interaction_id: Some(selection.request.interaction_id),
                input_id: None,
                operation_key: None,
            },
            None => InputContext {
                run_id: Some(self.run.run_id),
                interaction_id: None,
                input_id: pending.receipt_id(),
                operation_key: Some(pending.request.operation_key.clone()),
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
    ) -> Result<InputControlReply> {
        use ReceiptAction;
        use ReceiptReply;
        if let ReceiptAction::Retire { input_id } = action {
            return self.retire_received(conn, *input_id, deadline);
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
                    Ok(reply)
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
                let settled = with_database_deadline(conn, deadline, |conn| {
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    self.validate_receipt_owner(&tx)?;
                    let input = storage::get_input(&tx, *id)?;
                    operation_key = Some(input.operation_key.clone());
                    self.validate_receipt_cache(&input)?;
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
                    let settled = if input.state == storage::InputState::Settled {
                        ensure(
                            input.disposition == Some(*disposition),
                            "settled input disposition changed",
                        )?;
                        input
                    } else {
                        storage::settle_owned_input_in_transaction(
                            &tx,
                            &self.run.owner(),
                            &input,
                            *disposition,
                            evidence_ref,
                        )?
                    };
                    check_deadline(self.services.clock.now(), deadline)?;
                    tx.commit()?;
                    Ok(settled)
                })?;
                if let Some(retained) = self.operations.get_mut(&AttemptKey::Receipt(*id)) {
                    retained.operation = AttemptRecord::Receipt(settled.clone());
                }
                self.queue.retain(|queued| queued.receipt.input_id != *id);
                check_deadline(self.services.clock.now(), deadline)?;
                Ok(InputControlReply::Receipt(ReceiptReply::Settled {
                    input_id: *id,
                }))
            }
            ReceiptAction::Retire { .. } => {
                unreachable!("retirement handled before receipt transaction")
            }
        })();
        result.map_err(|source| {
            CafleetError::from(self.run_failure(source, None, input_id, operation_key))
        })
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

    fn verified_composer(&self, operation: ComposerOperation) -> bool {
        self.services
            .catalog
            .verified_composer(self.backend, operation)
    }

    fn attempt_requirement(&self, operation: ComposerOperation, stages: usize) -> Result<Duration> {
        let submit_settle = self.stage_settle(true);
        let settles = match stages {
            2 => submit_settle,
            3 => self.stage_settle(false) + submit_settle,
            _ => unreachable!("a composer delivery has two or three stages"),
        };
        Ok(settles
            + STAGE_WRITE_MARGIN
            + if self.verified_composer(operation) {
                POST_SUBMIT_VERIFICATION
            } else {
                Duration::ZERO
            })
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

    /// The submission result of an attempt's record. A receipt-free sweep preview reports its
    /// state with no input identity or delivery projection.
    fn attempt_result(&self, key: AttemptKey, record: &AttemptRecord) -> SubmissionResult {
        use storage::InputState;
        let record = match record {
            AttemptRecord::Receipt(operation) => return self.result(operation),
            AttemptRecord::ReceiptFree(record) => record,
        };
        let checkpoint = self.operations.contains_key(&key).then(|| {
            self.retained_checkpoint(key)
                .expect("present attempt supplies its checkpoint")
        });
        let (status, mut stage, reason) = match record.state {
            InputState::Accepted => (SubmissionStatus::Accepted, SubmissionStage::Submitted, None),
            InputState::InProgress | InputState::Uncertain => (
                SubmissionStatus::Uncertain,
                SubmissionStage::Unknown,
                record.stop_cause.map(|cause| cause.as_str().to_owned()),
            ),
            InputState::Ready => (
                SubmissionStatus::Held,
                SubmissionStage::ZeroBytes,
                Some("input requires live proven-zero revalidation".into()),
            ),
            InputState::Settled => unreachable!("a receipt-free attempt is never settled"),
        };
        if matches!(record.state, InputState::InProgress | InputState::Uncertain)
            && let Some(point) = checkpoint.as_ref()
            && point.stage != SubmissionStage::ZeroBytes
        {
            stage = point.stage;
        }
        SubmissionResult {
            status,
            input_id: None,
            stage,
            output_seq: checkpoint.map(|point| point.output_seq),
            reason,
            delivery: None,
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

    /// The runner's own sweep preview: it holds no durable receipt, so every obstacle leaves the
    /// message pending for a later sweep instead of queueing it.
    pub(super) fn handle_preview(
        &mut self,
        conn: &mut Connection,
        message: &crate::broker::MessageRecord,
        observation: &ObservationController,
        deadline: Instant,
    ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
        let previous_hold = self.preview_hold.take();
        let result = (|| {
            check_deadline(self.services.clock.now(), deadline)?;
            ensure(
                message.to_member_id == self.run.member_id,
                "a sweep preview addresses the run's member",
            )?;
            let literal = crate::runtime::preview::canonical_preview_line(message);
            let held = |reason: &'static str| {
                Ok(Some(InputControlReply::Submission(SubmissionResult::held(
                    reason,
                ))))
            };
            let status = observation.status();
            match ordinary_blocker(&status) {
                Some(OrdinaryBlocker::ObserverUnavailable) => return held("observer_unavailable"),
                Some(OrdinaryBlocker::Interaction) => {
                    self.preview_wait = None;
                    return held(interaction_cause(&status).as_str());
                }
                None => {}
            }
            if self.pending.is_some()
                || !self.queue.is_empty()
                || self.finalization.is_some()
                || with_database_deadline(conn, deadline, |conn| self.unresolved_ordinary(conn))?
            {
                return held("earlier_input");
            }
            if PaneLock::try_acquire(&self.database_url, &self.placement)?.is_none() {
                return held("pane_input_busy");
            }
            let parked = with_database_deadline(conn, deadline, |conn| {
                storage::preview_parked_until(conn, message.message_id)
            })?;
            let typings = with_database_deadline(conn, deadline, |conn| {
                storage::preview_typings(conn, message.message_id)
            })?;
            let mut exhausted = (typings >= 2).then_some("typings_exhausted");
            if let Some(until) = parked {
                if until > crate::time::format_utc(self.services.clock.wall_now()) {
                    return held("preview_parked");
                }
                let reservation = storage::PreviewReservation {
                    message_id: message.message_id,
                    typings,
                    parked_until: until,
                };
                let settlement = if exhausted.is_some() {
                    storage::PreviewSettlement::StampPending {
                        stamp: storage::PreviewStamp::Notify,
                    }
                } else {
                    storage::PreviewSettlement::ClearPending
                };
                let settled = with_database_deadline(conn, deadline, |conn| {
                    reservation.settle_member(conn, &self.run.owner(), settlement)
                })?;
                if settled != Some(crate::broker::MessageStatus::InputRequired) {
                    return held("preview_reservation_changed");
                }
                if exhausted.is_some() {
                    exhausted = Some(storage::StopCause::RunnerStopped.as_str());
                } else {
                    observation.publish_delivery_result(storage::preview_delivery_result_cause(
                        message.message_id,
                        storage::DeliveryMethod::Profile,
                        "unknown",
                        storage::StopCause::RunnerStopped,
                    ));
                }
            }
            if let Some(cause) = exhausted {
                if cause == "typings_exhausted" {
                    with_database_deadline(conn, deadline, |conn| {
                        storage::stamp_preview(
                            conn,
                            &self.run.owner(),
                            message.message_id,
                            storage::PreviewStamp::Notify,
                        )
                    })?;
                }
                self.record_diagnostic(
                    storage::RunnerDiagnosticSource::PreviewSweep,
                    &format!(
                        "preview delivery: message {} abandoned after pointer retry: {cause}",
                        message.message_id
                    ),
                );
                return held("typings_exhausted");
            }
            let input = ComposerInput {
                operation: ComposerOperation::Prompt,
                kind: AttemptKind::Preview {
                    message_id: message.message_id,
                },
                literal: &literal,
            };
            let DeliverySelection {
                method,
                reason,
                stages,
                stamp,
                require_visible_literal,
            } = match self.select_delivery(conn, observation, input, deadline)? {
                DeliveryChoice::Waiting => {
                    self.watch_preview(observation, message.message_id);
                    return held("composer_busy");
                }
                DeliveryChoice::NoFit(reason) => {
                    if reason == "composer_too_small" {
                        self.preview_wait = None;
                    } else {
                        self.watch_preview(observation, message.message_id);
                    }
                    if previous_hold != Some((message.message_id, reason)) {
                        self.record_diagnostic(
                            storage::RunnerDiagnosticSource::PreviewSweep,
                            &format!(
                                "preview delivery: message {} held: {reason}",
                                message.message_id
                            ),
                        );
                    }
                    self.preview_hold = Some((message.message_id, reason));
                    return held(reason);
                }
                DeliveryChoice::PlainLimit(cause) => {
                    return Err(error(format!(
                        "a preview renders its pointer form within the plain limit: {cause}"
                    )));
                }
                DeliveryChoice::Ready(selection) => selection,
            };
            if self.verified_composer(ComposerOperation::Prompt)
                && deadline.saturating_duration_since(self.services.clock.now())
                    < self.attempt_requirement(ComposerOperation::Prompt, stages.len())?
            {
                return held("delivery_budget_exhausted");
            }
            with_database_deadline(conn, deadline, |conn| self.validate_live(conn))?;
            self.preview_wait = None;
            self.pending = Some(PendingInput {
                reservation: PendingReservation::Unreserved,
                request: AttemptRequest {
                    operation_key: format!("preview:{}:{}", self.run.run_id, message.message_id),
                    kind: AttemptKind::Preview {
                        message_id: message.message_id,
                    },
                    payload_digest: crate::digest::sha256_hex(literal.as_bytes()),
                },
                bytes: stages[0].clone(),
                delivery: PendingDelivery::Composer(Box::new(ComposerDelivery {
                    method,
                    reason,
                    stages,
                    written_stages: 0,
                    started: false,
                    settle_until: None,
                    stop: None,
                    stop_failure: None,
                    verification: None,
                    pane: None,
                    literal,
                    operation: ComposerOperation::Prompt,
                    deferred: None,
                    late: None,
                    typing: None,
                    evidence: None,
                    stamp,
                    require_visible_literal,
                })),
                deadline,
                phase: InputPhase::AwaitReservation,
            });
            Ok(None)
        })();
        result.map_err(|source| self.run_failure(source, None, None, None))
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
                return self.receipt_received(conn, action, deadline).map(Some);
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
            let retained = with_database_deadline(conn, deadline, |conn| {
                ensure(
                    storage::database_identity(conn)? == self.run.database_identity_json,
                    "input database identity changed",
                )?;
                storage::find_input(conn, self.run.run_id, &input.operation_key)
            })?;
            if let Some(retained) = retained {
                known_input_id = Some(retained.input_id);
                let digest = storage::input_payload_digest(self.run.run_id, &input);
                ensure(
                    retained.kind == input.input_kind && retained.payload_digest == digest,
                    "conflicting input operation key reuse",
                )?;
                return Ok(Some(InputControlReply::Submission(self.result(&retained))));
            }
            let digest = storage::input_payload_digest(self.run.run_id, &input);
            request.identity.validate(&self.run)?;
            let unresolved_deferred =
                with_database_deadline(conn, deadline, |conn| self.unresolved_ordinary(conn))?;
            let status = observation.status();
            let defer_reason = match ordinary_blocker(&status) {
                Some(OrdinaryBlocker::ObserverUnavailable) => {
                    return Ok(Some(InputControlReply::Submission(SubmissionResult::held(
                        "observer_unavailable",
                    ))));
                }
                Some(OrdinaryBlocker::Interaction) => Some(interaction_cause(&status).as_str()),
                None if self.pending.is_some()
                    || !self.queue.is_empty()
                    || self.finalization.is_some()
                    || unresolved_deferred =>
                {
                    Some("earlier_input")
                }
                None => {
                    let selection = self.select_delivery(
                        conn,
                        observation,
                        ComposerInput {
                            operation: composer_operation,
                            kind: AttemptKind::receipt(input.input_kind),
                            literal: &input.literal,
                        },
                        deadline,
                    )?;
                    match selection {
                        DeliveryChoice::Waiting => Some("composer_busy"),
                        DeliveryChoice::NoFit(reason) => Some(reason),
                        DeliveryChoice::PlainLimit(cause) => {
                            return Ok(Some(InputControlReply::Submission(
                                SubmissionResult::rejected_before_write(cause),
                            )));
                        }
                        DeliveryChoice::Ready(selection)
                            if self.verified_composer(composer_operation)
                                && deadline
                                    .saturating_duration_since(self.services.clock.now())
                                    < self.attempt_requirement(
                                        composer_operation,
                                        selection.stages.len(),
                                    )? =>
                        {
                            Some("delivery_budget_exhausted")
                        }
                        DeliveryChoice::Ready(_) => None,
                    }
                }
            };
            let new_input = storage::NewInput {
                operation_key: input.operation_key.clone(),
                kind: input.input_kind,
                payload_digest: digest,
            };
            if let Some(defer_reason) = defer_reason {
                let reservation = with_database_deadline(conn, deadline, |conn| {
                    self.validate_live(conn)?;
                    storage::reserve_input_with_provenance(
                        conn,
                        &self.run.owner(),
                        &new_input,
                        storage::NewReservation {
                            selection: None,
                            defer_reason: Some(defer_reason),
                        },
                    )
                })?;
                let operation = match reservation {
                    storage::InputReservation::Inserted(operation) => {
                        self.queue.push_back(QueuedInput {
                            receipt: operation.clone(),
                            stalled: false,
                            literal: input.literal,
                            operation: composer_operation,
                            attempt_deadline: None,
                            obstacle: "delivery_budget_exhausted",
                            head_since: None,
                            too_small: defer_reason == "composer_too_small",
                        });
                        operation
                    }
                    storage::InputReservation::Existing(operation) => operation,
                };
                known_input_id = Some(operation.input_id);
                return Ok(Some(InputControlReply::Submission(self.result(&operation))));
            }
            ensure(
                self.operations.len() < RECEIPT_CACHE_CAPACITY,
                "input receipt cache is at capacity",
            )?;
            with_database_deadline(conn, deadline, |conn| self.validate_live(conn))?;
            let DeliverySelection {
                method,
                reason,
                stages,
                stamp,
                require_visible_literal,
            } = match self.select_delivery(
                conn,
                observation,
                ComposerInput {
                    operation: composer_operation,
                    kind: AttemptKind::receipt(input.input_kind),
                    literal: &input.literal,
                },
                deadline,
            )? {
                DeliveryChoice::Ready(selection) => selection,
                DeliveryChoice::PlainLimit(cause) => {
                    return Ok(Some(InputControlReply::Submission(
                        SubmissionResult::rejected_before_write(cause),
                    )));
                }
                DeliveryChoice::Waiting | DeliveryChoice::NoFit(_) => {
                    return Err(error(
                        "a busy or unfitting composer queues the input before selection",
                    ));
                }
            };
            self.pending = Some(PendingInput {
                reservation: PendingReservation::Unreserved,
                request: AttemptRequest::receipt(&new_input),
                bytes: stages[0].clone(),
                delivery: PendingDelivery::Composer(Box::new(ComposerDelivery {
                    method,
                    reason,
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
                    late: None,
                    typing: None,
                    evidence: None,
                    stamp,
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
        conn: &mut Connection,
        observation: &ObservationController,
        input: ComposerInput<'_>,
        deadline: Instant,
    ) -> Result<DeliveryChoice> {
        let ComposerInput {
            operation,
            kind,
            literal,
        } = input;
        let backend =
            coding_agent(&self.run.backend).ok_or_else(|| error("unknown input backend"))?;
        let Some(plan) = self.services.catalog.composer_plan(backend, operation) else {
            let literal = if matches!(kind, AttemptKind::Preview { .. }) {
                crate::runtime::preview::fallback_preview_line(literal)
            } else {
                literal.to_owned()
            };
            return Ok(DeliveryChoice::Ready(DeliverySelection {
                method: storage::DeliveryMethod::Fallback,
                reason: Some("submission_plan_unavailable"),
                stages: fallback_stages(operation.prefix(), &literal)?,
                stamp: storage::PreviewStamp::Notify,
                require_visible_literal: false,
            }));
        };
        if !Self::composer_eligible(observation) {
            if observation.status().eligibility == InputEligibility::Hold(GateReason::Geometry) {
                return Ok(DeliveryChoice::NoFit("composer_too_small"));
            }
            return Ok(DeliveryChoice::Waiting);
        }
        let framing = if self.bracketed_paste {
            plan.literal_framing()
        } else {
            crate::coding_agent::catalog::LiteralFraming::Plain
        };
        let bracketed = framing == crate::coding_agent::catalog::LiteralFraming::BracketedPaste;
        let require_visible_literal =
            self.verified_composer(operation) && observation.require_visible_literal();
        let mut literal = literal.to_owned();
        let mut stamp = storage::PreviewStamp::Notify;
        if let AttemptKind::Preview { message_id } = kind
            && self.verified_composer(operation)
        {
            let message = with_database_deadline(conn, deadline, |conn| {
                crate::broker::get_message(conn, message_id)
            })?;
            let reserved = self
                .pending
                .as_ref()
                .and_then(PendingInput::composer)
                .and_then(|composer| composer.typing);
            let typings = with_database_deadline(conn, deadline, |conn| {
                storage::preview_typings(conn, message_id)
            })?;
            let typings = if let Some(reserved) = reserved {
                ensure(
                    typings == reserved && reserved > 0,
                    "the reserved preview typing changed before selection",
                )?;
                reserved - 1
            } else {
                typings
            };
            let allowed = |literal: &str| bracketed || plan.plain_literal_allowed(literal);
            literal = match crate::runtime::preview::select_rung_with_visibility(
                &message,
                typings,
                observation.live_composer(),
                framing,
                require_visible_literal,
                &allowed,
            ) {
                RungSelection::Selected { rung, literal } => {
                    if rung.consumes_on_delivery() {
                        stamp = storage::PreviewStamp::Consume;
                    }
                    literal
                }
                RungSelection::ComposerTooSmall => {
                    return Ok(DeliveryChoice::NoFit("composer_too_small"));
                }
                RungSelection::ComposerGeometryUnavailable => {
                    return Ok(DeliveryChoice::NoFit("composer_geometry_unavailable"));
                }
            };
        } else if !bracketed && !plan.plain_literal_allowed(&literal) {
            let AttemptKind::Preview { message_id } = kind else {
                return Ok(DeliveryChoice::PlainLimit(
                    plan.plain_limit_refusal(&literal, &self.run.backend),
                ));
            };
            let message = with_database_deadline(conn, deadline, |conn| {
                crate::broker::get_message(conn, message_id)
            })?;
            literal = crate::runtime::preview::pointer_preview_line(&message);
        }
        if !matches!(kind, AttemptKind::Preview { .. }) && self.verified_composer(operation) {
            let Some(live) = observation.live_composer() else {
                return Ok(DeliveryChoice::NoFit("composer_geometry_unavailable"));
            };
            let prefix =
                std::str::from_utf8(operation.prefix()).expect("operation prefixes are UTF-8");
            let staged = format!("{prefix}{literal}");
            let fits = if require_visible_literal {
                live.fits_visible(&staged, framing, Headroom::Transient)
            } else {
                live.fits(&staged, framing, Headroom::Transient)
            };
            if !fits {
                return Ok(DeliveryChoice::NoFit("composer_too_small"));
            }
        }
        let [literal, submit] = plan.stages(&literal, framing)?;
        Ok(DeliveryChoice::Ready(DeliverySelection {
            method: storage::DeliveryMethod::Profile,
            reason: None,
            stages: Arc::from([Arc::from(literal), Arc::from(submit)]),
            stamp,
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

    /// The deadline of the in-flight attempt, which a late-submission park extends.
    pub(super) fn pending_deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|pending| pending.deadline)
    }

    pub(super) fn verification_deadline(&self) -> Option<Instant> {
        let pending = self.pending.as_ref()?;
        let verification = pending.composer()?.verification.as_ref()?;
        Some(verification.until.min(pending.deadline))
    }

    /// The sweep may start a preview only while no ordinary attempt is active and the FIFO is
    /// empty; a stopped FIFO is checked against storage when the preview is handled.
    pub(super) fn sweep_may_start(&self) -> bool {
        self.pending.is_none() && self.queue.is_empty() && self.finalization.is_none()
    }

    pub(super) fn has_deferred_work(&self) -> bool {
        !self.queue.is_empty()
            || self.finalization.is_some()
            || self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.deferred().is_some())
    }

    /// The attempt's current record: the stored row for prompt and exec, and the in-memory
    /// record of the sweep preview or the permission answer, which have no durable receipt.
    fn current_input(&self, conn: &Connection, key: AttemptKey) -> Result<AttemptRecord> {
        match key {
            AttemptKey::Receipt(id) => storage::get_input(conn, id).map(AttemptRecord::Receipt),
            AttemptKey::SweepPreview | AttemptKey::Answer => Ok(self
                .operations
                .get(&key)
                .expect("a receipt-free attempt retains its in-memory record")
                .operation
                .clone()),
        }
    }

    fn sweep_preview_message(&self) -> i64 {
        self.pending
            .as_ref()
            .and_then(|pending| match pending.request.kind {
                AttemptKind::Preview { message_id } => Some(message_id),
                AttemptKind::Prompt | AttemptKind::Exec | AttemptKind::Answer => None,
            })
            .expect("the sweep preview attempt names its message")
    }

    /// Moves an in-progress attempt to `next`; an accepted sweep preview stamps its message.
    fn record_state(
        &self,
        conn: &mut Connection,
        key: AttemptKey,
        expected: storage::InputState,
        next: storage::InputState,
    ) -> Result<AttemptRecord> {
        if let AttemptKey::Receipt(id) = key {
            return storage::record_input_state(conn, &self.run.owner(), id, expected, next)
                .map(AttemptRecord::Receipt);
        }
        ensure(
            key == AttemptKey::SweepPreview,
            "only a sweep preview records an in-memory state",
        )?;
        let AttemptRecord::ReceiptFree(mut record) = self.current_input(conn, key)? else {
            unreachable!("a sweep preview keeps an in-memory record");
        };
        ensure(record.state == expected, "sweep preview state changed")?;
        match next {
            storage::InputState::Accepted => {
                let composer = self
                    .pending
                    .as_ref()
                    .and_then(PendingInput::composer)
                    .expect("an accepted sweep preview keeps its composer delivery");
                if let Some(late) = &composer.late {
                    late.reservation.settle_member(
                        conn,
                        &self.run.owner(),
                        storage::PreviewSettlement::StampPending {
                            stamp: composer.stamp,
                        },
                    )?;
                } else {
                    storage::stamp_preview(
                        conn,
                        &self.run.owner(),
                        self.sweep_preview_message(),
                        composer.stamp,
                    )?;
                }
            }
            storage::InputState::Ready => {
                record.delivery_method = None;
                record.delivery_reason = None;
            }
            _ => {
                return Err(error(
                    "a sweep preview is accepted or returned to zero bytes",
                ));
            }
        }
        record.state = next;
        Ok(AttemptRecord::ReceiptFree(record))
    }

    /// Records an in-progress attempt as uncertain. An uncertain sweep preview stays unnotified on
    /// a verified-composer run, so the sweep types it again; any other run stamps it first.
    fn record_uncertain(
        &self,
        conn: &mut Connection,
        key: AttemptKey,
        cause: storage::StopCause,
    ) -> Result<AttemptRecord> {
        if let AttemptKey::Receipt(id) = key {
            return storage::record_input_uncertain(conn, &self.run.owner(), id, cause)
                .map(AttemptRecord::Receipt);
        }
        ensure(
            key == AttemptKey::SweepPreview,
            "only a sweep preview records an in-memory uncertainty",
        )?;
        let AttemptRecord::ReceiptFree(mut record) = self.current_input(conn, key)? else {
            unreachable!("a sweep preview keeps an in-memory record");
        };
        ensure(
            record.state == storage::InputState::InProgress,
            "sweep preview state changed",
        )?;
        let message_id = self.sweep_preview_message();
        let composer = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .expect("uncertain preview keeps its composer delivery");
        let second = composer.typing == Some(2);
        let abandon = !self.verified_composer(ComposerOperation::Prompt) || second;
        if let Some(late) = &composer.late {
            let settlement = if abandon {
                storage::PreviewSettlement::StampPending {
                    stamp: storage::PreviewStamp::Notify,
                }
            } else {
                storage::PreviewSettlement::ClearPending
            };
            late.reservation
                .settle_member(conn, &self.run.owner(), settlement)?;
        } else if abandon {
            storage::stamp_preview(
                conn,
                &self.run.owner(),
                message_id,
                storage::PreviewStamp::Notify,
            )?;
        }
        if second && self.verified_composer(ComposerOperation::Prompt) {
            self.record_diagnostic(
                storage::RunnerDiagnosticSource::PreviewSweep,
                &format!(
                    "preview delivery: message {message_id} abandoned after pointer retry: {}",
                    cause.as_str()
                ),
            );
        }
        record.state = storage::InputState::Uncertain;
        record.stop_cause = Some(cause);
        Ok(AttemptRecord::ReceiptFree(record))
    }

    /// Publishes a stopped attempt's result; a sweep preview publishes only an uncertain result,
    /// identified by its message.
    fn publish_outcome(
        &self,
        observation: &ObservationController,
        key: AttemptKey,
        stage: SubmissionStage,
        stop_cause: Option<storage::StopCause>,
    ) {
        if let AttemptKey::Receipt(id) = key {
            Self::publish_result(observation, id, stage, stop_cause);
            return;
        }
        assert!(
            key == AttemptKey::SweepPreview,
            "a permission answer publishes no delivery result"
        );
        if let Some(cause) = stop_cause {
            let method = self
                .operations
                .get(&key)
                .and_then(|retained| retained.operation.delivery_method())
                .expect("a stopped sweep preview recorded its method");
            observation.publish_delivery_result(storage::preview_delivery_result_cause(
                self.sweep_preview_message(),
                method,
                stage.as_str(),
                cause,
            ));
        }
    }

    fn publish_result(
        observation: &ObservationController,
        input_id: i64,
        stage: SubmissionStage,
        stop_cause: Option<storage::StopCause>,
    ) {
        observation.publish_delivery_result(storage::input_delivery_result_cause(
            input_id,
            stage.as_str(),
            stop_cause,
        ));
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
                    retained.operation = AttemptRecord::Receipt(operation);
                    retained.attempt_available = false;
                }
                Self::publish_result(observation, id, SubmissionStage::ZeroBytes, None);
                Ok(())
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
        if self.input_fenced {
            return Ok(());
        }
        self.watch_blocked(conn, observation)?;
        let active_zero = self
            .active_deferred()
            .is_some_and(|(_, _, written)| !written);
        if (self.queue.is_empty() && !active_zero) || self.finalization.is_some() {
            return Ok(());
        }
        let entries: Vec<i64> = self
            .queue
            .iter()
            .map(|queued| queued.receipt.input_id)
            .collect();
        let read = with_database_deadline(
            conn,
            self.services.clock.now() + DEFERRED_FINALIZATION,
            |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
                let mut sweep = Vec::with_capacity(entries.len());
                for input_id in &entries {
                    sweep.push((*input_id, storage::get_input(&tx, *input_id)?.state));
                }
                let target = self.deferred_target(&tx)?;
                tx.commit()?;
                Ok((sweep, target))
            },
        );
        let (sweep, target) = match read {
            Ok(read) => read,
            Err(cause) if cause.transient_storage() => {
                self.watch_head(observation);
                return Ok(());
            }
            Err(cause) => return Err(cause),
        };
        if let Some((input_id, state)) = sweep
            .iter()
            .find(|(_, state)| *state != storage::InputState::Ready)
        {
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

    /// Tracks queued input or a pending preview waiting behind the run's lowest uncertain ordinary
    /// input, and publishes one blocked `input_delivery_stalled` once that wait lasts the stall
    /// bound. A transient storage failure skips the pass and keeps the wait.
    fn watch_blocked(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
    ) -> Result<()> {
        let (run_id, member_id) = (self.run.run_id, self.run.member_id);
        let queued = !self.queue.is_empty();
        let read = with_database_deadline(
            conn,
            self.services.clock.now() + DEFERRED_FINALIZATION,
            |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
                let blocker = storage::first_uncertain_ordinary_input(&tx, run_id)?;
                let waiter = blocker.is_some()
                    && (queued || crate::broker::oldest_pending_preview(&tx, member_id)?.is_some());
                tx.commit()?;
                Ok((blocker, waiter))
            },
        );
        let (blocker, waiter) = match read {
            Ok(read) => read,
            Err(cause) if cause.transient_storage() => return Ok(()),
            Err(cause) => return Err(cause),
        };
        let Some(blocker) = blocker.filter(|_| waiter) else {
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
            Some(head.receipt.input_id),
            None,
            since,
            now,
            self.services.clock.as_ref(),
        ));
        let input_id = head.receipt.input_id;
        self.record_composer_hold(observation, "input", input_id);
    }

    /// Publishes one `input_delivery_stalled` for the sweep's selected preview once the composer
    /// has held it for the stall bound.
    fn watch_preview(&mut self, observation: &ObservationController, message_id: i64) {
        let now = self.services.clock.now();
        if observation.below_minimum() {
            self.preview_wait = None;
            return;
        }
        if self
            .preview_wait
            .as_ref()
            .is_none_or(|wait| wait.message_id != message_id)
        {
            self.preview_wait = Some(PreviewWait {
                message_id,
                since: now,
                stalled: false,
            });
        }
        let wait = self
            .preview_wait
            .as_mut()
            .expect("the preview wait is recorded");
        if wait.stalled || now.duration_since(wait.since) < self.stall_bound {
            return;
        }
        wait.stalled = true;
        observation.publish_delivery_stalled(stalled_record(
            None,
            Some(message_id),
            wait.since,
            now,
            self.services.clock.as_ref(),
        ));
        self.record_composer_hold(observation, "message", message_id);
    }

    fn record_composer_hold(
        &self,
        observation: &ObservationController,
        kind: &'static str,
        id: i64,
    ) {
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
            Self::composer_diagnostic_source(kind),
            &format!(
                "composer {kind}={id} role=member backend={backend} mux={mux} phase=admission stage=zero_bytes layout={layout} cursor={cursor} before=unknown after={after} framing=unknown settle_ms={settle_ms} cause=composer_busy"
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

    fn composer_diagnostic_source(kind: &str) -> storage::RunnerDiagnosticSource {
        match kind {
            "input" => storage::RunnerDiagnosticSource::Observation,
            "message" => storage::RunnerDiagnosticSource::PreviewSweep,
            _ => unreachable!("composer diagnostics address an input or message"),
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
                if composer.late.is_none()
                    && composer.written_stages + 1 == composer.stages.len() =>
            {
                ("pre_submit", "partial", composer.evidence)
            }
            _ => return Ok(()),
        };
        let (kind, id) = match key {
            AttemptKey::SweepPreview => ("message", self.sweep_preview_message()),
            _ => ("input", key.receipt_id()),
        };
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
        let literal_index = usize::from(composer.method == storage::DeliveryMethod::Fallback);
        let staged = &composer.stages[literal_index];
        let chunks = composer_stage_text(composer.operation, staged)?;
        let framing = if staged[composer.operation.prefix().len()..].starts_with(PASTE_OPEN) {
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
            Self::composer_diagnostic_source(kind),
            &format!(
                "composer {kind}={id} role=member backend={backend} mux={mux} phase={phase} stage={stage} layout={layout} cursor={cursor} before={before} after={after} framing={framing} bytes={bytes} scalars={scalars} settle_ms={settle_ms} cause={cause}"
            ),
        );
        Ok(())
    }

    /// Starts the queued head once no interaction blocks it, or settles it when its attempt
    /// budget expires or its preview was consumed.
    fn start_deferred(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
        deadline: Instant,
    ) -> Result<()> {
        if self.input_fenced {
            return Ok(());
        }
        let Some(head) = self.queue.front() else {
            return Ok(());
        };
        let (kind, operation) = (AttemptKind::receipt(head.receipt.kind), head.operation);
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
        let head = self
            .queue
            .front_mut()
            .expect("the checked queue head remains");
        if matches!(blocker, Some(OrdinaryBlocker::Interaction)) {
            head.attempt_deadline = None;
            return Ok(());
        }
        if blocker.is_none() {
            let literal = head.literal.clone();
            let choice = self.select_delivery(
                conn,
                observation,
                ComposerInput {
                    operation,
                    kind,
                    literal: &literal,
                },
                deadline,
            )?;
            match choice {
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
        let composer_operation = head.operation;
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
        let requirement = self.attempt_requirement(composer_operation, selection.stages.len())?;
        if attempt_deadline.saturating_duration_since(now) < requirement {
            self.note_head_obstacle("delivery_budget_exhausted");
            return Ok(());
        }
        let DeliverySelection {
            method,
            reason,
            stages,
            stamp,
            require_visible_literal,
        } = selection;
        let head = self.queue.pop_front().expect("queued head remains");
        let key = AttemptKey::Receipt(input_id);
        self.operations.insert(
            key,
            RetainedInput {
                operation: AttemptRecord::Receipt(head.receipt.clone()),
                bytes: stages[0].clone(),
                selection: RetainedSelection::Composer {
                    method,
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
            request: AttemptRequest {
                operation_key: head.receipt.operation_key.clone(),
                kind: AttemptKind::receipt(head.receipt.kind),
                payload_digest: head.receipt.payload_digest.clone(),
            },
            bytes: stages[0].clone(),
            delivery: PendingDelivery::Composer(Box::new(ComposerDelivery {
                method,
                reason,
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
                    transition: Some(DeferredChange::Begin(method, reason)),
                    comparison_obstacle: Some(storage::StopCause::ComposerUnreadable),
                }),
                late: None,
                typing: None,
                evidence: None,
                stamp,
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
        if submit && self.verified_composer(composer.operation) {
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
        let cutoff = if submit {
            deadline
        } else {
            deadline - PASTE_CLOSE_RESERVE
        };
        Some((cutoff, DeadlineExpired))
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
        self.cancel_deferred(conn, observation, prior, unresolved, reason)
    }

    pub(super) fn deferred_preflight(
        &mut self,
        conn: &mut Connection,
        observation: &ObservationController,
    ) -> Result<bool> {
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
                let waiting_for_composer = blocker.is_none()
                    && !Self::composer_eligible(observation)
                    && self
                        .services
                        .catalog
                        .composer_plan(self.backend, head.operation)
                        .is_some();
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
        let transition = if suspended && matches!(change, DeferredChange::Begin(..)) {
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
            .operation = AttemptRecord::Receipt(operation.clone());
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
        let insufficient_budget = self.verified_composer(composer.operation)
            && pending
                .deadline
                .saturating_duration_since(self.services.clock.now())
                < self.attempt_requirement(composer.operation, composer.stages.len())?;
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
        self.release_unwritten_preview(conn, deadline)?;
        let pending = self.pending.take().expect("immediate pending input");
        if matches!(pending.request.kind, AttemptKind::Preview { .. }) {
            self.operations.remove(&AttemptKey::SweepPreview);
            return Ok(SubmissionResult::held(defer_reason));
        }
        let input_id = pending.receipt_id();
        let composer = pending
            .delivery
            .into_composer()
            .expect("immediate composer delivery");
        let operation = match input_id {
            Some(id) => {
                self.operations.remove(&AttemptKey::Receipt(id));
                with_database_deadline(conn, deadline, |conn| {
                    storage::requeue_zero_byte_immediate(conn, &self.run.owner(), id, defer_reason)
                })?
            }
            None => {
                let reservation = with_database_deadline(conn, deadline, |conn| {
                    self.validate_live(conn)?;
                    storage::reserve_input_with_provenance(
                        conn,
                        &self.run.owner(),
                        &pending.request.new_input(),
                        storage::NewReservation {
                            selection: None,
                            defer_reason: Some(defer_reason),
                        },
                    )
                })?;
                match reservation {
                    storage::InputReservation::Inserted(operation) => operation,
                    storage::InputReservation::Existing(operation) => {
                        return Ok(self.result(&operation));
                    }
                }
            }
        };
        self.queue.push_front(QueuedInput {
            receipt: operation.clone(),
            stalled: false,
            literal: composer.literal,
            operation: composer.operation,
            attempt_deadline: None,
            obstacle: defer_reason,
            head_since: None,
            too_small: defer_reason == "composer_too_small",
        });
        Ok(self.result(&operation))
    }

    fn release_unwritten_preview(
        &mut self,
        conn: &mut Connection,
        deadline: Instant,
    ) -> Result<()> {
        let Some(pending) = &mut self.pending else {
            return Ok(());
        };
        let AttemptKind::Preview { message_id } = pending.request.kind else {
            return Ok(());
        };
        let composer = pending
            .composer_mut()
            .expect("a preview has a composer delivery");
        let Some(typing) = composer.typing else {
            return Ok(());
        };
        let retained = &self.operations[&AttemptKey::SweepPreview];
        if retained.stage != SubmissionStage::ZeroBytes {
            return Ok(());
        }
        ensure(
            !retained.leased && retained.written_bytes == 0 && !composer.started,
            "a zero-byte typing release requires the idle writer",
        )?;
        composer
            .pane
            .as_ref()
            .expect("an unwritten typing holds the pane lock")
            .validate_binding(&self.database_url, &self.placement)?;
        with_database_deadline(conn, deadline, |conn| {
            storage::release_preview_typing(conn, message_id, typing)
        })?;
        composer.typing = None;
        Ok(())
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
        Self::publish_result(observation, operation.input_id, stage, operation.stop_cause);
        Ok(())
    }

    fn retained_checkpoint(&self, attempt: AttemptKey) -> Result<InputCheckpoint> {
        let retained = self
            .operations
            .get(&attempt)
            .ok_or_else(|| error("retained input operation is absent"))?;
        Ok(InputCheckpoint {
            #[cfg(test)]
            attempt,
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
            if let AttemptRecord::Receipt(stored) = &current {
                ensure(
                    stored.run_id == self.run.run_id
                        && stored.operation_key == operation.request.operation_key
                        && stored.payload_digest == operation.request.payload_digest
                        && AttemptKind::receipt(stored.kind) == operation.request.kind,
                    "input reservation changed before write",
                )?;
            }
            if let Some(selection) = &operation.permission() {
                self.validate_permission_association(&tx, selection)?;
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
            retained: Some(retained),
            proof: Some(proof),
            deferred: self
                .pending
                .as_ref()
                .expect("guarded input is pending")
                .deferred()
                .is_some(),
            deadline,
            parked_until: None,
            permit: GuardPermit::Fresh,
            clock: self.services.clock.clone(),
            exclusion: std::marker::PhantomData,
        }))
    }

    pub(crate) fn advance(
        &mut self,
        conn: &mut Connection,
        transport: &mut Transport,
        pty: &mut impl PtyIo,
        observation: &ObservationController,
        deadline: Instant,
    ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
        self.output_seq = transport.screen_seq();
        let context = self.input_context();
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
                InputPhase::Parked => self.parked_turn(
                    conn,
                    (transport, observation),
                    effective,
                    &mut terminal_bookkeeping,
                ),
            }
        })();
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
        let source = match self
            .release_unwritten_preview(conn, self.services.clock.now() + DEFERRED_FINALIZATION)
        {
            Ok(()) => source,
            Err(cleanup) => source.with_diagnostic(cleanup.message()),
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
        let (operation, literal, request, deadline, id, deferred) = (
            composer.operation,
            composer.literal.clone(),
            pending.request.clone(),
            pending.deadline,
            pending.attempt(),
            composer.deferred.is_some(),
        );
        let choice = self.select_delivery(
            conn,
            observation,
            ComposerInput {
                operation,
                kind: request.kind,
                literal: &literal,
            },
            deadline,
        )?;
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
            method,
            reason,
            stages,
            stamp,
            require_visible_literal,
        } = selection;
        if let Some(id) = id {
            let retained = self.operations.get(&id).expect("zero-byte receipt remains");
            ensure(
                retained.stage == SubmissionStage::ZeroBytes
                    && retained.written_bytes == 0
                    && !retained.leased,
                "zero-byte selection requires its recorded writer exclusion",
            )?;
            if let AttemptRecord::ReceiptFree(_) = &retained.operation {
                let AttemptRecord::ReceiptFree(record) = &mut self
                    .operations
                    .get_mut(&id)
                    .expect("zero-byte receipt remains")
                    .operation
                else {
                    unreachable!("the matched receipt-free record remains");
                };
                record.delivery_method = Some(method);
                record.delivery_reason = reason.map(str::to_owned);
            } else if retained.operation.delivery_method() != Some(method)
                || retained.operation.delivery_reason() != reason
            {
                let expected = retained.operation.receipt().clone();
                let input_id = id.receipt_id();
                let operation = with_database_deadline(conn, deadline, |conn| {
                    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    self.validate_live(&tx)?;
                    ensure(
                        storage::get_input(&tx, input_id)? == expected,
                        "zero-byte selection receipt changed",
                    )?;
                    let count = tx.execute("UPDATE member_input_operations SET delivery_method=?1,delivery_reason=?2,updated_at=?3 WHERE input_id=?4 AND state='in_progress'", rusqlite::params![method.as_str(),reason,self.services.clock.wall_stamp(),input_id])?;
                    ensure(
                        count == 1,
                        "zero-byte selection requires its in-progress receipt",
                    )?;
                    let operation = storage::get_input(&tx, input_id)?;
                    tx.commit()?;
                    Ok(operation)
                })?;
                self.operations
                    .get_mut(&id)
                    .expect("zero-byte receipt remains")
                    .operation = AttemptRecord::Receipt(operation);
            }
            let retained = self
                .operations
                .get_mut(&id)
                .expect("zero-byte receipt remains");
            retained.bytes = stages[0].clone();
            retained.selection = RetainedSelection::Composer {
                method,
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
        composer.method = method;
        composer.reason = reason;
        composer.stages = stages;
        composer.stamp = stamp;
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
                (AttemptKey::Answer, receipt_free_record(None))
            }
            PendingDelivery::Composer(composer)
                if matches!(pending.request.kind, AttemptKind::Preview { .. }) =>
            {
                (
                    AttemptKey::SweepPreview,
                    receipt_free_record(Some((composer.method, composer.reason))),
                )
            }
            PendingDelivery::Composer(composer) => {
                let reservation = storage::NewReservation {
                    selection: Some((composer.method, composer.reason)),
                    defer_reason: None,
                };
                let reservation = with_database_deadline(conn, effective, |conn| {
                    self.validate_live(conn)?;
                    storage::reserve_input_with_provenance(
                        conn,
                        &self.run.owner(),
                        &pending.request.new_input(),
                        reservation,
                    )
                })?;
                match reservation {
                    storage::InputReservation::Inserted(operation) => (
                        AttemptKey::Receipt(operation.input_id),
                        AttemptRecord::Receipt(operation),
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
                        method: composer.method,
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
        let literal_index = usize::from(composer.method == storage::DeliveryMethod::Fallback);
        if *next_stage + 1 != stages.len()
            || *next_stage <= literal_index
            || !self.verified_composer(composer.operation)
        {
            return Ok(None);
        }
        let screen = transport.snapshot();
        let phase = if composer.late.is_some() {
            ComposerPhase::Parked
        } else {
            ComposerPhase::PreSubmit
        };
        let inspection = self.inspect_staged_composer(composer, &screen, phase)?;
        Ok(Some((screen.screen_seq, inspection)))
    }

    fn inspect_staged_composer(
        &self,
        composer: &ComposerDelivery,
        screen: &ScreenSnapshot,
        phase: ComposerPhase,
    ) -> Result<ComposerInspection> {
        let literal_index = usize::from(composer.method == storage::DeliveryMethod::Fallback);
        let chunks = composer_stage_text(composer.operation, &composer.stages[literal_index])?;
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
            stages,
            next_stage,
            offset,
            ..
        } = &retained.selection
        else {
            return Err(error("ordinary writer selection changed"));
        };
        let literal_index = usize::from(composer.method == storage::DeliveryMethod::Fallback);
        let between_chunks = *next_stage == literal_index && *offset > 0;
        let status = observation.status();
        if self.verified_composer(composer.operation)
            && observation
                .composer_inspection()
                .is_some_and(|inspection| inspection.guard == ComposerGuard::Menu)
        {
            return Ok(Some(storage::StopCause::ComposerUnreadable));
        }
        if let Some(OrdinaryBlocker::Interaction) = ordinary_blocker(&status) {
            return Ok(Some(interaction_cause(&status)));
        }
        let remaining = pending
            .deadline
            .saturating_duration_since(self.services.clock.now());
        if (between_chunks && remaining <= PASTE_CLOSE_RESERVE)
            || (*next_stage + 1 == stages.len()
                && self.verified_composer(composer.operation)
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
        if let Some(late) = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .and_then(|composer| composer.late.as_ref())
            && late.expired(self.services.clock.as_ref())
        {
            return self.parked_turn(
                conn,
                (transport, observation),
                effective,
                terminal_bookkeeping,
            );
        }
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
            if self.parks(cause) {
                return self.park_preview(conn, cause);
            }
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
            if self.parks(cause) {
                return self.park_preview(conn, cause);
            }
            *terminal_bookkeeping = true;
            return self.interrupt_composer(conn, id, observation, effective, cause);
        }
        let Some(output_seq) = fresh else {
            return Ok(None);
        };
        match self.count_preview_typing(conn, effective)? {
            TypingCount::Counted => {}
            TypingCount::LockBusy => return Ok(None),
            TypingCount::Refused(reply) => return Ok(Some(reply)),
        }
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

    /// Counts a sweep preview's typing once, holding the pane lock, right before its first
    /// literal byte; a refused typing ends the attempt with zero bytes.
    fn count_preview_typing(
        &mut self,
        conn: &mut Connection,
        effective: Instant,
    ) -> Result<TypingCount> {
        let Some(pending) = self.pending.as_ref() else {
            return Ok(TypingCount::Counted);
        };
        let AttemptKind::Preview { message_id } = pending.request.kind else {
            return Ok(TypingCount::Counted);
        };
        let composer = pending
            .composer()
            .expect("a sweep preview is a composer delivery");
        if composer.typing.is_some() || composer.written_stages > 0 {
            return Ok(TypingCount::Counted);
        }
        if !self.hold_composer_pane()? {
            return Ok(TypingCount::LockBusy);
        }
        let now = crate::time::format_utc(self.services.clock.wall_now());
        let counted = with_database_deadline(conn, effective, |conn| {
            storage::count_preview_typing(conn, message_id, &now)
        })?;
        let Some(typing) = counted else {
            self.pending = None;
            self.operations.remove(&AttemptKey::SweepPreview);
            return Ok(TypingCount::Refused(InputControlReply::Submission(
                SubmissionResult::held("preview_typing_refused"),
            )));
        };
        self.pending
            .as_mut()
            .and_then(PendingInput::composer_mut)
            .expect("the counted preview remains")
            .typing = Some(typing);
        Ok(TypingCount::Counted)
    }

    /// Whether a pre-submit window closing with `cause` parks the attempt: only a sweep preview
    /// on a verified-composer run whose literal the pane clips or hides parks.
    fn parks(&self, cause: storage::StopCause) -> bool {
        matches!(
            cause,
            storage::StopCause::ComposerClipped | storage::StopCause::ComposerUnreadable
        ) && self
            .pending
            .as_ref()
            .is_some_and(|pending| matches!(pending.request.kind, AttemptKind::Preview { .. }))
            && self.verified_composer(ComposerOperation::Prompt)
    }

    /// Parks the typed preview for late submission: records the park while the pane lock is
    /// still held, then releases the lock. A renewed park keeps its original window.
    fn park_preview(
        &mut self,
        conn: &mut Connection,
        cause: storage::StopCause,
    ) -> Result<Option<InputControlReply>> {
        let now = self.services.clock.now();
        self.record_composer_stop(AttemptKey::SweepPreview, cause)?;
        let message_id = self.sweep_preview_message();
        let composer = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .expect("a parked preview is a composer delivery");
        let late = match composer.late.as_ref() {
            Some(late) => LateSubmission {
                next_check: now + LATE_SUBMISSION_CHECK,
                ..late.clone()
            },
            None => {
                let wall_until = self
                    .services
                    .clock
                    .wall_now()
                    .checked_add(LATE_SUBMISSION_WINDOW)
                    .map_err(|error| {
                        CafleetError::App(format!("member preview expiry: {error}"))
                    })?;
                let reservation = storage::PreviewReservation {
                    message_id,
                    typings: composer.typing.expect("a parked preview was typed"),
                    parked_until: crate::time::format_utc(wall_until),
                };
                if !storage::park_member_preview(conn, &reservation)? {
                    let message = crate::broker::get_message(conn, message_id)?;
                    let reason = if message.status == crate::broker::MessageStatus::Completed {
                        "consumed"
                    } else {
                        "preview_reservation_changed"
                    };
                    return self.end_park(conn, reason);
                }
                LateSubmission {
                    cause,
                    until: now + LATE_SUBMISSION_WINDOW,
                    next_check: now + LATE_SUBMISSION_CHECK,
                    reservation,
                }
            }
        };
        let pending = self.pending.as_mut().expect("the parked preview remains");
        pending.phase = InputPhase::Parked;
        pending.deadline = late.until + LATE_SUBMISSION_ATTEMPT;
        let composer = pending
            .composer_mut()
            .expect("a parked preview is a composer delivery");
        composer.late = Some(late);
        composer.pane = None;
        Ok(None)
    }

    /// Ends a park whose message a poll consumed: no submit key and no uncertain outcome.
    fn end_park(
        &mut self,
        conn: &mut Connection,
        reason: &'static str,
    ) -> Result<Option<InputControlReply>> {
        let message_id = self.sweep_preview_message();
        if let Some(late) = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .and_then(|composer| composer.late.as_ref())
        {
            late.reservation.settle_member(
                conn,
                &self.run.owner(),
                storage::PreviewSettlement::CompletedOnly,
            )?;
        }
        self.record_diagnostic(
            storage::RunnerDiagnosticSource::PreviewSweep,
            &format!("preview delivery: message {message_id} park ended: {reason}"),
        );
        self.pending = None;
        self.operations.remove(&AttemptKey::SweepPreview);
        Ok(Some(InputControlReply::Submission(SubmissionResult::held(
            reason,
        ))))
    }

    /// Re-reads the parked message and compares the composer once per check interval: a whole
    /// literal resumes the attempt toward its submit key, and contradicting text, an emptied
    /// composer or the window's end stops it as uncertain.
    fn parked_turn(
        &mut self,
        conn: &mut Connection,
        (transport, observation): (&mut Transport, &ObservationController),
        effective: Instant,
        terminal_bookkeeping: &mut bool,
    ) -> Result<Option<InputControlReply>> {
        let id = self.reserved_attempt()?;
        let now = self.services.clock.now();
        let late = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .and_then(|composer| composer.late.as_ref())
            .expect("a parked preview records its park")
            .clone();
        if now < late.next_check && !late.expired(self.services.clock.as_ref()) {
            return Ok(None);
        }
        self.pending
            .as_mut()
            .and_then(PendingInput::composer_mut)
            .and_then(|composer| composer.late.as_mut())
            .expect("a parked preview records its park")
            .next_check = now + LATE_SUBMISSION_CHECK;
        let status = with_database_deadline(conn, effective, |conn| late.reservation.status(conn))?;
        match status {
            Some(crate::broker::MessageStatus::InputRequired) => {}
            Some(crate::broker::MessageStatus::Completed) => {
                return self.end_park(conn, "consumed");
            }
            _ => return self.end_park(conn, "preview_reservation_changed"),
        }
        let stop =
            if late.expired(self.services.clock.as_ref()) || Self::composer_eligible(observation) {
                Some(late.cause)
            } else {
                match self.composer_mismatch(id, transport)? {
                    None => {
                        let pending = self.pending.as_mut().expect("the parked preview remains");
                        pending.phase = InputPhase::AwaitBeforeWrite;
                        pending.deadline = now + LATE_SUBMISSION_ATTEMPT;
                        return Ok(None);
                    }
                    Some(storage::StopCause::LiteralMismatch) => {
                        Some(storage::StopCause::LiteralMismatch)
                    }
                    Some(_) => None,
                }
            };
        match stop {
            Some(cause) => {
                *terminal_bookkeeping = true;
                self.interrupt_composer(conn, id, observation, effective, cause)
            }
            None => Ok(None),
        }
    }

    /// Stops a staged composer delivery; a deferred attempt publishes its partial result
    /// instead of replying.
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
        pending.bytes = Arc::from(PASTE_CLOSE);
        pending.phase = InputPhase::Closing;
        let retained = self.operations.get_mut(&id).expect("stopped input remains");
        let RetainedSelection::Composer { closing, .. } = &mut retained.selection else {
            return Err(error("paste cleanup requires ordinary input"));
        };
        *closing = true;
        retained.bytes = Arc::from(PASTE_CLOSE);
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
        let literal_index = usize::from(composer.method == storage::DeliveryMethod::Fallback);
        let literal = &stages[literal_index];
        let written = if *next_stage > literal_index {
            literal.len()
        } else if *next_stage == literal_index {
            *offset
        } else {
            0
        };
        let prefix = composer.operation.prefix().len();
        let bracketed = literal
            .get(prefix..)
            .is_some_and(|bytes| bytes.starts_with(PASTE_OPEN));
        let complete_prefix = std::str::from_utf8(&literal[..written]).is_ok()
            && (!bracketed
                || written <= prefix
                || (written >= prefix + PASTE_OPEN.len()
                    && written <= literal.len() - PASTE_CLOSE.len())
                || written == literal.len());
        let needs_close =
            bracketed && written >= prefix + PASTE_OPEN.len() && written < literal.len();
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
        let bytes = self
            .pending
            .as_ref()
            .expect("armed pending input")
            .bytes
            .clone();
        let boundary = self.deferred_boundary();
        let write_deadline = boundary.map_or(effective, |(until, _)| effective.min(until));
        let late = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .and_then(|composer| composer.late.clone());
        if let Some(late) = &late
            && late.expired(self.services.clock.as_ref())
        {
            return self.parked_turn(
                conn,
                (transport, observation),
                effective,
                terminal_bookkeeping,
            );
        }
        let parked_binding = late.map(|late| {
            (
                late,
                self.run.clone(),
                self.placement.clone(),
                self.lock.clone(),
            )
        });
        let mut guard = match self.acquire_write_guard(conn, transport, observation, write_deadline)
        {
            Ok(Some(guard)) => guard,
            Ok(None) => return Ok(None),
            Err(CafleetError::DeadlineExceeded) if boundary.is_some() => return Ok(None),
            Err(cause) => return Err(cause),
        };
        let before_stage = guard
            .retained
            .as_ref()
            .expect("write guard retains its input")
            .stage;
        let before_count = guard
            .retained
            .as_ref()
            .expect("write guard retains its input")
            .written_bytes;
        let write = if let Some((late, run, placement, lock)) = &parked_binding {
            let submit_by = write_deadline.min(late.until);
            let result = with_database_budget(conn, Deadline::until(submit_by), |conn| {
                conn.busy_handler(Some(|_| false))?;
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                Self::validate_run_binding(&tx, run, placement, lock)?;
                let status = late.reservation.status(&tx)?;
                let reason = match status {
                    Some(crate::broker::MessageStatus::Completed) => Some("consumed"),
                    Some(crate::broker::MessageStatus::InputRequired)
                        if crate::broker::oldest_pending_preview(&tx, run.member_id)?
                            .is_some_and(|head| head.message_id == late.reservation.message_id) =>
                    {
                        None
                    }
                    _ => Some("preview_reservation_changed"),
                };
                if let Some(reason) = reason {
                    return Ok(Err(reason));
                }
                let wall_until = late.wall_until();
                let now = guard.clock.now();
                let wall_remaining = wall_until.duration_since(guard.clock.wall_now());
                if wall_remaining.is_negative() {
                    return Err(CafleetError::DeadlineExceeded);
                }
                let wall_remaining = Duration::try_from(wall_remaining)
                    .expect("a nonnegative member park remainder fits in Duration");
                let submit_by = now + wall_remaining.min(submit_by.saturating_duration_since(now));
                check_deadline(now, submit_by)?;
                guard.parked_until = Some(wall_until);
                Ok(Ok(
                    transport.write_programmatic(pty, &bytes, &mut guard, submit_by)
                ))
            });
            match result {
                Ok(Ok(write)) => write,
                Ok(Err(reason)) => {
                    drop(guard);
                    return self.end_park(conn, reason);
                }
                Err(CafleetError::DatabaseBusy(_) | CafleetError::DeadlineExceeded) => {
                    drop(guard);
                    self.pending
                        .as_mut()
                        .expect("parked composer remains")
                        .phase = InputPhase::AwaitBeforeWrite;
                    return Ok(None);
                }
                Err(cause) => return Err(cause),
            }
        } else {
            transport.write_programmatic(pty, &bytes, &mut guard, write_deadline)
        };
        if parked_binding.is_some()
            && matches!(write, Err(CafleetError::DeadlineExceeded))
            && !matches!(
                guard.permit,
                GuardPermit::IoPossible | GuardPermit::ResultRecorded
            )
        {
            drop(guard);
            self.pending
                .as_mut()
                .expect("parked composer remains")
                .phase = InputPhase::AwaitBeforeWrite;
            return Ok(None);
        }
        if guard.deferred && matches!(write, Err(CafleetError::DeadlineExceeded)) {
            return Ok(None);
        }
        let attempted = matches!(
            guard.permit,
            GuardPermit::IoPossible | GuardPermit::ResultRecorded
        );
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
        let literal_stage = self
            .pending
            .as_ref()
            .and_then(PendingInput::composer)
            .is_some_and(|composer| {
                composer.written_stages
                    == usize::from(composer.method == storage::DeliveryMethod::Fallback)
            });
        if point.written_bytes > 0
            && let Some(composer) = self.pending.as_mut().and_then(PendingInput::composer_mut)
        {
            composer.started = true;
        }
        if matches!(&write, Ok(ProgrammaticWrite::Partial { .. })) && literal_stage {
            let next_bytes = self
                .operations
                .get(&id)
                .expect("partial receipt remains")
                .bytes
                .clone();
            let pending = self.pending.as_mut().expect("partial literal remains");
            pending.bytes = next_bytes;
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
            let settle = self.stage_settle(literal_stage);
            let pending = self.pending.as_mut().expect("pending multistage response");
            if let Some(composer) = pending.composer_mut() {
                composer.written_stages += 1;
                composer.settle_until = Some(self.services.clock.now() + settle);
            }
            pending.bytes = next_bytes;
            pending.phase = InputPhase::AwaitBeforeWrite;
            return Ok(None);
        }
        if matches!(&write, Ok(ProgrammaticWrite::Complete { .. }))
            && point.stage == SubmissionStage::Submitted
            && let Some((output_seq, inspection)) = inspection
        {
            let verification = PostSubmitVerification {
                until: wrote_at + POST_SUBMIT_VERIFICATION,
                output_seq,
                episode_seq: observation.active_episode_seq(),
                baseline: inspection,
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
        let reply = InputControlReply::Submission(self.attempt_result(id, &operation));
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
        retained.operation = AttemptRecord::Receipt(operation.clone());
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
                Self::publish_result(observation, id, stage, operation.stop_cause);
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
        self.publish_outcome(observation, id, stage, operation.stop_cause());
        self.record_composer_stop(id, stop.cause)?;
        let reply = self.attempt_result(id, &operation);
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
            retained: Some(retained),
            proof: None,
            deadline: effective,
            parked_until: None,
            permit: GuardPermit::Fresh,
            clock: self.services.clock.clone(),
            exclusion: std::marker::PhantomData,
        };
        let written = transport.write_programmatic(pty, PASTE_CLOSE, &mut guard, effective);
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
                let queued = id == AttemptKey::SweepPreview
                    && verification.baseline.queue == DirectorQueueEvidence::Absent
                    && inspection.queue == DirectorQueueEvidence::Present;
                if !retained
                    && now < verify_by
                    && let Some(editor) = editor
                {
                    confirmed = (new_interaction && (empty || suggestion))
                        || (block.is_none()
                            && inspection.guard == ComposerGuard::Clear
                            && ((queued && (bare_clear || suggestion))
                                || (suggestion && Self::composer_eligible(observation))));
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
            let reply = self.attempt_result(id, &operation);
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
        let source = match self
            .release_unwritten_preview(conn, self.services.clock.now() + DEFERRED_FINALIZATION)
        {
            Ok(()) => source,
            Err(cleanup) => source.with_diagnostic(cleanup.message()),
        };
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
                self.publish_outcome(
                    observation,
                    id,
                    stage,
                    Some(storage::StopCause::WriteFailed),
                );
                source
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
        self.operations.remove(&AttemptKey::SweepPreview);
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
        let composer_reader = crate::coding_agent::Detector::new(&services.catalog, backend, None);
        Ok(Self {
            composer_reader,
            placement,
            operations: BTreeMap::new(),
            answered_interactions: BTreeSet::new(),
            pending: None,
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
            finalization: None,
            deferred_failed: false,
            output_seq: 0,
            bracketed_paste: false,
            stall_bound: STALL_BOUND,
            preview_wait: None,
            preview_hold: None,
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
        self.output_seq = transport.screen_seq();
        self.bracketed_paste = transport.bracketed_paste();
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
        combine_manual_progress(progress, accounting).map_err(|source| self.failure(source))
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
    mod scalar_screen_sequence {
        use crate::runtime::TerminalSize;
        use crate::runtime::input::tests::ordinary_prompt::support::{Host, with_host};
        use crate::runtime::input::tests::permission_inspection_contracts::{
            inspect_request, request, stable_form, with_inspection,
        };
        use crate::runtime::transport::InputDrain;
        use crate::runtime::transport::test_support::SNAPSHOT_COUNT;

        fn resize(h: &mut Host) -> u64 {
            let before = h.transport.snapshot();
            h.transport
                .resize(
                    &mut h.pty,
                    TerminalSize {
                        rows: before.rows + 1,
                        cols: before.cols,
                    },
                )
                .unwrap();
            let after = h.transport.snapshot().screen_seq;
            assert!(after > before.screen_seq);
            after
        }

        #[test]
        fn a_quiet_tick_records_the_resized_sequence_without_cloning_the_screen() {
            with_host(|h| {
                h.drain();
                let expected = resize(h);
                SNAPSHOT_COUNT.set(0);
                h.coordinator
                    .progress_with_manual(&mut h.transport, |t| {
                        t.tick(
                            &mut h.human,
                            &mut h.pty,
                            &mut h.output,
                            &mut h.controller.observer(&h.writer, h.clock.as_ref()),
                        )
                    })
                    .unwrap();
                assert_eq!(SNAPSHOT_COUNT.get(), 0);
                assert_eq!(h.coordinator.output_seq, expected);
            });
        }

        #[test]
        fn advancing_ordinary_input_reads_the_current_sequence_without_cloning_the_screen() {
            with_host(|h| {
                let expected = resize(h);
                SNAPSHOT_COUNT.set(0);
                assert!(h.advance().is_none());
                assert_eq!(SNAPSHOT_COUNT.get(), 0);
                assert_eq!(h.coordinator.output_seq, expected);
            });
        }

        #[test]
        fn a_successful_permission_inspection_returns_the_sequence_without_cloning_the_screen() {
            with_inspection(|h, _, _| {
                let ids = stable_form(h);
                h.drain();
                let expected = h.transport.snapshot().screen_seq;
                let request = request(h, ids);
                SNAPSHOT_COUNT.set(0);
                let value = inspect_request(h, request, h.until).unwrap();
                assert_eq!(SNAPSHOT_COUNT.get(), 0);
                assert!(value.request_token.is_some());
                assert_eq!(value.output_seq, expected);
            });
        }

        #[test]
        fn successful_and_failed_drains_record_all_observed_output() {
            for broken_display in [false, true] {
                with_host(|h| {
                    h.drain();
                    let before = h.transport.snapshot().screen_seq;
                    h.child_output(b"\x1b[0m");
                    h.output.broken = broken_display;
                    let outcome = h.coordinator.progress_with_manual(&mut h.transport, |t| {
                        t.quiesce_for_input(
                            &mut h.human,
                            &mut h.pty,
                            &mut h.output,
                            &mut h.controller.observer(&h.writer, h.clock.as_ref()),
                            h.until,
                        )
                    });
                    if broken_display {
                        assert!(outcome.is_err(), "a broken display fails the drain");
                    } else {
                        assert_eq!(outcome.unwrap(), InputDrain::Quiescent);
                    }
                    let expected = h.transport.snapshot().screen_seq;
                    assert!(expected > before, "broken display: {broken_display}");
                    assert_eq!(
                        h.coordinator.output_seq, expected,
                        "broken display: {broken_display}"
                    );
                });
            }
        }
    }

    mod manual_progress {
        use crate::coding_agent::ProfileCatalog;
        use crate::error::CafleetError;
        use crate::runtime::input::tests::ordinary_prompt::support::RunnerFixture;
        use crate::runtime::input::*;
        use crate::time::Clock as _;
        use std::io::ErrorKind;
        use std::panic::AssertUnwindSafe;
        use std::panic::catch_unwind;
        use std::panic::resume_unwind;
        use std::time::Duration;
        use std::time::Instant;

        use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty};

        impl RunnerFixture {
            fn coordinator(&mut self) -> InputCoordinator {
                InputCoordinator::new(
                    &mut self.fixture.conn,
                    &self.fixture.run,
                    self.lock.clone(),
                    crate::runtime::input::tests::ordinary_prompt::support::services(
                        ProfileCatalog::bundled().clone(),
                        crate::runtime::input::test_support::default_input_hooks(),
                        crate::runtime::input::STAGE_SETTLE,
                        "manual progress",
                        &self.clock,
                    ),
                    self.until,
                )
                .unwrap()
            }

            fn quiet_control(&mut self) {
                loop {
                    self.controller
                        .poll(
                            &self.transport.snapshot(),
                            &self.writer,
                            self.clock.as_ref(),
                        )
                        .unwrap();
                    let health = self.controller.health(&self.writer);
                    if !health.degraded && health.pending_count == 0 {
                        break;
                    }
                    assert!(self.clock.now() < self.until, "writer health: {health:?}");
                    self.clock.advance(Duration::from_millis(1));
                }
                assert_eq!(
                    self.transport
                        .quiesce_for_input(
                            &mut FakeInput::default(),
                            &mut FakePty::new(b"", 1),
                            &mut FakeDisplay::default(),
                            &mut self.controller.observer(&self.writer, self.clock.as_ref()),
                            self.until,
                        )
                        .unwrap(),
                    InputDrain::Quiescent
                );
            }
        }

        fn with_harness(body: impl FnOnce(&mut RunnerFixture)) {
            let mut harness = RunnerFixture::new(
                ProfileCatalog::bundled(),
                None,
                TerminalSize { rows: 24, cols: 80 },
                TransportLimits {
                    input_bytes: 64,
                    display_bytes: 64,
                    bytes_per_tick: 64,
                },
                Instant::now() + Duration::from_secs(4),
                crate::runtime::test_support::VIRTUAL_LEAD,
            );
            let primary = catch_unwind(AssertUnwindSafe(|| body(&mut harness)));
            let cleanup = catch_unwind(AssertUnwindSafe(|| harness.finish()));
            if let Err(panic) = primary.and(cleanup) {
                resume_unwind(panic);
            }
        }

        #[test]
        fn manual_progress_counts_only_new_reads_across_pending_zero_and_successive_steps() {
            with_harness(|h| {
                h.quiet_control();
                let mut coordinator = h.coordinator();
                assert_eq!(coordinator.manual_generation, 0);
                let mut human = FakeInput::default();
                human.chunks.push_back(b"first".to_vec());
                let mut pty = FakePty {
                    blocked: true,
                    ..FakePty::new(b"", 1)
                };
                let mut calls = 0;
                let result = coordinator
                    .progress_with_manual(&mut h.transport, |transport| {
                        calls += 1;
                        transport.quiesce_for_input(
                            &mut human,
                            &mut pty,
                            &mut FakeDisplay::default(),
                            &mut h.controller.observer(&h.writer, h.clock.as_ref()),
                            h.until,
                        )
                    })
                    .unwrap();
                assert_eq!(result, InputDrain::Pending);
                assert_eq!(calls, 1);
                assert_eq!(human.consumed, b"first");
                assert_eq!(h.transport.human_generation(), 5);
                assert_eq!(coordinator.manual_generation, 5);
                assert_eq!(h.transport.pending_input_bytes(), 5);
                assert!(pty.written.is_empty());

                let zero = coordinator
                    .progress_with_manual(&mut h.transport, |transport| {
                        calls += 1;
                        transport.tick(
                            &mut human,
                            &mut pty,
                            &mut FakeDisplay::default(),
                            &mut h.controller.observer(&h.writer, h.clock.as_ref()),
                        )
                    })
                    .unwrap();
                assert_eq!(zero.human_bytes, 0);
                assert_eq!(calls, 2);
                assert_eq!(h.transport.human_generation(), 5);
                assert_eq!(coordinator.manual_generation, 5);
                assert_eq!(h.transport.pending_input_bytes(), 5);

                human.chunks.push_back(b"+next".to_vec());
                pty.blocked = false;
                let next = coordinator
                    .progress_with_manual(&mut h.transport, |transport| {
                        calls += 1;
                        transport.tick(
                            &mut human,
                            &mut pty,
                            &mut FakeDisplay::default(),
                            &mut h.controller.observer(&h.writer, h.clock.as_ref()),
                        )
                    })
                    .unwrap();
                assert_eq!(next.human_bytes, 5);
                assert_eq!(calls, 3);
                assert_eq!(human.consumed, b"first+next");
                assert_eq!(h.transport.human_generation(), 10);
                assert_eq!(coordinator.manual_generation, 10);
                assert_eq!(h.transport.pending_input_bytes(), 0);
                assert_eq!(pty.written, b"first+next");
            });
        }

        #[test]
        fn manual_progress_accounts_real_human_read_before_returning_the_pty_failure() {
            with_harness(|h| {
                h.quiet_control();
                let mut coordinator = h.coordinator();
                let mut human = FakeInput::default();
                human.chunks.push_back(b"typed".to_vec());
                let mut pty = FakePty {
                    failure: Some(ErrorKind::BrokenPipe),
                    ..FakePty::new(b"", 1)
                };
                let mut calls = 0;
                let result = coordinator.progress_with_manual(&mut h.transport, |transport| {
                    calls += 1;
                    transport.tick(
                        &mut human,
                        &mut pty,
                        &mut FakeDisplay::default(),
                        &mut h.controller.observer(&h.writer, h.clock.as_ref()),
                    )
                });
                let failure = match result {
                    Ok(_) => panic!("actual PTY failure remains the progress result"),
                    Err(failure) => failure,
                };
                assert_eq!(calls, 1);
                assert_eq!(human.consumed, b"typed");
                assert_eq!(h.transport.human_generation(), 5);
                assert_eq!(coordinator.manual_generation, 5);
                assert_eq!(h.transport.pending_input_bytes(), 5);
                assert_eq!(pty.offers, vec![b"typed".to_vec()]);
                assert!(pty.written.is_empty());
                assert_eq!(pty.reads, 0);
                assert!(matches!(&failure.source, CafleetError::App(message)
                    if message == "member runtime: fixture PTY write failure"));
                assert_eq!(failure.source.exit_code(), 1);
                assert_eq!(failure.context.run_id, Some(h.fixture.run.run_id));
                assert_eq!(failure.context.interaction_id, None);
                assert_eq!(failure.context.input_id, None);
                assert_eq!(failure.context.operation_key, None);
            });
        }

        #[test]
        fn manual_progress_composes_only_the_constructed_accounting_error_branches() {
            let only = combine_manual_progress(
                Ok(17),
                Err(CafleetError::DatabaseBusy("accounting only".into())),
            )
            .expect_err("accounting error remains visible after successful progress");
            assert!(
                matches!(&only, CafleetError::DatabaseBusy(message) if message == "accounting only")
            );
            assert_eq!(only.exit_code(), 1);
            let both = combine_manual_progress::<()>(
                Err(CafleetError::Usage("primary progress".into())),
                Err(CafleetError::DatabaseBusy("secondary accounting".into())),
            )
            .expect_err("both errors remain visible");
            assert_eq!(both.exit_code(), 2);
            match both {
                CafleetError::WithDiagnostics { cause, diagnostics } => {
                    assert!(
                        matches!(*cause, CafleetError::Usage(ref message) if message == "primary progress")
                    );
                    assert_eq!(diagnostics, vec!["secondary accounting"]);
                }
                other => {
                    panic!(
                        "dual errors retain the primary cause and accounting diagnostic: {other:?}"
                    )
                }
            }
        }
    }

    pub(in crate::runtime::input) mod ordinary_prompt {
        use crate::broker::runtime as storage;
        use crate::coding_agent::ProfileCatalog;
        use crate::error::CafleetError;
        use crate::runtime::input::*;
        use crate::runtime::test_support::Fixture;
        use std::io;
        use std::panic::AssertUnwindSafe;
        use std::panic::catch_unwind;
        use std::panic::resume_unwind;
        use std::sync::Arc;
        use std::time::Duration;
        use std::time::Instant;

        use crate::runtime::input::tests::ordinary_prompt::support::*;

        fn submitted(reply: InputControlReply) -> SubmissionResult {
            match reply {
                InputControlReply::Submission(value) => value,
                _ => panic!("ordinary Prompt returns its actual submission"),
            }
        }

        #[test]
        fn checkpoint_hook_error_precedes_expiry_and_blocks_before_write() {
            use std::sync::Mutex;

            #[derive(Clone, Copy)]
            struct ObservedCheckpoint {
                attempt: AttemptKey,
                stage: SubmissionStage,
                written_bytes: u64,
                output_seq: u64,
                deadline: Instant,
            }

            struct ExpiringReservedHooks {
                fail: bool,
                observed: Mutex<Option<ObservedCheckpoint>>,
                clock: Arc<TestClock>,
            }

            impl InputHooks for ExpiringReservedHooks {
                fn checkpoint(
                    &self,
                    boundary: InputBoundary,
                    state: &InputCheckpoint,
                    deadline: Instant,
                ) -> std::result::Result<(), CafleetError> {
                    assert!(matches!(boundary, InputBoundary::Reserved));
                    assert!(self.clock.now() < deadline);
                    {
                        let mut observed = self.observed.lock().unwrap();
                        assert!(observed.is_none(), "one actual reservation checkpoint");
                        *observed = Some(ObservedCheckpoint {
                            attempt: state.attempt,
                            stage: state.stage,
                            written_bytes: state.written_bytes,
                            output_seq: state.output_seq,
                            deadline,
                        });
                    }
                    self.clock
                        .advance(deadline.saturating_duration_since(self.clock.now()));
                    assert!(self.clock.now() >= deadline);
                    if self.fail {
                        Err(CafleetError::App(
                            "fixture checkpoint failed after expiry".into(),
                        ))
                    } else {
                        Ok(())
                    }
                }
            }

            for fail in [true, false] {
                with_host(|h| {
                    let key = "prompt:checkpoint-error-expiry";
                    let cache_count = h.coordinator.operations.len();
                    assert!(h.handle(h.request(key)).unwrap().is_none());
                    let pending = h.pending_snapshot();
                    let hooks = Arc::new(ExpiringReservedHooks {
                        fail,
                        observed: Mutex::new(None),
                        clock: h.clock.clone(),
                    });
                    h.coordinator.services.hooks = hooks.clone();
                    let deadline = h.clock.now() + Duration::from_millis(150);
                    assert!(deadline < h.until);
                    let failure = (0..8)
                        .find_map(|_| {
                            h.drain();
                            match h.coordinator.advance(
                                &mut h.fixture.conn,
                                &mut h.transport,
                                &mut h.pty,
                                &h.controller,
                                deadline,
                            ) {
                                Err(failure) => Some(failure),
                                Ok(None) => None,
                                Ok(Some(_)) => panic!("the hook blocks before a reply"),
                            }
                        })
                        .expect("the real reservation reaches the configured checkpoint");
                    let ObservedCheckpoint {
                        attempt,
                        stage,
                        written_bytes: written,
                        output_seq,
                        deadline: actual_deadline,
                    } = hooks
                        .observed
                        .lock()
                        .unwrap()
                        .as_ref()
                        .copied()
                        .expect("the hook received the actual reserved input");
                    let id = attempt.receipt_id();
                    assert_eq!(actual_deadline, deadline);
                    assert!(h.clock.now() >= deadline);
                    if fail {
                        assert!(
                            matches!(&failure.source, CafleetError::App(cause) if cause == "fixture checkpoint failed after expiry")
                        );
                    } else {
                        assert!(matches!(&failure.source, CafleetError::DeadlineExceeded));
                    }
                    assert_eq!(failure.context.run_id, Some(h.fixture.run.run_id));
                    assert_eq!(failure.context.input_id, attempt.receipt());
                    assert_eq!(failure.context.operation_key.as_deref(), Some(key));
                    assert_eq!(stage, SubmissionStage::ZeroBytes);
                    assert_eq!(written, 0);
                    let retained = h.coordinator.retained_checkpoint(attempt).unwrap();
                    assert_eq!(
                        (
                            retained.attempt,
                            retained.stage,
                            retained.written_bytes,
                            retained.output_seq,
                        ),
                        (attempt, stage, written, output_seq)
                    );
                    let blocked = h.pending_snapshot();
                    assert_eq!(
                        (&blocked.0, &blocked.1, &blocked.2, blocked.3),
                        (&pending.0, &pending.1, &pending.2, pending.3)
                    );
                    assert!(matches!(blocked.4, InputPhase::Blocked), "fail={fail}");
                    assert_eq!(blocked.5, Some(id));
                    assert_eq!(h.coordinator.operations.len(), cache_count + 1);
                    let durable = storage::get_input(&h.fixture.conn, id).unwrap();
                    assert_eq!(durable.state, storage::InputState::InProgress);
                    let changes = h.fixture.conn.total_changes();
                    assert!(h.try_advance().unwrap().is_none());
                    assert!(h.pending_snapshot() == blocked);
                    assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), durable);
                    assert_eq!(h.fixture.conn.total_changes(), changes);
                    assert!(h.pty.offers.is_empty());
                    assert!(h.pty.stages.is_empty());
                    assert!(h.pty.program.is_empty());
                    assert!(h.pty.manual.is_empty());
                });
            }
        }

        #[test]
        fn prompt_reservation_and_each_hook_require_a_fresh_drain_before_one_real_write() {
            let profile = HostProfile {
                stage_settle: crate::runtime::input::composer_submit_settle(CodingAgent::Codex),
                ..HostProfile::metadata()
            };
            with_profile_host(catalog(), encoded(), profile, |h| {
                let id = h.arm("prompt:fixture-complete");
                assert!(h.advance().is_none());
                assert!(
                    h.pty.offers.is_empty(),
                    "no stage is written without a fresh drain"
                );
                h.drain();
                let first_seq = h.transport.snapshot().screen_seq;
                let reply = loop {
                    assert!(
                        h.clock.now() < h.until,
                        "the staged write completes in time"
                    );
                    if let Some(reply) = h.advance() {
                        break submitted(reply);
                    }
                    h.clock.advance(Duration::from_millis(5));
                    h.drain();
                };
                assert!(matches!(reply.status, SubmissionStatus::Accepted));
                assert!(matches!(reply.stage, SubmissionStage::Submitted));
                assert_eq!(reply.input_id, Some(id));
                assert_eq!(
                    h.pty.stage_bytes(),
                    vec![LITERAL.as_bytes().to_vec(), b"~".to_vec()]
                );
                let gaps = h.pty.stage_gaps();
                assert_eq!(gaps.len(), 1, "{gaps:?}");
                assert!(
                    gaps[0] >= Duration::from_secs(1),
                    "the submit key follows the production settle: {gaps:?}"
                );
                assert!(!h.pty.offers.iter().any(|offer| offer.contains(&0x1b)));
                assert_eq!(delivery_selection(h, id), (Some("profile".into()), None));
                assert_eq!(h.pty.program, vec![encoded()]);
                assert!(matches!(
                    storage::get_input(&h.fixture.conn, id).unwrap().state,
                    storage::InputState::Accepted
                ));
                let retained = h
                    .coordinator
                    .retained_checkpoint(AttemptKey::Receipt(id))
                    .unwrap();
                assert!(matches!(retained.stage, SubmissionStage::Submitted));
                assert_eq!(
                    retained.written_bytes,
                    u64::try_from(encoded().len()).unwrap()
                );
                assert!(retained.output_seq >= first_seq);
                assert_eq!(reply.output_seq, Some(retained.output_seq));
                let repeat = h.request("prompt:fixture-complete");
                let replay = submitted(h.handle(repeat).unwrap().expect("retained key lookup"));
                assert!(matches!(replay.status, SubmissionStatus::Accepted));
                assert_eq!(replay.input_id, Some(id));
                assert_eq!(h.pty.program.len(), 1);
                assert_eq!(h.hooks.count("reserved"), 1);
                assert!(h.hooks.count("before") >= 1);
                assert!(h.hooks.count("after") >= 1);
            });
        }

        #[test]
        fn prompt_positive_short_writes_continue_to_one_confirmed_submission() {
            with_host(|host| {
                let id = host.arm("prompt:fixture-short");
                host.pty.short = Some(3);
                let reply = composer_reliability::finish(host, true);
                assert_eq!(reply.status, SubmissionStatus::Accepted);
                assert_eq!(reply.input_id, Some(id));
                assert_eq!(host.pty.written, encoded());
                assert_eq!(
                    storage::get_input(&host.fixture.conn, id).unwrap().state,
                    storage::InputState::Accepted
                );
                let checkpoint = host
                    .coordinator
                    .retained_checkpoint(AttemptKey::Receipt(id))
                    .unwrap();
                assert_eq!(checkpoint.written_bytes, encoded().len() as u64);
                assert!(host.hooks.count("after") > 1);
                let points = host.hooks.points.lock().unwrap();
                let after = points
                    .iter()
                    .rev()
                    .find(|point| {
                        point.boundary == "after" && point.id == Some(AttemptKey::Receipt(id))
                    })
                    .expect("the completed short writes retain their final checkpoint");
                assert_eq!(after.count, checkpoint.written_bytes);
                assert!(after.seq <= checkpoint.output_seq);
            });
        }

        #[test]
        fn prompt_failed_write_after_a_possible_byte_records_write_failed() {
            with_host(|h| {
                let id = h.arm("prompt:fixture-failed");
                h.pty.failure = Some(io::ErrorKind::BrokenPipe);
                h.drain();
                let Err(failure) = h.try_advance() else {
                    panic!("an actual PTY write failure surfaces");
                };
                assert!(
                    failure
                        .source
                        .message()
                        .contains("injected PTY write failure"),
                    "{failure:?}"
                );
                let stored = storage::get_input(&h.fixture.conn, id).unwrap();
                assert_eq!(stored.state, storage::InputState::Uncertain);
                assert_eq!(stored.stop_cause, Some(storage::StopCause::WriteFailed));
                h.pty.failure = None;
                let repeat = h.request("prompt:fixture-failed");
                let replay = submitted(h.handle(repeat).unwrap().expect("retained key lookup"));
                assert_eq!(replay.status, SubmissionStatus::Uncertain);
                assert_eq!(replay.reason.as_deref(), Some("write_failed"));
            });
        }

        #[test]
        fn prompt_reservation_race_returns_existing_uncertainty_without_write_authority() {
            with_host(|h| {
                let key = "prompt:interleaved-reservation";
                let request = h.request(key);
                assert!(h.handle(request).unwrap().is_none());
                assert!(
                    storage::find_input(&h.fixture.conn, h.fixture.run.run_id, key)
                        .unwrap()
                        .is_none()
                );
                let new = storage::NewInput {
                    operation_key: key.into(),
                    kind: storage::InputKind::Prompt,
                    payload_digest: storage::input_payload_digest(
                        h.fixture.run.run_id,
                        &SubmitInput {
                            operation_key: key.into(),
                            input_kind: storage::InputKind::Prompt,
                            literal: LITERAL.into(),
                        },
                    ),
                };
                let mut independent =
                    crate::db::connect(&format!("sqlite:///{}", h.fixture.conn.path().unwrap()))
                        .unwrap();
                let original = storage::test_support::reserve_input(
                    &mut independent,
                    &h.fixture.run.owner(),
                    &new,
                )
                .unwrap();
                assert!(matches!(original.state, storage::InputState::InProgress));
                assert_eq!(
                    storage::find_input(&h.fixture.conn, h.fixture.run.run_id, key).unwrap(),
                    Some(original.clone())
                );
                let reply = submitted(
                    (0..3)
                        .find_map(|_| {
                            h.drain();
                            h.advance()
                        })
                        .expect("retained reservation resolves within three real drained turns"),
                );
                let after = storage::get_input(&independent, original.input_id).unwrap();
                assert!(
                    reply.input_id == Some(original.input_id)
                        && matches!(reply.status, SubmissionStatus::Uncertain)
                        && matches!(reply.stage, SubmissionStage::Unknown)
                        && h.pty.offers.is_empty()
                        && after == original,
                    "existing reservation retains its history without fresh write authority: status={}; input_id={:?}; stage={:?}; offers={:?}; before={original:?}; after={after:?}",
                    reply.status.as_str(),
                    reply.input_id,
                    reply.stage,
                    h.pty.offers,
                );
            });
        }

        mod guards {
            use crate::runtime::input::tests::ordinary_prompt::*;

            fn rejected(result: Result<ProgrammaticWrite>) {
                assert!(
                    result.is_err(),
                    "genuine guarded write is refused before native I/O"
                );
            }

            fn binding(
                h: &mut Host,
                other: Option<&mut Transport>,
                wrong_bytes: bool,
                stale: bool,
            ) {
                let id = h.arm("prompt:guard-binding");
                h.drain();
                let before = storage::get_input(&h.fixture.conn, id).unwrap();
                let mut guard = h
                    .coordinator
                    .acquire_write_guard(
                        &mut h.fixture.conn,
                        &mut h.transport,
                        &h.controller,
                        h.until,
                    )
                    .unwrap()
                    .expect("actual Armed acquisition");
                if stale {
                    h.transport
                        .tick(
                            &mut h.human,
                            &mut h.pty,
                            &mut h.output,
                            &mut h.controller.observer(&h.writer, h.clock.as_ref()),
                        )
                        .unwrap();
                }
                let bytes = if wrong_bytes {
                    b"unselected bytes".to_vec()
                } else {
                    LITERAL.as_bytes().to_vec()
                };
                match other {
                    Some(other) => {
                        rejected(other.write_programmatic(&mut h.pty, &bytes, &mut guard, h.until))
                    }
                    None => rejected(
                        h.transport
                            .write_programmatic(&mut h.pty, &bytes, &mut guard, h.until),
                    ),
                }
                rejected(h.transport.write_programmatic(
                    &mut h.pty,
                    LITERAL.as_bytes(),
                    &mut guard,
                    h.until,
                ));
                assert!(h.pty.offers.is_empty());
                drop(guard);
                let point = h
                    .coordinator
                    .retained_checkpoint(AttemptKey::Receipt(id))
                    .unwrap();
                assert!(matches!(point.stage, SubmissionStage::ZeroBytes));
                assert_eq!(point.written_bytes, 0);
                assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), before);
            }

            #[test]
            fn prompt_genuine_guard_binds_transport_turn_and_selected_bytes_and_consumes_rejection()
            {
                with_host(|h| {
                    with_host(|other| binding(h, Some(&mut other.transport), false, false))
                });
                with_host(|h| binding(h, None, true, false));
                with_host(|h| binding(h, None, false, true));
            }

            #[test]
            fn prompt_guard_drop_distinguishes_consumed_pre_io_from_unrecorded_possible_io() {
                for possible in [false, true] {
                    with_host(|h| {
                        let id = h.arm("prompt:guard-drop");
                        h.drain();
                        let before = storage::get_input(&h.fixture.conn, id).unwrap();
                        let hooks = h.hooks.points.lock().unwrap().len();
                        let mut guard = h
                            .coordinator
                            .acquire_write_guard(
                                &mut h.fixture.conn,
                                &mut h.transport,
                                &h.controller,
                                h.until,
                            )
                            .unwrap()
                            .expect("real reservation and fresh drain");
                        let bound = if possible {
                            h.until
                        } else {
                            h.clock.now() + Duration::from_millis(30)
                        };
                        let effective = guard
                            .begin_write(&h.transport, LITERAL.as_bytes(), bound)
                            .unwrap();
                        assert!(effective <= bound);
                        if possible {
                            guard.mark_io_possible();
                        } else {
                            assert!(
                                guard
                                    .begin_write(&h.transport, LITERAL.as_bytes(), h.until)
                                    .is_err(),
                                "successful pre-I/O validation consumes the permit too"
                            );
                            h.clock.advance(
                                effective.saturating_duration_since(h.clock.now())
                                    + Duration::from_millis(1),
                            );
                        }
                        drop(guard);
                        let point = h
                            .coordinator
                            .retained_checkpoint(AttemptKey::Receipt(id))
                            .unwrap();
                        if possible {
                            assert!(matches!(point.stage, SubmissionStage::Unknown));
                        } else {
                            assert!(matches!(point.stage, SubmissionStage::ZeroBytes));
                        }
                        assert_eq!(point.written_bytes, 0);
                        assert_eq!(point.output_seq, h.transport.snapshot().screen_seq);
                        assert!(h.pty.offers.is_empty());
                        assert_eq!(
                            h.hooks.points.lock().unwrap().len(),
                            hooks,
                            "drop creates no checkpoint hook"
                        );
                        assert_eq!(
                            storage::get_input(&h.fixture.conn, id).unwrap(),
                            before,
                            "durable InProgress stays unchanged"
                        );
                    });
                }
            }
        }

        mod preview_exec {
            use crate::runtime::input::tests::ordinary_prompt::*;

            fn request(host: &Host, key: String, kind: storage::InputKind) -> InputControlRequest {
                let mut request = host.request(&key);
                let input = SubmitInput {
                    operation_key: key,
                    input_kind: kind,
                    literal: LITERAL.into(),
                };
                request.operation = if kind == storage::InputKind::Exec {
                    InputControlOperation::SubmitExec(input)
                } else {
                    InputControlOperation::SubmitPrompt(input)
                };
                request
            }

            fn complete(host: &mut Host, request: InputControlRequest) -> SubmissionResult {
                let reply = settle(host, request);
                assert_eq!(reply.status, SubmissionStatus::Accepted);
                assert_eq!(reply.stage, SubmissionStage::Submitted);
                reply
            }

            #[test]
            fn operations_exec_selects_its_native_shell_plan_and_requires_its_own_coverage() {
                let mut definition = catalog_definition();
                definition["codex"]["screens"]["synthetic-exec-plan"] =
                    crate::coding_agent::catalog::test_support::fixture_at(
                        crate::coding_agent::catalog::test_support::VERSION,
                    );
                definition["codex"]["profile"]["capabilities"]["composer"]["submission"] = serde_json::json!({
                    "prompt":{"literal_framing":"plain","plain_literal_limit":null,"prefix_hex":"","submit_hex":"0d","fixture_ids":["synthetic-exec-plan"]},
                    "exec":{"literal_framing":"plain","plain_literal_limit":null,"prefix_hex":"2120","submit_hex":"6b6c","fixture_ids":["synthetic-exec-plan"]}
                });
                let exec_catalog = crate::coding_agent::catalog::test_support::load(&definition)
                    .unwrap()
                    .without_submission(
                        crate::coding_agent::CodingAgent::Codex,
                        crate::coding_agent::ComposerOperation::Prompt,
                    );
                let mut expected = b"! ".to_vec();
                expected.extend_from_slice(LITERAL.as_bytes());
                expected.extend_from_slice(b"kl");
                with_catalog_host(exec_catalog, expected.clone(), |host| {
                    let key = format!("exec:{}:{}", host.fixture.run.run_id, "b".repeat(64));
                    let input = request(host, key.clone(), storage::InputKind::Exec);
                    let reply = complete(host, input);
                    let row =
                        storage::get_input(&host.fixture.conn, reply.input_id.unwrap()).unwrap();
                    assert_eq!(row.kind, storage::InputKind::Exec);
                    assert_eq!(row.operation_key, key);
                    assert_eq!(row.state, storage::InputState::Accepted);
                    let mut literal = b"! ".to_vec();
                    literal.extend_from_slice(LITERAL.as_bytes());
                    assert_eq!(host.pty.offers, vec![literal, b"kl".to_vec()]);
                    assert_eq!(
                        delivery_selection(host, row.input_id),
                        (Some("profile".into()), None)
                    );
                });
            }
        }

        pub(super) mod composer_reliability {
            use crate::runtime::input::tests::ordinary_prompt::deferred_queue::{
                form, queued, row,
            };
            use crate::runtime::input::tests::ordinary_prompt::*;
            use serde_json::{Value, json};

            const OPEN: &[u8] = b"\x1b[200~";
            const CLOSE: &[u8] = b"\x1b[201~";

            fn after_native_submit(fixture_id: &str, body: impl FnOnce(&mut Host)) {
                use crate::coding_agent::ComposerOperation;
                use crate::coding_agent::catalog::LiteralFraming;

                let (backend, file) =
                    crate::coding_agent::catalog::test_support::bundled_file(fixture_id);
                let screens = file["screens"].as_object().unwrap();
                let fixture = &screens[fixture_id];
                let native_version = fixture["native_version"].as_str().unwrap();
                let size = TerminalSize {
                    rows: u16::try_from(fixture["rows"].as_u64().unwrap()).unwrap(),
                    cols: u16::try_from(fixture["cols"].as_u64().unwrap()).unwrap(),
                };
                let operation = if fixture_id.contains("-composer-exec-") {
                    ComposerOperation::Exec
                } else {
                    assert!(fixture_id.contains("-composer-prompt-"), "{fixture_id}");
                    ComposerOperation::Prompt
                };
                let catalog = ProfileCatalog::bundled().clone();
                let plan = catalog.composer_plan(backend, operation).unwrap();
                let literal = "printf native-verification";
                assert!(plan.plain_literal_allowed(literal));
                let stages = plan.stages(literal, LiteralFraming::Plain).unwrap();
                let staged = std::str::from_utf8(&stages[0]).unwrap();
                let expected = stages.concat();
                with_profile_host(
                    catalog,
                    expected.clone(),
                    HostProfile {
                        backend,
                        native_version: Some(native_version),
                        size,
                        screen: staged_native_editor(backend, size, ""),
                        ..HostProfile::metadata()
                    },
                    |host| {
                        host.confirm_submissions = false;
                        assert!(
                            !host.transport.bracketed_paste(),
                            "native screen replay leaves mode 2004 off"
                        );
                        let mut request = host.request("native:verification");
                        let input = SubmitInput {
                            operation_key: "native:verification".into(),
                            input_kind: if operation == ComposerOperation::Exec {
                                storage::InputKind::Exec
                            } else {
                                storage::InputKind::Prompt
                            },
                            literal: literal.into(),
                        };
                        request.operation = if operation == ComposerOperation::Exec {
                            InputControlOperation::SubmitExec(input)
                        } else {
                            InputControlOperation::SubmitPrompt(input)
                        };
                        if let Some(reply) = host.handle(request).unwrap() {
                            let reply = submitted(reply);
                            panic!("{fixture_id}: {:?} {:?}", reply.status, reply.reason);
                        }
                        until_written(host, staged.len());
                        host.show(staged_native_editor(backend, size, staged));
                        until_written(host, expected.len());
                        assert_eq!(host.pty.written, expected, "{fixture_id}");
                        assert!(
                            host.coordinator.pending.is_some(),
                            "the complete submit key awaits native confirmation: {fixture_id}"
                        );
                        body(host);
                    },
                );
            }

            fn native_verification_reply(host: &mut Host) -> SubmissionResult {
                for _ in 0..256 {
                    if let Some(reply) = turn(host) {
                        return reply;
                    }
                }
                panic!("native verification completes within bounded real coordinator turns");
            }

            #[test]
            fn every_authoritative_retained_native_snapshot_leaves_submit_unconfirmed() {
                use crate::coding_agent::detector::test_support::{
                    bundled_screen, native_fixture_bytes,
                };
                for fixture_id in [
                    "claude-2.1.319-composer-exec-plain-41-args-literal-tapped-v2-herdr-119-68",
                    "claude-2.1.319-composer-exec-plain-41-args-literal-tapped-v2-tmux-120-68",
                    "claude-2.1.319-composer-prompt-plain-41-literal-tapped-v2-herdr-119-33",
                    "claude-2.1.319-composer-prompt-plain-41-literal-tapped-v2-tmux-120-33",
                    "codex-0.167.0-composer-exec-plain-42-args-literal-tapped-v2-tmux-120-39",
                    "codex-0.166.0-composer-exec-plain-42-literal-herdr-092-1",
                    "codex-0.166.0-composer-exec-plain-42-literal-tmux-120-1",
                    "codex-0.167.0-composer-exec-plain-42-literal-herdr-092-1",
                    "codex-0.167.0-composer-exec-plain-42-literal-tmux-120-1",
                    "codex-0.167.0-composer-prompt-plain-41-literal-herdr-092-1",
                    "codex-0.167.0-composer-prompt-plain-41-literal-tmux-120-1",
                    "opencode-2.2.5-composer-exec-plain-41-args-literal-tapped-v2-herdr-119-68",
                    "opencode-2.2.5-composer-exec-plain-41-args-literal-tapped-v2-tmux-120-68",
                    "opencode-2.2.5-composer-prompt-plain-41-literal-tapped-v2-herdr-119-33",
                    "opencode-2.2.5-composer-prompt-plain-41-literal-tapped-v2-tmux-120-33",
                    "codex-0.167.0-composer-prompt-plain-1025-post-1900ms-tapped-v2-tmux-120-37",
                    "codex-0.167.0-composer-exec-plain-1025-args-post-1900ms-tapped-v2-tmux-120-37",
                    "codex-0.167.0-composer-prompt-retained-authoritative-no-submit-tapped-v2-tmux-120-2",
                ] {
                    after_native_submit(fixture_id, |host| {
                        host.show(native_fixture_bytes(&bundled_screen(fixture_id)));
                        assert_ne!(
                            host.controller.health(&host.writer).eligibility,
                            InputEligibility::ComposerEmpty,
                            "{fixture_id}"
                        );
                        host.coordinator
                            .set_post_submit_verification_until(host.clock.now());
                        let reply = native_verification_reply(host);
                        assert_uncertain(host, &reply, storage::StopCause::SubmitUnconfirmed);
                        assert_eq!(reply.stage, SubmissionStage::Submitted, "{fixture_id}");
                    });
                }
            }

            pub(in crate::runtime::input::tests) fn opencode_verification_screen_with_width(
                cols: u16,
                contents: &[&str],
                cursor_col: usize,
            ) -> Vec<u8> {
                let cols = usize::from(cols);
                let padding = "\x1b[38;2;255;255;255m";
                let text = "\x1b[38;2;238;238;238m";
                let accent = "\x1b[38;2;92;156;245m";
                let secondary = "\x1b[38;2;128;128;128m";
                let gap = format!("{padding}{:cols$}\x1b[0m", "");
                let editor = contents
                    .iter()
                    .map(|content| {
                        let width = cols - 2 - content.chars().count();
                        format!(
                            "{accent}┃{padding} {text}{content}{padding}{:width$}\x1b[0m",
                            ""
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\r\n");
                let cursor_row = 23 + contents.len() - 1;
                format!(
                        "\x1b[2J\x1b[22;1H{gap}\r\n{editor}\r\n{gap}\r\n\x1b[38;2;55;90;139m🯦{padding} {text}esc stop{secondary} · {accent}Build{secondary} · {text}Seaglass{secondary} · OpenCode · {text}ctrl+p{secondary} menu\x1b[0m\x1b[{cursor_row};{cursor_col}H"
                    )
                    .into_bytes()
            }

            fn opencode_verification_screen(contents: &[&str], cursor_col: usize) -> Vec<u8> {
                opencode_verification_screen_with_width(120, contents, cursor_col)
            }

            fn staged_native_editor(
                backend: CodingAgent,
                size: TerminalSize,
                literal: &str,
            ) -> Vec<u8> {
                let end = literal.chars().count() + 3;
                match backend {
                    CodingAgent::Opencode => {
                        opencode_verification_screen_with_width(size.cols, &[literal], end)
                    }
                    CodingAgent::Claude => {
                        let border = "─".repeat(usize::from(size.cols));
                        let footer = size.rows;
                        let upper = footer - 3;
                        let editor = upper + 1;
                        let transcript = upper - 4;
                        format!(
                            "\x1b[2J\x1b[{transcript};1HPrevious conversation\x1b[{upper};1H\x1b[38;5;244m{border}\x1b[0m\r\n❯\u{a0}{literal}\r\n\x1b[38;5;244m{border}\x1b[0m\x1b[{footer};1H  ⏵⏵ auto mode on\x1b[{editor};{end}H"
                        )
                        .into_bytes()
                    }
                    CodingAgent::Codex => {
                        crate::runtime::service::test_support::scenario::codex_composer_frame(
                            size, literal,
                        )
                    }
                }
            }

            fn with_opencode_composer(body: impl FnOnce(&mut Host)) {
                use crate::coding_agent::detector::test_support::{
                    bundled_screen, native_fixture_bytes,
                };

                with_profile_host(
                    ProfileCatalog::bundled().clone(),
                    Vec::new(),
                    HostProfile {
                        backend: CodingAgent::Opencode,
                        native_version: Some("2.4.5"),
                        size: TerminalSize {
                            rows: 40,
                            cols: 120,
                        },
                        screen: native_fixture_bytes(&bundled_screen(
                            "opencode-2.4.5-composer-259-tmux-member-clear-120",
                        )),
                        ..HostProfile::metadata()
                    },
                    |host| {
                        host.confirm_submissions = false;
                        body(host);
                    },
                );
            }

            #[test]
            fn opencode_full_preview_consumption_requires_the_editor_to_release_the_literal() {
                use crate::broker::{MessageStatus, get_message, messaging::poll_messages};
                use crate::runtime::preview::canonical_preview_line;

                #[derive(Clone, Copy, Debug)]
                enum AfterSubmit {
                    Clear,
                    ClearAfterPoll,
                    ClearAfterResize,
                    Retained(usize),
                    TransientClear,
                    ClearAtExpiry,
                }
                let cases = [
                    AfterSubmit::Clear,
                    AfterSubmit::ClearAfterPoll,
                    AfterSubmit::ClearAfterResize,
                    AfterSubmit::Retained(0),
                    AfterSubmit::Retained(1),
                    AfterSubmit::Retained(2),
                    AfterSubmit::TransientClear,
                    AfterSubmit::ClearAtExpiry,
                ];
                for case in cases {
                    let name = format!("{case:?}");
                    let idle = opencode_verification_screen(&[""], 3);
                    with_opencode_composer(|host| {
                        let run = host.fixture.run.clone();
                        let body = "a full preview for OpenCode";
                        let message = crate::broker::send_message(
                            &mut host.fixture.conn,
                            run.director_member_id,
                            run.member_id,
                            body,
                        )
                        .unwrap();
                        let id = message.message_id;
                        let literal = canonical_preview_line(&message);
                        let program = [literal.as_bytes(), b"\r"].concat();
                        host.pty.expect_program(program.clone());
                        assert!(
                            host.coordinator
                                .handle_preview(
                                    &mut host.fixture.conn,
                                    &message,
                                    &host.controller,
                                    host.until,
                                )
                                .unwrap()
                                .is_none(),
                            "{name}: stages a verified preview"
                        );
                        until_written(host, literal.len());
                        let end = literal.chars().count() + 3;
                        host.show(opencode_verification_screen(&[&literal], end));
                        until_written(host, program.len());

                        let poll_timestamp = if matches!(case, AfterSubmit::ClearAfterPoll) {
                            let polled = poll_messages(&host.fixture.conn, run.member_id).unwrap();
                            assert_eq!(polled.len(), 1, "{name}");
                            assert_eq!(polled[0].message_id, id, "{name}");
                            assert_eq!(polled[0].text, body, "{name}");
                            Some(polled[0].status_timestamp.clone())
                        } else {
                            None
                        };
                        match case {
                            AfterSubmit::Clear | AfterSubmit::ClearAfterPoll => {
                                host.show(idle.clone());
                            }
                            AfterSubmit::ClearAfterResize => {
                                for rows in [20, 40, 40] {
                                    host.transport
                                        .resize(&mut host.pty, TerminalSize { rows, cols: 120 })
                                        .unwrap();
                                    assert!(
                                        turn(host).is_none(),
                                        "{name}: resize to {rows} without child bytes is not submit evidence"
                                    );
                                    assert_eq!(
                                        get_message(&host.fixture.conn, id).unwrap().status,
                                        MessageStatus::InputRequired,
                                        "{name}: resize to {rows} leaves the message pending"
                                    );
                                }
                                host.show(idle.clone());
                            }
                            AfterSubmit::Retained(blank_rows) => {
                                let mut contents = vec![literal.as_str()];
                                contents.extend(std::iter::repeat_n("", blank_rows));
                                let cursor_col = if blank_rows == 0 { end } else { 3 };
                                host.show(opencode_verification_screen(&contents, cursor_col));
                            }
                            AfterSubmit::TransientClear => {
                                host.show(idle.clone());
                                assert!(
                                    turn(host).is_none(),
                                    "{name}: the first clear is provisional"
                                );
                                host.clock.advance(Duration::from_millis(20));
                                host.show(opencode_verification_screen(&[&literal, ""], 3));
                            }
                            AfterSubmit::ClearAtExpiry => {
                                let until = host.clock.now() + POST_SUBMIT_VERIFICATION;
                                host.clock
                                    .advance(POST_SUBMIT_VERIFICATION - Duration::from_millis(100));
                                host.show(idle.clone());
                                assert!(
                                    turn(host).is_none(),
                                    "{name}: the first clear is provisional"
                                );
                                host.clock
                                    .advance(until.saturating_duration_since(host.clock.now()));
                                host.show(idle.clone());
                            }
                        }

                        let confirmed = matches!(
                            case,
                            AfterSubmit::Clear
                                | AfterSubmit::ClearAfterPoll
                                | AfterSubmit::ClearAfterResize
                        );
                        let redraw_interval = Duration::from_millis(50);
                        let mut next_redraw = host.clock.now() + redraw_interval;
                        let reply = (0..150)
                            .find_map(|_| {
                                let reply = turn(host);
                                if reply.is_none() {
                                    host.clock.advance(WAIT_STEP);
                                    if confirmed && host.clock.now() >= next_redraw {
                                        host.child_output(&idle);
                                        next_redraw = host.clock.now() + redraw_interval;
                                    }
                                }
                                reply
                            })
                            .unwrap_or_else(|| panic!("{name}: verification settles"));
                        assert_eq!(reply.stage, SubmissionStage::Submitted, "{name}");
                        assert_eq!(reply.input_id, None, "{name}");
                        assert_eq!(host.pty.written, program, "{name}");
                        assert_eq!(
                            host.pty.offers,
                            [literal.into_bytes(), b"\r".to_vec()],
                            "{name}: one literal and one Enter"
                        );
                        host.drain();
                        let (typings, notified): (i64, Option<String>) = host
                                .fixture
                                .conn
                                .query_row(
                                    "SELECT preview_typings, notified_at FROM messages WHERE message_id=?1",
                                    [id],
                                    |row| Ok((row.get(0)?, row.get(1)?)),
                                )
                                .unwrap();
                        assert_eq!(typings, 1, "{name}");
                        let stored = get_message(&host.fixture.conn, id).unwrap();
                        let events: Vec<String> = host.fixture.conn.prepare(
                                "SELECT payload_json FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_result' AND json_extract(payload_json,'$.message_id')=?2",
                            ).unwrap().query_map([run.run_id, id], |row| row.get(0))
                                .unwrap().collect::<rusqlite::Result<_>>().unwrap();
                        if !confirmed {
                            assert_eq!(reply.status, SubmissionStatus::Uncertain, "{name}");
                            assert_eq!(stored.status, MessageStatus::InputRequired, "{name}");
                            assert_eq!(notified, None, "{name}");
                            assert_eq!(events.len(), 1, "{name}");
                            let event: serde_json::Value =
                                serde_json::from_str(&events[0]).unwrap();
                            assert_eq!(event["input_id"], serde_json::Value::Null, "{name}");
                            assert_eq!(event["stage"], "submitted", "{name}");
                            assert_eq!(event["cause"]["kind"], "submit_unconfirmed", "{name}");
                            let polled = poll_messages(&host.fixture.conn, run.member_id).unwrap();
                            assert_eq!(polled.len(), 1, "{name}");
                            assert_eq!(polled[0].message_id, id, "{name}");
                            assert_eq!(polled[0].text, body, "{name}");
                        } else {
                            assert_eq!(reply.status, SubmissionStatus::Accepted, "{name}");
                            assert_eq!(stored.status, MessageStatus::Completed, "{name}");
                            let stamp =
                                notified.expect("verified delivery stamps the notification");
                            assert_eq!(
                                stored.status_timestamp.as_str(),
                                poll_timestamp.as_deref().unwrap_or(&stamp),
                                "{name}"
                            );
                            assert!(events.is_empty(), "{name}");
                        }
                        assert!(
                            poll_messages(&host.fixture.conn, run.member_id)
                                .unwrap()
                                .is_empty(),
                            "{name}: a subsequent poll returns nothing"
                        );
                    });
                }
            }

            #[test]
            fn a_parked_member_withholds_the_key_when_utc_expires_before_monotonic_time() {
                let cases = [
                    ("already at expiry", false, Duration::ZERO),
                    (
                        "at expiry during the final reservation check",
                        true,
                        Duration::ZERO,
                    ),
                    (
                        "past expiry during the final reservation check",
                        true,
                        Duration::from_nanos(1),
                    ),
                ];
                for (name, during_final_check, past_expiry) in cases {
                    assert_parked_member_utc_expiry(name, during_final_check, past_expiry);
                }
            }

            fn assert_parked_member_utc_expiry(
                name: &str,
                during_final_check: bool,
                past_expiry: Duration,
            ) {
                use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
                use std::sync::atomic::{AtomicBool, Ordering};

                struct RolloverClock {
                    monotonic: Arc<TestClock>,
                    wall_shift: jiff::SignedDuration,
                    rolled_over: Arc<AtomicBool>,
                }

                impl Clock for RolloverClock {
                    fn now(&self) -> Instant {
                        self.monotonic.now()
                    }

                    fn wall_now(&self) -> jiff::Timestamp {
                        let wall = self.monotonic.wall_now();
                        if self.rolled_over.load(Ordering::SeqCst) {
                            wall.checked_add(self.wall_shift)
                                .expect("test wall shift fits")
                        } else {
                            wall
                        }
                    }

                    fn monotonic_sample(&self) -> Result<crate::time::MonotonicSample> {
                        self.monotonic.monotonic_sample()
                    }

                    fn sleep(&self, duration: Duration) {
                        self.monotonic.sleep(duration);
                    }

                    fn shutdown_unit(&self) -> Duration {
                        self.monotonic.shutdown_unit()
                    }

                    fn kind(&self) -> crate::time::ClockKind {
                        self.monotonic.kind()
                    }
                }

                with_opencode_composer(|host| {
                    let run = host.fixture.run.clone();
                    let message = crate::broker::send_message(
                        &mut host.fixture.conn,
                        run.director_member_id,
                        run.member_id,
                        "an expired parked member preview",
                    )
                    .unwrap();
                    let id = message.message_id;
                    let literal = crate::runtime::preview::canonical_preview_line(&message);
                    host.pty
                        .expect_program([literal.as_bytes(), b"\r"].concat());
                    assert!(
                        host.coordinator
                            .handle_preview(
                                &mut host.fixture.conn,
                                &message,
                                &host.controller,
                                host.until
                            )
                            .unwrap()
                            .is_none()
                    );
                    until_written(host, literal.len());
                    host.show(b"\x1b[2J\x1b[1;1Htemporarily unreadable editor".to_vec());
                    let expiry = (0..100)
                        .find_map(|_| {
                            assert!(turn(host).is_none());
                            host.clock.advance(WAIT_STEP);
                            storage::preview_parked_until(&host.fixture.conn, id).unwrap()
                        })
                        .expect("the unreadable preview parks");
                    let original_until = host
                        .coordinator
                        .pending
                        .as_ref()
                        .unwrap()
                        .composer()
                        .unwrap()
                        .late
                        .as_ref()
                        .unwrap()
                        .until;
                    let revealed =
                        opencode_verification_screen(&[&literal], literal.chars().count() + 3);
                    host.show(revealed.clone());
                    for _ in 0..100 {
                        if host.pending_snapshot().4 == InputPhase::AwaitBeforeWrite {
                            break;
                        }
                        assert!(turn(host).is_none(), "{name}");
                        host.clock.advance(WAIT_STEP);
                    }
                    assert!(
                        host.pending_snapshot().4 == InputPhase::AwaitBeforeWrite,
                        "{name}"
                    );
                    host.show(b"\x1b[2J\x1b[1;1Htemporarily unreadable again".to_vec());
                    for _ in 0..100 {
                        if host.pending_snapshot().4 == InputPhase::Parked {
                            break;
                        }
                        assert!(turn(host).is_none(), "{name}");
                        host.clock.advance(WAIT_STEP);
                    }
                    assert!(host.pending_snapshot().4 == InputPhase::Parked, "{name}");
                    assert_eq!(
                        storage::preview_parked_until(&host.fixture.conn, id)
                            .unwrap()
                            .as_deref(),
                        Some(expiry.as_str()),
                        "{name}: renewing keeps the original wall expiry"
                    );
                    host.show(revealed);
                    for _ in 0..100 {
                        if host.pending_snapshot().4 == InputPhase::Armed {
                            break;
                        }
                        assert!(turn(host).is_none());
                        host.clock.advance(WAIT_STEP);
                    }
                    assert!(host.pending_snapshot().4 == InputPhase::Armed);
                    let late = host
                        .coordinator
                        .pending
                        .as_ref()
                        .unwrap()
                        .composer()
                        .unwrap()
                        .late
                        .as_ref()
                        .expect("the armed key retains the park");
                    assert_eq!(
                        late.until, original_until,
                        "{name}: renewing keeps the monotonic deadline"
                    );
                    assert!(host.clock.now() < late.until, "{name}");
                    assert!(host.clock.wall_stamp() < expiry, "{name}");
                    let wall_until: jiff::Timestamp = expiry.parse().unwrap();
                    let shifted_wall = wall_until.checked_add(past_expiry).unwrap();
                    let rolled_over = Arc::new(AtomicBool::new(!during_final_check));
                    host.coordinator.services.clock = Arc::new(RolloverClock {
                        monotonic: host.clock.clone(),
                        wall_shift: shifted_wall.duration_since(host.clock.wall_now()),
                        rolled_over: rolled_over.clone(),
                    });
                    if during_final_check {
                        let clock_signal = rolled_over.clone();
                        host.fixture
                            .conn
                            .authorizer(Some(move |context: AuthContext<'_>| {
                                if matches!(
                                    context.action,
                                    AuthAction::Read {
                                        table_name: "messages",
                                        column_name: "preview_parked_until",
                                    }
                                ) {
                                    clock_signal.store(true, Ordering::SeqCst);
                                }
                                Authorization::Allow
                            }))
                            .unwrap();
                    }
                    host.drain();
                    let reply = host.try_advance();
                    if during_final_check {
                        host.fixture
                            .conn
                            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
                            .unwrap();
                    }
                    let _reply = reply.unwrap_or_else(|error| panic!("{name}: {error:?}"));
                    assert!(
                        rolled_over.load(Ordering::SeqCst),
                        "{name}: the UTC rollover occurred"
                    );
                    assert_eq!(
                        host.pty.offers,
                        [literal.as_bytes()],
                        "{name}: no Enter at or after UTC expiry"
                    );
                    assert_eq!(
                        storage::preview_typings(&host.fixture.conn, id).unwrap(),
                        1,
                        "{name}"
                    );
                    let polled =
                        crate::broker::messaging::poll_messages(&host.fixture.conn, run.member_id)
                            .unwrap();
                    assert_eq!(polled.len(), 1, "{name}");
                    assert_eq!(polled[0].message_id, id, "{name}");
                    assert_eq!(polled[0].text, message.text, "{name}");
                });
            }

            #[test]
            fn opencode_preview_revalidates_the_literal_after_the_submit_stage_is_armed() {
                for change in ["extra character", "extra blank row"] {
                    with_opencode_composer(|host| {
                        let run = host.fixture.run.clone();
                        let message = crate::broker::send_message(
                            &mut host.fixture.conn,
                            run.director_member_id,
                            run.member_id,
                            "a preview changed while armed",
                        )
                        .unwrap();
                        let literal = crate::runtime::preview::canonical_preview_line(&message);
                        let program = [literal.as_bytes(), b"\r"].concat();
                        host.pty.expect_program(program);
                        assert!(
                            host.coordinator
                                .handle_preview(
                                    &mut host.fixture.conn,
                                    &message,
                                    &host.controller,
                                    host.until,
                                )
                                .unwrap()
                                .is_none(),
                            "{change}"
                        );
                        until_written(host, literal.len());
                        host.show(opencode_verification_screen(
                            &[&literal],
                            literal.chars().count() + 3,
                        ));
                        for _ in 0..16 {
                            if host.hooks.count("before") == 2 {
                                break;
                            }
                            assert!(turn(host).is_none(), "{change}");
                        }
                        assert_eq!(host.hooks.count("before"), 2, "{change}: Enter is armed");
                        assert_eq!(host.pty.written, literal.as_bytes(), "{change}");
                        let database_url =
                            format!("sqlite:///{}", host.fixture.conn.path().unwrap());
                        let placement = host.placement();
                        assert!(
                            PaneLock::try_acquire(&database_url, &placement)
                                .unwrap()
                                .is_none(),
                            "{change}: the final drain happens with the pane locked"
                        );

                        let changed = if change == "extra character" {
                            let edit = format!("{literal}x");
                            opencode_verification_screen(&[&edit], edit.chars().count() + 3)
                        } else {
                            opencode_verification_screen(&[&literal, ""], 3)
                        };
                        host.show(changed);
                        let reply = (0..100)
                            .find_map(|_| {
                                let reply = turn(host);
                                assert_eq!(
                                    host.pty.offers,
                                    [literal.as_bytes()],
                                    "{change}: never offers Enter"
                                );
                                host.clock.advance(WAIT_STEP);
                                reply
                            })
                            .unwrap_or_else(|| panic!("{change}: verification settles"));
                        assert_eq!(reply.status, SubmissionStatus::Uncertain, "{change}");
                        assert_eq!(reply.stage, SubmissionStage::Partial, "{change}");
                        assert_eq!(
                            reply.reason.as_deref(),
                            Some("literal_mismatch"),
                            "{change}"
                        );
                    });
                }
            }

            #[test]
            fn claude_sweep_preview_confirms_only_its_exact_native_queue_echo() {
                use crate::runtime::preview::cue_preview_line;

                let size = TerminalSize { rows: 9, cols: 89 };
                with_profile_host(
                    ProfileCatalog::bundled().clone(),
                    Vec::new(),
                    HostProfile {
                        backend: CodingAgent::Claude,
                        size,
                        screen: staged_native_editor(CodingAgent::Claude, size, ""),
                        ..HostProfile::metadata()
                    },
                    |host| {
                        host.confirm_submissions = false;
                        let run = &host.fixture.run;
                        let message = crate::broker::send_message(
                            &mut host.fixture.conn,
                            run.director_member_id,
                            run.member_id,
                            "a preview for a busy Claude member",
                        )
                        .unwrap();
                        let literal = cue_preview_line(&message);
                        let program = [literal.as_bytes(), b"\r"].concat();
                        host.pty.expect_program(program.clone());
                        assert!(
                            host.coordinator
                                .handle_preview(
                                    &mut host.fixture.conn,
                                    &message,
                                    &host.controller,
                                    host.until
                                )
                                .unwrap()
                                .is_none()
                        );
                        until_written(host, literal.len());
                        host.show(staged_native_editor(CodingAgent::Claude, size, &literal));
                        until_written(host, program.len());
                        assert_eq!(host.pty.written, program);

                        let border = "─".repeat(usize::from(size.cols));
                        let queued = |echo: &str| {
                            format!("\x1b[2J\x1b[3;1H\x1b[38;5;246m❯ {echo}\r\n  ⎿  Queued · ctrl+enter to send now\x1b[6;1H\x1b[38;5;244m{border}\x1b[0m\r\n\x1b[38;5;246m❯\u{a0}\x1b[0m\r\n\x1b[38;5;244m{border}\x1b[0m\r\n  ⏵⏵ auto mode on\x1b[7;3H").into_bytes()
                        };
                        for (name, screen) in [
                            (
                                "another queued preview",
                                queued("[cafleet msg 99] unrelated"),
                            ),
                            (
                                "the same ID with different text",
                                queued(&format!("{literal} edited")),
                            ),
                            (
                                "the retained draft",
                                staged_native_editor(CodingAgent::Claude, size, &literal),
                            ),
                        ] {
                            host.show(screen);
                            assert!(
                                turn(host).is_none(),
                                "{name}: the sweep remains unconfirmed"
                            );
                        }
                        let (first, rest) = literal.rsplit_once(' ').unwrap();
                        host.show(queued(&format!("{first}\r\n  {rest}")));
                        assert_eq!(
                            host.controller.status().eligibility,
                            InputEligibility::Hold(GateReason::Unknown)
                        );
                        let reply = native_verification_reply(host);
                        assert_eq!(reply.status, SubmissionStatus::Accepted);
                        assert_eq!(reply.stage, SubmissionStage::Submitted);
                        let notified: bool = host
                            .fixture
                            .conn
                            .query_row(
                                "SELECT notified_at IS NOT NULL FROM messages WHERE message_id=?1",
                                [message.message_id],
                                |row| row.get(0),
                            )
                            .unwrap();
                        assert!(notified, "the accepted queue echo stamps the preview");
                    },
                );
            }

            /// Sends `body` to the run's member and drives the coordinator's receipt-free sweep
            /// preview of it to its reply, confirming each submit with the idle screen.
            pub(super) fn sweep_preview(
                host: &mut Host,
                body: &str,
                program: impl FnOnce(&crate::broker::MessageRecord) -> Vec<u8>,
            ) -> (crate::broker::MessageRecord, SubmissionResult) {
                host.confirm_submissions = false;
                let run = host.fixture.run.clone();
                let message = crate::broker::send_message(
                    &mut host.fixture.conn,
                    run.director_member_id,
                    run.member_id,
                    body,
                )
                .unwrap();
                host.pty.expect_program(program(&message));
                let until = host.until;
                let reply = match host
                    .coordinator
                    .handle_preview(&mut host.fixture.conn, &message, &host.controller, until)
                    .unwrap()
                {
                    Some(reply) => submitted(reply),
                    None => finish(host, true),
                };
                (message, reply)
            }

            /// The compact preview with the longest stored excerpt whose literal `fits`.
            fn longest_compact(
                message: &crate::broker::MessageRecord,
                fits: impl Fn(&str) -> bool,
            ) -> String {
                (1..=message.text.chars().count())
                    .rev()
                    .map(|prefix| crate::runtime::preview::compact_preview_line(message, prefix))
                    .find(|literal| fits(literal))
                    .expect("a one-scalar excerpt fits")
            }

            #[test]
            fn a_sweep_preview_renders_the_rung_that_fits_and_the_fallback_clause_without_a_plan() {
                use crate::runtime::preview::{canonical_preview_line, fallback_preview_line};
                type Line = fn(&crate::broker::MessageRecord) -> String;
                /// The case name, its catalog, the message body, the typed line and the bytes
                /// framing it before and after.
                type Case = (
                    &'static str,
                    ProfileCatalog,
                    String,
                    Line,
                    &'static [u8],
                    &'static [u8],
                );
                let cases: [Case; 4] = [
                    (
                        "a preview that fits the pane types its full form",
                        catalog(),
                        "w".repeat(1700),
                        canonical_preview_line,
                        b"",
                        b"~",
                    ),
                    (
                        "a preview over the plain limit types its longest compact form within it",
                        configured("plain", json!({"unit":"bytes","max":1024})),
                        "あ".repeat(3000),
                        |message| longest_compact(message, |literal| literal.len() <= 1024),
                        b"",
                        b"~",
                    ),
                    (
                        "a preview taller than the 24x80 pane types its longest compact form",
                        catalog(),
                        "w".repeat(2500),
                        |message| {
                            longest_compact(message, |literal| literal.chars().count() <= 24 * 80)
                        },
                        b"",
                        b"~",
                    ),
                    (
                        "a run without a submission plan types the fallback line with its dismissal clause",
                        catalog().without_submission(
                            crate::coding_agent::CodingAgent::Codex,
                            crate::coding_agent::ComposerOperation::Prompt,
                        ),
                        "fallback preview body".into(),
                        |message| fallback_preview_line(&canonical_preview_line(message)),
                        b"\x1b",
                        b"\r",
                    ),
                ];
                for (name, catalog, body, line, prefix, submit) in cases {
                    with_catalog_host(catalog, Vec::new(), |host| {
                        let program = |message: &crate::broker::MessageRecord| {
                            [prefix, line(message).as_bytes(), submit].concat()
                        };
                        let (message, reply) = sweep_preview(host, &body, program);
                        assert_eq!(reply.status, SubmissionStatus::Accepted, "{name}");
                        let expected = program(&message);
                        assert_eq!(
                            String::from_utf8_lossy(&host.pty.written),
                            String::from_utf8_lossy(&expected),
                            "{name}"
                        );
                    });
                }
            }

            fn configured(framing: &str, limit: Value) -> ProfileCatalog {
                let mut value = catalog_definition();
                for operation in ["prompt", "exec"] {
                    let plan = &mut value["codex"]["profile"]["capabilities"]["composer"]["submission"]
                        [operation];
                    plan["literal_framing"] = json!(framing);
                    plan["plain_literal_limit"] = limit.clone();
                }
                crate::coding_agent::catalog::test_support::load(&value).unwrap()
            }

            fn permission_configured(framing: &str, limit: Value) -> ProfileCatalog {
                let mut definition =
                    crate::coding_agent::catalog::test_support::inspection_fixture_definition();
                let composer = catalog_definition();
                definition["codex"]["screens"]["synthetic-prompt-plan"] =
                    composer["codex"]["screens"]["synthetic-prompt-plan"].clone();
                definition["codex"]["profile"]["rules"]
                    .as_array_mut()
                    .unwrap()
                    .extend([
                        composer["codex"]["profile"]["rules"][0].clone(),
                        crate::coding_agent::catalog::test_support::synthetic_text_rule(),
                    ]);
                definition["codex"]["profile"]["capabilities"]["composer"] =
                    composer["codex"]["profile"]["capabilities"]["composer"].clone();
                for operation in ["prompt", "exec"] {
                    let plan = &mut definition["codex"]["profile"]["capabilities"]["composer"]["submission"]
                        [operation];
                    plan["literal_framing"] = json!(framing);
                    plan["plain_literal_limit"] = limit.clone();
                }
                crate::coding_agent::catalog::test_support::load(&definition).unwrap()
            }

            fn program(literal: &str, bracketed: bool) -> Vec<u8> {
                let mut bytes = Vec::new();
                if bracketed {
                    bytes.extend_from_slice(OPEN);
                }
                bytes.extend_from_slice(literal.as_bytes());
                if bracketed {
                    bytes.extend_from_slice(CLOSE);
                }
                bytes.push(b'~');
                bytes
            }

            fn request(host: &Host, key: &str, literal: &str) -> InputControlRequest {
                let mut request = host.request(key);
                let InputControlOperation::SubmitPrompt(input) = &mut request.operation else {
                    panic!("the prompt harness creates a prompt request")
                };
                input.literal = literal.into();
                request
            }

            fn turn(host: &mut Host) -> Option<SubmissionResult> {
                if let Some(composer) = host
                    .coordinator
                    .pending
                    .as_mut()
                    .and_then(PendingInput::composer_mut)
                    && composer
                        .settle_until
                        .is_some_and(|until| until > host.clock.now())
                {
                    composer.settle_until = Some(host.clock.now());
                }
                crate::runtime::input::tests::ordinary_prompt::deferred_queue::housekeep(host);
                host.drain();
                host.advance().map(submitted)
            }

            fn until_written(host: &mut Host, bytes: usize) {
                for _ in 0..256 {
                    if host.pty.written.len() >= bytes {
                        return;
                    }
                    assert!(
                        turn(host).is_none(),
                        "the literal reaches its checkpoint before replying"
                    );
                }
                panic!("the actual writer reaches its checkpoint within bounded turns");
            }

            /// The virtual time a waiting helper lets pass between turns.
            pub(super) const WAIT_STEP: Duration = Duration::from_millis(20);

            pub(super) fn finish(host: &mut Host, confirm: bool) -> SubmissionResult {
                for _ in 0..256 {
                    if host.coordinator.pending.is_some()
                        && host
                            .pty
                            .offers
                            .last()
                            .is_some_and(|bytes| bytes == b"~" || bytes == b"\r")
                    {
                        if confirm {
                            host.child_output(SCREEN);
                        } else {
                            host.coordinator
                                .set_post_submit_verification_until(host.clock.now());
                        }
                    }
                    if let Some(reply) = turn(host) {
                        return reply;
                    }
                    host.clock.advance(WAIT_STEP);
                }
                panic!("the actual coordinator finishes within bounded turns");
            }

            fn stored(host: &Host, reply: &SubmissionResult) -> storage::InputOperation {
                storage::get_input(
                    &host.fixture.conn,
                    reply.input_id.expect("a written input has a receipt"),
                )
                .unwrap()
            }

            fn assert_uncertain(host: &Host, reply: &SubmissionResult, cause: storage::StopCause) {
                assert_eq!(reply.status, SubmissionStatus::Uncertain);
                let input = stored(host, reply);
                assert_eq!(input.state, storage::InputState::Uncertain);
                assert_eq!(input.stop_cause, Some(cause));
            }

            /// Opens the synthetic permission form: an appearing interaction is what stops a staged
            /// write.
            fn interrupt(host: &mut Host) {
                crate::runtime::input::tests::permission_inspection_contracts::stable_form(host);
            }

            fn enable_paste(host: &mut Host) {
                host.child_output(b"\x1b[?2004h");
                host.drain();
                assert!(host.transport.bracketed_paste());
            }

            fn start(host: &mut Host, key: &str, literal: &str) {
                host.confirm_submissions = false;
                let request = request(host, key, literal);
                assert!(host.handle(request).unwrap().is_none());
            }

            #[test]
            fn pointer_input_during_the_settle_preserves_ordinary_submission() {
                for pointer in [b"\x1b[<35;10;20M".as_slice(), b"\x1b[M !!"] {
                    with_host(|host| {
                        start(host, "prompt:pointer-settle", LITERAL);
                        until_written(host, LITERAL.len());
                        let keyboard = host.transport.human_generation();
                        host.type_human(pointer);
                        let reply = finish(host, true);
                        assert_eq!(reply.status, SubmissionStatus::Accepted);
                        assert_eq!(host.transport.human_generation(), keyboard);
                        assert_eq!(host.transport.pointer_generation(), pointer.len() as u64);
                        assert_eq!(stored(host, &reply).stop_cause, None);
                    });
                }
            }

            #[test]
            fn positive_short_literal_writes_continue_without_settling_between_chunks() {
                let literal = "あ".repeat(4000);
                crate::runtime::input::tests::ordinary_prompt::support::with_profile_host(
                    configured("plain", Value::Null),
                    program(&literal, false),
                    crate::runtime::input::tests::ordinary_prompt::support::HostProfile {
                        size: TerminalSize {
                            rows: 110,
                            cols: 80,
                        },
                        ..crate::runtime::input::tests::ordinary_prompt::support::HostProfile::metadata()
                    },
                    |host| {
                        host.pty.short = Some(1000);
                        start(host, "prompt:long-chunks", &literal);
                        until_written(host, 1000);
                        assert_eq!(host.pty.written, literal.as_bytes()[..1000]);
                        let keyboard = host.transport.human_generation();
                        let pointer = host.transport.pointer_generation();
                        let output_seq = host.transport.snapshot().screen_seq;
                        let visible_prefix =
                            std::str::from_utf8(&literal.as_bytes()[..999]).unwrap();
                        host.show(format!("\x1b[2J\x1b[1;1H{visible_prefix}").into_bytes());
                        assert!(host.transport.snapshot().screen_seq > output_seq);
                        assert_ne!(
                            host.controller.health(&host.writer).eligibility,
                            InputEligibility::ComposerEmpty,
                        );
                        assert_eq!(host.transport.human_generation(), keyboard);
                        assert_eq!(host.transport.pointer_generation(), pointer);
                        until_written(host, 2000);
                        assert_eq!(host.pty.written, literal.as_bytes()[..2000]);
                        assert!(
                            host.coordinator
                                .pending
                                .as_ref()
                                .unwrap()
                                .composer()
                                .unwrap()
                                .settle_until
                                .is_none()
                        );
                        let reply = finish(host, true);
                        assert_eq!(reply.status, SubmissionStatus::Accepted);
                        assert_eq!(host.pty.written, program(&literal, false));
                    },
                );
            }

            #[test]
            fn a_stop_inside_a_utf8_scalar_closes_paste_and_remains_uncertain() {
                let literal = "あいう";
                with_catalog_host(
                    permission_configured("bracketed_paste", Value::Null),
                    program(literal, true),
                    |host| {
                        enable_paste(host);
                        host.pty.short = Some(OPEN.len() + 1);
                        start(host, "prompt:scalar-prefix", literal);
                        until_written(host, OPEN.len() + 1);
                        host.pty.short = None;
                        interrupt(host);
                        let reply = finish(host, false);
                        assert_eq!(reply.status, SubmissionStatus::Uncertain);
                        assert_eq!(
                            stored(host, &reply).stop_cause,
                            Some(storage::StopCause::ShortWrite)
                        );
                        assert_eq!(host.pty.offers.last().unwrap(), CLOSE);
                    },
                );
            }

            #[test]
            fn a_stop_inside_the_opening_marker_does_not_emit_a_close_marker() {
                with_catalog_host(
                    permission_configured("bracketed_paste", Value::Null),
                    program(LITERAL, true),
                    |host| {
                        enable_paste(host);
                        host.pty.short = Some(3);
                        start(host, "prompt:marker-prefix", LITERAL);
                        until_written(host, 3);
                        host.pty.short = None;
                        interrupt(host);
                        let reply = finish(host, false);
                        assert_eq!(reply.status, SubmissionStatus::Uncertain);
                        assert_eq!(
                            stored(host, &reply).stop_cause,
                            Some(storage::StopCause::ShortWrite)
                        );
                        assert!(!host.pty.offers.iter().any(|bytes| bytes == CLOSE));
                    },
                );
            }

            #[test]
            fn a_chunk_deadline_at_a_complete_prefix_records_partial_deadline_expired() {
                with_host(|host| {
                    host.pty.short = Some(3);
                    start(host, "prompt:chunk-deadline", LITERAL);
                    until_written(host, 3);
                    host.coordinator.pending.as_mut().unwrap().deadline =
                        host.clock.now() + Duration::from_millis(100);
                    let reply = finish(host, false);
                    assert_uncertain(host, &reply, storage::StopCause::DeadlineExpired);
                });
            }

            #[test]
            fn bracketed_framing_is_selected_only_while_mode_2004_is_enabled() {
                for enabled in [false, true] {
                    with_catalog_host(
                        configured("bracketed_paste", Value::Null),
                        program(LITERAL, enabled),
                        |host| {
                            if enabled {
                                enable_paste(host);
                            }
                            start(host, "prompt:mode-selection", LITERAL);
                            let reply = finish(host, true);
                            assert_eq!(reply.status, SubmissionStatus::Accepted);
                            assert_eq!(host.pty.written, program(LITERAL, enabled));
                        },
                    );
                }
            }

            #[test]
            fn a_bundled_codex_preview_above_1024_bytes_is_pasted_whole_at_its_full_rung() {
                use crate::coding_agent::catalog::LiteralFraming;
                use crate::coding_agent::detector::test_support::{
                    bundled_screen, native_fixture_bytes,
                };
                use crate::runtime::preview::Rung;
                use crate::runtime::preview::canonical_preview_line;
                use crate::runtime::preview::select_rung;

                let size = TerminalSize {
                    rows: 40,
                    cols: 120,
                };
                with_profile_host(
                    ProfileCatalog::bundled().clone(),
                    Vec::new(),
                    HostProfile {
                        backend: CodingAgent::Codex,
                        native_version: Some("0.177.3"),
                        size,
                        screen: native_fixture_bytes(&bundled_screen(
                            "codex-0.177.3-composer-259-tmux-member-clear-120",
                        )),
                        ..HostProfile::metadata()
                    },
                    |host| {
                        enable_paste(host);
                        host.confirm_submissions = false;
                        let run = host.fixture.run.clone();
                        let message = crate::broker::send_message(
                            &mut host.fixture.conn,
                            run.director_member_id,
                            run.member_id,
                            "lorem ipsum ".repeat(87).trim_end(),
                        )
                        .unwrap();
                        let full = canonical_preview_line(&message);
                        assert!(
                            full.is_ascii() && full.len() > 1024 && full.len() < 1200,
                            "the full rung is about 1100 bytes of ASCII: {}",
                            full.len()
                        );
                        assert_eq!(
                            select_rung(
                                &message,
                                0,
                                host.controller.live_composer(),
                                LiteralFraming::BracketedPaste,
                                &|_| true,
                            ),
                            RungSelection::Selected {
                                rung: Rung::Full,
                                literal: full.clone(),
                            },
                            "the live composer fits the full rung"
                        );
                        let program = [OPEN, full.as_bytes(), CLOSE, b"\r"].concat();
                        host.pty.expect_program(program.clone());
                        let until = host.until;
                        assert!(
                            host.coordinator
                                .handle_preview(
                                    &mut host.fixture.conn,
                                    &message,
                                    &host.controller,
                                    until
                                )
                                .unwrap()
                                .is_none()
                        );
                        until_written(host, program.len() - 1);
                        host.show(staged_native_editor(CodingAgent::Codex, size, &full));
                        until_written(host, program.len());
                        assert_eq!(
                            String::from_utf8_lossy(&host.pty.written),
                            String::from_utf8_lossy(&program)
                        );
                    },
                );
            }

            #[test]
            fn immediate_over_limit_prompt_is_refused_before_receipt_or_bytes() {
                assert_immediate_limit_rejection(storage::InputKind::Prompt);
            }

            #[test]
            fn immediate_over_limit_exec_is_refused_before_receipt_or_bytes() {
                assert_immediate_limit_rejection(storage::InputKind::Exec);
            }

            fn assert_immediate_limit_rejection(kind: storage::InputKind) {
                for framing in ["plain", "bracketed_paste"] {
                    with_catalog_host(
                        configured(framing, json!({"unit":"bytes","max":1})),
                        encoded(),
                        |host| {
                            let before = crate::broker::runtime::test_support::rows(
                                &host.fixture.conn,
                                "member_input_operations",
                            );
                            let mut input = request(host, "ordinary:over-limit", LITERAL);
                            if kind == storage::InputKind::Exec {
                                let InputControlOperation::SubmitPrompt(mut body) = input.operation
                                else {
                                    panic!("the harness creates a prompt body")
                                };
                                body.input_kind = kind;
                                input.operation = InputControlOperation::SubmitExec(body);
                            }
                            let reply = submitted(
                                host.handle(input)
                                    .unwrap()
                                    .expect("a pre-write refusal returns immediately"),
                            );
                            assert_eq!(reply.status, SubmissionStatus::Rejected);
                            assert_eq!(reply.stage, SubmissionStage::ZeroBytes);
                            assert_eq!(reply.input_id, None);
                            assert_eq!(reply.output_seq, None);
                            assert_eq!(reply.delivery, None);
                            let size = LITERAL.len()
                                + if kind == storage::InputKind::Exec {
                                    2
                                } else {
                                    0
                                };
                            let cause = if framing == "plain" {
                                "the codex profile has no bracketed-paste delivery"
                            } else {
                                "the native CLI has not enabled bracketed paste"
                            };
                            assert_eq!(
                                reply.reason,
                                Some(format!(
                                    "the input is {size} bytes, above the codex plain-input limit of 1 bytes, and {cause}"
                                ))
                            );
                            assert!(host.pty.offers.is_empty());
                            assert_eq!(
                                crate::broker::runtime::test_support::rows(
                                    &host.fixture.conn,
                                    "member_input_operations"
                                ),
                                before
                            );
                        },
                    );
                }
            }

            #[test]
            fn zero_byte_reselection_refuses_with_the_actual_ready_receipt_and_projection() {
                for kind in [storage::InputKind::Prompt, storage::InputKind::Exec] {
                    with_catalog_host(
                        configured("bracketed_paste", json!({"unit":"bytes","max":1})),
                        encoded(),
                        |host| {
                            enable_paste(host);
                            let mut input = request(host, "ordinary:mode-disabled", LITERAL);
                            if kind == storage::InputKind::Exec {
                                let InputControlOperation::SubmitPrompt(mut body) = input.operation
                                else {
                                    panic!("the harness creates a prompt body")
                                };
                                body.input_kind = kind;
                                input.operation = InputControlOperation::SubmitExec(body);
                            }
                            assert!(host.handle(input).unwrap().is_none());
                            assert!(turn(host).is_none());
                            assert!(host.pty.offers.is_empty());
                            let id = host
                                .coordinator
                                .pending
                                .as_ref()
                                .unwrap()
                                .receipt_id()
                                .unwrap();
                            let before = row(host, id);
                            assert_eq!(before.state, storage::InputState::InProgress);
                            let retained = host
                                .coordinator
                                .operations
                                .get(&AttemptKey::Receipt(id))
                                .unwrap();
                            assert_eq!(retained.stage, SubmissionStage::ZeroBytes);
                            assert_eq!(retained.written_bytes, 0);
                            assert!(!retained.leased);
                            let mut screen = b"\x1b[?2004l".to_vec();
                            screen.extend_from_slice(SCREEN);
                            host.show(screen);
                            assert!(!host.transport.bracketed_paste());
                            let reply = finish(host, false);
                            assert_eq!(reply.status, SubmissionStatus::Rejected);
                            assert_eq!(reply.stage, SubmissionStage::ZeroBytes);
                            assert_eq!(reply.input_id, Some(id));
                            let after = row(host, id);
                            assert_eq!(after.state, storage::InputState::Ready);
                            assert_eq!(after.operation_key, before.operation_key);
                            assert_eq!(after.payload_digest, before.payload_digest);
                            assert_eq!(after.kind, kind);
                            assert_eq!(after.disposition, None);
                            assert_eq!(reply.delivery, Some(after.delivery()));
                            let size = LITERAL.len()
                                + if kind == storage::InputKind::Exec {
                                    2
                                } else {
                                    0
                                };
                            assert_eq!(
                                reply.reason,
                                Some(format!(
                                    "the input is {size} bytes, above the codex plain-input limit of 1 bytes, and the native CLI has not enabled bracketed paste"
                                ))
                            );
                            assert!(host.pty.offers.is_empty());
                        },
                    );
                }
            }

            #[test]
            fn queued_prompt_over_the_limit_settles_not_submitted_and_advances() {
                with_catalog_host(
                    permission_configured("plain", json!({"unit":"bytes","max":1})),
                    encoded(),
                    |host| {
                        form(host);
                        let id = queued(
                            host,
                            request(host, "prompt:queued-over-limit", LITERAL),
                            "interaction_open",
                        );
                        host.show(SCREEN.to_vec());
                        crate::runtime::input::tests::ordinary_prompt::deferred_queue::turns_until(
                            host,
                            |host| row(host, id).state == storage::InputState::Settled,
                        );
                        assert_eq!(host.controller.status().visibility, Visibility::NotVisible);
                        assert_eq!(
                            host.controller.status().eligibility,
                            InputEligibility::ComposerEmpty,
                        );
                        assert!(host.controller.active_episode_seq().is_none());
                        let input = row(host, id);
                        assert_eq!(
                            input.disposition,
                            Some(storage::InputDisposition::NotSubmitted)
                        );
                        assert_eq!(
                            input.delivery_reason.as_deref(),
                            Some("plain_limit_exceeded")
                        );
                        assert!(host.pty.offers.is_empty());
                        assert!(host.coordinator.queue.is_empty());
                    },
                );
            }

            #[test]
            fn submit_key_requires_the_full_verification_window_before_writing() {
                with_host(|host| {
                    start(host, "prompt:submit-budget", LITERAL);
                    until_written(host, LITERAL.len());
                    host.coordinator.pending.as_mut().unwrap().deadline =
                        host.clock.now() + Duration::from_secs(1);
                    let reply = finish(host, false);
                    assert_uncertain(host, &reply, storage::StopCause::DeadlineExpired);
                    assert!(!host.pty.offers.iter().any(|bytes| bytes == b"~"));
                });
            }

            #[test]
            fn short_immediate_budget_queues_zero_bytes_then_uses_a_fresh_runner_budget() {
                with_host(|host| {
                    let request = request(host, "prompt:initial-budget", LITERAL);
                    let reply = submitted(
                        host.handle_until(request, host.clock.now() + Duration::from_secs(1))
                            .unwrap()
                            .expect("short budget queues immediately"),
                    );
                    assert_eq!(reply.status, SubmissionStatus::Queued);
                    assert_eq!(reply.stage, SubmissionStage::ZeroBytes);
                    assert!(host.pty.offers.is_empty());
                    assert_eq!(
                        stored(host, &reply).defer_reason.as_deref(),
                        Some("delivery_budget_exhausted")
                    );
                    let input_id = reply.input_id.unwrap();
                    for _ in 0..256 {
                        if row(host, input_id).state == storage::InputState::Accepted {
                            break;
                        }
                        if !host.pty.program.is_empty() {
                            host.child_output(SCREEN);
                        }
                        let _ = turn(host);
                    }
                    assert_eq!(row(host, input_id).state, storage::InputState::Accepted);
                    assert_eq!(host.pty.written, encoded());
                });
            }

            #[test]
            fn deferred_head_budget_check_includes_the_verification_window() {
                with_catalog_host(
                    permission_configured("plain", Value::Null),
                    encoded(),
                    |host| {
                        form(host);
                        let id = queued(
                            host,
                            request(host, "prompt:deferred-budget", LITERAL),
                            "interaction_open",
                        );
                        host.show(SCREEN.to_vec());
                        host.coordinator
                            .queue
                            .front_mut()
                            .expect("the actual queued head")
                            .attempt_deadline = Some(host.clock.now() + Duration::from_secs(1));
                        let _ = turn(host);
                        assert_eq!(row(host, id).state, storage::InputState::Ready);
                        assert!(host.pty.offers.is_empty());
                        assert_eq!(
                            host.coordinator
                                .queue
                                .front()
                                .expect("the same waiting head")
                                .obstacle,
                            "delivery_budget_exhausted"
                        );
                    },
                );
            }

            #[test]
            fn an_expired_post_submit_verification_records_uncertain_submit_unconfirmed() {
                with_host(|host| {
                    start(host, "prompt:unconfirmed", LITERAL);
                    let reply = finish(host, false);
                    assert_uncertain(host, &reply, storage::StopCause::SubmitUnconfirmed);
                    assert_eq!(reply.stage, SubmissionStage::Submitted);
                    assert_eq!(host.pty.written, encoded());
                });
            }

            #[test]
            fn freshly_verified_empty_composer_confirms_the_written_submit_key() {
                with_host(|host| {
                    start(host, "prompt:confirmed", LITERAL);
                    let reply = finish(host, true);
                    assert_eq!(reply.status, SubmissionStatus::Accepted);
                    assert_eq!(stored(host, &reply).stop_cause, None);
                    assert_eq!(host.pty.written, encoded());
                });
            }

            #[test]
            fn a_newly_opened_interaction_without_editor_evidence_leaves_the_submit_unconfirmed() {
                with_catalog_host(
                    permission_configured("plain", Value::Null),
                    encoded(),
                    |host| {
                        host.confirm_submissions = false;
                        start(host, "prompt:interaction-confirmation", LITERAL);
                        until_written(host, encoded().len());
                        form(host);
                        assert!(host.controller.active_episode_seq().is_some());
                        assert!(turn(host).is_none());
                        let reply = finish(host, false);
                        assert_uncertain(host, &reply, storage::StopCause::SubmitUnconfirmed);
                        assert_eq!(reply.stage, SubmissionStage::Submitted);
                        assert_eq!(host.pty.written, encoded());
                    },
                );
            }

            #[test]
            fn partial_submit_key_is_uncertain_with_write_failed() {
                let mut definition = catalog_definition();
                for operation in ["prompt", "exec"] {
                    definition["codex"]["profile"]["capabilities"]["composer"]["submission"]
                        [operation]["literal_framing"] = json!("plain");
                    definition["codex"]["profile"]["capabilities"]["composer"]["submission"]
                        [operation]["plain_literal_limit"] = Value::Null;
                }
                definition["codex"]["profile"]["capabilities"]["composer"]["submission"]["prompt"]
                    ["submit_hex"] = json!("6b6c");
                let catalog =
                    crate::coding_agent::catalog::test_support::load(&definition).unwrap();
                let mut bytes = LITERAL.as_bytes().to_vec();
                bytes.extend_from_slice(b"kl");
                with_catalog_host(catalog, bytes, |host| {
                    start(host, "prompt:short-submit", LITERAL);
                    until_written(host, LITERAL.len());
                    host.pty.short = Some(1);
                    let reply = finish(host, false);
                    assert_eq!(reply.status, SubmissionStatus::Uncertain);
                    assert_eq!(
                        stored(host, &reply).stop_cause,
                        Some(storage::StopCause::WriteFailed)
                    );
                });
            }

            struct FailAfterWrite {
                inner: Arc<Hooks>,
                armed: std::sync::atomic::AtomicBool,
            }

            impl InputHooks for FailAfterWrite {
                fn checkpoint(
                    &self,
                    boundary: InputBoundary,
                    state: &InputCheckpoint,
                    deadline: Instant,
                ) -> Result<()> {
                    let after_write = matches!(boundary, InputBoundary::AfterWrite);
                    self.inner.checkpoint(boundary, state, deadline)?;
                    if after_write && self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        return Err(error("injected post-write checkpoint failure"));
                    }
                    Ok(())
                }
            }

            fn finish_fault(host: &mut Host, input_id: i64) -> InputFailure {
                for _ in 0..64 {
                    host.drain();
                    match host.try_advance() {
                        Err(failure) => return failure,
                        Ok(Some(_)) => panic!("a failed write preserves its primary InputFailure"),
                        Ok(None) => {
                            if !host.pty.offers.iter().any(|bytes| bytes == CLOSE) {
                                assert_eq!(
                                    storage::get_input(&host.fixture.conn, input_id)
                                        .unwrap()
                                        .state,
                                    storage::InputState::InProgress
                                );
                            }
                        }
                    }
                }
                panic!("paste cleanup finishes within bounded drained turns");
            }

            fn assert_fault_closed(host: &Host, input_id: i64) {
                assert_eq!(host.pty.offers.last().unwrap(), CLOSE);
                assert!(!host.pty.offers.iter().any(|bytes| bytes == b"~"));
                assert!(host.pty.program.is_empty());
                assert!(host.pty.manual.is_empty());
                let input = storage::get_input(&host.fixture.conn, input_id).unwrap();
                assert_eq!(input.state, storage::InputState::Uncertain);
                assert_eq!(input.stop_cause, Some(storage::StopCause::WriteFailed));
                assert_eq!(input.disposition, None);
            }

            #[test]
            fn known_open_paste_write_failure_attempts_close_and_preserves_the_primary_failure() {
                for close_fails in [false, true] {
                    with_catalog_host(
                        configured("bracketed_paste", Value::Null),
                        program(LITERAL, true),
                        |host| {
                            enable_paste(host);
                            host.pty.short = Some(OPEN.len() + 3);
                            start(host, "prompt:open-paste-write-failure", LITERAL);
                            until_written(host, OPEN.len() + 3);
                            let input_id = host
                                .coordinator
                                .pending
                                .as_ref()
                                .unwrap()
                                .receipt_id()
                                .unwrap();
                            host.pty.short = None;
                            host.pty.fail_next = Some(std::io::ErrorKind::BrokenPipe);
                            host.pty.failure =
                                close_fails.then_some(std::io::ErrorKind::PermissionDenied);
                            let failure = finish_fault(host, input_id);
                            assert_fault_closed(host, input_id);
                            assert!(
                                failure
                                    .source
                                    .message()
                                    .contains("injected one-shot PTY write failure")
                            );
                            let mut expected = [OPEN, &LITERAL.as_bytes()[..3]].concat();
                            if !close_fails {
                                expected.extend_from_slice(CLOSE);
                            }
                            assert_eq!(host.pty.written, expected);
                        },
                    );
                }
            }

            #[test]
            fn known_open_paste_checkpoint_failure_closes_before_terminal_settlement() {
                with_catalog_host(
                    configured("bracketed_paste", Value::Null),
                    program(LITERAL, true),
                    |host| {
                        enable_paste(host);
                        host.pty.short = Some(OPEN.len() + 3);
                        start(host, "prompt:open-paste-checkpoint-failure", LITERAL);
                        until_written(host, OPEN.len() + 3);
                        let input_id = host
                            .coordinator
                            .pending
                            .as_ref()
                            .unwrap()
                            .receipt_id()
                            .unwrap();
                        let hooks = Arc::new(FailAfterWrite {
                            inner: host.hooks.clone(),
                            armed: std::sync::atomic::AtomicBool::new(true),
                        });
                        host.coordinator.services.hooks = hooks;
                        let failure = finish_fault(host, input_id);
                        assert_fault_closed(host, input_id);
                        assert!(
                            failure
                                .source
                                .message()
                                .contains("injected post-write checkpoint failure")
                        );
                        assert!(host.pty.written.ends_with(CLOSE));
                    },
                );
            }

            #[test]
            fn failed_or_partial_close_stages_record_write_failed() {
                for failed in [false, true] {
                    with_catalog_host(
                        permission_configured("bracketed_paste", Value::Null),
                        program(LITERAL, true),
                        |host| {
                            enable_paste(host);
                            host.pty.short = Some(OPEN.len() + 3);
                            start(host, "prompt:bad-close", LITERAL);
                            until_written(host, OPEN.len() + 3);
                            host.pty.short = None;
                            interrupt(host);
                            host.drain();
                            if failed {
                                host.pty.failure = Some(std::io::ErrorKind::BrokenPipe);
                            } else {
                                host.pty.short = Some(1);
                            }
                            for _ in 0..64 {
                                match host.try_advance() {
                                    Err(_) | Ok(Some(_)) => break,
                                    Ok(None) => host.drain(),
                                }
                            }
                            let input = storage::find_input(
                                &host.fixture.conn,
                                host.fixture.run.run_id,
                                "prompt:bad-close",
                            )
                            .unwrap()
                            .unwrap();
                            assert_eq!(input.state, storage::InputState::Uncertain);
                            assert_eq!(input.stop_cause, Some(storage::StopCause::WriteFailed));
                            assert!(host.pty.offers.iter().any(|bytes| bytes == CLOSE));
                        },
                    );
                }
            }

            #[test]
            fn a_stop_inside_the_closing_marker_closes_paste_and_keeps_short_write_uncertainty() {
                with_catalog_host(
                    permission_configured("bracketed_paste", Value::Null),
                    program(LITERAL, true),
                    |host| {
                        enable_paste(host);
                        let prefix = OPEN.len() + LITERAL.len() + 3;
                        host.pty.short = Some(prefix);
                        start(host, "prompt:closing-marker-prefix", LITERAL);
                        until_written(host, prefix);
                        host.pty.short = None;
                        interrupt(host);
                        let reply = finish(host, false);
                        assert_eq!(reply.status, SubmissionStatus::Uncertain);
                        assert_eq!(
                            stored(host, &reply).stop_cause,
                            Some(storage::StopCause::ShortWrite)
                        );
                        assert_eq!(host.pty.offers.last().unwrap(), CLOSE);
                    },
                );
            }

            #[test]
            fn verified_fifo_advances_past_uncertain_and_holds_the_following_ordinary_head() {
                with_catalog_host(
                    permission_configured("plain", Value::Null),
                    program("あxx", false),
                    |host| {
                        host.pty.short = Some(1);
                        start(host, "prompt:uncertain-head", "あxx");
                        until_written(host, 1);
                        let later = queued(
                            host,
                            request(host, "prompt:behind-uncertain", LITERAL),
                            "earlier_input",
                        );
                        interrupt(host);
                        let reply = finish(host, false);
                        assert_eq!(reply.status, SubmissionStatus::Uncertain);
                        assert_eq!(
                            stored(host, &reply).stop_cause,
                            Some(storage::StopCause::ShortWrite)
                        );
                        let writes = host.pty.written.clone();
                        for _ in 0..64 {
                            let _ = turn(host);
                        }
                        assert_eq!(row(host, later).state, storage::InputState::Ready);
                        assert_eq!(
                            host.coordinator
                                .queue
                                .front()
                                .expect("the FIFO advanced to the ordinary head")
                                .receipt
                                .input_id,
                            later
                        );
                        assert_eq!(host.pty.written, writes);
                    },
                );
            }

            #[test]
            fn a_nonverified_run_keeps_the_fifo_stopped_behind_an_uncertain_prompt() {
                let catalog = permission_configured("plain", Value::Null).without_submission(
                    crate::coding_agent::CodingAgent::Codex,
                    ComposerOperation::Prompt,
                );
                with_catalog_host(catalog, encoded(), |host| {
                    host.confirm_submissions = false;
                    let mut bytes = b"\x1b".to_vec();
                    bytes.extend_from_slice(LITERAL.as_bytes());
                    bytes.push(b'\r');
                    host.pty.expect_program(bytes);
                    assert!(
                        host.handle(request(host, "prompt:legacy-uncertain", LITERAL))
                            .unwrap()
                            .is_none()
                    );
                    until_written(host, 1 + LITERAL.len());
                    let later = queued(
                        host,
                        request(host, "prompt:legacy-fifo", LITERAL),
                        "earlier_input",
                    );
                    interrupt(host);
                    let reply = finish(host, false);
                    assert_eq!(reply.status, SubmissionStatus::Uncertain);
                    let input = stored(host, &reply);
                    assert!(input.stop_cause.is_some(), "{input:?}");
                    let written = host.pty.written.clone();
                    for _ in 0..64 {
                        let _ = turn(host);
                    }
                    assert_eq!(row(host, later).state, storage::InputState::Ready);
                    assert_eq!(host.pty.written, written);
                });
            }

            mod pre_submit {
                use crate::runtime::input::tests::ordinary_prompt::composer_reliability::*;

                /// Drives turns, letting virtual time pass so the pre-submit window can close.
                fn reply_after(host: &mut Host) -> SubmissionResult {
                    for _ in 0..256 {
                        if let Some(reply) = turn(host) {
                            return reply;
                        }
                        host.clock.advance(WAIT_STEP);
                    }
                    panic!("the coordinator replies within bounded turns");
                }

                fn erased(host: &Host) -> bool {
                    host.pty
                        .written
                        .iter()
                        .any(|byte| matches!(byte, 0x08 | 0x15 | 0x17 | 0x7f))
                }

                fn assert_mismatch_without_submit(host: &Host, reply: &SubmissionResult) {
                    assert_uncertain(host, reply, storage::StopCause::LiteralMismatch);
                    assert_eq!(reply.stage, SubmissionStage::Partial);
                    assert!(
                        host.pty.program.is_empty(),
                        "no submit key completes the program"
                    );
                    assert!(!erased(host), "the mismatch erases nothing");
                }

                /// The child repaints its composer empty, as a native CLI that has not yet rendered
                /// the written literal shows it.
                const UNRENDERED: &[u8] = b"[23;1H[2KSynthetic state
[2KState end";

                /// Drives turns for `span` of virtual time, asserting the pre-submit window holds
                /// the write: no reply and no submit key.
                fn hold_for(host: &mut Host, span: Duration) {
                    let until = host.clock.now() + span;
                    while host.clock.now() < until {
                        assert!(turn(host).is_none(), "the pre-submit window is still open");
                        host.clock.advance(WAIT_STEP);
                    }
                    assert!(
                        host.pty.program.is_empty(),
                        "no submit key inside the window"
                    );
                }

                #[test]
                fn a_complete_echo_after_a_transient_pre_submit_screen_allows_submission() {
                    let clipped = format!("\x1b[2J\x1b[24;1H{SHOWN_PREFIX}");
                    let cases = [
                        ("prompt:pre-submit-late-render", UNRENDERED),
                        ("prompt:pre-submit-clipped-reveal", clipped.as_bytes()),
                    ];
                    for (case, screen) in cases {
                        with_host(|host| {
                            start(host, case, LITERAL);
                            until_written(host, LITERAL.len());
                            host.child_output(screen);
                            hold_for(host, crate::runtime::input::PRE_SUBMIT_WINDOW / 2);
                            host.child_output(
                                crate::coding_agent::catalog::test_support::synthetic_composer_echo(
                                    LITERAL,
                                ),
                            );
                            let reply = finish(host, true);
                            assert_eq!(reply.status, SubmissionStatus::Accepted, "{case}");
                            assert_eq!(stored(host, &reply).stop_cause, None, "{case}");
                            assert_eq!(host.pty.written, encoded(), "{case}");
                        });
                    }
                }

                #[test]
                fn an_appended_key_records_literal_mismatch_when_the_pre_submit_window_closes() {
                    with_host(|host| {
                        start(host, "prompt:pre-submit-window-close", LITERAL);
                        until_written(host, LITERAL.len());
                        host.type_human(b"x");
                        let opened = host.clock.now();
                        hold_for(
                            host,
                            crate::runtime::input::PRE_SUBMIT_WINDOW - 5 * WAIT_STEP,
                        );
                        let reply = reply_after(host);
                        assert!(
                            host.clock.now() >= opened + crate::runtime::input::PRE_SUBMIT_WINDOW,
                            "the mismatch is recorded once the window closes"
                        );
                        assert_mismatch_without_submit(host, &reply);
                        assert_eq!(
                            host.pty.written,
                            [LITERAL.as_bytes(), b"x"].concat(),
                            "the literal and the typed key stay, with no submit key"
                        );
                    });
                }

                #[test]
                fn a_collapsed_literal_matches_through_its_placeholder_count() {
                    let literal = "λ".repeat(40);
                    for (name, typed, accepted) in [
                        ("the placeholder count", None, true),
                        ("one extra scalar", Some(b"y".as_slice()), false),
                    ] {
                        with_catalog_host(catalog(), program(&literal, false), |host| {
                            start(host, "prompt:pre-submit-placeholder", &literal);
                            until_written(host, literal.len());
                            if let Some(typed) = typed {
                                host.type_human(typed);
                            }
                            let reply = if accepted {
                                finish(host, true)
                            } else {
                                reply_after(host)
                            };
                            if accepted {
                                assert_eq!(reply.status, SubmissionStatus::Accepted, "{name}");
                                assert_eq!(stored(host, &reply).stop_cause, None, "{name}");
                            } else {
                                assert_mismatch_without_submit(host, &reply);
                            }
                        });
                    }
                }

                /// The literal's first twelve scalars on the synthetic composer row.
                const SHOWN_PREFIX: &str = "Synthetic input: ordinary fix";

                #[test]
                fn each_pre_submit_class_records_its_stop_cause_without_a_submit_key() {
                    let cases: [(&str, Vec<u8>, storage::StopCause); 3] = [
                        (
                            "unrelated output leaves no composer text",
                            b"\x1b[2J\x1b[1;1Hunrelated output".to_vec(),
                            storage::StopCause::ComposerUnreadable,
                        ),
                        (
                            "the screen bottom clips the literal's tail",
                            format!("\x1b[2J\x1b[24;1H{SHOWN_PREFIX}").into_bytes(),
                            storage::StopCause::ComposerClipped,
                        ),
                        (
                            "a whole composer missing the literal's tail",
                            format!("\x1b[2J\x1b[23;1H{SHOWN_PREFIX}\r\nState end").into_bytes(),
                            storage::StopCause::LiteralMismatch,
                        ),
                    ];
                    for (name, screen, cause) in cases {
                        with_host(|host| {
                            start(host, "prompt:pre-submit-class", LITERAL);
                            until_written(host, LITERAL.len());
                            host.child_output(&screen);
                            let reply = reply_after(host);
                            assert_uncertain(host, &reply, cause);
                            assert_eq!(reply.stage, SubmissionStage::Partial, "{name}");
                            assert!(host.pty.program.is_empty(), "{name}: no submit key");
                            assert!(!erased(host), "{name}: nothing is erased");
                            assert_eq!(host.pty.written, LITERAL.as_bytes(), "{name}");
                        });
                    }
                }

                fn exec_request(host: &Host, key: &str) -> InputControlRequest {
                    let mut request = host.request(key);
                    request.operation = InputControlOperation::SubmitExec(SubmitInput {
                        operation_key: key.into(),
                        input_kind: storage::InputKind::Exec,
                        literal: LITERAL.into(),
                    });
                    request
                }

                #[test]
                fn a_mismatched_prompt_or_exec_stays_uncertain_and_stops_the_fifo() {
                    let both =
                        crate::coding_agent::catalog::test_support::load(&catalog_definition())
                            .unwrap();
                    for exec in [false, true] {
                        let (program, literal_stage) = if exec {
                            (
                                [b"! ", LITERAL.as_bytes(), b"\r"].concat(),
                                2 + LITERAL.len(),
                            )
                        } else {
                            (encoded(), LITERAL.len())
                        };
                        with_catalog_host(both.clone(), program, |host| {
                            host.confirm_submissions = false;
                            let first = if exec {
                                exec_request(host, "exec:pre-submit-fifo")
                            } else {
                                request(host, "prompt:pre-submit-fifo", LITERAL)
                            };
                            assert!(host.handle(first).unwrap().is_none());
                            until_written(host, literal_stage);
                            let later = queued(
                                host,
                                request(host, "prompt:behind-mismatch", LITERAL),
                                "earlier_input",
                            );
                            host.type_human(b"x");
                            let reply = reply_after(host);
                            assert_mismatch_without_submit(host, &reply);
                            let written = host.pty.written.clone();
                            for _ in 0..64 {
                                let _ = turn(host);
                            }
                            assert_eq!(
                                row(host, later).state,
                                storage::InputState::Ready,
                                "exec={exec}: the queued head waits behind the mismatch"
                            );
                            assert_eq!(host.pty.written, written, "exec={exec}");
                        });
                    }
                }

                /// The cause kind of the preview's receipt-free delivery result, once the event
                /// writer has persisted it.
                fn result_cause(host: &mut Host, message_id: i64) -> Option<String> {
                    host.drain();
                    let payloads: Vec<Value> = host
                        .fixture
                        .conn
                        .prepare(
                            "SELECT payload_json FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_result'",
                        )
                        .unwrap()
                        .query_map([host.fixture.run.run_id], |row| row.get::<_, String>(0))
                        .unwrap()
                        .map(|text| serde_json::from_str(&text.unwrap()).unwrap())
                        .collect();
                    let result = payloads
                        .iter()
                        .find(|payload| payload["message_id"] == message_id)
                        .unwrap_or_else(|| {
                            panic!("a delivery result names message {message_id}: {payloads:?}")
                        });
                    result["cause"]["kind"].as_str().map(str::to_owned)
                }

                fn preview(
                    host: &mut Host,
                    message: &crate::broker::MessageRecord,
                ) -> Option<InputControlReply> {
                    let until = host.until;
                    host.coordinator
                        .handle_preview(&mut host.fixture.conn, message, &host.controller, until)
                        .unwrap()
                }

                #[test]
                fn a_mismatched_preview_is_retyped_as_its_pointer_once_the_composer_is_cleared() {
                    type Clear = fn(&mut Host);
                    let cases: [(&str, Clear); 2] = [
                        ("the user clears the composer", |_| {}),
                        ("a member press clears the composer", |host| {
                            host.type_human(b"\x15");
                        }),
                    ];
                    for (name, clear) in cases {
                        with_host(|host| {
                            host.confirm_submissions = false;
                            let run = host.fixture.run.clone();
                            let message = crate::broker::send_message(
                                &mut host.fixture.conn,
                                run.director_member_id,
                                run.member_id,
                                "retyped after a mismatch",
                            )
                            .unwrap();
                            let line = crate::runtime::preview::canonical_preview_line(&message);
                            let program = [line.as_bytes(), b"~"].concat();
                            host.pty.expect_program(program.clone());
                            assert!(preview(host, &message).is_none(), "{name}");
                            until_written(host, line.len());
                            host.type_human(b"x");
                            let reply = reply_after(host);
                            assert_eq!(reply.status, SubmissionStatus::Uncertain, "{name}");
                            assert_eq!(reply.stage, SubmissionStage::Partial, "{name}");
                            assert!(host.pty.program.is_empty(), "{name}: no submit key");
                            assert_eq!(
                                result_cause(host, message.message_id).as_deref(),
                                Some("literal_mismatch"),
                                "{name}"
                            );
                            clear(host);
                            host.pty.clear_composer();
                            host.show(SCREEN.to_vec());
                            let retry = [
                                crate::runtime::preview::pointer_preview_line(&message).as_bytes(),
                                b"~",
                            ]
                            .concat();
                            host.pty.expect_program(retry.clone());
                            let reply = match preview(host, &message) {
                                Some(reply) => submitted(reply),
                                None => finish(host, true),
                            };
                            assert_eq!(reply.status, SubmissionStatus::Accepted, "{name}");
                            assert!(
                                host.pty.written.ends_with(&retry),
                                "{name}: the single retry is the pointer rung"
                            );
                            assert_eq!(host.pty.program, std::slice::from_ref(&retry), "{name}");
                        });
                    }
                }
            }
        }

        mod staged_delivery {
            use crate::runtime::input::tests::ordinary_prompt::*;

            const ESCAPE: &[u8] = b"\x1b";

            fn prompt_request(host: &Host, key: &str) -> InputControlRequest {
                host.request(key)
            }

            fn exec_request(host: &Host, key: &str) -> InputControlRequest {
                let mut request = host.request(key);
                request.operation = InputControlOperation::SubmitExec(SubmitInput {
                    operation_key: key.into(),
                    input_kind: storage::InputKind::Exec,
                    literal: LITERAL.into(),
                });
                request
            }

            fn fallback_program(prefix: &[u8]) -> Vec<u8> {
                let mut bytes = ESCAPE.to_vec();
                bytes.extend_from_slice(prefix);
                bytes.extend_from_slice(LITERAL.as_bytes());
                bytes.push(b'\r');
                bytes
            }

            fn literal_with(prefix: &[u8]) -> Vec<u8> {
                let mut bytes = prefix.to_vec();
                bytes.extend_from_slice(LITERAL.as_bytes());
                bytes
            }

            fn assert_settled_gaps(host: &Host, count: usize) {
                let gaps = host.pty.stage_gaps();
                assert_eq!(gaps.len(), count, "{gaps:?}");
                for gap in gaps {
                    assert!(
                        gap >= host.stage_settle,
                        "each stage follows its {:?} settle: {gap:?}",
                        host.stage_settle
                    );
                }
            }

            pub(super) fn permission_catalog() -> ProfileCatalog {
                let mut definition =
                    crate::coding_agent::catalog::test_support::inspection_fixture_definition();
                let composer = catalog_definition();
                definition["codex"]["screens"]["synthetic-prompt-plan"] =
                    composer["codex"]["screens"]["synthetic-prompt-plan"].clone();
                definition["codex"]["profile"]["rules"]
                    .as_array_mut()
                    .unwrap()
                    .extend([
                        composer["codex"]["profile"]["rules"][0].clone(),
                        crate::coding_agent::catalog::test_support::synthetic_text_rule(),
                    ]);
                definition["codex"]["profile"]["capabilities"]["composer"] =
                    composer["codex"]["profile"]["capabilities"]["composer"].clone();
                prompt_plan_catalog(&definition)
            }

            /// Drives turns until the literal stage has been written, then returns.
            fn until_literal_written(host: &mut Host, request: InputControlRequest) {
                assert!(host.handle(request).unwrap().is_none());
                while host.pty.stages.is_empty() {
                    assert!(
                        host.clock.now() < host.until,
                        "the literal stage is written"
                    );
                    host.drain();
                    assert!(host.advance().is_none(), "no reply before the submit stage");
                    host.clock.advance(Duration::from_millis(5));
                }
            }

            fn finish_after_interruption(host: &mut Host) -> SubmissionResult {
                loop {
                    assert!(
                        host.clock.now() < host.until,
                        "the interrupted input replies"
                    );
                    host.drain();
                    if let Some(reply) = host.advance() {
                        return submitted(reply);
                    }
                    host.clock.advance(Duration::from_millis(5));
                }
            }

            #[test]
            fn staged_fallback_without_an_operation_plan_escapes_settles_types_settles_and_enters()
            {
                with_catalog_host(catalog(), fallback_program(b"! "), |host| {
                    let reply = settle(host, exec_request(host, "exec:fallback"));
                    assert_eq!(reply.status, SubmissionStatus::Accepted);
                    assert_eq!(
                        host.pty.stage_bytes(),
                        vec![ESCAPE.to_vec(), literal_with(b"! "), b"\r".to_vec()]
                    );
                    assert_settled_gaps(host, 2);
                    assert_eq!(
                        delivery_selection(host, reply.input_id.unwrap()),
                        (
                            Some("fallback".into()),
                            Some("submission_plan_unavailable".into())
                        )
                    );
                });
            }

            #[test]
            fn staged_runner_holds_the_pane_lock_across_the_settle_and_releases_it_after_submission()
             {
                with_host(|host| {
                    let url = format!("sqlite:///{}", host.fixture.conn.path().unwrap());
                    let placement = host.placement();
                    until_literal_written(host, prompt_request(host, "prompt:locked"));
                    assert!(
                        crate::pane_lock::PaneLock::try_acquire(&url, &placement)
                            .unwrap()
                            .is_none(),
                        "the runner retains the pane lock between its stages"
                    );
                    let reply = finish_after_interruption(host);
                    assert_eq!(reply.status, SubmissionStatus::Accepted);
                    assert!(
                        crate::pane_lock::PaneLock::acquire_released(&url, &placement)
                            .unwrap()
                            .is_some(),
                        "the runner releases the pane lock after the submit stage"
                    );
                });
            }

            #[test]
            fn staged_runner_writes_zero_bytes_while_another_writer_holds_the_pane_lock() {
                with_host(|host| {
                    let url = format!("sqlite:///{}", host.fixture.conn.path().unwrap());
                    let placement = host.placement();
                    let held = crate::pane_lock::PaneLock::try_acquire(&url, &placement)
                        .unwrap()
                        .expect("the pane lock is free before submission");
                    assert!(
                        host.handle(prompt_request(host, "prompt:busy-lock"))
                            .unwrap()
                            .is_none()
                    );
                    let busy_until = host.clock.now() + Duration::from_millis(300);
                    while host.clock.now() < busy_until {
                        host.drain();
                        assert!(host.advance().is_none());
                        assert!(host.pty.offers.is_empty(), "no byte while the lock is busy");
                        host.clock.advance(Duration::from_millis(5));
                    }
                    drop(held);
                    let reply = finish_after_interruption(host);
                    assert_eq!(reply.status, SubmissionStatus::Accepted);
                    assert_eq!(host.pty.program, vec![encoded()]);
                });
            }

            mod immediate_failure_bookkeeping {
                use crate::runtime::input::tests::ordinary_prompt::staged_delivery::*;

                fn expired(host: &Host) -> Instant {
                    let deadline = host.clock.now();
                    host.clock.advance(Duration::from_millis(2));
                    deadline
                }

                fn fail_advance_at_an_expired_deadline(host: &mut Host) {
                    host.drain();
                    let deadline = expired(host);
                    let failed = host.coordinator.advance(
                        &mut host.fixture.conn,
                        &mut host.transport,
                        &mut host.pty,
                        &host.controller,
                        deadline,
                    );
                    assert!(
                        failed.is_err(),
                        "a written attempt fails at its expired deadline"
                    );
                }

                fn assert_recorded_uncertain_write_failed(host: &Host, input_id: i64) {
                    let row = storage::get_input(&host.fixture.conn, input_id).unwrap();
                    assert_eq!(row.state, storage::InputState::Uncertain, "{row:?}");
                    assert_eq!(
                        row.stop_cause,
                        Some(storage::StopCause::WriteFailed),
                        "{row:?}"
                    );
                }

                #[test]
                fn a_written_immediate_prompt_failing_in_advance_after_its_literal_records_uncertain_write_failed()
                 {
                    with_host(|host| {
                        until_literal_written(host, prompt_request(host, "prompt:d1-literal"));
                        let id = host.hooks.input_id();
                        fail_advance_at_an_expired_deadline(host);
                        assert_recorded_uncertain_write_failed(host, id);
                    });
                }

                #[test]
                fn a_written_immediate_prompt_failing_in_advance_after_its_submit_key_records_uncertain_write_failed()
                 {
                    with_host(|host| {
                        host.confirm_submissions = false;
                        until_literal_written(host, prompt_request(host, "prompt:d1-submit"));
                        let id = host.hooks.input_id();
                        host.clock
                            .advance(host.stage_settle + Duration::from_millis(50));
                        while host.pty.stage_bytes().len() < 2 {
                            assert!(host.clock.now() < host.until, "the submit stage is written");
                            host.drain();
                            assert!(host.advance().is_none(), "no reply before verification");
                            host.clock.advance(Duration::from_millis(1));
                        }
                        fail_advance_at_an_expired_deadline(host);
                        assert_recorded_uncertain_write_failed(host, id);
                    });
                }

                #[test]
                fn a_written_immediate_prompt_failing_in_its_pre_write_drain_records_uncertain_write_failed()
                 {
                    with_host(|host| {
                        until_literal_written(host, prompt_request(host, "prompt:d2-drain"));
                        let id = host.hooks.input_id();
                        host.child_output(b"echo");
                        let deadline = expired(host);
                        let drained = host.coordinator.progress_with_manual(
                            &mut host.transport,
                            |transport| {
                                transport.quiesce_for_input(
                                    &mut host.human,
                                    &mut host.pty,
                                    &mut host.output,
                                    &mut host
                                        .controller
                                        .observer(&host.writer, host.clock.as_ref()),
                                    deadline,
                                )
                            },
                        );
                        let failure =
                            drained.expect_err("the pre-write drain fails at its deadline");
                        let _reply = host.coordinator.pending_attempt_failed(
                            &mut host.fixture.conn,
                            &host.controller,
                            failure,
                        );
                        host.coordinator.finish_pending_attempt();
                        assert_recorded_uncertain_write_failed(host, id);
                    });
                }
            }

            mod stop_cause {
                use crate::runtime::input::tests::ordinary_prompt::staged_delivery::*;

                const FOCUS_REPLY: &[u8] = b"\x1b[I";
                const CURSOR_REPORT: &[u8] = b"\x1b[24;80R";
                const OSC_REPLY: &[u8] = b"\x1b]11;rgb:0000/0000/0000\x1b\\";

                fn stored(host: &Host, reply: &SubmissionResult) -> storage::InputOperation {
                    storage::get_input(
                        &host.fixture.conn,
                        reply.input_id.expect("an attempted input has a receipt"),
                    )
                    .unwrap()
                }

                fn assert_stopped_with(
                    host: &Host,
                    reply: &SubmissionResult,
                    cause: storage::StopCause,
                ) {
                    assert_eq!(reply.status, SubmissionStatus::Uncertain, "{cause:?}");
                    assert_eq!(reply.stage, SubmissionStage::Partial, "{cause:?}");
                    let row = stored(host, reply);
                    assert_eq!(row.state, storage::InputState::Uncertain);
                    assert_eq!(row.stop_cause, Some(cause));
                    assert_eq!(
                        host.pty.stage_bytes(),
                        vec![LITERAL.as_bytes().to_vec()],
                        "no submit byte follows a stopped stage"
                    );
                }

                #[test]
                fn staged_claude_pending_question_notice_during_the_settle_stops_before_the_submit_key()
                 {
                    use crate::coding_agent::detector::test_support::bundled_screen;
                    use crate::coding_agent::detector::test_support::native_fixture_bytes;
                    use crate::runtime::input::tests::permission_inspection_contracts::with_claude_host;
                    with_claude_host(
                        "2.1.312",
                        "claude-2.1.312-auto-default-decline-continuation-1",
                        |host, _, _| {
                            let mut program = LITERAL.as_bytes().to_vec();
                            program.push(b'\r');
                            host.pty.expect_program(program);
                            until_literal_written(
                                host,
                                prompt_request(host, "prompt:pending-question-notice"),
                            );
                            host.show(native_fixture_bytes(&bundled_screen(
                                "claude-2.1.312-question-pending-notice-1",
                            )));
                            let reply = finish_after_interruption(host);
                            let cause = stored(host, &reply)
                                .stop_cause
                                .expect("a stopped stage records its cause");
                            assert!(
                                matches!(
                                    cause,
                                    storage::StopCause::InteractionCandidate
                                        | storage::StopCause::InteractionOpen
                                ),
                                "{cause:?}"
                            );
                            assert_stopped_with(host, &reply, cause);
                            assert!(
                                host.pty.program.is_empty(),
                                "the submit key is never written"
                            );
                            assert!(!host.pty.offers.iter().any(|offer| offer.contains(&0x1b)));
                        },
                    );
                }

                fn until_armed(host: &mut Host) {
                    host.clock
                        .advance(host.stage_settle + Duration::from_millis(50));
                    while host.pending_snapshot().4 != InputPhase::Armed {
                        assert!(host.clock.now() < host.until, "the submit stage arms");
                        host.drain();
                        assert!(host.advance().is_none());
                        host.clock.advance(Duration::from_millis(1));
                    }
                    assert_eq!(host.pty.stage_bytes(), vec![LITERAL.as_bytes().to_vec()]);
                }

                fn candidate_form(host: &mut Host) {
                    host.show(
                        crate::coding_agent::catalog::test_support::inspection_fixture_form(
                            "write candidate.txt",
                            "synthetic-only",
                        ),
                    );
                    assert_eq!(
                        host.controller.health(&host.writer).eligibility,
                        InputEligibility::Hold(GateReason::Candidate)
                    );
                }

                fn with_interaction_host(body: impl FnOnce(&mut Host)) {
                    with_profile_host(
                        permission_catalog(),
                        encoded(),
                        HostProfile::metadata(),
                        body,
                    );
                }

                fn open_form(host: &mut Host) {
                    crate::runtime::input::tests::permission_inspection_contracts::stable_form(
                        host,
                    );
                }

                fn keystroke(host: &mut Host) {
                    host.type_human(b"x");
                }

                fn lone_escape(host: &mut Host) {
                    host.type_human(b"\x1b");
                }

                fn pointer_report(host: &mut Host) {
                    host.type_human(b"\x1b[<0;10;20M");
                }

                fn unsupported_screen(host: &mut Host) {
                    host.show(b"\x1b[2J\x1b[1;1Hunrecognized editor layout".to_vec());
                }

                struct StagedEvent {
                    name: &'static str,
                    armed: bool,
                    event: fn(&mut Host),
                    cause: Option<storage::StopCause>,
                }

                const STAGED_EVENTS: &[StagedEvent] = &[
                    StagedEvent {
                        name: "an open interaction during the settle",
                        armed: false,
                        event: open_form,
                        cause: Some(storage::StopCause::InteractionOpen),
                    },
                    StagedEvent {
                        name: "an open interaction once the submit stage is armed",
                        armed: true,
                        event: open_form,
                        cause: Some(storage::StopCause::InteractionOpen),
                    },
                    StagedEvent {
                        name: "a candidate interaction during the settle",
                        armed: false,
                        event: candidate_form,
                        cause: Some(storage::StopCause::InteractionCandidate),
                    },
                    StagedEvent {
                        name: "a candidate interaction once the submit stage is armed",
                        armed: true,
                        event: candidate_form,
                        cause: Some(storage::StopCause::InteractionCandidate),
                    },
                    StagedEvent {
                        name: "a keystroke during the settle",
                        armed: false,
                        event: keystroke,
                        cause: Some(storage::StopCause::LiteralMismatch),
                    },
                    StagedEvent {
                        name: "a keystroke once the submit stage is armed",
                        armed: true,
                        event: keystroke,
                        cause: Some(storage::StopCause::LiteralMismatch),
                    },
                    StagedEvent {
                        name: "an unsupported layout once the submit stage is armed",
                        armed: true,
                        event: unsupported_screen,
                        cause: Some(storage::StopCause::ComposerUnreadable),
                    },
                    StagedEvent {
                        name: "a lone Escape during the settle",
                        armed: false,
                        event: lone_escape,
                        cause: None,
                    },
                    StagedEvent {
                        name: "a pointer report during the settle",
                        armed: false,
                        event: pointer_report,
                        cause: None,
                    },
                ];

                #[test]
                fn the_final_drain_requires_a_complete_literal_with_clear_interaction_gates() {
                    for case in STAGED_EVENTS {
                        with_interaction_host(|host| {
                            host.confirm_submissions = false;
                            until_literal_written(
                                host,
                                prompt_request(host, "prompt:staged-event"),
                            );
                            if case.armed {
                                until_armed(host);
                            }
                            (case.event)(host);
                            let reply =
                                crate::runtime::input::tests::ordinary_prompt::composer_reliability::finish(
                                    host, true,
                                );
                            let row = stored(host, &reply);
                            if let Some(cause) = case.cause {
                                assert_eq!(
                                    reply.status,
                                    SubmissionStatus::Uncertain,
                                    "{}",
                                    case.name
                                );
                                assert_eq!(reply.stage, SubmissionStage::Partial, "{}", case.name);
                                assert_eq!(
                                    row.state,
                                    storage::InputState::Uncertain,
                                    "{}",
                                    case.name
                                );
                                assert_eq!(row.stop_cause, Some(cause), "{}", case.name);
                                assert_eq!(
                                    host.pty.stage_bytes(),
                                    vec![LITERAL.as_bytes().to_vec()],
                                    "{}: no submit byte follows the stop",
                                    case.name
                                );
                            } else {
                                assert_eq!(
                                    reply.status,
                                    SubmissionStatus::Accepted,
                                    "{}",
                                    case.name
                                );
                                assert_eq!(
                                    reply.stage,
                                    SubmissionStage::Submitted,
                                    "{}",
                                    case.name
                                );
                                assert_eq!(row.stop_cause, None, "{}", case.name);
                                assert_eq!(
                                    host.pty.stage_bytes().len(),
                                    2,
                                    "{}: the submit key follows the literal",
                                    case.name
                                );
                            }
                        });
                    }
                }

                #[test]
                fn post_submit_verification_detects_an_unsubmitted_result() {
                    for (name, verifies_empty) in [
                        ("a composer that verifies empty after the submit key", true),
                        ("a composer that never verifies empty", false),
                    ] {
                        with_interaction_host(|host| {
                            host.confirm_submissions = false;
                            until_literal_written(host, prompt_request(host, "prompt:post-submit"));
                            let reply =
                                crate::runtime::input::tests::ordinary_prompt::composer_reliability::finish(
                                    host,
                                    verifies_empty,
                                );
                            assert_eq!(reply.stage, SubmissionStage::Submitted, "{name}");
                            assert_eq!(
                                host.pty.stage_bytes().len(),
                                2,
                                "{name}: the submit key is written"
                            );
                            let row = stored(host, &reply);
                            if verifies_empty {
                                assert_eq!(reply.status, SubmissionStatus::Accepted, "{name}");
                                assert_eq!(row.stop_cause, None, "{name}");
                            } else {
                                assert_eq!(reply.status, SubmissionStatus::Uncertain, "{name}");
                                assert_eq!(row.state, storage::InputState::Uncertain, "{name}");
                                assert_eq!(
                                    row.stop_cause,
                                    Some(storage::StopCause::SubmitUnconfirmed),
                                    "{name}"
                                );
                            }
                        });
                    }
                }

                #[test]
                fn staged_terminal_replies_during_the_settle_still_write_the_submit_key() {
                    for terminal_reply in [FOCUS_REPLY, CURSOR_REPORT, OSC_REPLY] {
                        with_host(|host| {
                            until_literal_written(host, prompt_request(host, "prompt:reply"));
                            host.type_human(terminal_reply);
                            host.drain();
                            assert_eq!(
                                host.human.consumed.len(),
                                terminal_reply.len(),
                                "the reply is read during the settle"
                            );
                            let reply = finish_after_interruption(host);
                            assert_eq!(
                                reply.status,
                                SubmissionStatus::Accepted,
                                "{terminal_reply:?}"
                            );
                            assert_eq!(reply.stage, SubmissionStage::Submitted);
                            assert_eq!(
                                host.pty.stage_bytes(),
                                vec![LITERAL.as_bytes().to_vec(), b"~".to_vec()]
                            );
                            assert_eq!(
                                host.pty.manual, terminal_reply,
                                "the reply reaches the child unchanged"
                            );
                            let forwarded = host
                                .pty
                                .offers
                                .iter()
                                .position(|offer| offer.as_slice() == terminal_reply)
                                .expect("the reply is forwarded");
                            let submit = host
                                .pty
                                .offers
                                .iter()
                                .position(|offer| offer.as_slice() == b"~")
                                .expect("the submit key is written");
                            assert!(forwarded < submit, "the reply precedes the submit key");
                            let row = stored(host, &reply);
                            assert_eq!(row.state, storage::InputState::Accepted);
                            assert_eq!(row.stop_cause, None);
                        });
                    }
                }
            }
        }

        mod deferred_queue {
            use crate::broker::runtime::DeliveryMethod;
            use crate::broker::runtime::DeliveryProjection;
            use crate::broker::runtime::DeliveryStatus;
            use crate::pane_lock::PaneLock;
            use crate::runtime::input::tests::ordinary_prompt::staged_delivery::permission_catalog;
            use crate::runtime::input::tests::ordinary_prompt::*;

            pub(super) fn form(host: &mut Host) {
                crate::runtime::input::tests::permission_inspection_contracts::stable_form(host);
            }

            pub(super) fn close(host: &mut Host) {
                host.show(SCREEN.to_vec());
            }

            pub(super) fn with_permission_host(until: Duration, body: impl FnOnce(&mut Host)) {
                with_profile_host_until(
                    permission_catalog(),
                    encoded(),
                    HostProfile::metadata(),
                    Instant::now() + until,
                    body,
                );
            }

            /// A permission host whose clock starts at real time, for a test that holds a real
            /// SQLite write lock and needs the coordinator's busy wait to expire.
            pub(super) fn with_contended_permission_host(
                until: Duration,
                body: impl FnOnce(&mut Host),
            ) {
                with_profile_host_until(
                    permission_catalog(),
                    encoded(),
                    HostProfile {
                        clock_lead: Duration::ZERO,
                        ..HostProfile::metadata()
                    },
                    Instant::now() + until,
                    body,
                );
            }

            pub(super) fn queued(
                host: &mut Host,
                request: InputControlRequest,
                reason: &str,
            ) -> i64 {
                let reply = submitted(
                    host.handle(request)
                        .unwrap()
                        .expect("queue acceptance replies immediately"),
                );
                assert_eq!(reply.status, SubmissionStatus::Queued);
                assert_eq!(reply.stage, SubmissionStage::ZeroBytes);
                assert_eq!(
                    reply.delivery,
                    Some(DeliveryProjection {
                        status: DeliveryStatus::Queued,
                        method: None,
                        reason: Some(reason.into()),
                    })
                );
                reply.input_id.expect("queued work has a durable input ID")
            }

            /// Drives runner turns, each housekeeping the queue first as `tick_running` does, with
            /// no further request until `done` holds.
            pub(super) fn turns_until(host: &mut Host, mut done: impl FnMut(&Host) -> bool) {
                while !done(host) {
                    assert!(
                        host.clock.now() < host.until,
                        "queued work resolves in time; offers {:?}; screen {:?}",
                        host.pty
                            .offers
                            .iter()
                            .map(|offer| String::from_utf8_lossy(offer).into_owned())
                            .collect::<Vec<_>>(),
                        host.transport.snapshot().screen.contents()
                    );
                    housekeep(host);
                    host.drain();
                    host.advance();
                    host.clock.advance(Duration::from_millis(5));
                }
            }

            pub(super) fn row(host: &Host, input_id: i64) -> storage::InputOperation {
                storage::get_input(&host.fixture.conn, input_id).unwrap()
            }

            fn settled(host: &Host, input_id: i64) -> bool {
                matches!(
                    row(host, input_id).state,
                    storage::InputState::Accepted | storage::InputState::Settled
                )
            }

            pub(super) fn result_events(host: &Host, input_id: i64) -> i64 {
                host.fixture
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_result' AND json_extract(payload_json,'$.input_id')=?2",
                        rusqlite::params![host.fixture.run.run_id, input_id],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            fn result_cause(host: &Host, input_id: i64) -> Option<serde_json::Value> {
                host.fixture
                    .conn
                    .query_row(
                        "SELECT json_extract(payload_json,'$.cause') FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_result' AND json_extract(payload_json,'$.input_id')=?2",
                        rusqlite::params![host.fixture.run.run_id, input_id],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .unwrap()
                    .map(|text| serde_json::from_str(&text).unwrap())
            }

            fn assert_not_submitted(host: &Host, input_id: i64, reason: &str) {
                let input = row(host, input_id);
                assert_eq!(input.state, storage::InputState::Settled);
                assert_eq!(
                    input.disposition,
                    Some(storage::InputDisposition::NotSubmitted)
                );
                assert_eq!(input.delivery_method, None);
                assert_eq!(input.delivery_reason.as_deref(), Some(reason));
            }

            fn no_literal_persisted(host: &Host) {
                let rows = crate::db::test_support::table_snapshot(&host.fixture.conn, |_| true);
                for table in rows {
                    for row in table.rows {
                        for value in row {
                            if let rusqlite::types::Value::Text(text) = value {
                                assert!(!text.contains(LITERAL), "{}: {text}", table.name);
                            }
                        }
                    }
                }
            }

            #[test]
            fn queue_admission_commits_a_durable_ready_receipt_and_keeps_the_literal_in_memory() {
                with_permission_host(Duration::from_secs(5), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:queued"), "interaction_open");
                    let input = row(host, id);
                    assert_eq!(input.state, storage::InputState::Ready);
                    assert!(input.deferred_at.is_some());
                    assert_eq!(input.defer_reason.as_deref(), Some("interaction_open"));
                    assert_eq!(input.delivery_method, None);
                    assert!(host.pty.offers.is_empty());
                    no_literal_persisted(host);
                });
            }

            #[test]
            fn queue_repeated_key_returns_its_queued_result_and_a_conflicting_digest_fails() {
                with_permission_host(Duration::from_secs(5), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:repeat"), "interaction_open");
                    assert_eq!(
                        queued(host, host.request("prompt:repeat"), "interaction_open"),
                        id
                    );
                    let mut conflicting = host.request("prompt:repeat");
                    let InputControlOperation::SubmitPrompt(input) = &mut conflicting.operation
                    else {
                        panic!("prompt request")
                    };
                    input.literal = "different literal".into();
                    assert!(host.handle(conflicting).is_err());
                    let count: i64 = host
                        .fixture
                        .conn
                        .query_row("SELECT COUNT(*) FROM member_input_operations", [], |row| {
                            row.get(0)
                        })
                        .unwrap();
                    assert_eq!(count, 1);
                });
            }

            #[test]
            fn queue_drains_once_after_the_interaction_closes_without_another_request() {
                with_permission_host(Duration::from_secs(8), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:after-close"), "interaction_open");
                    close(host);
                    turns_until(host, |host| {
                        settled(host, id) && result_events(host, id) == 1
                    });
                    assert_eq!(host.pty.program, vec![encoded()]);
                    let input = row(host, id);
                    assert_eq!(input.delivery_method, Some(DeliveryMethod::Profile));
                    assert_eq!(input.defer_reason.as_deref(), Some("interaction_open"));
                    for _ in 0..20 {
                        host.drain();
                        host.advance();
                    }
                    assert_eq!(result_events(host, id), 1, "the result is published once");
                    assert_eq!(host.pty.program.len(), 1, "no replay");
                });
            }

            #[test]
            fn queue_drains_after_a_candidate_clears() {
                with_permission_host(Duration::from_secs(8), |host| {
                    host.show(
                        crate::coding_agent::catalog::test_support::inspection_fixture_form(
                            "write candidate.txt",
                            "synthetic-only",
                        ),
                    );
                    assert_eq!(
                        host.controller.health(&host.writer).eligibility,
                        InputEligibility::Hold(GateReason::Candidate)
                    );
                    let id = queued(
                        host,
                        host.request("prompt:candidate"),
                        "interaction_candidate",
                    );
                    close(host);
                    turns_until(host, |host| settled(host, id));
                    assert_eq!(host.pty.program, vec![encoded()]);
                });
            }

            #[test]
            fn queue_drains_behind_an_earlier_input_when_it_completes() {
                with_host(|host| {
                    assert!(host.handle(host.request("prompt:first")).unwrap().is_none());
                    while host.pty.stages.is_empty() {
                        assert!(host.clock.now() < host.until);
                        host.drain();
                        host.advance();
                        host.clock.advance(Duration::from_millis(5));
                    }
                    let second = queued(host, host.request("prompt:second"), "earlier_input");
                    turns_until(host, |host| settled(host, second));
                    assert_eq!(host.pty.program, vec![encoded(), encoded()]);
                    assert_eq!(
                        host.pty.stage_bytes(),
                        vec![
                            LITERAL.as_bytes().to_vec(),
                            b"~".to_vec(),
                            LITERAL.as_bytes().to_vec(),
                            b"~".to_vec()
                        ],
                        "the queued input never interleaves with the active one"
                    );
                });
            }

            #[test]
            fn queue_timer_retries_a_busy_pane_lock_without_child_output_and_delivers_once_free() {
                with_permission_host(Duration::from_secs(10), |host| {
                    let url = format!("sqlite:///{}", host.fixture.conn.path().unwrap());
                    form(host);
                    let id = queued(host, host.request("prompt:busy"), "interaction_open");
                    let held = PaneLock::try_acquire(&url, &host.placement())
                        .unwrap()
                        .unwrap();
                    close(host);
                    let busy_until = host.clock.now() + Duration::from_millis(300);
                    while host.clock.now() < busy_until {
                        host.drain();
                        host.advance();
                        host.clock.advance(Duration::from_millis(20));
                    }
                    assert!(host.pty.offers.is_empty());
                    assert_eq!(row(host, id).state, storage::InputState::Ready);
                    drop(held);
                    turns_until(host, |host| settled(host, id));
                    assert_eq!(host.pty.program, vec![encoded()]);
                });
            }

            #[test]
            fn queue_attempt_deadline_with_a_busy_pane_lock_settles_not_submitted_and_publishes_once()
             {
                with_permission_host(Duration::from_secs(12), |host| {
                    let url = format!("sqlite:///{}", host.fixture.conn.path().unwrap());
                    form(host);
                    let id = queued(host, host.request("prompt:deadline"), "interaction_open");
                    let _held = PaneLock::try_acquire(&url, &host.placement())
                        .unwrap()
                        .unwrap();
                    close(host);
                    let started = host.clock.now();
                    turns_until(host, |host| {
                        row(host, id).state == storage::InputState::Settled
                    });
                    let spent = host.clock.now().duration_since(started);
                    assert!(
                        spent >= Duration::from_secs(5),
                        "the attempt keeps its five-second budget: {spent:?}"
                    );
                    assert_not_submitted(host, id, "pane_input_busy");
                    assert_eq!(
                        row(host, id).defer_reason.as_deref(),
                        Some("interaction_open")
                    );
                    assert!(host.pty.offers.is_empty());
                    turns_until(host, |host| result_events(host, id) == 1);
                });
            }

            fn queued_ids(host: &Host) -> Vec<i64> {
                host.coordinator
                    .queue
                    .iter()
                    .map(|queued| queued.receipt.input_id)
                    .collect()
            }

            fn exec_request(host: &Host, key: &str) -> InputControlRequest {
                let mut request = host.request(key);
                request.operation = InputControlOperation::SubmitExec(SubmitInput {
                    operation_key: key.into(),
                    input_kind: storage::InputKind::Exec,
                    literal: LITERAL.into(),
                });
                request
            }

            fn cancel_queued(host: &mut Host, input_id: i64) {
                let reply = host
                    .receipt(crate::runtime::ReceiptAction::Reconcile {
                        input_id,
                        expected: storage::InputState::Ready,
                        disposition: storage::InputDisposition::NotSubmitted,
                        evidence_ref: "audit:cancelled-before-resend".into(),
                    })
                    .unwrap();
                assert!(
                    matches!(
                        reply,
                        InputControlReply::Receipt(crate::runtime::ReceiptReply::Settled {
                            input_id: settled
                        }) if settled == input_id
                    ),
                    "the coordinator cancels the queued receipt"
                );
            }

            fn assert_cancelled_zero_byte(host: &Host, input_id: i64) {
                let input = row(host, input_id);
                assert_eq!(input.state, storage::InputState::Settled, "{input:?}");
                assert_eq!(
                    input.disposition,
                    Some(storage::InputDisposition::NotSubmitted)
                );
                assert_eq!(input.delivery_method, None);
                assert_eq!(result_events(host, input_id), 0);
            }

            #[test]
            fn reconcile_cancels_a_queued_ready_prompt_and_pops_it_from_the_fifo_in_place() {
                with_permission_host(Duration::from_secs(20), |host| {
                    form(host);
                    let first = queued(host, host.request("prompt:first"), "interaction_open");
                    let cancelled =
                        queued(host, host.request("prompt:cancelled"), "interaction_open");
                    let last = queued(host, host.request("prompt:last"), "interaction_open");
                    cancel_queued(host, cancelled);
                    assert_cancelled_zero_byte(host, cancelled);
                    assert_eq!(
                        queued_ids(host),
                        vec![first, last],
                        "the settled entry leaves the FIFO in the same call"
                    );
                    close(host);
                    turns_until(host, |host| settled(host, first) && settled(host, last));
                    assert_eq!(
                        host.pty.program,
                        vec![encoded(), encoded()],
                        "only the two remaining prompts are typed"
                    );
                    assert!(!host.coordinator.input_fenced);
                    assert_cancelled_zero_byte(host, cancelled);
                });
            }

            #[test]
            fn reconcile_cancels_a_queued_ready_exec_and_pops_it_from_the_fifo() {
                with_permission_host(Duration::from_secs(20), |host| {
                    form(host);
                    let exec = queued(
                        host,
                        exec_request(host, "exec:cancelled"),
                        "interaction_open",
                    );
                    let after = queued(host, host.request("prompt:after-exec"), "interaction_open");
                    cancel_queued(host, exec);
                    assert_cancelled_zero_byte(host, exec);
                    assert_eq!(queued_ids(host), vec![after]);
                    close(host);
                    turns_until(host, |host| settled(host, after));
                    assert_eq!(host.pty.program, vec![encoded()]);
                    assert!(!host.coordinator.input_fenced);
                });
            }

            #[test]
            fn housekeeping_fails_loudly_and_fences_input_when_a_queued_receipt_changed_outside_the_runner_queue()
             {
                with_permission_host(Duration::from_secs(20), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:changed"), "interaction_open");
                    let owner = host.fixture.run.owner();
                    storage::settle_zero_byte_deferred(
                        &mut host.fixture.conn,
                        &owner,
                        id,
                        storage::InputState::Ready,
                        "target_inactive",
                    )
                    .unwrap();
                    let failure = host
                        .coordinator
                        .queue_housekeeping(&mut host.fixture.conn, &host.controller)
                        .expect_err(
                            "a queued receipt settled outside the runner is an invariant violation",
                        );
                    let expected =
                        format!("queued input {id} changed to settled outside the runner queue");
                    assert!(
                        format!("{failure:?}").contains(&expected),
                        "{failure:?} names {expected}"
                    );
                    assert!(
                        host.coordinator.input_fenced,
                        "the violation fences ordinary input permanently"
                    );
                });
            }

            /// Backdates the queued head's wait past the three-minute stall bound.
            pub(super) fn backdate_head_since(host: &mut Host, input_id: i64) -> Instant {
                let since = host
                    .clock
                    .now()
                    .checked_sub(Duration::from_secs(181))
                    .expect("the host has run past the stall bound");
                let head = host.coordinator.queue.front_mut().expect("a queued head");
                assert_eq!(
                    head.receipt.input_id, input_id,
                    "only the head carries head_since"
                );
                head.head_since = Some(since);
                since
            }

            pub(super) fn housekeep(host: &mut Host) {
                host.coordinator
                    .queue_housekeeping(&mut host.fixture.conn, &host.controller)
                    .unwrap();
            }

            pub(super) fn stalled_payloads(host: &Host, head: i64) -> Vec<serde_json::Value> {
                host.fixture
                    .conn
                    .prepare(
                        "SELECT payload_json FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_stalled' AND json_extract(payload_json,'$.input_id')=?2 ORDER BY event_id",
                    )
                    .unwrap()
                    .query_map(rusqlite::params![host.fixture.run.run_id, head], |row| {
                        row.get::<_, String>(0)
                    })
                    .unwrap()
                    .map(|text| serde_json::from_str(&text.unwrap()).unwrap())
                    .collect()
            }

            pub(super) mod stall_watchdog {
                use crate::runtime::input::tests::ordinary_prompt::deferred_queue::*;
                use serde_json::Value;

                /// A head queued behind an interaction that has since closed, so no queue turn
                /// has started it and no live gate holds it.
                pub(in crate::runtime::input) fn waiting_head(host: &mut Host, key: &str) -> i64 {
                    form(host);
                    let id = queued(host, host.request(key), "interaction_open");
                    close_observed(host);
                    id
                }

                /// Closes the interaction and drives frames until the observer no longer reports
                /// it, so the head's wait is no longer reset by an obscured interaction.
                pub(in crate::runtime::input) fn close_observed(host: &mut Host) {
                    close(host);
                    while crate::runtime::input::ordinary_blocker(&host.controller.status())
                        .is_some()
                    {
                        assert!(
                            host.clock.now() < host.until,
                            "the observer reports the interaction closed"
                        );
                        host.clock.advance(Duration::from_millis(5));
                        host.drain();
                    }
                }

                fn await_stalled(host: &mut Host, head: i64) -> Value {
                    loop {
                        host.drain();
                        let mut payloads = stalled_payloads(host, head);
                        if !payloads.is_empty() {
                            assert_eq!(payloads.len(), 1, "{payloads:?}");
                            return payloads.remove(0);
                        }
                        assert!(
                            host.clock.now() < host.until,
                            "the watchdog publishes the stalled head"
                        );
                        host.clock.advance(Duration::from_millis(5));
                    }
                }

                fn settle_publications(host: &mut Host) {
                    let until = host.clock.now() + Duration::from_millis(300);
                    while host.clock.now() < until {
                        host.drain();
                        host.clock.advance(Duration::from_millis(10));
                    }
                }

                fn assert_unpublished(host: &mut Host, head: i64) {
                    settle_publications(host);
                    assert!(stalled_payloads(host, head).is_empty());
                }

                /// Backdates the head past the stall bound, runs housekeeping and checks the single
                /// cause-free event that names the head, its wait start and one instruction.
                pub(in crate::runtime::input) fn assert_stalled_once(host: &mut Host, head: i64) {
                    let since = backdate_head_since(host, head);
                    housekeep(host);
                    let payload = await_stalled(host, head);
                    assert_eq!(payload["input_id"], head, "{payload}");
                    assert_eq!(payload["blocked_by_input_id"], Value::Null, "{payload}");
                    assert!(
                        payload["director_action"]["instruction"]
                            .as_str()
                            .is_some_and(|instruction| !instruction.trim().is_empty()),
                        "one instruction: {payload}"
                    );
                    let waited = host.clock.now().duration_since(since);
                    assert_eq!(
                        payload["waiting_since"],
                        crate::time::format_utc(host.clock.wall_now().checked_sub(waited).unwrap()),
                        "waiting_since is the head's wait start: {payload}"
                    );
                    housekeep(host);
                    housekeep(host);
                    settle_publications(host);
                    assert_eq!(
                        stalled_payloads(host, head).len(),
                        1,
                        "the watchdog publishes once per head"
                    );
                }

                #[test]
                fn a_queued_prompt_or_exec_head_publishes_one_stall_event_at_the_stall_bound() {
                    for kind in [storage::InputKind::Prompt, storage::InputKind::Exec] {
                        with_permission_host(Duration::from_secs(20), |host| {
                            let key = format!("{}:stalled-head", kind.as_str());
                            let mut request = host.request(&key);
                            let input = SubmitInput {
                                operation_key: key,
                                input_kind: kind,
                                literal: LITERAL.into(),
                            };
                            request.operation = if kind == storage::InputKind::Exec {
                                InputControlOperation::SubmitExec(input)
                            } else {
                                InputControlOperation::SubmitPrompt(input)
                            };
                            form(host);
                            let head = queued(host, request, "interaction_open");
                            close_observed(host);
                            housekeep(host);
                            assert_unpublished(host, head);
                            assert_stalled_once(host, head);
                        });
                    }
                }

                #[test]
                fn an_interaction_resets_the_head_wait_and_a_fresh_wait_publishes_after_it_closes()
                {
                    with_permission_host(Duration::from_secs(20), |host| {
                        let head = waiting_head(host, "prompt:behind-reopened-form");
                        backdate_head_since(host, head);
                        form(host);
                        housekeep(host);
                        host.advance();
                        assert_eq!(
                            host.coordinator.queue.front().unwrap().head_since,
                            None,
                            "an interaction blocking the head excludes its time"
                        );
                        assert_unpublished(host, head);
                        close_observed(host);
                        housekeep(host);
                        let restarted = host
                            .coordinator
                            .queue
                            .front()
                            .unwrap()
                            .head_since
                            .expect("the head's wait restarts when the interaction closes");
                        assert!(
                            host.clock.now().duration_since(restarted) < Duration::from_secs(10)
                        );
                        assert_unpublished(host, head);
                        assert_stalled_once(host, head);
                    });
                }

                #[test]
                fn each_head_publishes_its_own_single_event() {
                    with_permission_host(Duration::from_secs(20), |host| {
                        form(host);
                        let first =
                            queued(host, host.request("prompt:first-head"), "interaction_open");
                        let second =
                            queued(host, host.request("prompt:second-head"), "interaction_open");
                        close_observed(host);
                        assert_stalled_once(host, first);
                        cancel_queued(host, first);
                        housekeep(host);
                        assert_unpublished(host, second);
                        assert_stalled_once(host, second);
                        assert_eq!(stalled_payloads(host, first).len(), 1);
                    });
                }

                const RECONCILE_INSTRUCTION: &str = "Inspect the uncertain input and the member's pane, then settle the input with input reconcile from that evidence. Queued input and message previews resume once it settles.";

                /// An uncertain prompt of the host's run, reserved and stopped outside the queue.
                fn uncertain_blocker(host: &mut Host, key: &str) -> i64 {
                    let owner = host.fixture.run.owner();
                    let input = crate::broker::runtime::test_support::reserve_input(
                        &mut host.fixture.conn,
                        &owner,
                        &storage::NewInput {
                            operation_key: key.into(),
                            kind: storage::InputKind::Prompt,
                            payload_digest: "d".repeat(64),
                        },
                    )
                    .unwrap();
                    storage::record_input_uncertain(
                        &mut host.fixture.conn,
                        &owner,
                        input.input_id,
                        storage::StopCause::WriteFailed,
                    )
                    .unwrap()
                    .input_id
                }

                fn settle_blocker(host: &mut Host, blocker: i64) {
                    crate::broker::runtime::test_support::settle_input(
                        &mut host.fixture.conn,
                        &host.fixture.run.owner(),
                        blocker,
                        storage::InputState::Uncertain,
                        storage::InputDisposition::Submitted,
                        "audit:pane-shows-the-input",
                    )
                    .unwrap();
                }

                fn pending_preview(host: &mut Host, body: &str) -> i64 {
                    crate::broker::messaging::insert_message_validated(
                        &host.fixture.conn,
                        host.fixture.run.director_member_id,
                        host.fixture.run.member_id,
                        body,
                    )
                    .unwrap()
                    .message_id
                }

                fn blocked_rows(host: &Host, blocker: i64) -> Vec<(Value, String, Option<String>)> {
                    host.fixture
                        .conn
                        .prepare(
                            "SELECT payload_json,notification_state,archive_reason FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_stalled' AND json_extract(payload_json,'$.blocked_by_input_id')=?2 ORDER BY event_seq",
                        )
                        .unwrap()
                        .query_map(rusqlite::params![host.fixture.run.run_id, blocker], |row| {
                            Ok((
                                serde_json::from_str(&row.get::<_, String>(0)?).unwrap(),
                                row.get(1)?,
                                row.get(2)?,
                            ))
                        })
                        .unwrap()
                        .collect::<rusqlite::Result<_>>()
                        .unwrap()
                }

                /// Moves the blocked wait's start past the three-minute stall bound.
                fn backdate_blocked_since(host: &mut Host, blocker: i64) -> Instant {
                    let since = host
                        .clock
                        .now()
                        .checked_sub(Duration::from_secs(181))
                        .expect("the host has run past the stall bound");
                    let wait = host
                        .coordinator
                        .blocked_wait
                        .as_mut()
                        .expect("a blocked wait is recorded");
                    assert_eq!(wait.blocker_input_id, blocker);
                    wait.since = since;
                    since
                }

                fn await_blocked(host: &mut Host, blocker: i64, count: usize) {
                    loop {
                        host.drain();
                        if blocked_rows(host, blocker).len() >= count {
                            return;
                        }
                        assert!(
                            host.clock.now() < host.until,
                            "the blocked wait publishes its record"
                        );
                        host.clock.advance(Duration::from_millis(5));
                    }
                }

                /// Backdates the blocked wait, runs housekeeping and checks the record that names
                /// the blocker, its wait start and the reconcile action, published once.
                fn assert_blocked_once(host: &mut Host, blocker: i64, published: usize) {
                    let since = backdate_blocked_since(host, blocker);
                    housekeep(host);
                    await_blocked(host, blocker, published);
                    let rows = blocked_rows(host, blocker);
                    let (payload, _, _) = rows.last().unwrap();
                    assert_eq!(payload["input_id"], Value::Null, "{payload}");
                    assert_eq!(payload["message_id"], Value::Null, "{payload}");
                    assert_eq!(payload["blocked_by_input_id"], blocker, "{payload}");
                    let waited = host.clock.now().duration_since(since);
                    assert_eq!(
                        payload["waiting_since"],
                        crate::time::format_utc(host.clock.wall_now().checked_sub(waited).unwrap()),
                        "{payload}"
                    );
                    assert_eq!(
                        payload["director_action"]["kind"], "reconcile_uncertain_input",
                        "{payload}"
                    );
                    assert_eq!(
                        payload["director_action"]["instruction"], RECONCILE_INSTRUCTION,
                        "{payload}"
                    );
                    let argv = payload["director_action"]["inspect_argv"]
                        .as_array()
                        .expect("the reconcile action names its inspect command");
                    assert_eq!(
                        argv[..5],
                        [
                            serde_json::json!("cafleet"),
                            serde_json::json!("input"),
                            serde_json::json!("show"),
                            serde_json::json!(blocker.to_string()),
                            serde_json::json!("--json"),
                        ],
                        "{payload}"
                    );
                    assert!(host.coordinator.blocked_wait.as_ref().unwrap().stalled);
                    housekeep(host);
                    housekeep(host);
                    settle_publications(host);
                    assert_eq!(
                        blocked_rows(host, blocker).len(),
                        published,
                        "the blocked wait publishes once per wait"
                    );
                }

                #[test]
                fn a_head_behind_an_uncertain_input_publishes_one_blocked_record_and_no_head_stall()
                {
                    with_permission_host(Duration::from_secs(20), |host| {
                        let head = waiting_head(host, "prompt:behind-uncertain");
                        let blocker = uncertain_blocker(host, "prompt:uncertain-blocker");
                        housekeep(host);
                        let wait = host
                            .coordinator
                            .blocked_wait
                            .as_ref()
                            .expect("a waiting head starts the blocked wait");
                        assert_eq!(wait.blocker_input_id, blocker);
                        assert!(!wait.stalled);
                        assert_eq!(
                            host.coordinator.queue.front().unwrap().head_since,
                            None,
                            "a blocker suspends the head's own watch"
                        );
                        assert!(blocked_rows(host, blocker).is_empty());
                        assert_blocked_once(host, blocker, 1);
                        let rows = blocked_rows(host, blocker);
                        assert_eq!(rows[0].1, "inbox");
                        assert_eq!(rows[0].2, None);
                        assert!(
                            stalled_payloads(host, head).is_empty(),
                            "a blocked head publishes no review_stalled_delivery"
                        );
                    });
                }

                #[test]
                fn a_pending_preview_behind_an_uncertain_input_publishes_one_blocked_record() {
                    with_permission_host(Duration::from_secs(20), |host| {
                        let blocker = uncertain_blocker(host, "prompt:uncertain-blocker");
                        pending_preview(host, "preview behind the uncertain prompt");
                        housekeep(host);
                        assert_eq!(
                            host.coordinator
                                .blocked_wait
                                .as_ref()
                                .expect("a pending preview starts the blocked wait")
                                .blocker_input_id,
                            blocker
                        );
                        assert_blocked_once(host, blocker, 1);
                    });
                }

                #[test]
                fn a_blocked_wait_clears_without_a_waiter_and_restarts_for_the_same_blocker() {
                    with_permission_host(Duration::from_secs(20), |host| {
                        let blocker = uncertain_blocker(host, "prompt:uncertain-blocker");
                        housekeep(host);
                        assert!(
                            host.coordinator.blocked_wait.is_none(),
                            "a blocker without a waiter starts no wait"
                        );
                        let head = waiting_head(host, "prompt:first-waiter");
                        housekeep(host);
                        assert_blocked_once(host, blocker, 1);
                        cancel_queued(host, head);
                        housekeep(host);
                        assert!(
                            host.coordinator.blocked_wait.is_none(),
                            "the wait clears once no waiter remains"
                        );
                        waiting_head(host, "prompt:second-waiter");
                        housekeep(host);
                        let restarted = host
                            .coordinator
                            .blocked_wait
                            .as_ref()
                            .expect("a new waiter restarts the wait for the same blocker");
                        assert_eq!(restarted.blocker_input_id, blocker);
                        assert!(!restarted.stalled);
                        assert!(
                            host.clock.now().duration_since(restarted.since)
                                < Duration::from_secs(10)
                        );
                        assert_blocked_once(host, blocker, 2);
                        let rows = blocked_rows(host, blocker);
                        assert_eq!((rows[0].1.as_str(), rows[0].2.as_deref()), ("inbox", None));
                        assert_eq!(
                            (rows[1].1.as_str(), rows[1].2.as_deref()),
                            ("archived", Some("duplicate_delivery")),
                            "the restarted wait's record is a silent duplicate"
                        );
                    });
                }

                #[test]
                fn a_settled_blocker_clears_the_wait_and_restarts_the_heads_own_watch() {
                    with_permission_host(Duration::from_secs(20), |host| {
                        let head = waiting_head(host, "prompt:behind-uncertain");
                        let blocker = uncertain_blocker(host, "prompt:uncertain-blocker");
                        housekeep(host);
                        assert!(host.coordinator.blocked_wait.is_some());
                        assert_eq!(host.coordinator.queue.front().unwrap().head_since, None);
                        settle_blocker(host, blocker);
                        housekeep(host);
                        assert!(host.coordinator.blocked_wait.is_none());
                        assert!(
                            host.coordinator.queue.front().unwrap().head_since.is_some(),
                            "the head's ordinary watch starts afresh"
                        );
                        assert_unpublished(host, head);
                        assert_stalled_once(host, head);
                        assert!(blocked_rows(host, blocker).is_empty());
                    });
                }
            }

            #[test]
            fn queue_orderly_shutdown_settles_queued_work_not_submitted_without_bytes() {
                with_permission_host(Duration::from_secs(5), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:shutdown"), "interaction_open");
                    host.coordinator.finish_pending_attempt();
                    let settled = host.coordinator.fence(host.until).unwrap();
                    assert_eq!(settled, vec![id]);
                    assert_not_submitted(host, id, "runner_stopped");
                    for input_id in settled {
                        host.controller.publish_delivery_result(
                            storage::input_delivery_result_cause(
                                input_id,
                                SubmissionStage::ZeroBytes.as_str(),
                                None,
                            ),
                        );
                    }
                    host.drain();
                    assert_eq!(
                        result_events(host, id),
                        1,
                        "the shutdown settlement publishes its deferred result"
                    );
                    assert!(host.pty.offers.is_empty());
                    close(host);
                    for _ in 0..10 {
                        host.drain();
                        host.advance();
                    }
                    assert!(
                        host.pty.offers.is_empty(),
                        "a stopped queue is never replayed"
                    );
                    assert_eq!(result_events(host, id), 1, "the result is published once");
                });
            }

            #[test]
            fn queue_head_settles_target_changed_for_a_moved_placement_and_target_inactive_for_a_deregistered_member()
             {
                with_permission_host(Duration::from_secs(60), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:moved"), "interaction_open");
                    host.fixture
                        .conn
                        .execute(
                            "UPDATE member_placements SET mux_session='foreign-session' WHERE member_id=?1",
                            [host.fixture.run.member_id],
                        )
                        .unwrap();
                    close(host);
                    turns_until(host, |host| settled(host, id));
                    assert!(host.pty.offers.is_empty(), "{:?}", host.pty.offers);
                    let input = row(host, id);
                    assert_eq!(
                        input.disposition,
                        Some(storage::InputDisposition::NotSubmitted)
                    );
                    assert_eq!(input.delivery_reason.as_deref(), Some("target_changed"));
                });
                with_permission_host(Duration::from_secs(60), |host| {
                    host.fixture
                        .conn
                        .execute(
                            "UPDATE members SET status='deregistered' WHERE member_id=?1",
                            [host.fixture.run.member_id],
                        )
                        .unwrap();
                    assert_eq!(
                        host.coordinator
                            .deferred_target(&host.fixture.conn)
                            .unwrap(),
                        Some("target_inactive")
                    );
                });
            }

            /// Drives turns until the queued head's literal stage is written.
            fn until_head_literal(host: &mut Host) {
                while host.pty.stages.is_empty() {
                    assert!(
                        host.clock.now() < host.until,
                        "the head's literal stage is written"
                    );
                    host.drain();
                    host.advance();
                    host.clock.advance(Duration::from_millis(5));
                }
            }

            fn reconcile(host: &mut Host, input_id: i64) {
                let reply = host
                    .receipt(crate::runtime::ReceiptAction::Reconcile {
                        input_id,
                        expected: storage::InputState::Uncertain,
                        disposition: storage::InputDisposition::AbandonedUncertain,
                        evidence_ref: "audit:inspected-pane".into(),
                    })
                    .unwrap();
                assert!(
                    matches!(
                        reply,
                        InputControlReply::Receipt(crate::runtime::ReceiptReply::Settled {
                            input_id: settled
                        }) if settled == input_id
                    ),
                    "the coordinator reconciles the uncertain receipt"
                );
            }

            #[test]
            fn queued_stopped_inputs_publish_once_and_resume_only_after_reconciliation() {
                for case in [
                    "write_failure",
                    "interaction_after_the_settle",
                    "interaction_during_the_settle",
                ] {
                    with_permission_host(Duration::from_secs(60), |host| {
                        form(host);
                        let first =
                            queued(host, host.request("prompt:failing"), "interaction_open");
                        let next = queued(host, host.request("prompt:after"), "interaction_open");
                        close(host);
                        until_head_literal(host);
                        match case {
                            "write_failure" => host.pty.failure = Some(io::ErrorKind::BrokenPipe),
                            "interaction_after_the_settle" => {
                                host.clock
                                    .advance(host.stage_settle + Duration::from_millis(100));
                                form(host);
                            }
                            _ => form(host),
                        }
                        while row(host, first).state != storage::InputState::Uncertain {
                            assert!(
                                host.clock.now() < host.until,
                                "{case}: the head records its stopped outcome"
                            );
                            host.drain();
                            if let Err(failure) = host.try_advance() {
                                assert_eq!(case, "write_failure", "{failure:?}");
                                assert!(
                                    failure
                                        .source
                                        .message()
                                        .contains("injected PTY write failure"),
                                    "{failure:?}"
                                );
                            }
                            host.clock.advance(Duration::from_millis(5));
                        }
                        if case == "write_failure" {
                            assert_eq!(
                                row(host, first).stop_cause,
                                Some(storage::StopCause::WriteFailed),
                                "a failed deferred attempt records write_failed"
                            );
                        }
                        host.pty.failure = None;
                        turns_until(host, |host| result_events(host, first) > 0);
                        crate::runtime::input::tests::ordinary_prompt::composer_busy::hold_turns(
                            host,
                        );
                        assert_eq!(result_events(host, first), 1, "{case}");
                        let recorded = row(host, first)
                            .stop_cause
                            .expect("a stopped result records its cause");
                        assert_eq!(
                            result_cause(host, first),
                            Some(serde_json::json!({ "kind": recorded.as_str() })),
                            "{case}: the published cause is the receipt's"
                        );
                        assert_eq!(row(host, next).state, storage::InputState::Ready, "{case}");
                        host.show(SCREEN.to_vec());
                        let offers = host.pty.offers.len();
                        crate::runtime::input::tests::ordinary_prompt::composer_busy::hold_turns(
                            host,
                        );
                        assert_eq!(
                            row(host, next).state,
                            storage::InputState::Ready,
                            "{case}: a verified empty composer leaves the FIFO stopped"
                        );
                        assert_eq!(host.pty.offers.len(), offers, "{case}");
                        reconcile(host, first);
                        turns_until(host, |host| settled(host, next));
                        assert_eq!(
                            host.pty.offers[host.pty.offers.len() - 2..],
                            [LITERAL.as_bytes().to_vec(), b"~".to_vec()],
                            "{case}: the next queued input drains"
                        );
                        assert_eq!(result_events(host, first), 1, "{case}");
                    });
                }
            }

            #[test]
            fn queue_head_expiry_precedes_a_new_interaction_at_zero_bytes() {
                with_permission_host(Duration::from_secs(60), |host| {
                    form(host);
                    let id = queued(
                        host,
                        host.request("prompt:expired-then-form"),
                        "interaction_open",
                    );
                    close(host);
                    while row(host, id).state == storage::InputState::Ready {
                        assert!(host.clock.now() < host.until, "the deferred attempt starts");
                        host.drain();
                        host.advance();
                        host.clock.advance(Duration::from_millis(5));
                    }
                    assert!(host.pty.offers.is_empty());
                    host.coordinator.pending.as_mut().unwrap().deadline =
                        host.clock.now() - Duration::from_millis(1);
                    form(host);
                    crate::runtime::input::tests::ordinary_prompt::composer_busy::hold_turns(host);
                    assert_not_submitted(host, id, "delivery_budget_exhausted");
                    close(host);
                    turns_until(host, |host| result_events(host, id) == 1);
                    assert!(host.pty.offers.is_empty(), "{:?}", host.pty.offers);
                });
            }

            #[test]
            fn deferred_attempt_expiring_after_storage_contention_settles_storage_unavailable() {
                with_contended_permission_host(Duration::from_secs(60), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:contended"), "interaction_open");
                    close(host);
                    while host
                        .coordinator
                        .pending
                        .as_ref()
                        .is_none_or(|pending| pending.phase != InputPhase::Armed)
                    {
                        assert!(host.clock.now() < host.until, "the deferred attempt arms");
                        host.drain();
                        host.advance();
                        host.clock.advance(Duration::from_millis(5));
                    }
                    assert!(host.pty.offers.is_empty());
                    let writer =
                        rusqlite::Connection::open(host.fixture.conn.path().unwrap()).unwrap();
                    host.drain();
                    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
                    host.advance();
                    writer.execute_batch("ROLLBACK").unwrap();
                    assert!(
                        host.pty.offers.is_empty(),
                        "contended storage writes nothing: {:?}",
                        host.pty.offers
                    );
                    assert_eq!(row(host, id).state, storage::InputState::InProgress);
                    host.coordinator.pending.as_mut().unwrap().deadline =
                        host.clock.now() - Duration::from_millis(1);
                    turns_until(host, |host| settled(host, id));
                    assert!(host.pty.offers.is_empty(), "{:?}", host.pty.offers);
                    assert_not_submitted(host, id, "storage_unavailable");
                    turns_until(host, |host| result_events(host, id) > 0);
                    assert_eq!(result_events(host, id), 1);
                });
            }

            /// Applies the runner's orderly shutdown order: settle and publish the fenced results.
            fn shut_down(host: &mut Host) -> Vec<i64> {
                host.coordinator.finish_pending_attempt();
                let settled = host.coordinator.fence(host.until).unwrap();
                for (input_id, stage, cause) in storage::unpublished_delivery_results(
                    &host.fixture.conn,
                    host.fixture.run.run_id,
                )
                .unwrap()
                {
                    host.controller
                        .publish_delivery_result(storage::input_delivery_result_cause(
                            input_id, stage, cause,
                        ));
                }
                host.drain();
                settled
            }

            #[test]
            fn queue_orderly_shutdown_settles_an_active_deferred_attempt_by_its_written_bytes() {
                for written in [false, true] {
                    with_permission_host(Duration::from_secs(60), |host| {
                        form(host);
                        let id = queued(host, host.request("prompt:active"), "interaction_open");
                        close(host);
                        if written {
                            until_head_literal(host);
                        } else {
                            while row(host, id).state == storage::InputState::Ready {
                                assert!(host.clock.now() < host.until, "the attempt starts");
                                host.drain();
                                host.advance();
                                host.clock.advance(Duration::from_millis(5));
                            }
                            assert!(host.pty.offers.is_empty());
                        }
                        assert_eq!(row(host, id).state, storage::InputState::InProgress);
                        assert_eq!(shut_down(host), vec![id], "written={written}");
                        let input = row(host, id);
                        if written {
                            assert_eq!(input.state, storage::InputState::Uncertain);
                            assert_eq!(
                                input.stop_cause,
                                Some(storage::StopCause::RunnerStopped),
                                "fence records runner_stopped for a written deferred attempt"
                            );
                            assert_eq!(
                                result_cause(host, id),
                                Some(serde_json::json!({"kind": "runner_stopped"}))
                            );
                        } else {
                            assert_not_submitted(host, id, "runner_stopped");
                            assert_eq!(result_cause(host, id), None);
                        }
                        assert_eq!(result_events(host, id), 1, "written={written}");
                    });
                }
            }

            #[test]
            fn queue_head_terminal_commit_survives_a_temporary_storage_failure_and_publishes_once()
            {
                with_contended_permission_host(Duration::from_secs(60), |host| {
                    let id = queued_for_a_moved_target(host);
                    let writer =
                        rusqlite::Connection::open(host.fixture.conn.path().unwrap()).unwrap();
                    let advance_while_busy = |host: &mut Host| {
                        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
                        host.advance();
                        writer.execute_batch("ROLLBACK").unwrap();
                    };
                    while host.coordinator.finalization.is_none() {
                        assert!(
                            host.clock.now() < host.until,
                            "the busy terminal transaction becomes a pending finalization"
                        );
                        host.drain();
                        advance_while_busy(host);
                    }
                    let pending = host.coordinator.finalization.as_ref().unwrap();
                    assert_eq!(pending.receipt.input_id, id);
                    assert_eq!(pending.reason, "target_changed");
                    advance_while_busy(host);
                    assert!(
                        host.coordinator.finalization.is_some(),
                        "a retry while storage is still busy keeps the finalization pending"
                    );
                    assert_eq!(
                        row(host, id).state,
                        storage::InputState::Ready,
                        "the failed terminal transaction keeps the head's receipt"
                    );
                    assert_eq!(result_events(host, id), 0);
                    turns_until(host, |host| settled(host, id));
                    let input = row(host, id);
                    assert_eq!(
                        input.disposition,
                        Some(storage::InputDisposition::NotSubmitted)
                    );
                    assert_eq!(input.delivery_reason.as_deref(), Some("target_changed"));
                    assert!(host.pty.offers.is_empty(), "{:?}", host.pty.offers);
                    turns_until(host, |host| result_events(host, id) > 0);
                    crate::runtime::input::tests::ordinary_prompt::composer_busy::hold_turns(host);
                    assert_eq!(result_events(host, id), 1, "the result is published once");
                });
            }

            /// Queues a head whose target placement then moves, so its next turn settles it
            /// `target_changed` through the terminal zero-byte transaction.
            fn queued_for_a_moved_target(host: &mut Host) -> i64 {
                form(host);
                let id = queued(host, host.request("prompt:storage"), "interaction_open");
                host.fixture
                    .conn
                    .execute(
                        "UPDATE member_placements SET mux_session='foreign-session' WHERE member_id=?1",
                        [host.fixture.run.member_id],
                    )
                    .unwrap();
                close(host);
                id
            }

            #[test]
            fn queue_head_permanent_settle_failure_surfaces_instead_of_retrying() {
                with_permission_host(Duration::from_secs(60), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:storage"), "interaction_open");
                    let later = queued(host, host.request("prompt:later"), "interaction_open");
                    host.fixture
                        .conn
                        .execute(
                            "UPDATE member_placements SET mux_session='foreign-session' WHERE member_id=?1",
                            [host.fixture.run.member_id],
                        )
                        .unwrap();
                    close(host);
                    host.fixture
                        .conn
                        .authorizer(Some(|context: rusqlite::hooks::AuthContext<'_>| {
                            if matches!(
                                context.action,
                                rusqlite::hooks::AuthAction::Update {
                                    table_name: "member_input_operations",
                                    ..
                                }
                            ) {
                                rusqlite::hooks::Authorization::Deny
                            } else {
                                rusqlite::hooks::Authorization::Allow
                            }
                        }))
                        .unwrap();
                    let failure = loop {
                        assert!(
                            host.clock.now() < host.until,
                            "the permanent failure surfaces"
                        );
                        assert!(
                            host.coordinator.finalization.is_none(),
                            "a permanent failure never becomes a retried finalization"
                        );
                        host.drain();
                        if let Err(failure) = host.try_advance() {
                            break failure;
                        }
                        host.clock.advance(Duration::from_millis(5));
                    };
                    assert!(
                        failure.source.message().contains("not authorized"),
                        "{failure:?}"
                    );
                    host.fixture
                        .conn
                        .authorizer(
                            None::<
                                fn(
                                    rusqlite::hooks::AuthContext<'_>,
                                )
                                    -> rusqlite::hooks::Authorization,
                            >,
                        )
                        .unwrap();
                    assert!(
                        host.coordinator.input_fenced,
                        "a permanent failure fences ordinary input for recovery"
                    );
                    for _ in 0..40 {
                        host.drain();
                        let _ = host.try_advance();
                    }
                    assert_eq!(row(host, id).state, storage::InputState::Ready);
                    assert_eq!(
                        row(host, later).state,
                        storage::InputState::Ready,
                        "no later queued input is dispatched after the failure"
                    );
                    assert!(host.pty.offers.is_empty(), "{:?}", host.pty.offers);
                });
            }

            #[test]
            fn queue_head_acquiring_the_pane_lock_too_late_for_its_settles_writes_zero_bytes() {
                with_permission_host(Duration::from_secs(60), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:late-lock"), "interaction_open");
                    let placement = host.coordinator.placement.clone();
                    let busy = PaneLock::try_acquire(&host.coordinator.database_url, &placement)
                        .unwrap()
                        .expect("another writer holds the pane lock");
                    close(host);
                    while host
                        .coordinator
                        .queue
                        .front()
                        .is_none_or(|head| head.attempt_deadline.is_none())
                    {
                        assert!(
                            host.clock.now() < host.until,
                            "the head starts its attempt budget"
                        );
                        host.drain();
                        host.advance();
                        host.clock.advance(Duration::from_millis(5));
                    }
                    host.coordinator.queue.front_mut().unwrap().attempt_deadline =
                        Some(host.clock.now() + Duration::from_millis(300));
                    drop(busy);
                    turns_until(host, |host| settled(host, id));
                    assert!(
                        host.pty.offers.is_empty(),
                        "a lock acquired with less than one settle left writes nothing: {:?}",
                        host.pty.offers
                    );
                    assert_not_submitted(host, id, "delivery_budget_exhausted");
                });
            }

            #[test]
            fn queue_head_under_an_observer_outage_settles_within_the_observer_budget() {
                with_permission_host(Duration::from_secs(90), |host| {
                    form(host);
                    let id = queued(host, host.request("prompt:outage"), "interaction_open");
                    close(host);
                    host.drain();
                    let mut backdated = false;
                    while !settled(host, id) {
                        assert!(
                            host.clock.now() < host.until,
                            "the observer_unavailable attempt budget, not the 3-minute bound, settles the head"
                        );
                        host.controller
                            .observer_failed(
                                crate::runtime::observation::ObservationFailure::Detector,
                                host.clock.as_ref(),
                            )
                            .unwrap();
                        host.advance();
                        if !backdated
                            && let Some(head) = host.coordinator.queue.front_mut()
                            && head.attempt_deadline.is_some()
                        {
                            head.attempt_deadline =
                                Some(host.clock.now() + Duration::from_millis(300));
                            backdated = true;
                        }
                        host.clock.advance(Duration::from_millis(20));
                    }
                    assert!(backdated, "the outage started the head's attempt budget");
                    assert!(host.pty.offers.is_empty(), "{:?}", host.pty.offers);
                    let input = row(host, id);
                    assert_eq!(
                        input.disposition,
                        Some(storage::InputDisposition::NotSubmitted)
                    );
                    assert_eq!(input.delivery_method, None);
                    assert_eq!(
                        input.delivery_reason.as_deref(),
                        Some("observer_unavailable")
                    );
                });
            }
        }

        mod geometry_hold {
            use crate::broker::runtime::RunnerDiagnosticSource;
            use crate::runtime::TerminalSize;
            use crate::runtime::input::tests::ordinary_prompt::composer_busy::hold_turns;
            use crate::runtime::input::tests::ordinary_prompt::composer_reliability::finish;
            use crate::runtime::input::tests::ordinary_prompt::deferred_queue::housekeep;
            use crate::runtime::input::tests::ordinary_prompt::deferred_queue::queued;
            use crate::runtime::input::tests::ordinary_prompt::deferred_queue::row;
            use crate::runtime::input::tests::ordinary_prompt::deferred_queue::stalled_payloads;
            use crate::runtime::input::tests::ordinary_prompt::deferred_queue::turns_until;
            use crate::runtime::input::tests::ordinary_prompt::*;
            use serde_json::json;

            const UNRELATED: &[u8] = b"\x1b[2J\x1b[1;1Hunrelated output";
            const STALL_BOUND: Duration = Duration::from_secs(2);

            /// The prompt-plan catalog with its composer capability adjusted by `change`.
            fn composer_catalog(change: impl FnOnce(&mut Value)) -> ProfileCatalog {
                let mut definition = catalog_definition();
                change(&mut definition["codex"]["profile"]["capabilities"]["composer"]);
                prompt_plan_catalog(&definition)
            }

            /// Ten text columns and, at 24 rows, one visible text row: the literal and every
            /// preview rung need two, which a 27-row pane gives.
            fn narrow() -> ProfileCatalog {
                composer_catalog(|composer| {
                    composer["geometry"]["margin_columns"] = json!(70);
                    composer["geometry"]["reserved_rows"] = json!(23);
                })
            }

            /// A 30-row minimum, which the 24-row host pane is below.
            fn tall_minimum() -> ProfileCatalog {
                composer_catalog(|composer| composer["geometry"]["min_rows"] = json!(30))
            }

            fn with_geometry_host(catalog: ProfileCatalog, body: impl FnOnce(&mut Host)) {
                with_profile_host_until(
                    catalog,
                    encoded(),
                    HostProfile::metadata(),
                    Instant::now() + Duration::from_secs(60),
                    |host| {
                        host.coordinator.set_stall_bound(STALL_BOUND);
                        body(host);
                    },
                );
            }

            /// Resizes the pane to `rows` x 80 and repaints `screen`.
            fn resize(host: &mut Host, rows: u16, screen: &[u8]) {
                host.transport
                    .resize(&mut host.pty, TerminalSize { rows, cols: 80 })
                    .unwrap();
                host.show(screen.to_vec());
            }

            /// A typed draft in the synthetic composer, which holds it as a non-empty composer.
            fn draft() -> Vec<u8> {
                format!(
                    "\x1b[2J\x1b[23;1H{}\r\nState end",
                    crate::coding_agent::catalog::test_support::synthetic_composer_line("draft")
                )
                .into_bytes()
            }

            fn message(host: &mut Host, body: &str) -> crate::broker::MessageRecord {
                let run = host.fixture.run.clone();
                crate::broker::send_message(
                    &mut host.fixture.conn,
                    run.director_member_id,
                    run.member_id,
                    body,
                )
                .unwrap()
            }

            fn preview(
                host: &mut Host,
                message: &crate::broker::MessageRecord,
            ) -> Option<InputControlReply> {
                let until = host.until;
                host.coordinator
                    .handle_preview(&mut host.fixture.conn, message, &host.controller, until)
                    .unwrap()
            }

            /// The reason the sweep holds `message` for, with zero bytes written.
            fn held(host: &mut Host, message: &crate::broker::MessageRecord) -> String {
                let reply = submitted(preview(host, message).expect("a held preview replies"));
                assert_eq!(reply.status, SubmissionStatus::Held, "{:?}", reply.reason);
                assert!(
                    host.pty.offers.is_empty(),
                    "zero bytes: {:?}",
                    host.pty.offers
                );
                reply.reason.expect("a hold names its reason")
            }

            fn preview_stalls(host: &mut Host, message_id: i64) -> usize {
                host.drain();
                let count: i64 = host
                    .fixture
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_stalled' AND json_extract(payload_json,'$.message_id')=?2",
                        rusqlite::params![host.fixture.run.run_id, message_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                usize::try_from(count).unwrap()
            }

            /// The total count of preview-sweep diagnostics reading `message`, buffered or
            /// flushed.
            fn sweep_diagnostic_count(host: &Host, message: &str) -> i64 {
                let buffered: i64 = host
                    .coordinator
                    .diagnostics
                    .snapshot()
                    .0
                    .into_iter()
                    .filter(|entry| {
                        entry.source == RunnerDiagnosticSource::PreviewSweep
                            && entry.message == message
                    })
                    .map(|entry| entry.count)
                    .sum();
                let flushed: i64 = host
                    .fixture
                    .conn
                    .query_row(
                        "SELECT COALESCE(SUM(count),0) FROM member_runner_diagnostics WHERE run_id=?1 AND source='preview_sweep' AND message=?2",
                        rusqlite::params![host.fixture.run.run_id, message],
                        |row| row.get(0),
                    )
                    .unwrap();
                buffered + flushed
            }

            /// Repeats the hold past the stall bound.
            fn hold_past_the_stall_bound(
                host: &mut Host,
                message: &crate::broker::MessageRecord,
                reason: &str,
            ) {
                for _ in 0..3 {
                    assert_eq!(held(host, message), reason);
                    host.clock.advance(STALL_BOUND);
                }
                assert_eq!(held(host, message), reason);
            }

            #[test]
            fn an_unmatched_screen_below_the_minimum_holds_for_geometry() {
                type Case = (
                    &'static str,
                    fn() -> ProfileCatalog,
                    &'static [u8],
                    InputEligibility,
                );
                let cases: [Case; 4] = [
                    (
                        "an unmatched screen below the minimum",
                        tall_minimum,
                        UNRELATED,
                        InputEligibility::Hold(GateReason::Geometry),
                    ),
                    (
                        "an unmatched screen at the minimum",
                        catalog,
                        UNRELATED,
                        InputEligibility::Hold(GateReason::Unknown),
                    ),
                    (
                        "an empty composer below the minimum",
                        tall_minimum,
                        SCREEN,
                        InputEligibility::ComposerEmpty,
                    ),
                    (
                        "a draft below the minimum",
                        tall_minimum,
                        b"\x1b[2J\x1b[23;1HSynthetic input: draft\r\nState end",
                        InputEligibility::Hold(GateReason::Unknown),
                    ),
                ];
                for (name, catalog, screen, eligibility) in cases {
                    with_geometry_host(catalog(), |host| {
                        host.show(screen.to_vec());
                        assert_eq!(host.controller.status().eligibility, eligibility, "{name}");
                    });
                }
            }

            #[test]
            fn a_preview_that_fits_no_rung_holds_without_stalling_and_a_grow_delivers_it() {
                with_geometry_host(narrow(), |host| {
                    let message = message(host, "held until the pane grows");
                    hold_past_the_stall_bound(host, &message, "composer_too_small");
                    assert_eq!(preview_stalls(host, message.message_id), 0, "no stall wait");
                    assert_eq!(
                        sweep_diagnostic_count(
                            host,
                            &format!(
                                "preview delivery: message {} held: composer_too_small",
                                message.message_id
                            ),
                        ),
                        1,
                        "one diagnostic per continuous hold"
                    );
                    resize(host, 27, SCREEN);
                    let program = [
                        crate::runtime::preview::minimal_preview_line(&message).as_bytes(),
                        b"~",
                    ]
                    .concat();
                    host.pty.expect_program(program.clone());
                    let reply = match preview(host, &message) {
                        Some(reply) => submitted(reply),
                        None => finish(host, true),
                    };
                    assert_eq!(reply.status, SubmissionStatus::Accepted);
                    assert_eq!(
                        host.pty.written, program,
                        "the grow delivers the minimal rung"
                    );
                });
            }

            #[test]
            fn an_unmatched_screen_below_the_minimum_holds_a_preview_without_stalling() {
                with_geometry_host(tall_minimum(), |host| {
                    host.show(UNRELATED.to_vec());
                    let message = message(host, "held behind a short unmatched pane");
                    for _ in 0..3 {
                        let _ = held(host, &message);
                        host.clock.advance(STALL_BOUND);
                    }
                    assert_eq!(preview_stalls(host, message.message_id), 0);
                });
            }

            #[test]
            fn a_draft_below_the_minimum_starts_its_stall_wait_only_after_a_grow() {
                with_geometry_host(tall_minimum(), |host| {
                    host.show(draft());
                    let message = message(host, "held behind a draft");
                    hold_past_the_stall_bound(host, &message, "composer_busy");
                    assert_eq!(
                        preview_stalls(host, message.message_id),
                        0,
                        "a below-minimum pane suspends the wait"
                    );
                    resize(host, 30, &draft());
                    assert_eq!(held(host, &message), "composer_busy");
                    host.clock.advance(STALL_BOUND / 2);
                    assert_eq!(held(host, &message), "composer_busy");
                    assert_eq!(
                        preview_stalls(host, message.message_id),
                        0,
                        "the wait starts fresh at the grow"
                    );
                    host.clock.advance(STALL_BOUND);
                    assert_eq!(held(host, &message), "composer_busy");
                    assert_eq!(preview_stalls(host, message.message_id), 1);
                });
            }

            #[test]
            fn an_unsupported_layout_keeps_a_preview_pending_and_records_one_stall() {
                with_geometry_host(catalog(), |host| {
                    host.show(UNRELATED.to_vec());
                    let message = message(host, "held by an undescribed screen");
                    let mux = host.placement().backend;
                    let diagnostic = format!(
                        "composer message={} role=member backend=codex mux={mux} phase=admission stage=zero_bytes layout=unknown cursor=known before=unknown after=unsupported_layout framing=unknown settle_ms=1000 cause=composer_busy",
                        message.message_id
                    );
                    assert_eq!(held(host, &message), "composer_busy");
                    assert_eq!(sweep_diagnostic_count(host, &diagnostic), 0);
                    hold_past_the_stall_bound(host, &message, "composer_busy");
                    assert_eq!(
                        preview_stalls(host, message.message_id),
                        1,
                        "an unsupported layout at normal size uses the stall timer"
                    );
                    assert_eq!(sweep_diagnostic_count(host, &diagnostic), 1);
                });
            }

            #[test]
            fn a_prompt_that_fits_no_composer_queues_without_stalling_and_drains_after_a_grow() {
                with_geometry_host(narrow(), |host| {
                    let id = queued(host, host.request("prompt:too-small"), "composer_too_small");
                    hold_turns(host);
                    assert!(host.pty.offers.is_empty(), "{:?}", host.pty.offers);
                    assert_eq!(row(host, id).state, storage::InputState::Ready);
                    for _ in 0..3 {
                        housekeep(host);
                        host.clock.advance(STALL_BOUND);
                    }
                    housekeep(host);
                    host.drain();
                    assert!(stalled_payloads(host, id).is_empty(), "no head stall wait");
                    resize(host, 27, SCREEN);
                    turns_until(host, |host| {
                        matches!(
                            row(host, id).state,
                            storage::InputState::Accepted | storage::InputState::Settled
                        )
                    });
                    assert_eq!(
                        host.pty.stage_bytes(),
                        vec![LITERAL.as_bytes().to_vec(), b"~".to_vec()]
                    );
                    assert_eq!(
                        row(host, id).defer_reason.as_deref(),
                        Some("composer_too_small")
                    );
                });
            }

            #[test]
            fn a_prompt_in_an_unsupported_layout_queues_as_composer_busy() {
                with_geometry_host(catalog(), |host| {
                    host.show(UNRELATED.to_vec());
                    let id = queued(host, host.request("prompt:unselectable"), "composer_busy");
                    hold_turns(host);
                    assert!(host.pty.offers.is_empty(), "{:?}", host.pty.offers);
                    assert_eq!(row(host, id).state, storage::InputState::Ready);
                });
            }
        }

        mod composer_busy {
            use crate::broker::runtime::DeliveryMethod;
            use crate::runtime::input::tests::ordinary_prompt::deferred_queue::queued;
            use crate::runtime::input::tests::ordinary_prompt::deferred_queue::row;
            use crate::runtime::input::tests::ordinary_prompt::deferred_queue::turns_until;
            use crate::runtime::input::tests::ordinary_prompt::*;

            const DRAFT: &[u8] = b"\x1b[2J\x1b[23;1HSynthetic draft\r\nDraft end";

            /// The prompt-plan catalog, whose composer the draft screen leaves unverified.
            pub(super) fn busy_catalog() -> ProfileCatalog {
                prompt_plan_catalog(&catalog_definition())
            }

            /// The permission-form catalog with the prompt-plan composer.
            fn permission_busy_catalog() -> ProfileCatalog {
                let mut definition =
                    crate::coding_agent::catalog::test_support::inspection_fixture_definition();
                let composer = catalog_definition();
                definition["codex"]["screens"]["synthetic-prompt-plan"] =
                    composer["codex"]["screens"]["synthetic-prompt-plan"].clone();
                let empty = composer["codex"]["profile"]["rules"][0].clone();
                definition["codex"]["profile"]["rules"]
                    .as_array_mut()
                    .unwrap()
                    .extend([
                        empty,
                        crate::coding_agent::catalog::test_support::synthetic_text_rule(),
                    ]);
                definition["codex"]["profile"]["capabilities"]["composer"] =
                    composer["codex"]["profile"]["capabilities"]["composer"].clone();
                prompt_plan_catalog(&definition)
            }

            fn busy(host: &mut Host) {
                host.show(DRAFT.to_vec());
                assert!(matches!(
                    host.controller.health(&host.writer).eligibility,
                    InputEligibility::Hold(_)
                ));
            }

            /// Drives a fixed number of runner turns, enough for a misbehaving queue to write.
            pub(super) fn hold_turns(host: &mut Host) {
                for _ in 0..40 {
                    host.drain();
                    host.advance();
                }
            }

            /// A host whose deadline only bounds a hang, so suite load cannot fail a delivery.
            pub(super) fn with_busy_host(
                catalog: ProfileCatalog,
                expected_program: Vec<u8>,
                body: impl FnOnce(&mut Host),
            ) {
                with_profile_host_until(
                    catalog,
                    expected_program,
                    HostProfile::metadata(),
                    Instant::now() + Duration::from_secs(60),
                    body,
                );
            }

            fn delivered(host: &Host, input_id: i64) -> bool {
                matches!(
                    row(host, input_id).state,
                    storage::InputState::Accepted | storage::InputState::Settled
                )
            }

            #[test]
            fn composer_busy_queues_with_zero_bytes_and_drains_by_profile_when_the_composer_empties()
             {
                with_busy_host(busy_catalog(), encoded(), |host| {
                    host.show(DRAFT.to_vec());
                    assert!(matches!(
                        host.controller.health(&host.writer).eligibility,
                        InputEligibility::Hold(GateReason::Unknown)
                    ));
                    busy_then_profile(host);
                });
            }

            #[test]
            fn composer_busy_selection_requeues_with_zero_bytes_when_the_screen_blocks_before_the_first_write()
             {
                type Case = (fn() -> ProfileCatalog, fn(&mut Host), &'static str);
                let cases: [Case; 2] = [
                    (
                        crate::runtime::input::tests::ordinary_prompt::staged_delivery::permission_catalog,
                        crate::runtime::input::tests::ordinary_prompt::deferred_queue::form,
                        "interaction_open",
                    ),
                    (
                        busy_catalog,
                        |host| host.show(DRAFT.to_vec()),
                        "composer_busy",
                    ),
                ];
                for (catalog, block, reason) in cases {
                    with_busy_host(catalog(), encoded(), |host| {
                        let key = "prompt:blocked-after-selection";
                        let request = host.request(key);
                        assert!(
                            host.handle(request).unwrap().is_none(),
                            "{reason}: an eligible composer selects its method immediately"
                        );
                        block(host);
                        hold_turns(host);
                        assert!(
                            host.pty.offers.is_empty(),
                            "{reason}: no byte, Escape included: {:?}",
                            host.pty.offers
                        );
                        let requeued =
                            storage::find_input(&host.fixture.conn, host.fixture.run.run_id, key)
                                .unwrap()
                                .unwrap_or_else(|| panic!("{reason}: a durable requeued receipt"));
                        assert_eq!(requeued.state, storage::InputState::Ready, "{reason}");
                        assert_eq!(requeued.defer_reason.as_deref(), Some(reason));
                        assert_eq!(requeued.delivery_method, None, "{reason}");
                        host.show(SCREEN.to_vec());
                        turns_until(host, |host| delivered(host, requeued.input_id));
                        assert_eq!(host.pty.program, vec![encoded()], "{reason}");
                    });
                }
            }

            #[test]
            fn composer_busy_does_not_hold_a_working_member_whose_composer_row_is_empty() {
                with_busy_host(catalog(), encoded(), |host| {
                    host.show(
                        b"\x1b[2J\x1b[21;1HWorking\x1b[23;1HSynthetic state\r\nState end".to_vec(),
                    );
                    let reply = settle(host, host.request("prompt:working-empty-row"));
                    assert_eq!(reply.status, SubmissionStatus::Accepted);
                    assert_eq!(
                        host.pty.stage_bytes(),
                        vec![LITERAL.as_bytes().to_vec(), b"~".to_vec()],
                        "the native CLI queues profile input behind its current turn"
                    );
                    let input = row(host, reply.input_id.unwrap());
                    assert_eq!(input.delivery_method, Some(DeliveryMethod::Profile));
                    assert_eq!(input.deferred_at, None);
                });
            }

            fn busy_then_profile(host: &mut Host) {
                let request = host.request("prompt:busy-composer");
                let id = queued(host, request, "composer_busy");
                hold_turns(host);
                assert!(
                    host.pty.offers.is_empty(),
                    "a busy composer receives no byte, Escape included: {:?}",
                    host.pty.offers
                );
                assert_eq!(row(host, id).state, storage::InputState::Ready);
                host.show(SCREEN.to_vec());
                turns_until(host, |host| delivered(host, id));
                assert_eq!(
                    host.pty.stage_bytes(),
                    vec![LITERAL.as_bytes().to_vec(), b"~".to_vec()]
                );
                let input = row(host, id);
                assert_eq!(input.delivery_method, Some(DeliveryMethod::Profile));
                assert_eq!(input.delivery_reason, None);
                assert_eq!(input.defer_reason.as_deref(), Some("composer_busy"));
            }

            #[test]
            fn composer_busy_requeues_a_started_deferred_attempt_with_zero_bytes_before_its_first_stage()
             {
                with_profile_host_until(
                    permission_busy_catalog(),
                    encoded(),
                    HostProfile::metadata(),
                    Instant::now() + Duration::from_secs(60),
                    |host| {
                        crate::runtime::input::tests::ordinary_prompt::deferred_queue::form(host);
                        let request = host.request("prompt:busy-after-start");
                        let id = queued(host, request, "interaction_open");
                        let behind =
                            queued(host, host.request("prompt:behind"), "interaction_open");
                        host.show(SCREEN.to_vec());
                        while row(host, id).state == storage::InputState::Ready {
                            assert!(
                                host.clock.now() < host.until,
                                "the deferred attempt starts on the verified empty composer"
                            );
                            host.drain();
                            host.advance();
                            host.clock.advance(Duration::from_millis(5));
                        }
                        assert_eq!(row(host, id).state, storage::InputState::InProgress);
                        assert!(host.pty.offers.is_empty());
                        host.show(DRAFT.to_vec());
                        hold_turns(host);
                        assert!(
                            host.pty.offers.is_empty(),
                            "a draft before the first stage keeps zero bytes: {:?}",
                            host.pty.offers
                        );
                        let requeued = row(host, id);
                        assert_eq!(requeued.state, storage::InputState::Ready);
                        assert_eq!(requeued.disposition, None);
                        assert_eq!(requeued.delivery_method, None);
                        assert_eq!(
                            requeued.defer_reason.as_deref(),
                            Some("interaction_open"),
                            "defer_reason keeps why the input first entered the queue"
                        );
                        assert_eq!(row(host, behind).state, storage::InputState::Ready);
                        host.show(SCREEN.to_vec());
                        turns_until(host, |host| delivered(host, id));
                        assert_eq!(
                            row(host, behind).state,
                            storage::InputState::Ready,
                            "the requeued input keeps its head position"
                        );
                        assert_eq!(
                            host.pty.offers,
                            vec![LITERAL.as_bytes().to_vec(), b"~".to_vec()]
                        );
                        assert_eq!(row(host, id).delivery_method, Some(DeliveryMethod::Profile));
                    },
                );
            }

            #[test]
            fn composer_busy_requeued_immediate_input_keeps_its_place_ahead_of_later_queued_input()
            {
                with_busy_host(busy_catalog(), encoded(), |host| {
                    let first = host.request("prompt:first");
                    assert!(
                        host.handle(first).unwrap().is_none(),
                        "the first input selects its method immediately"
                    );
                    let later = queued(host, host.request("prompt:later"), "earlier_input");
                    busy(host);
                    hold_turns(host);
                    assert!(host.pty.offers.is_empty(), "{:?}", host.pty.offers);
                    let first = storage::find_input(
                        &host.fixture.conn,
                        host.fixture.run.run_id,
                        "prompt:first",
                    )
                    .unwrap()
                    .expect("the busy composer requeues the first input")
                    .input_id;
                    assert_eq!(row(host, first).state, storage::InputState::Ready);
                    host.show(SCREEN.to_vec());
                    turns_until(host, |host| {
                        if delivered(host, later) {
                            assert!(
                                delivered(host, first),
                                "the requeued first input drains before the later one"
                            );
                        }
                        delivered(host, first) && delivered(host, later)
                    });
                });
            }
        }

        mod sql {
            use crate::db::with_database_budget;
            use crate::runtime::input::tests::ordinary_prompt::*;
            use crate::time::Deadline;
            use rusqlite::Connection;
            use rusqlite::hooks::AuthAction;
            use rusqlite::hooks::AuthContext;
            use rusqlite::hooks::Authorization;
            use rusqlite::hooks::TransactionOperation;
            use std::sync::atomic::AtomicBool;
            use std::sync::atomic::AtomicUsize;
            use std::sync::atomic::Ordering;

            struct SqlObservation {
                begins: AtomicUsize,
                run_read: AtomicBool,
                delay: Option<Instant>,
                entered: AtomicBool,
                clock: Arc<TestClock>,
            }
            fn observed_sql<T>(
                conn: &mut Connection,
                state: Arc<SqlObservation>,
                body: impl FnOnce(&mut Connection) -> T,
            ) -> T {
                let authorization = state.clone();
                conn.authorizer(Some(move |context: AuthContext<'_>| {
                    match context.action {
                        AuthAction::Transaction {
                            operation: TransactionOperation::Begin,
                        } => {
                            authorization.begins.fetch_add(1, Ordering::SeqCst);
                        }
                        AuthAction::Read {
                            table_name: "member_runs",
                            ..
                        } => {
                            authorization.run_read.store(true, Ordering::SeqCst);
                        }
                        _ => {}
                    }
                    Authorization::Allow
                }))
                .unwrap();
                conn.progress_handler(
                    1,
                    Some(move || {
                        if state.run_read.load(Ordering::SeqCst)
                            && !state.entered.swap(true, Ordering::SeqCst)
                            && let Some(until) = state.delay
                        {
                            pass(until, &state.clock);
                        }
                        false
                    }),
                )
                .expect("install supplied-connection SQL progress observer");
                let result = catch_unwind(AssertUnwindSafe(|| body(conn)));
                let progress = conn.progress_handler(0, None::<fn() -> bool>);
                let authorization = conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
                match result {
                    Ok(result) => {
                        assert!(
                            progress.is_ok() && authorization.is_ok(),
                            "SQL observer cleanup failed: progress={progress:?}; authorizer={authorization:?}"
                        );
                        result
                    }
                    Err(primary) => resume_unwind(primary),
                }
            }
            fn sql_state(delay: Option<Instant>, clock: &Arc<TestClock>) -> Arc<SqlObservation> {
                Arc::new(SqlObservation {
                    begins: AtomicUsize::new(0),
                    run_read: AtomicBool::new(false),
                    delay,
                    entered: AtomicBool::new(false),
                    clock: clock.clone(),
                })
            }

            fn pass(until: Instant, clock: &TestClock) {
                clock.advance(
                    until.saturating_duration_since(clock.now()) + Duration::from_millis(1),
                );
            }
            fn timeout(conn: &Connection) -> i64 {
                conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))
                    .unwrap()
            }

            #[test]
            fn prompt_final_sql_is_nonwaiting_on_the_supplied_connection_and_fresh_drain_progresses()
             {
                with_host(|h| {
                    let id = h.arm("prompt:contended");
                    h.drain();
                    h.fixture
                        .conn
                        .busy_timeout(Duration::from_millis(600))
                        .unwrap();
                    let blocker = crate::db::connect(&format!(
                        "sqlite:///{}",
                        h.fixture.conn.path().unwrap()
                    ))
                    .unwrap();
                    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
                    let state = sql_state(None, &h.clock);
                    let until = h.until;
                    let coordinator = &mut h.coordinator;
                    let transport = &mut h.transport;
                    let pty = &mut h.pty;
                    let observation = &h.controller;
                    let started = Instant::now();
                    let pending = observed_sql(&mut h.fixture.conn, state.clone(), |conn| {
                        with_database_budget(conn, Deadline::until(until), |conn| {
                            let result = coordinator
                                .advance(conn, transport, pty, observation, until)
                                .map_err(|f| f.source)?;
                            assert!(conn.is_autocommit());
                            Ok(result)
                        })
                    })
                    .unwrap();
                    let elapsed = started.elapsed();
                    assert!(pending.is_none());
                    assert!(
                        elapsed < Duration::from_millis(200),
                        "final validation waits neither its600ms connection timeout nor the original request budget: {elapsed:?}"
                    );
                    assert!(h.pty.program.is_empty());
                    assert!(matches!(
                        storage::get_input(&h.fixture.conn, id).unwrap().state,
                        storage::InputState::InProgress
                    ));
                    assert_eq!(h.hooks.count("before"), 1);

                    h.type_human(b"human");
                    h.child_output(SCREEN);
                    let previous_seq = h.transport.snapshot().screen_seq;
                    h.drain();
                    assert_eq!(h.human.consumed.len(), 5);
                    assert_eq!(h.coordinator.manual_generation, 5);
                    assert_eq!(h.pty.manual, b"human");
                    assert!(h.transport.snapshot().screen_seq > previous_seq);
                    assert!(h.advance().is_none());
                    assert!(h.pty.program.is_empty());
                    blocker.execute_batch("ROLLBACK").unwrap();
                    assert!(
                        h.advance().is_none(),
                        "contention consumes the preceding drain"
                    );
                    let result = loop {
                        assert!(
                            h.clock.now() < h.until,
                            "the released write completes in time"
                        );
                        h.drain();
                        if let Some(reply) = h.advance() {
                            break submitted(reply);
                        }
                        h.clock.advance(Duration::from_millis(5));
                    };
                    assert!(matches!(result.status, SubmissionStatus::Accepted));
                    assert_eq!(result.input_id, Some(id));
                    assert_eq!(
                        h.pty.stage_bytes(),
                        vec![LITERAL.as_bytes().to_vec(), b"~".to_vec()]
                    );
                    assert_eq!(h.pty.program, vec![encoded()]);
                    assert!(h.hooks.count("before") >= 1);
                });
            }

            #[test]
            fn prompt_inherited_expiry_refuses_before_sql_and_after_uncontended_sql_on_the_actual_connection()
             {
                for during in [false, true] {
                    with_host(|h| {
                        let id = h.arm("prompt:sql-expiry");
                        h.drain();
                        h.fixture
                            .conn
                            .busy_timeout(Duration::from_millis(123))
                            .unwrap();
                        let outer = h.clock.now() + Duration::from_millis(50);
                        let state = sql_state(during.then_some(outer), &h.clock);
                        let clock = h.clock.clone();
                        let until = h.until;
                        let coordinator = &mut h.coordinator;
                        let transport = &mut h.transport;
                        let observation = &h.controller;
                        let result = observed_sql(&mut h.fixture.conn, state.clone(), |conn| {
                            with_database_budget(conn, Deadline::until(outer), |conn| {
                                if !during {
                                    pass(outer, &clock);
                                }
                                match coordinator.acquire_write_guard(
                                    conn,
                                    transport,
                                    observation,
                                    until,
                                ) {
                                    Err(cause) => Err(cause),
                                    Ok(Some(guard)) => {
                                        drop(guard);
                                        Ok(true)
                                    }
                                    Ok(None) => Ok(false),
                                }
                            })
                        });
                        assert!(matches!(result, Err(CafleetError::DeadlineExceeded)));
                        assert_eq!(
                            state.entered.load(Ordering::SeqCst),
                            during,
                            "actual member-run SQL entry is control-separated"
                        );
                        assert!(h.pty.offers.is_empty());
                        assert!(matches!(
                            storage::get_input(&h.fixture.conn, id).unwrap().state,
                            storage::InputState::InProgress
                        ));
                    });
                }
            }

            #[test]
            fn prompt_guard_keeps_the_earliest_inherited_expiration_after_sql_scope_restoration() {
                with_host(|h| {
                    let id = h.arm("prompt:guard-sql-bound");
                    h.drain();
                    let before = storage::get_input(&h.fixture.conn, id).unwrap();
                    h.fixture
                        .conn
                        .busy_timeout(Duration::from_millis(321))
                        .unwrap();
                    let outer = h.clock.now() + Duration::from_millis(80);
                    let until = h.until;
                    let coordinator = &mut h.coordinator;
                    let transport = &mut h.transport;
                    let observation = &h.controller;
                    let mut guard =
                        with_database_budget(&mut h.fixture.conn, Deadline::until(outer), |conn| {
                            coordinator
                                .acquire_write_guard(conn, transport, observation, until)?
                                .ok_or_else(|| {
                                    CafleetError::App(
                                        "healthy Armed operation yields a real guard".into(),
                                    )
                                })
                        })
                        .unwrap();
                    assert_eq!(timeout(&h.fixture.conn), 321);
                    pass(outer, &h.clock);
                    assert!(h.clock.now() < until);
                    let result =
                        h.transport
                            .write_programmatic(&mut h.pty, &encoded(), &mut guard, until);
                    assert!(matches!(result, Err(CafleetError::DeadlineExceeded)));
                    assert!(h.pty.offers.is_empty());
                    drop(guard);
                    let point = h
                        .coordinator
                        .retained_checkpoint(AttemptKey::Receipt(id))
                        .unwrap();
                    assert!(matches!(point.stage, SubmissionStage::ZeroBytes));
                    assert_eq!(point.written_bytes, 0);
                    assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), before);
                    assert!(h.fixture.conn.is_autocommit());
                    assert_eq!(timeout(&h.fixture.conn), 321);
                });
            }
        }

        pub(in crate::runtime::input) mod support {
            use crate::runtime::input::tests::ordinary_prompt::*;
            use crate::runtime::writer::test_support::WriterFixture;
            pub(in crate::runtime::input) use crate::runtime::writer::test_support::YieldingClock;
            pub(in crate::runtime::input) use crate::time::Clock;
            pub(in crate::runtime::input) use crate::time::test_support::TestClock;
            use std::sync::Mutex;

            /// Yields until the writer has persisted every accepted event or reported a failure,
            /// within a real-time bound, so a drain observes a settled sink.
            pub(in crate::runtime::input) fn await_writer(writer: &EventWriter) {
                let until = Instant::now() + Duration::from_secs(10);
                loop {
                    let status = writer.status();
                    if status.pending_count == 0 || status.diagnostic.is_some() {
                        return;
                    }
                    assert!(
                        Instant::now() < until,
                        "the event writer settles: {status:?}"
                    );
                    std::thread::yield_now();
                }
            }

            pub(super) const LITERAL: &str = "ordinary fixture λ";
            pub(super) const SCREEN: &[u8] = b"\x1b[2J\x1b[23;1HSynthetic state\r\nState end";
            pub(super) use crate::coding_agent::catalog::test_support::VERSION;
            use crate::runtime::transport::test_support::{FakeDisplay, FakeInput};

            pub(in crate::runtime::input) fn offers(values: &[&[u8]]) -> Vec<Vec<u8>> {
                values.iter().map(|value| value.to_vec()).collect()
            }

            /// Input services whose token source refuses use, naming `purpose` in the panic.
            pub(in crate::runtime::input) fn services(
                catalog: ProfileCatalog,
                hooks: Arc<dyn InputHooks>,
                stage_settle: Duration,
                purpose: &'static str,
                clock: &Arc<TestClock>,
            ) -> InputServices {
                InputServices {
                    catalog,
                    token_source: Box::new(PanicTokens(purpose)),
                    clock: clock.clone(),
                    hooks,
                    stage_settle_override: Some(stage_settle),
                }
            }

            pub(in crate::runtime::input) fn catalog_definition() -> serde_json::Value {
                use crate::coding_agent::catalog::test_support::{FIXTURE, VERSION, fixture_at};
                let mut value = crate::coding_agent::catalog::test_support::synthetic_definitions();
                value["codex"]["screens"]["synthetic-prompt-plan"] = fixture_at(VERSION);
                let rule = &mut value["codex"]["profile"]["rules"][0];
                rule["id"] = serde_json::json!("synthetic-composer-empty");
                rule["observation"] = serde_json::json!("composer_empty");
                rule["region"]["start_pattern"] = serde_json::json!("^Synthetic state$");
                rule["region"]["end_pattern"] = serde_json::json!("^State end$");
                rule["matchers"] = serde_json::json!([{"id":"state","scope":"line","pattern":"^Synthetic state$"}]);
                rule["extract"] = serde_json::json!({"operation":null,"choices":[]});
                rule["verified_noninteraction"] = serde_json::json!(true);
                value["codex"]["profile"]["capabilities"] = serde_json::json!({
                    "detection":null,"answers":[],"composer":{
                        "rule_ids":["synthetic-composer-empty"],"fixture_ids":[FIXTURE],
                        "submission":{"prompt":{"literal_framing":"plain","plain_literal_limit":null,"prefix_hex":"","submit_hex":"7e","fixture_ids":["synthetic-prompt-plan"]},"exec":{"literal_framing":"plain","plain_literal_limit":null,"prefix_hex":"2120","submit_hex":"0d","fixture_ids":["synthetic-prompt-plan"]}}
                    }
                });
                crate::coding_agent::catalog::test_support::add_synthetic_composer_text(
                    &mut value, "codex",
                );
                value
            }

            pub(super) fn catalog() -> ProfileCatalog {
                prompt_plan_catalog(&catalog_definition())
            }

            /// A catalog built on [`catalog_definition`]'s composer, whose exec submission is a
            /// placeholder: only the prompt operation keeps an executable plan.
            pub(in crate::runtime::input) fn prompt_plan_catalog(
                definition: &serde_json::Value,
            ) -> ProfileCatalog {
                crate::coding_agent::catalog::test_support::load(definition)
                    .unwrap()
                    .without_submission(
                        crate::coding_agent::CodingAgent::Codex,
                        crate::coding_agent::ComposerOperation::Exec,
                    )
            }

            pub(super) fn encoded() -> Vec<u8> {
                let mut bytes = LITERAL.as_bytes().to_vec();
                bytes.push(b'~');
                bytes
            }

            /// Submits `request`, then drives drained turns until its first reply.
            pub(in crate::runtime::input) fn settle(
                host: &mut Host,
                request: InputControlRequest,
            ) -> SubmissionResult {
                if let Some(reply) = host.handle(request).unwrap() {
                    return submitted(reply);
                }
                loop {
                    assert!(
                        host.clock.now() < host.until,
                        "the submission replies in time"
                    );
                    host.drain();
                    if let Some(reply) = host.advance() {
                        return submitted(reply);
                    }
                    host.clock.advance(Duration::from_millis(5));
                }
            }

            pub(in crate::runtime::input) fn delivery_selection(
                host: &Host,
                input_id: i64,
            ) -> (Option<String>, Option<String>) {
                host.fixture
                    .conn
                    .query_row(
                        "SELECT delivery_method,delivery_reason FROM member_input_operations WHERE input_id=?1",
                        [input_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .unwrap()
            }

            pub(in crate::runtime::input) struct HostProfile<'a> {
                pub(crate) backend: crate::coding_agent::CodingAgent,
                pub(crate) native_version: Option<&'a str>,
                pub(crate) size: TerminalSize,
                pub(crate) screen: Vec<u8>,
                pub(crate) stage_settle: Duration,
                /// How far the host clock starts ahead of real time; zero for a test whose
                /// storage contention must expire on the real-time database budget.
                pub(crate) clock_lead: Duration,
            }
            pub(in crate::runtime::input) const TEST_STAGE_SETTLE: Duration =
                Duration::from_millis(50);
            impl HostProfile<'_> {
                pub(crate) fn metadata() -> Self {
                    Self {
                        backend: crate::coding_agent::CodingAgent::Codex,
                        native_version: Some(VERSION),
                        size: TerminalSize { rows: 24, cols: 80 },
                        screen: SCREEN.to_vec(),
                        stage_settle: TEST_STAGE_SETTLE,
                        clock_lead: crate::runtime::test_support::VIRTUAL_LEAD,
                    }
                }
            }

            pub(in crate::runtime::input) struct PanicTokens(pub(crate) &'static str);
            impl RequestTokenSource for PanicTokens {
                fn fill(&mut self, _: &mut [u8; 32]) -> Result<()> {
                    panic!("{} creates no request token", self.0)
                }
            }

            #[derive(Clone, Debug)]
            pub(in crate::runtime::input) struct Point {
                pub(crate) boundary: &'static str,
                pub(crate) id: Option<AttemptKey>,
                pub(crate) count: u64,
                pub(crate) seq: u64,
            }

            pub(in crate::runtime::input) struct Hooks {
                pub(crate) points: Mutex<Vec<Point>>,
                pub(crate) until: Instant,
            }
            impl Hooks {
                pub(crate) fn count(&self, boundary: &str) -> usize {
                    self.points
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|p| p.boundary == boundary)
                        .count()
                }
                pub(crate) fn attempt(&self) -> AttemptKey {
                    self.points
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|p| p.boundary == "reserved")
                        .expect("real Reserved checkpoint")
                        .id
                        .expect("a reserved checkpoint names its attempt")
                }
                pub(crate) fn input_id(&self) -> i64 {
                    self.attempt().receipt_id()
                }
                pub(crate) fn reserved_attempts(&self) -> Vec<AttemptKey> {
                    self.points
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|p| p.boundary == "reserved")
                        .map(|p| p.id.expect("a reserved checkpoint names its attempt"))
                        .collect()
                }
            }
            impl InputHooks for Hooks {
                fn checkpoint(
                    &self,
                    boundary: InputBoundary,
                    state: &InputCheckpoint,
                    deadline: Instant,
                ) -> Result<()> {
                    assert!(deadline <= self.until);
                    let boundary = match boundary {
                        InputBoundary::Reserved => "reserved",
                        InputBoundary::BeforeWrite => "before",
                        InputBoundary::AfterWrite => "after",
                        InputBoundary::TerminalState => "terminal",
                    };
                    self.points.lock().unwrap().push(Point {
                        boundary,
                        id: Some(state.attempt),
                        count: state.written_bytes,
                        seq: state.output_seq,
                    });
                    Ok(())
                }
            }

            /// `program` holds each completed programmatic input; `stages` holds every
            /// separately offered programmatic stage with its offer time, so settle intervals
            /// between a literal and its submit key are observable.
            pub(in crate::runtime::input) struct Pty {
                pub(crate) child: FakeInput,
                pub(crate) offers: Vec<Vec<u8>>,
                pub(crate) written: Vec<u8>,
                pub(crate) program: Vec<Vec<u8>>,
                pub(crate) stages: Vec<(Instant, Vec<u8>)>,
                pub(crate) manual: Vec<u8>,
                pub(crate) short: Option<usize>,
                pub(crate) fail_next: Option<io::ErrorKind>,
                pub(crate) failure: Option<io::ErrorKind>,
                expected_program: Vec<u8>,
                program_offset: usize,
                database_url: String,
                hooks: Arc<Hooks>,
                clock: Arc<TestClock>,
                /// How the child paints typed input into its composer, as a native composer shows
                /// its unsubmitted literal before the submit key.
                painter: Option<crate::coding_agent::catalog::test_support::ComposerPainter>,
                typed: Vec<u8>,
            }
            impl Pty {
                /// The child empties its composer: the partly written program is abandoned and
                /// the next programmatic write starts a fresh one.
                pub(crate) fn clear_composer(&mut self) {
                    self.program_offset = 0;
                    self.typed.clear();
                }
                /// The child redrew its empty composer after a submit key inside a longer program.
                fn clear_typed(&mut self) {
                    self.typed.clear();
                }
                /// Echoes accepted programmatic bytes; the program's completing stage is its
                /// submit key, which empties the composer.
                fn echo_program(&mut self, bytes: &[u8], starts_program: bool, completed: bool) {
                    if self.painter.is_none() {
                        return;
                    }
                    if starts_program || completed {
                        self.typed.clear();
                    }
                    if completed {
                        return;
                    }
                    self.typed.extend_from_slice(bytes);
                    self.paint_composer();
                }
                /// Echoes typed characters that land in a composer already holding a literal;
                /// escape sequences such as pointer reports paint nothing.
                fn echo_manual(&mut self, bytes: &[u8]) {
                    if self.painter.is_none()
                        || self.typed.is_empty()
                        || bytes.first() == Some(&0x1b)
                    {
                        return;
                    }
                    self.typed.extend(
                        bytes
                            .iter()
                            .copied()
                            .filter(|byte| !byte.is_ascii_control()),
                    );
                    self.paint_composer();
                }
                fn paint_composer(&mut self) {
                    let mut shown = self.typed.clone();
                    for marker in [b"\x1b[200~".as_slice(), b"\x1b[201~"] {
                        while let Some(at) = shown
                            .windows(marker.len())
                            .position(|window| window == marker)
                        {
                            shown.drain(at..at + marker.len());
                        }
                    }
                    let shown = shown.strip_prefix(b"\x1b").unwrap_or(&shown);
                    let painter = self.painter.as_ref().expect("an echoing child paints");
                    let echo = painter(&String::from_utf8_lossy(shown));
                    queue(&mut self.child, &echo);
                }
                pub(crate) fn expect_program(&mut self, bytes: Vec<u8>) {
                    assert_eq!(self.program_offset, 0, "no partially written program");
                    self.expected_program = bytes;
                }
                pub(crate) fn stage_bytes(&self) -> Vec<Vec<u8>> {
                    self.stages.iter().map(|(_, bytes)| bytes.clone()).collect()
                }
                pub(crate) fn stage_gaps(&self) -> Vec<Duration> {
                    self.stages
                        .windows(2)
                        .map(|pair| pair[1].0.duration_since(pair[0].0))
                        .collect()
                }
            }
            impl ByteInput for Pty {
                fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                    self.child.try_read(bytes)
                }
            }
            impl PtyIo for Pty {
                fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                    assert!(!bytes.is_empty());
                    self.offers.push(bytes.to_vec());
                    if let Some(kind) = self.fail_next.take() {
                        return Err(io::Error::new(kind, "injected one-shot PTY write failure"));
                    }
                    if let Some(kind) = self.failure {
                        return Err(io::Error::new(kind, "injected PTY write failure"));
                    }
                    let belongs_to_program =
                        self.expected_program[self.program_offset..].starts_with(bytes);
                    if belongs_to_program || bytes == b"\x1b[201~" {
                        let conn = crate::db::connect(&self.database_url).unwrap();
                        assert!(
                            self.hooks.reserved_attempts().into_iter().any(|attempt| {
                                attempt.receipt().is_none_or(|id| {
                                    storage::get_input(&conn, id).unwrap().state
                                        == storage::InputState::InProgress
                                })
                            }),
                            "a programmatic stage writes only for an in-progress reservation"
                        );
                        assert!(self.hooks.count("before") > 0);
                        let starts_program = belongs_to_program && self.program_offset == 0;
                        self.stages.push((self.clock.now(), bytes.to_vec()));
                        let accepted = self.short.unwrap_or(bytes.len()).min(bytes.len());
                        self.written.extend_from_slice(&bytes[..accepted]);
                        if belongs_to_program {
                            self.program_offset += accepted;
                        }
                        let completed = belongs_to_program
                            && self.program_offset == self.expected_program.len();
                        if completed {
                            self.program.push(self.expected_program.clone());
                            self.program_offset = 0;
                        }
                        self.echo_program(&bytes[..accepted], starts_program, completed);
                        Ok(accepted)
                    } else {
                        self.manual.extend_from_slice(bytes);
                        self.written.extend_from_slice(bytes);
                        self.echo_manual(bytes);
                        Ok(bytes.len())
                    }
                }
                fn resize(&mut self, _: TerminalSize) -> Result<()> {
                    Ok(())
                }
                fn close(&mut self) -> Result<()> {
                    Ok(())
                }
            }
            fn queue(input: &mut FakeInput, bytes: &[u8]) {
                assert!(
                    !bytes.is_empty(),
                    "an empty chunk would read as end of file"
                );
                input.chunks.push_back(bytes.to_vec());
            }

            pub(in crate::runtime::input) struct RunSelection<'a> {
                pub(crate) backend: crate::coding_agent::CodingAgent,
                pub(crate) native_version: Option<&'a str>,
            }

            struct InputFixtureWriterHooks;

            impl crate::runtime::writer::WriterHooks for InputFixtureWriterHooks {
                fn before(
                    &self,
                    _: crate::runtime::writer::WriterBoundary,
                    _: &crate::runtime::writer::StepBound,
                ) -> Result<()> {
                    Ok(())
                }
            }

            /// A run owned by this process as its runner, with a started writer, observation
            /// controller and transport on one virtual clock; this process stands in as the
            /// recorded native child.
            pub(in crate::runtime::input) struct RunnerFixture {
                pub(crate) fixture: Fixture,
                pub(crate) artifacts: RunArtifacts,
                pub(crate) lock: Arc<RunLock>,
                pub(crate) writer: EventWriter,
                pub(crate) controller: ObservationController,
                pub(crate) transport: Transport,
                pub(crate) clock: Arc<TestClock>,
                pub(crate) until: Instant,
            }

            impl RunnerFixture {
                pub(in crate::runtime::input) fn new(
                    catalog: &ProfileCatalog,
                    selection: Option<RunSelection>,
                    size: TerminalSize,
                    limits: TransportLimits,
                    until: Instant,
                    clock_lead: Duration,
                ) -> Self {
                    let mut writer_fixture = WriterFixture::new();
                    let fixture = &mut writer_fixture.fixture;
                    if let Some(selection) = selection {
                        let selected = catalog.capabilities(selection.backend);
                        let coverage = selected.detection;
                        fixture.conn.execute("UPDATE member_runs SET backend=?1,native_version=?2,coverage=?3 WHERE run_id=?4",rusqlite::params![selection.backend.name(),selection.native_version,coverage.as_str(),fixture.run.run_id]).unwrap();
                        fixture
                            .conn
                            .execute(
                                "UPDATE member_placements SET coding_agent=?1 WHERE member_id=?2",
                                rusqlite::params![selection.backend.name(), fixture.run.member_id],
                            )
                            .unwrap();
                    }
                    fixture.run = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
                    let budget = until.saturating_duration_since(Instant::now());
                    let clock = Arc::new(TestClock::starting_at(Instant::now() + clock_lead));
                    let until = clock.now() + budget;
                    let mut controller = ObservationController::new(&fixture.run, catalog).unwrap();
                    let mut writer = EventWriter::start_with_hooks(
                        format!("sqlite:///{}", writer_fixture.fixture.conn.path().unwrap()),
                        writer_fixture.fixture.run.clone(),
                        writer_fixture.lock.clone(),
                        Arc::new(YieldingClock(clock.clone())),
                        Arc::new(InputFixtureWriterHooks),
                        crate::runtime::diagnostics::RunnerDiagnostics::default(),
                    )
                    .unwrap();
                    writer.set_deadline(until);
                    let WriterFixture {
                        mut fixture,
                        artifacts,
                        lock,
                    } = writer_fixture;
                    let identity = ProcessIdentity::current().unwrap();
                    fixture.conn.execute("UPDATE member_runs SET status='running',child_pid=?1,child_start_identity=?2,started_at=?3 WHERE run_id=?4",rusqlite::params![identity.pid,identity.start_identity,clock.wall_stamp(),fixture.run.run_id]).unwrap();
                    fixture.run = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
                    assert_eq!(fixture.run.status, storage::RunStatus::Running);
                    let transport = Transport::new(size, limits, clock.clone()).unwrap();
                    controller
                        .started(&fixture.run, &transport.snapshot(), &writer, clock.as_ref())
                        .unwrap();
                    Self {
                        fixture,
                        artifacts,
                        lock,
                        writer,
                        controller,
                        transport,
                        clock,
                        until,
                    }
                }

                pub(crate) fn finish(&mut self) {
                    finish_writer(&mut self.writer, self.until);
                }
            }

            fn finish_writer(writer: &mut EventWriter, until: Instant) {
                let counts = writer.finish(until);
                let status = writer.status();
                assert_eq!(counts, (0, 0), "writer cleanup: {status:?}");
                assert!(
                    status.diagnostic.is_none(),
                    "writer finish confirms join or reports degradation: {status:?}"
                );
            }

            pub(in crate::runtime::input) struct Host {
                pub(crate) fixture: Fixture,
                _artifacts: RunArtifacts,
                pub(crate) coordinator: InputCoordinator,
                pub(crate) writer: EventWriter,
                pub(crate) controller: ObservationController,
                pub(crate) transport: Transport,
                pub(crate) human: FakeInput,
                pub(crate) pty: Pty,
                pub(crate) output: FakeDisplay,
                pub(crate) hooks: Arc<Hooks>,
                pub(crate) until: Instant,
                pub(crate) stage_settle: Duration,
                pub(crate) confirm_submissions: bool,
                confirmation_frame: Vec<u8>,
                /// The empty-composer screen the host started on.
                idle_frame: Vec<u8>,
                confirmation_programs: std::collections::VecDeque<Vec<u8>>,
                confirmed_bytes: usize,
                expires: u64,
                pub(crate) clock: Arc<TestClock>,
                tracks_real_time: bool,
            }

            impl Host {
                /// Queues `bytes` as one read of native child output.
                pub(crate) fn child_output(&mut self, bytes: impl AsRef<[u8]>) {
                    queue(&mut self.pty.child, bytes.as_ref());
                }
                /// Queues `bytes` as one read of human terminal input.
                pub(crate) fn type_human(&mut self, bytes: impl AsRef<[u8]>) {
                    queue(&mut self.human, bytes.as_ref());
                }
                pub(in crate::runtime::input) fn pending_snapshot(
                    &self,
                ) -> (String, String, Vec<u8>, Instant, InputPhase, Option<i64>) {
                    let pending = self
                        .coordinator
                        .pending
                        .as_ref()
                        .expect("actual pending writer");
                    (
                        pending.request.operation_key.clone(),
                        pending.request.payload_digest.clone(),
                        pending.bytes.to_vec(),
                        pending.deadline,
                        pending.phase,
                        pending.receipt_id(),
                    )
                }

                pub(crate) fn new() -> Self {
                    Self::until(Instant::now() + Duration::from_secs(5))
                }
                fn until(until: Instant) -> Self {
                    Self::build(catalog, encoded(), HostProfile::metadata(), until)
                }
                fn with_catalog(
                    catalog: ProfileCatalog,
                    expected_program: Vec<u8>,
                    profile: HostProfile,
                ) -> Self {
                    Self::build(
                        || catalog,
                        expected_program,
                        profile,
                        Instant::now() + Duration::from_secs(5),
                    )
                }
                fn build(
                    catalog: impl FnOnce() -> ProfileCatalog,
                    expected_program: Vec<u8>,
                    profile: HostProfile,
                    until: Instant,
                ) -> Self {
                    assert!(
                        Instant::now() < until,
                        "original fixture construction deadline"
                    );
                    let HostProfile {
                        backend,
                        native_version,
                        size,
                        screen,
                        stage_settle,
                        clock_lead,
                    } = profile;
                    let catalog = catalog();
                    let painter = if screen == SCREEN {
                        Some(
                            crate::coding_agent::catalog::test_support::synthetic_composer_painter(
                            ),
                        )
                    } else {
                        crate::coding_agent::catalog::test_support::native_composer_painter(
                            backend, size, &screen,
                        )
                    };
                    let composer_selected =
                        catalog.capabilities(backend).composer == storage::Coverage::Tested;
                    let RunnerFixture {
                        mut fixture,
                        artifacts,
                        lock,
                        writer,
                        controller,
                        transport,
                        clock,
                        until,
                    } = RunnerFixture::new(
                        &catalog,
                        Some(RunSelection {
                            backend,
                            native_version,
                        }),
                        size,
                        TransportLimits {
                            input_bytes: 4096,
                            display_bytes: 4096,
                            bytes_per_tick: 4096,
                        },
                        until,
                        clock_lead,
                    );
                    let expires = InputExpiration::capture(until, clock.as_ref())
                        .unwrap()
                        .monotonic_ns();
                    let url = format!("sqlite:///{}", fixture.conn.path().unwrap());
                    let hooks = Arc::new(Hooks {
                        points: Mutex::new(Vec::new()),
                        until,
                    });
                    let coordinator = InputCoordinator::new(
                        &mut fixture.conn,
                        &fixture.run,
                        lock,
                        services(
                            catalog,
                            hooks.clone(),
                            stage_settle,
                            "ordinary Prompt",
                            &clock,
                        ),
                        until,
                    )
                    .unwrap();
                    let pty = Pty {
                        child: FakeInput::new(&screen, screen.len().max(1)),
                        offers: Vec::new(),
                        written: Vec::new(),
                        program: Vec::new(),
                        stages: Vec::new(),
                        manual: Vec::new(),
                        short: None,
                        fail_next: None,
                        failure: None,
                        expected_program,
                        program_offset: 0,
                        database_url: url,
                        hooks: hooks.clone(),
                        clock: clock.clone(),
                        painter,
                        typed: Vec::new(),
                    };
                    let mut host = Self {
                        fixture,
                        _artifacts: artifacts,
                        coordinator,
                        writer,
                        controller,
                        transport,
                        human: FakeInput::default(),
                        pty,
                        output: FakeDisplay::default(),
                        hooks,
                        until,
                        stage_settle,
                        confirm_submissions: true,
                        idle_frame: screen.clone(),
                        confirmation_frame: screen,
                        confirmation_programs: std::collections::VecDeque::new(),
                        confirmed_bytes: 0,
                        expires,
                        clock,
                        tracks_real_time: clock_lead.is_zero(),
                    };
                    host.drain();
                    if composer_selected {
                        assert_eq!(
                            host.controller.health(&host.writer).eligibility,
                            InputEligibility::ComposerEmpty,
                            "{backend:?} {native_version:?} at {size:?}: the host starts with an admissible editor"
                        );
                    }
                    host
                }
                pub(crate) fn request(&self, key: &str) -> InputControlRequest {
                    let run = &self.fixture.run;
                    InputControlRequest {
                        identity: ControlIdentity {
                            database_identity_json: run.database_identity_json.clone(),
                            fleet_id: run.fleet_id,
                            member_id: run.member_id,
                            director_member_id: run.director_member_id,
                            run_id: run.run_id,
                            owner_epoch: run.owner_epoch,
                            launch_nonce: run.launch_nonce.clone(),
                        },
                        expires_at_mono_ns: self.expires,
                        operation: InputControlOperation::SubmitPrompt(SubmitInput {
                            operation_key: key.into(),
                            input_kind: storage::InputKind::Prompt,
                            literal: LITERAL.into(),
                        }),
                    }
                }
                pub(crate) fn show(&mut self, bytes: Vec<u8>) {
                    self.child_output(&bytes);
                    self.drain();
                    if bytes == self.idle_frame {
                        self.pty.clear_composer();
                    }
                    if self.controller.health(&self.writer).eligibility
                        == InputEligibility::ComposerEmpty
                    {
                        self.pty.clear_composer();
                        self.confirmation_frame = bytes;
                    }
                }
                /// On a host whose clock starts at real time, moves virtual time up to real time, so
                /// a storage deadline derived from it is never already past on the real-time
                /// database budget.
                fn catch_up(&self) {
                    if !self.tracks_real_time {
                        return;
                    }
                    let origin = self.clock.now() - self.clock.elapsed();
                    let real = Instant::now().saturating_duration_since(origin);
                    if real > self.clock.elapsed() {
                        self.clock.set_elapsed(real);
                    }
                }
                pub(crate) fn drain(&mut self) {
                    loop {
                        self.catch_up();
                        assert!(
                            self.clock.now() < self.until,
                            "actual fixture becomes healthy and quiescent within its original deadline"
                        );
                        await_writer(&self.writer);
                        self.controller
                            .poll(
                                &self.transport.snapshot(),
                                &self.writer,
                                self.clock.as_ref(),
                            )
                            .unwrap();
                        let result = self
                            .coordinator
                            .progress_with_manual(&mut self.transport, |transport| {
                                transport.quiesce_for_input(
                                    &mut self.human,
                                    &mut self.pty,
                                    &mut self.output,
                                    &mut self
                                        .controller
                                        .observer(&self.writer, self.clock.as_ref()),
                                    self.until,
                                )
                            })
                            .unwrap();
                        if matches!(result, InputDrain::Quiescent) {
                            return;
                        }
                        self.clock.sleep(Duration::from_millis(1));
                    }
                }
                pub(crate) fn advance(&mut self) -> Option<InputControlReply> {
                    self.try_advance().unwrap()
                }
                pub(crate) fn confirm_after_programs(
                    &mut self,
                    programs: impl IntoIterator<Item = Vec<u8>>,
                ) {
                    assert!(self.confirmation_programs.is_empty());
                    self.confirmation_programs.extend(programs);
                    assert!(!self.confirmation_programs.is_empty());
                    assert!(
                        self.confirmation_programs
                            .iter()
                            .all(|program| !program.is_empty())
                    );
                    self.confirmed_bytes = self.pty.written.len();
                }
                pub(crate) fn try_advance(
                    &mut self,
                ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
                    self.catch_up();
                    let ordinary = self
                        .coordinator
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.composer().is_some());
                    let completed = self.pty.program.len();
                    let result = self.coordinator.advance(
                        &mut self.fixture.conn,
                        &mut self.transport,
                        &mut self.pty,
                        &self.controller,
                        self.until,
                    );
                    let complete_program = match self.confirmation_programs.front() {
                        Some(program) => {
                            self.pty.written.len() >= self.confirmed_bytes + program.len()
                                && self.pty.written.ends_with(program)
                        }
                        None => self.pty.program.len() > completed,
                    };
                    if ordinary && self.confirm_submissions && complete_program {
                        self.confirmation_programs.pop_front();
                        self.confirmed_bytes = self.pty.written.len();
                        self.pty.clear_typed();
                        self.child_output(self.confirmation_frame.clone());
                    }
                    result
                }
                pub(crate) fn handle(
                    &mut self,
                    request: InputControlRequest,
                ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
                    self.handle_until(request, self.until)
                }
                /// Applies the request's own expiration first, as the control service does before
                /// it hands a received request to the coordinator.
                pub(crate) fn handle_until(
                    &mut self,
                    request: InputControlRequest,
                    deadline: Instant,
                ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
                    let deadline = check_deadline(self.clock.now(), deadline)
                        .and_then(|()| {
                            crate::runtime::receive_input_expiration(
                                request.expires_at_mono_ns,
                                self.clock.now(),
                                self.clock.as_ref(),
                            )
                        })
                        .map(|received| received.min(deadline))
                        .map_err(|source| {
                            let operation_key = match &request.operation {
                                InputControlOperation::SubmitPrompt(input)
                                | InputControlOperation::SubmitExec(input) => {
                                    Some(input.operation_key.clone())
                                }
                                _ => None,
                            };
                            self.coordinator
                                .run_failure(source, None, None, operation_key)
                        })?;
                    self.coordinator.handle_received(
                        &mut self.fixture.conn,
                        request,
                        &self.controller,
                        deadline,
                    )
                }
                pub(crate) fn receipt(
                    &mut self,
                    action: crate::runtime::ReceiptAction,
                ) -> std::result::Result<InputControlReply, InputFailure> {
                    let mut request = self.request("unused-receipt-key");
                    request.operation = InputControlOperation::Receipt(action);
                    self.handle(request)
                        .map(|reply| reply.expect("receipt actions reply immediately"))
                }
                pub(crate) fn respond(
                    &mut self,
                    input: &crate::runtime::PermissionRespondInput,
                ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
                    self.respond_until(input, self.until)
                }
                pub(crate) fn respond_until(
                    &mut self,
                    input: &crate::runtime::PermissionRespondInput,
                    deadline: Instant,
                ) -> std::result::Result<Option<InputControlReply>, InputFailure> {
                    let mut request = self.request("unused-response-key");
                    request.operation = InputControlOperation::PermissionRespond(input.clone());
                    self.coordinator.handle_received(
                        &mut self.fixture.conn,
                        request,
                        &self.controller,
                        deadline,
                    )
                }
                pub(crate) fn arm(&mut self, key: &str) -> i64 {
                    let request = self.request(key);
                    assert!(self.handle(request).unwrap().is_none());
                    for _ in 0..8 {
                        self.drain();
                        assert!(self.advance().is_none());
                        assert!(self.pty.program.is_empty());
                        if self.hooks.count("before") == 1 {
                            let id = self.hooks.input_id();
                            assert!(matches!(
                                storage::get_input(&self.fixture.conn, id).unwrap().state,
                                storage::InputState::InProgress
                            ));
                            return id;
                        }
                        if self.hooks.count("reserved") == 1 {
                            assert!(self.advance().is_none());
                            assert_eq!(
                                self.hooks.count("before"),
                                0,
                                "reservation consumes its old drain proof"
                            );
                        }
                    }
                    panic!("real reservation and BeforeWrite reach Armed within finite turns");
                }
                pub(crate) fn finish(&mut self) {
                    finish_writer(&mut self.writer, self.until);
                }
                pub(crate) fn placement(&self) -> crate::broker::Placement {
                    crate::broker::get_member(
                        &self.fixture.conn,
                        self.fixture.run.member_id,
                        self.fixture.run.fleet_id,
                    )
                    .unwrap()
                    .unwrap()
                    .placement
                }
                pub(crate) fn quiesce_once(&mut self) -> InputDrain {
                    self.coordinator
                        .progress_with_manual(&mut self.transport, |transport| {
                            transport.quiesce_for_input(
                                &mut self.human,
                                &mut self.pty,
                                &mut self.output,
                                &mut self.controller.observer(&self.writer, self.clock.as_ref()),
                                self.until,
                            )
                        })
                        .unwrap()
                }
            }
            pub(in crate::runtime::input) fn with_host(body: impl FnOnce(&mut Host)) {
                with_owned_host(Host::new(), body);
            }
            pub(in crate::runtime::input) fn with_host_until(
                until: Instant,
                body: impl FnOnce(&mut Host),
            ) {
                with_owned_host(Host::until(until), body);
            }
            pub(in crate::runtime::input) fn with_catalog_host(
                catalog: ProfileCatalog,
                expected_program: Vec<u8>,
                body: impl FnOnce(&mut Host),
            ) {
                with_profile_host(catalog, expected_program, HostProfile::metadata(), body);
            }
            pub(in crate::runtime::input) fn with_profile_host(
                catalog: ProfileCatalog,
                expected_program: Vec<u8>,
                profile: HostProfile,
                body: impl FnOnce(&mut Host),
            ) {
                with_owned_host(Host::with_catalog(catalog, expected_program, profile), body);
            }
            pub(in crate::runtime::input) fn with_profile_host_until(
                catalog: ProfileCatalog,
                expected_program: Vec<u8>,
                profile: HostProfile,
                until: Instant,
                body: impl FnOnce(&mut Host),
            ) {
                with_owned_host(
                    Host::build(|| catalog, expected_program, profile, until),
                    body,
                );
            }
            fn with_owned_host(mut host: Host, body: impl FnOnce(&mut Host)) {
                let primary = catch_unwind(AssertUnwindSafe(|| body(&mut host)));
                let cleanup = catch_unwind(AssertUnwindSafe(|| host.finish()));
                if let Err(panic) = primary.and(cleanup) {
                    resume_unwind(panic);
                }
            }
        }
    }
    mod permission_inspection_contracts {
        use crate::broker::runtime::Coverage;
        use crate::broker::runtime::InteractionClass;
        use crate::broker::runtime::PermissionDecision;
        use crate::coding_agent::catalog::test_support::inspection_fixture_definition;
        use crate::coding_agent::catalog::test_support::inspection_fixture_form;
        pub(super) use crate::coding_agent::detector::test_support::native_fixture_bytes;
        use crate::runtime::PermissionInspectInput;
        use crate::runtime::PermissionInspection;
        use crate::runtime::RuntimePaths;
        use crate::runtime::input::tests::ordinary_prompt::support::Host;
        use crate::runtime::input::tests::ordinary_prompt::support::HostProfile;
        use crate::runtime::input::tests::ordinary_prompt::support::catalog_definition;
        use crate::runtime::input::tests::ordinary_prompt::support::with_profile_host;
        use crate::runtime::input::*;
        use crate::time::Clock as _;
        use rusqlite::OptionalExtension;
        use std::sync::atomic::AtomicBool;
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        struct Tokens {
            calls: Arc<AtomicUsize>,
            fail: Arc<AtomicBool>,
        }
        impl RequestTokenSource for Tokens {
            fn fill(&mut self, bytes: &mut [u8; 32]) -> Result<()> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                if self.fail.load(Ordering::SeqCst) {
                    return Err(error("owned inspection entropy failure"));
                }
                bytes.fill(u8::try_from(call).expect("bounded fixture token calls"));
                Ok(())
            }
        }

        pub(super) fn with_inspection(
            body: impl FnOnce(&mut Host, Arc<AtomicUsize>, Arc<AtomicBool>),
        ) {
            with_definition(
                inspection_fixture_definition(),
                b"unused-program~".to_vec(),
                body,
            );
        }
        pub(super) fn with_definition(
            definition: serde_json::Value,
            expected_program: Vec<u8>,
            body: impl FnOnce(&mut Host, Arc<AtomicUsize>, Arc<AtomicBool>),
        ) {
            with_definition_profile(definition, expected_program, HostProfile::metadata(), body);
        }

        pub(super) fn with_claude_inspection(
            body: impl FnOnce(&mut Host, Arc<AtomicUsize>, Arc<AtomicBool>),
        ) {
            with_claude_host("2.1.302", "claude-2.1.302-idle-composer-1", body);
        }

        pub(super) fn with_claude_host(
            native_version: &'static str,
            idle_fixture: &str,
            body: impl FnOnce(&mut Host, Arc<AtomicUsize>, Arc<AtomicBool>),
        ) {
            with_profile_host(
                ProfileCatalog::bundled().clone(),
                b"unused-program~".to_vec(),
                HostProfile {
                    backend: crate::coding_agent::CodingAgent::Claude,
                    native_version: Some(native_version),
                    size: crate::runtime::TerminalSize {
                        rows: 36,
                        cols: 120,
                    },
                    screen: native_fixture_bytes(
                        &crate::coding_agent::detector::test_support::bundled_screen(idle_fixture),
                    ),
                    ..HostProfile::metadata()
                },
                |h| with_counted_tokens(h, body),
            );
        }

        pub(super) fn with_opencode_inspection(
            body: impl FnOnce(&mut Host, Arc<AtomicUsize>, Arc<AtomicBool>),
        ) {
            use crate::runtime::input::tests::ordinary_prompt::composer_reliability::opencode_verification_screen_with_width;

            let size = crate::runtime::TerminalSize {
                rows: 36,
                cols: 120,
            };
            with_profile_host(
                ProfileCatalog::bundled().clone(),
                b"\r".to_vec(),
                HostProfile {
                    backend: crate::coding_agent::CodingAgent::Opencode,
                    native_version: Some("2.1.4"),
                    size,
                    screen: opencode_verification_screen_with_width(size.cols, &[""], 3),
                    ..HostProfile::metadata()
                },
                |h| with_counted_tokens(h, body),
            );
        }

        fn with_counted_tokens(
            h: &mut Host,
            body: impl FnOnce(&mut Host, Arc<AtomicUsize>, Arc<AtomicBool>),
        ) {
            let calls = Arc::new(AtomicUsize::new(0));
            let fail = Arc::new(AtomicBool::new(false));
            h.coordinator.services.token_source = Box::new(Tokens {
                calls: calls.clone(),
                fail: fail.clone(),
            });
            body(h, calls, fail);
        }

        fn with_definition_profile(
            mut definition: serde_json::Value,
            expected_program: Vec<u8>,
            profile: HostProfile,
            body: impl FnOnce(&mut Host, Arc<AtomicUsize>, Arc<AtomicBool>),
        ) {
            let composer = catalog_definition();
            definition["codex"]["screens"]["synthetic-prompt-plan"] =
                composer["codex"]["screens"]["synthetic-prompt-plan"].clone();
            definition["codex"]["profile"]["rules"]
                .as_array_mut()
                .unwrap()
                .extend([
                    composer["codex"]["profile"]["rules"][0].clone(),
                    crate::coding_agent::catalog::test_support::synthetic_text_rule(),
                ]);
            definition["codex"]["profile"]["capabilities"]["composer"] =
                composer["codex"]["profile"]["capabilities"]["composer"].clone();
            with_profile_host(
                crate::runtime::input::tests::ordinary_prompt::support::prompt_plan_catalog(
                    &definition,
                ),
                expected_program,
                profile,
                |h| with_counted_tokens(h, body),
            );
        }

        pub(super) fn form(h: &mut Host, operation: &str, focus: &str) {
            h.show(inspection_fixture_form(operation, focus));
        }

        pub(super) fn current_ids(h: &Host) -> Option<(i64, i64, i64, i64)> {
            h.fixture.conn.query_row(
            "SELECT e.event_id,e.interaction_id,e.message_id,i.episode_seq FROM member_runtime_events e JOIN member_interactions i ON i.interaction_id=e.interaction_id WHERE e.run_id=?1 AND e.kind='interaction_opened' AND i.closed_at IS NULL ORDER BY e.event_id DESC LIMIT 1",
            [h.fixture.run.run_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))
        ).optional().unwrap()
        }

        pub(super) fn stable_form(h: &mut Host) -> (i64, i64, i64, i64) {
            form(h, "PRIVATE_INSPECTION_OPERATION", "synthetic-only");
            settled_ids(h)
        }
        // The detail row is inside the request region but outside its fingerprint and answer focus.
        pub(super) fn stable_detailed_form(h: &mut Host, detail: &str) -> (i64, i64, i64, i64) {
            h.child_output(
            format!("\x1b[2J\x1b[18;1HSynthetic permission request\r\nOperation: PRIVATE_INSPECTION_OPERATION\r\n> Allow once\r\n  Deny once\r\nRequest form: synthetic-only\r\nDetail: {detail}\r\nSelection: ").into_bytes(),
        );
            h.drain();
            settled_ids(h)
        }
        pub(super) fn settled_ids(h: &mut Host) -> (i64, i64, i64, i64) {
            loop {
                h.drain();
                if h.controller.current_request().is_some()
                    && let Some(ids) = current_ids(h)
                {
                    return ids;
                }
                assert!(
                    h.clock.now() < h.until,
                    "stable actual request within original fixture deadline"
                );
                h.clock.advance(Duration::from_millis(2));
            }
        }

        pub(super) fn request(h: &Host, ids: (i64, i64, i64, i64)) -> InputControlRequest {
            let mut request = h.request("unused-inspection-key");
            request.operation = InputControlOperation::PermissionInspect(PermissionInspectInput {
                event_id: ids.0,
                interaction_id: ids.1,
                director_member_id: h.fixture.run.director_member_id,
            });
            request
        }

        pub(super) fn inspect_request(
            h: &mut Host,
            request: InputControlRequest,
            until: Instant,
        ) -> std::result::Result<PermissionInspection, InputFailure> {
            let InputControlOperation::PermissionInspect(input) = request.operation else {
                panic!("an inspection request carries an inspection operation")
            };
            h.coordinator
                .inspect_received(
                    &mut h.fixture.conn,
                    input,
                    (&h.controller, &mut h.transport),
                    until,
                )
                .map(|reply| {
                    let InputControlReply::Inspection(value) = reply else {
                        panic!("actual inspection typed reply")
                    };
                    *value
                })
        }
        pub(super) fn inspect(h: &mut Host, ids: (i64, i64, i64, i64)) -> PermissionInspection {
            h.drain();
            inspect_request(h, request(h, ids), h.until).unwrap()
        }

        #[test]
        fn a_run_without_a_recorded_native_version_gets_a_tested_permission_answer() {
            with_definition_profile(
                inspection_fixture_definition(),
                b"unused-program~".to_vec(),
                HostProfile {
                    native_version: None,
                    ..HostProfile::metadata()
                },
                |h, calls, _| {
                    assert_eq!(h.fixture.run.native_version, None);
                    assert_eq!(h.fixture.run.coverage, Coverage::Tested);
                    let ids = stable_form(h);
                    let value = inspect(h, ids);
                    assert_eq!(value.native_version, None);
                    assert_eq!(value.answer_capability, Coverage::Tested);
                    assert!(
                        value.capability_reason.is_none(),
                        "{:?}",
                        value.capability_reason
                    );
                    assert_eq!(
                        value.supported_decisions,
                        [PermissionDecision::Allow, PermissionDecision::Deny]
                    );
                    assert_eq!(value.request_token.as_ref().map(String::len), Some(64));
                    assert_eq!(calls.load(Ordering::SeqCst), 1);
                },
            );
        }

        #[test]
        fn events_and_permission_inspection_carry_metadata_only_evidence() {
            with_inspection(|h, _, _| {
                let ids = stable_form(h);
                let inspection = inspect(h, ids);
                let event = storage::get_event(&h.fixture.conn, ids.0).unwrap();
                for (surface, evidence) in [
                    ("event", event.event.payload_json["evidence"].clone()),
                    ("inspection", inspection.evidence.clone()),
                ] {
                    for field in ["operation", "choices", "excerpt"] {
                        assert_eq!(
                            evidence[field],
                            serde_json::Value::Null,
                            "{surface} {field}: {evidence}"
                        );
                    }
                    assert!(
                        !evidence
                            .to_string()
                            .contains("PRIVATE_INSPECTION_OPERATION"),
                        "{surface}: {evidence}"
                    );
                }
            });
        }

        #[test]
        fn current_request_binding_compares_every_field_except_output_seq() {
            with_inspection(|h, _, _| {
                let first = stable_form(h);
                inspect(h, first);
                let (current, _) = h
                    .coordinator
                    .current_request
                    .clone()
                    .expect("an inspected request is current");
                form(h, "OTHER_INSPECTION_OPERATION", "synthetic-only");
                settled_ids(h);
                let other = h
                    .controller
                    .current_request()
                    .expect("the redrawn request is observed")
                    .clone();
                assert!(other.semantic != current.observed.semantic);
                assert!(current.same_request(&current.clone()));
                let mut moved = current.clone();
                moved.observed.output_seq += 1;
                assert!(current.same_request(&moved), "output_seq stays unbound");
                type Mutation<'a> = (&'a str, Box<dyn Fn(&mut CurrentRequest) + 'a>);
                let mutations: [Mutation; 12] = [
                    (
                        "request_generation",
                        Box::new(|r| r.observed.request_generation += 1),
                    ),
                    ("interaction_id", Box::new(|r| r.interaction_id += 1)),
                    ("event_id", Box::new(|r| r.event_id += 1)),
                    ("message_id", Box::new(|r| r.message_id += 1)),
                    ("manual_generation", Box::new(|r| r.manual_generation += 1)),
                    ("episode_seq", Box::new(|r| r.observed.episode_seq += 1)),
                    (
                        "classification",
                        Box::new(|r| {
                            r.observed.classification = storage::InteractionClass::Question
                        }),
                    ),
                    (
                        "request_rule_id",
                        Box::new(|r| r.observed.request_rule_id.push('x')),
                    ),
                    (
                        "semantic",
                        Box::new(|r| r.observed.semantic = other.semantic.clone()),
                    ),
                    ("choices", Box::new(|r| r.observed.choices.push("x".into()))),
                    ("focus", Box::new(|r| r.observed.focus.push('x'))),
                    (
                        "answer_matches",
                        Box::new(|r| {
                            r.observed.answer_matches.pop();
                        }),
                    ),
                ];
                for (field, mutate) in mutations {
                    let mut changed = current.clone();
                    mutate(&mut changed);
                    assert!(!current.same_request(&changed), "{field} binds the request");
                }
            });
        }
        fn token(value: &PermissionInspection) -> String {
            let token = value
                .request_token
                .as_ref()
                .expect("current matched request token");
            assert_eq!(token.len(), 64);
            assert!(
                token
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            token.clone()
        }
        pub(super) fn input_rows(h: &Host) -> i64 {
            h.fixture
                .conn
                .query_row("SELECT COUNT(*) FROM member_input_operations", [], |r| {
                    r.get(0)
                })
                .unwrap()
        }
        #[test]
        fn permission_inspection_matches_durable_current_request_and_preserves_the_armed_writer() {
            with_inspection(|h, calls, _| {
                let input_id = h.arm("prompt:inspection-pending");
                let ids = stable_form(h);
                let pending = h.pending_snapshot();
                let row = storage::get_input(&h.fixture.conn, input_id).unwrap();
                let retained = h
                    .coordinator
                    .retained_checkpoint(AttemptKey::Receipt(input_id))
                    .unwrap();
                let before = input_rows(h);
                let hooks = h.hooks.points.lock().unwrap().len();
                let value = inspect(h, ids);
                assert_eq!(
                    (
                        value.event_id,
                        value.interaction_id,
                        value.message_id,
                        value.episode_seq
                    ),
                    ids
                );
                let run = &h.fixture.run;
                assert_eq!(
                    (
                        value.run_id,
                        value.owner_epoch,
                        value.fleet_id,
                        value.member_id,
                        value.director_member_id
                    ),
                    (
                        run.run_id,
                        run.owner_epoch,
                        run.fleet_id,
                        run.member_id,
                        run.director_member_id
                    )
                );
                assert_eq!(
                    value.classification,
                    Some(InteractionClass::PermissionRequest)
                );
                assert_eq!(value.visibility, Visibility::Visible);
                assert_eq!(value.answer_capability, Coverage::Tested);
                assert!(
                    value.answer_rule_id.is_none(),
                    "distinct Allow/Deny rules have no unique common rule"
                );
                assert_eq!(
                    value.supported_decisions,
                    vec![PermissionDecision::Allow, PermissionDecision::Deny]
                );
                assert!(value.capability_reason.is_none());
                assert_eq!(
                    value.evidence,
                    h.controller.current_evidence().unwrap().clone()
                );
                assert!(value.evidence["operation"].is_null());
                assert_eq!(
                    value
                        .missing_evidence
                        .iter()
                        .map(|missing| missing.as_str())
                        .collect::<Vec<_>>(),
                    [
                        "operation",
                        "arguments",
                        "cwd",
                        "environment",
                        "targets",
                        "effects",
                        "choice_scope"
                    ]
                );
                let first = token(&value);
                let no_drain = inspect_request(h, request(h, ids), h.until).unwrap();
                assert!(no_drain.request_token.is_none());
                assert!(no_drain.supported_decisions.is_empty());
                assert_eq!(no_drain.answer_capability, Coverage::Unknown);
                assert_eq!(token(&inspect(h, ids)), first);
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert!(pending == h.pending_snapshot());
                assert_eq!(storage::get_input(&h.fixture.conn, input_id).unwrap(), row);
                let after = h
                    .coordinator
                    .retained_checkpoint(AttemptKey::Receipt(input_id))
                    .unwrap();
                assert_eq!(
                    (after.stage, after.written_bytes, after.output_seq),
                    (retained.stage, retained.written_bytes, retained.output_seq)
                );
                assert_eq!(input_rows(h), before);
                assert_eq!(h.hooks.points.lock().unwrap().len(), hooks);
                assert!(h.pty.offers.is_empty());
                let (evidence,body,notified):(String,String,Option<String>) = h.fixture.conn.query_row("SELECT i.evidence_json,m.text,m.notified_at FROM member_interactions i JOIN messages m ON m.message_id=?1 WHERE i.interaction_id=?2",rusqlite::params![ids.2,ids.1],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
                for stored in [evidence, body] {
                    assert!(!stored.contains(&first));
                    assert!(!stored.contains("PRIVATE_INSPECTION_OPERATION"));
                }
                assert!(notified.is_none());
            });
        }

        #[test]
        fn permission_inspection_token_binds_focus_plan_set_and_intermediate_invalidations() {
            with_inspection(|h, calls, _| {
                let ids = stable_form(h);
                let original = inspect(h, ids);
                let mut previous = token(&original);
                let revision = h.controller.request_generation();
                h.child_output(b"\x1b[?25l\x1b[?25h");
                h.drain();
                let redraw = inspect(h, ids);
                assert!(redraw.output_seq > original.output_seq);
                assert_eq!(h.controller.request_generation(), revision);
                assert_eq!(token(&redraw), previous);
                h.transport
                    .resize(
                        &mut h.pty,
                        crate::runtime::TerminalSize { rows: 24, cols: 81 },
                    )
                    .unwrap();
                assert_eq!(token(&inspect(h, ids)), previous);
                h.coordinator.observe_manual(0).unwrap();
                assert_eq!(token(&inspect(h, ids)), previous);
                form(h, "PRIVATE_INSPECTION_OPERATION", "synthetic-only");
                let rebuilt = token(&inspect(h, ids));
                assert_ne!(
                    rebuilt, previous,
                    "clear/rebuild traverses incompatible observed screens"
                );
                previous = rebuilt;
                h.type_human(b"!");
                h.drain();
                assert_eq!(h.pty.manual, b"!");
                let manual = token(&inspect(h, ids));
                assert_ne!(manual, previous);
                previous = manual;
                let revision = h.controller.request_generation();
                form(h, "PRIVATE_INSPECTION_OPERATION", "missing-focus");
                assert!(h.controller.current_request().is_none());
                assert!(h.controller.request_generation() > revision);
                form(h, "PRIVATE_INSPECTION_OPERATION", "synthetic-only");
                let returned = token(&inspect(h, ids));
                assert_ne!(
                    returned, previous,
                    "A-invalid-A cannot resurrect a token without an intervening inspect"
                );
                previous = returned;
                assert_eq!(
                    current_ids(h),
                    Some(ids),
                    "invalidation precedes durable obscurity debounce"
                );
                form(h, "PRIVATE_INSPECTION_OPERATION", "synthetic-other");
                let focused = token(&inspect(h, ids));
                assert_ne!(focused, previous);
                form(h, "PRIVATE_INSPECTION_OPERATION", "synthetic-alt");
                let alternate = inspect(h, ids);
                assert_ne!(token(&alternate), focused);
                assert_eq!(
                    alternate.supported_decisions,
                    vec![PermissionDecision::Allow]
                );
                assert_eq!(
                    alternate.answer_rule_id.as_deref(),
                    Some("inspection-alternate-allow")
                );
                assert_eq!(
                    current_ids(h),
                    Some(ids),
                    "plan/focus changes are independent of semantic episode identity"
                );
                form(h, "different semantic request", "synthetic-only");
                assert!(h.controller.current_request().is_none());
                let candidate = inspect_request(h, request(h, ids), h.until).unwrap();
                assert!(candidate.request_token.is_none());
                assert!(candidate.supported_decisions.is_empty());
                form(h, "PRIVATE_INSPECTION_OPERATION", "synthetic-alt");
                assert_ne!(token(&inspect(h, ids)), token(&alternate));
                assert_eq!(calls.load(Ordering::SeqCst), 7);
                assert!(h.pty.program.is_empty());
            });
        }

        #[test]
        fn permission_inspection_refuses_stale_associations_and_expired_budget_without_effects() {
            with_inspection(|h, calls, _| {
                let ids = stable_form(h);
                let original = token(&inspect(h, ids));
                let before = input_rows(h);
                h.drain();
                assert!(inspect_request(h, request(h, ids), h.clock.now()).is_err());
                h.fixture.conn.execute("UPDATE member_interactions SET closed_at=?1,close_reason='not_visible' WHERE interaction_id=?2",rusqlite::params![crate::time::now_stamp(),ids.1]).unwrap();
                h.drain();
                assert!(inspect_request(h, request(h, ids), h.until).is_err());
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert_eq!(input_rows(h), before);
                assert!(h.pty.offers.is_empty());
                assert!(!original.is_empty());
            });
        }

        #[test]
        fn permission_inspection_entropy_failure_supplies_no_fallback_authority() {
            with_inspection(|h, calls, fail| {
                let ids = stable_form(h);
                fail.store(true, Ordering::SeqCst);
                h.drain();
                let failure = match inspect_request(h, request(h, ids), h.until) {
                    Err(e) => e,
                    Ok(_) => panic!("entropy failure is explicit"),
                };
                assert!(
                    failure
                        .source
                        .message()
                        .contains("owned inspection entropy failure")
                );
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                fail.store(false, Ordering::SeqCst);
                let value = inspect(h, ids);
                assert_eq!(token(&value), "02".repeat(32));
                assert_eq!(input_rows(h), 0);
                assert!(h.pty.offers.is_empty());
            });
        }

        #[test]
        fn permission_inspection_owner_loss_revokes_the_existing_token() {
            with_inspection(|h, calls, _| {
                let ids = stable_form(h);
                let original = token(&inspect(h, ids));
                let paths = RuntimePaths::for_run(
                    &h.fixture.run.database_identity_json,
                    h.fixture.run.run_id,
                )
                .unwrap();
                let backup = paths.owner_lock.with_extension("inspection-owned-backup");
                h.drain();
                std::fs::rename(&paths.owner_lock, &backup).unwrap();
                let lost = inspect_request(h, request(h, ids), h.until);
                std::fs::rename(&backup, &paths.owner_lock).unwrap();
                assert!(
                    lost.is_err(),
                    "actual lock inode no longer occupies its pinned path"
                );
                assert_ne!(token(&inspect(h, ids)), original);
                assert_eq!(calls.load(Ordering::SeqCst), 2);
                assert!(h.pty.offers.is_empty());
            });
        }

        #[test]
        fn permission_inspection_observation_gap_revokes_authority_before_recovery() {
            with_inspection(|h, _, _| {
                let ids = stable_form(h);
                let original = token(&inspect(h, ids));
                let generation = h.controller.request_generation();
                h.controller
                    .observer_failed(crate::runtime::ObservationFailure::Parser, h.clock.as_ref())
                    .unwrap();
                assert!(h.controller.current_request().is_none());
                assert!(h.controller.request_generation() > generation);
                let unavailable = inspect_request(h, request(h, ids), h.until);
                assert!(
                    unavailable.is_err()
                        || unavailable.is_ok_and(|value| value.request_token.is_none())
                );
                let later_ids = stable_form(h);
                assert_ne!(token(&inspect(h, later_ids)), original);
                assert!(h.pty.offers.is_empty());
            });
        }

        #[test]
        fn permission_inspection_current_authority_has_no_debug_or_serialized_representation() {
            assert_not_impl!(CurrentRequest: std::fmt::Debug, serde::Serialize);
        }
    }
    mod permission_response_contracts {
        use crate::broker::runtime::PermissionDecision;
        use crate::coding_agent::catalog::AnswerKey;
        use crate::coding_agent::catalog::test_support::inspection_fixture_definition;
        use crate::runtime::ByteInput;
        use crate::runtime::PermissionInspection;
        use crate::runtime::PermissionRespondInput;
        use crate::runtime::PermissionResponseResult;
        use crate::runtime::TerminalSize;
        use crate::runtime::input::tests::ordinary_prompt::support::Host;
        use crate::runtime::input::tests::ordinary_prompt::support::Pty;
        use crate::runtime::input::tests::permission_inspection_contracts::form;
        use crate::runtime::input::tests::permission_inspection_contracts::input_rows;
        use crate::runtime::input::tests::permission_inspection_contracts::inspect;
        use crate::runtime::input::tests::permission_inspection_contracts::inspect_request;
        use crate::runtime::input::tests::permission_inspection_contracts::native_fixture_bytes;
        use crate::runtime::input::tests::permission_inspection_contracts::request as inspection_target;
        use crate::runtime::input::tests::permission_inspection_contracts::settled_ids;
        use crate::runtime::input::tests::permission_inspection_contracts::stable_detailed_form;
        use crate::runtime::input::tests::permission_inspection_contracts::stable_form;
        use crate::runtime::input::tests::permission_inspection_contracts::with_claude_host;
        use crate::runtime::input::tests::permission_inspection_contracts::with_claude_inspection;
        use crate::runtime::input::tests::permission_inspection_contracts::with_definition;
        use crate::runtime::input::tests::permission_inspection_contracts::with_inspection;
        use crate::runtime::input::*;
        use crate::time::Clock as _;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        fn command(
            h: &Host,
            inspection: &PermissionInspection,
            decision: PermissionDecision,
        ) -> PermissionRespondInput {
            keyed_command(h, inspection, AnswerKey::Decision(decision))
        }
        fn keyed_command(
            h: &Host,
            inspection: &PermissionInspection,
            answer: AnswerKey,
        ) -> PermissionRespondInput {
            PermissionRespondInput {
                event_id: inspection.event_id,
                interaction_id: inspection.interaction_id,
                director_member_id: h.fixture.run.director_member_id,
                expected_run_id: h.fixture.run.run_id,
                expected_owner_epoch: h.fixture.run.owner_epoch,
                request_token: inspection
                    .request_token
                    .as_ref()
                    .expect("actual inspected token")
                    .clone(),
                key: answer,
            }
        }
        fn response(reply: InputControlReply) -> PermissionResponseResult {
            let InputControlReply::PermissionResponse(value) = reply else {
                panic!("typed actual permission response")
            };
            value
        }
        fn arm_stage(h: &mut Host, before: usize) -> AttemptKey {
            let offers = h.pty.offers.len();
            for _ in 0..16 {
                h.drain();
                assert!(
                    h.advance().is_none(),
                    "stage acquisition yields after its bounded hooks"
                );
                assert_eq!(
                    h.pty.offers.len(),
                    offers,
                    "fresh guard acquisition precedes its syscall"
                );
                if h.hooks.count("before") == before {
                    return h.hooks.attempt();
                }
            }
            panic!("real selected stage reaches Armed within its finite turn budget");
        }
        const UNAVAILABLE: &str = "current executable permission request unavailable";

        fn blocked_reason(h: &mut Host, ids: (i64, i64, i64, i64)) -> String {
            let target = inspection_target(h, ids);
            let inspected = inspect_request(h, target, h.until)
                .expect("a blocked request is an inspection result, not an error");
            assert_eq!(inspected.request_token, None);
            assert!(inspected.supported_decisions.is_empty());
            assert_eq!(inspected.answer_capability, storage::Coverage::Unknown);
            inspected
                .capability_reason
                .expect("a blocked request names its reason")
        }

        fn refused_reason(h: &mut Host, input: &PermissionRespondInput) -> String {
            match h.respond(input) {
                Err(failure) => failure.source.message().into_owned(),
                Ok(_) => panic!("a blocked request refuses the response"),
            }
        }

        #[test]
        fn permission_inspection_and_response_name_the_same_blocking_conjunct() {
            let mut reasons = Vec::new();
            for (case, block) in [
                (
                    "fenced input",
                    (|h: &mut Host| {
                        h.coordinator.fence(h.until).unwrap();
                    }) as fn(&mut Host),
                ),
                ("failed manual accounting", |h: &mut Host| {
                    h.coordinator.manual_generation = u64::MAX;
                    assert!(h.coordinator.observe_manual(1).is_err());
                    assert!(h.coordinator.manual_accounting_failed);
                }),
            ] {
                with_inspection(|h, calls, _| {
                    let ids = stable_form(h);
                    let inspected = inspect(h, ids);
                    let input = command(h, &inspected, PermissionDecision::Allow);
                    let minted = calls.load(Ordering::SeqCst);
                    block(h);
                    h.drain();
                    let reason = blocked_reason(h, ids);
                    assert_ne!(reason, UNAVAILABLE, "{case} names its own conjunct");
                    let refused = refused_reason(h, &input);
                    assert!(
                        refused.contains(&reason),
                        "{case}: respond reports the inspect reason {reason:?}, got {refused:?}"
                    );
                    assert_eq!(
                        calls.load(Ordering::SeqCst),
                        minted,
                        "{case}: a blocked inspection draws no request token"
                    );
                    assert_eq!(input_rows(h), 0);
                    assert!(h.pty.program.is_empty());
                    reasons.push(reason);
                });
            }
            assert_ne!(reasons[0], reasons[1], "each conjunct has its own reason");
        }

        #[test]
        fn permission_screen_seq_only_redraw_schedules_no_refresh_and_keeps_the_settled_token() {
            with_inspection(|h, _, _| {
                let ids = stable_form(h);
                let inspected = inspect(h, ids);
                let input = command(h, &inspected, PermissionDecision::Allow);
                let output_seq = h.transport.snapshot().screen_seq;
                let lock = Connection::open(h.fixture.conn.path().unwrap()).unwrap();
                lock.execute_batch("BEGIN IMMEDIATE").unwrap();
                // Every observed frame keeps identical cells with the cursor at the request end: the
                // observer runs after each control byte, so `[24;1HSelection: ` lands as one chunk.
                h.child_output(b"\x1b[?25l\x1b[0m\x1b[24;1HSelection: \x1b[?25h");
                let drained = h
                    .coordinator
                    .progress_with_manual(&mut h.transport, |transport| {
                        transport.quiesce_for_input(
                            &mut h.human,
                            &mut h.pty,
                            &mut h.output,
                            &mut h.controller.observer(&h.writer, h.clock.as_ref()),
                            h.until,
                        )
                    })
                    .unwrap();
                assert!(
                    h.transport.snapshot().screen_seq > output_seq,
                    "the redraw produced new output"
                );
                assert!(
                    matches!(drained, InputDrain::Quiescent),
                    "a screen_seq-only redraw needs no write, so it settles while the database is locked"
                );
                assert!(h.controller.current_request().is_some());
                let while_locked = inspect_request(h, inspection_target(h, ids), h.until).unwrap();
                assert_eq!(
                    while_locked.request_token, inspected.request_token,
                    "the settled request keeps its token without a database write"
                );
                lock.execute_batch("COMMIT").unwrap();
                drop(lock);
                h.drain();
                let settled = inspect(h, ids);
                assert_eq!(settled.request_token, inspected.request_token);
                assert!(
                    h.respond(&input).unwrap().is_none(),
                    "the settled request accepts its original token"
                );
                arm_stage(h, 1);
                assert_eq!(input_rows(h), 0, "an answer stores no input row");
            });
        }

        // One CSI sequence longer than the drain's per-tick child budget: it changes no cell or
        // cursor and yields only two observed frames, so the drain ends with output still arriving.
        fn neutral_output_flood(h: &mut Host) {
            let mut bytes = b"\x1b[".to_vec();
            bytes.extend(b"0;".repeat(2200));
            bytes.push(b'm');
            h.child_output(bytes);
        }

        const OUTPUT_ARRIVING: &str = "terminal output still arriving";

        // The blocked Claude Code 2.1.302 form's eleven status-dot blink writes: each moves the
        // cursor home, to the bottom row and back to the form without touching form rows.
        fn blink_writes() -> Vec<Vec<u8>> {
            (0..11)
                .map(|index| {
                    let dot = if index % 2 == 0 { "●" } else { " " };
                    format!("\x1b[H\r\x1b[9B\x1b[38;5;246m{dot}\x1b[39m\x1b[80;1H\x1b[23;2H")
                        .into_bytes()
                })
                .collect()
        }

        fn claude_blocked_form(h: &mut Host) -> (i64, i64, i64, i64) {
            h.child_output(native_fixture_bytes(
                &crate::coding_agent::detector::test_support::bundled_screen(
                    "claude-2.1.302-default-permission-1",
                ),
            ));
            settled_ids(h)
        }

        #[test]
        fn a_prompt_and_exec_during_dialog_a_queue_with_zero_bytes_and_each_drains_once() {
            const IDLE: &str = "claude-2.1.302-auto-idle-composer-1";
            const LITERAL: &str = "queued behind the auto-mode nudge";
            let fixture = |id: &str| {
                native_fixture_bytes(
                    &crate::coding_agent::detector::test_support::bundled_screen(id),
                )
            };
            for (version, form) in [
                ("2.1.309", "claude-2.1.309-read-outside-permission-1"),
                ("2.1.312", "claude-2.1.312-auto-default-nudge-1"),
            ] {
                with_claude_host(version, IDLE, |h, _, _| {
                    h.child_output(fixture(form));
                    settled_ids(h);
                    assert!(matches!(
                        h.controller.health(&h.writer).eligibility,
                        InputEligibility::Hold(_)
                    ));
                    let mut program = LITERAL.as_bytes().to_vec();
                    program.push(b'\r');
                    program.extend_from_slice(b"! ");
                    program.extend_from_slice(LITERAL.as_bytes());
                    program.push(b'\r');
                    h.pty.expect_program(program.clone());
                    h.confirm_after_programs([
                        [LITERAL.as_bytes(), b"\r"].concat(),
                        [b"! ".as_slice(), LITERAL.as_bytes(), b"\r"].concat(),
                    ]);
                    let mut prompt = h.request("prompt:dialog-a");
                    prompt.operation = InputControlOperation::SubmitPrompt(SubmitInput {
                        operation_key: "prompt:dialog-a".into(),
                        input_kind: storage::InputKind::Prompt,
                        literal: LITERAL.into(),
                    });
                    let mut exec = h.request("exec:dialog-a");
                    exec.operation = InputControlOperation::SubmitExec(SubmitInput {
                        operation_key: "exec:dialog-a".into(),
                        input_kind: storage::InputKind::Exec,
                        literal: LITERAL.into(),
                    });
                    let mut queued_ids = Vec::new();
                    for (case, request) in [("prompt", prompt), ("exec", exec)] {
                        let Some(InputControlReply::Submission(queued)) =
                            h.handle(request).unwrap()
                        else {
                            panic!("a {case} during Dialog A returns a Submission reply")
                        };
                        assert_eq!(
                            (queued.status, queued.stage),
                            (SubmissionStatus::Queued, SubmissionStage::ZeroBytes),
                            "{case}"
                        );
                        assert_eq!(
                            queued
                                .delivery
                                .as_ref()
                                .and_then(|delivery| delivery.reason.as_deref()),
                            Some("interaction_open"),
                            "{case}"
                        );
                        queued_ids
                            .push(queued.input_id.expect("queued work has a durable input ID"));
                    }
                    for _ in 0..20 {
                        h.drain();
                        h.advance();
                    }
                    assert!(
                        h.pty.offers.is_empty(),
                        "no byte, Enter included, reaches Dialog A: {:?}",
                        h.pty.offers
                    );
                    h.show(fixture(IDLE));
                    while !queued_ids.iter().all(|id| {
                        matches!(
                            storage::get_input(&h.fixture.conn, *id).unwrap().state,
                            storage::InputState::Accepted | storage::InputState::Settled
                        )
                    }) {
                        assert!(h.clock.now() < h.until, "the queued inputs drain in time");
                        h.drain();
                        h.advance();
                        h.clock.advance(Duration::from_millis(5));
                    }
                    for _ in 0..20 {
                        h.drain();
                        h.advance();
                    }
                    assert_eq!(
                        h.pty.program,
                        vec![program],
                        "each input is delivered once, in order"
                    );
                    assert!(h.pty.manual.is_empty(), "{:?}", h.pty.manual);
                    for id in queued_ids {
                        let input = storage::get_input(&h.fixture.conn, id).unwrap();
                        assert_eq!(input.state, storage::InputState::Accepted, "{id}");
                        assert_eq!(
                            input.delivery_method,
                            Some(crate::broker::runtime::DeliveryMethod::Profile)
                        );
                        assert_eq!(input.defer_reason.as_deref(), Some("interaction_open"));
                    }
                });
            }
        }

        #[test]
        fn permission_claude_blink_cursor_transit_keeps_generation_and_token_and_admits_respond() {
            let writes = blink_writes();
            with_claude_inspection(|h, _, _| {
                let ids = claude_blocked_form(h);
                let inspected = inspect(h, ids);
                assert!(inspected.request_token.is_some());
                assert_eq!(
                    inspected.supported_decisions,
                    [PermissionDecision::Allow, PermissionDecision::Deny]
                );
                let generation = h.controller.request_generation();
                for (index, write) in writes.iter().enumerate() {
                    h.child_output(&write[..]);
                    h.drain();
                    assert_eq!(
                        h.controller.request_generation(),
                        generation,
                        "blink write {index} is a cursor transit"
                    );
                    assert!(
                        h.controller.current_request().is_some(),
                        "blink write {index} ends on the restored request"
                    );
                    assert_eq!(
                        inspect(h, ids).request_token,
                        inspected.request_token,
                        "blink write {index} keeps the token"
                    );
                }
                let input = command(h, &inspected, PermissionDecision::Allow);
                assert!(
                    h.respond(&input).unwrap().is_none(),
                    "respond is admitted on the quiesced frame after every blink"
                );
            });
        }

        #[test]
        fn permission_claude_transit_that_rewrites_a_form_row_revokes_the_token() {
            let blink = &blink_writes()[0];
            let landing = b"\x1b[9B";
            let at = blink
                .windows(landing.len())
                .position(|window| window == landing)
                .expect("the blink moves down to its status row");
            let mut onto_form = blink[..at].to_vec();
            onto_form.extend(b"\x1b[21B");
            onto_form.extend(&blink[at + landing.len()..]);
            with_claude_inspection(|h, _, _| {
                let ids = claude_blocked_form(h);
                let inspected = inspect(h, ids);
                let generation = h.controller.request_generation();
                h.child_output(onto_form);
                h.drain();
                assert!(
                    h.controller.request_generation() > generation,
                    "a transit frame with a changed form row invalidates the request"
                );
                assert_ne!(inspect(h, ids).request_token, inspected.request_token);
                let input = command(h, &inspected, PermissionDecision::Allow);
                assert!(
                    h.respond(&input).is_err(),
                    "the revoked token refuses respond"
                );
                assert_eq!(input_rows(h), 0);
                assert!(h.pty.program.is_empty());
            });
        }

        #[test]
        fn permission_pending_admission_drain_refuses_respond_before_any_receipt() {
            with_inspection(|h, _, _| {
                let ids = stable_form(h);
                let inspected = inspect(h, ids);
                let input = command(h, &inspected, PermissionDecision::Allow);
                neutral_output_flood(h);
                assert!(matches!(h.quiesce_once(), InputDrain::Pending));
                let failure = h
                    .respond(&input)
                    .err()
                    .expect("a Pending admission drain refuses the response");
                assert!(
                    failure
                        .source
                        .message()
                        .contains(&format!("permission request is blocked: {OUTPUT_ARRIVING}")),
                    "{:?}",
                    failure.source.message()
                );
                assert_eq!(
                    (
                        failure.context.run_id,
                        failure.context.interaction_id,
                        failure.context.input_id
                    ),
                    (Some(h.fixture.run.run_id), Some(ids.1), None)
                );
                assert_eq!(input_rows(h), 0);
                assert!(h.pty.offers.is_empty());
                let settled = inspect(h, ids);
                assert_eq!(
                    settled.request_token, inspected.request_token,
                    "the neutral output changed no request state"
                );
                assert!(
                    h.respond(&input).unwrap().is_none(),
                    "a Quiescent admission drain admits the same response"
                );
            });
        }

        #[test]
        fn pointer_reports_revoke_permission_tokens_without_keyboard_generation_changes() {
            for pointer in [b"\x1b[<0;10;20M".as_slice(), b"\x1b[M !!"] {
                with_inspection(|host, _, _| {
                    let ids = stable_detailed_form(host, "opened");
                    let inspection = inspect(host, ids);
                    let input = command(host, &inspection, PermissionDecision::Allow);
                    let keyboard = host.transport.human_generation();
                    host.type_human(pointer);
                    host.drain();
                    assert_eq!(host.transport.human_generation(), keyboard);
                    assert_eq!(host.transport.pointer_generation(), pointer.len() as u64);
                    assert!(host.respond(&input).is_err());
                    assert_eq!(input_rows(host), 0);
                    assert!(host.pty.program.is_empty());
                });
            }
        }

        fn admitted(h: &mut Host) -> ((i64, i64, i64, i64), PermissionRespondInput, AttemptKey) {
            let ids = stable_form(h);
            let current = inspect(h, ids);
            let input = command(h, &current, PermissionDecision::Allow);
            assert!(h.respond(&input).unwrap().is_none());
            let id = arm_stage(h, 1);
            (ids, input, id)
        }
        fn first_stage(h: &mut Host, id: AttemptKey) {
            h.drain();
            assert!(h.advance().is_none());
            let point = h.coordinator.retained_checkpoint(id).unwrap();
            assert_eq!(
                (point.stage, point.written_bytes),
                (SubmissionStage::Partial, 1)
            );
            assert_eq!(h.pty.offers, vec![b"y".to_vec()]);
        }

        struct StageIo<'a> {
            inner: &'a mut Pty,
            fault: Option<io::ErrorKind>,
        }
        impl ByteInput for StageIo<'_> {
            fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.inner.try_read(bytes)
            }
        }
        impl PtyIo for StageIo<'_> {
            fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if let Some(kind) = self.fault.take() {
                    assert!(!bytes.is_empty());
                    self.inner.offers.push(bytes.to_vec());
                    return Err(kind.into());
                }
                self.inner.try_write(bytes)
            }
            fn resize(&mut self, size: TerminalSize) -> Result<()> {
                self.inner.resize(size)
            }
            fn close(&mut self) -> Result<()> {
                self.inner.close()
            }
        }
        fn pending_syscall(h: &mut Host, kind: io::ErrorKind) {
            h.drain();
            let mut io = StageIo {
                inner: &mut h.pty,
                fault: Some(kind),
            };
            let result = h.coordinator.advance(
                &mut h.fixture.conn,
                &mut h.transport,
                &mut io,
                &h.controller,
                h.until,
            );
            assert!(
                io.fault.is_none(),
                "real selected-stage PtyIo call consumes this fault"
            );
            assert!(result.unwrap().is_none());
        }

        #[test]
        fn permission_response_later_pending_preserves_partial_and_retries_only_untouched_stage() {
            with_inspection(|h, _, _| {
                let (_, _, id) = admitted(h);
                first_stage(h, id);
                let original = h.coordinator.pending.as_ref().unwrap().deadline;
                for (index, kind) in [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted]
                    .into_iter()
                    .enumerate()
                {
                    arm_stage(h, index + 2);
                    pending_syscall(h, kind);
                    let point = h.coordinator.retained_checkpoint(id).unwrap();
                    assert_eq!(
                        (point.stage, point.written_bytes),
                        (SubmissionStage::Partial, 1)
                    );
                    assert_eq!(h.coordinator.pending.as_ref().unwrap().deadline, original);
                    let offers = h.pty.offers.len();
                    assert!(h.try_advance().unwrap().is_none());
                    assert_eq!(
                        h.pty.offers.len(),
                        offers,
                        "consumed guard requires a new real drain"
                    );
                }
                arm_stage(h, 4);
                h.drain();
                let result = response(h.advance().expect("last untouched stage completes"));
                assert_eq!(
                    (result.submission.status, result.submission.stage),
                    (SubmissionStatus::Accepted, SubmissionStage::Submitted)
                );
                assert_eq!(
                    h.pty.offers,
                    vec![
                        b"y".to_vec(),
                        b"\r".to_vec(),
                        b"\r".to_vec(),
                        b"\r".to_vec()
                    ]
                );
                let after = h
                    .hooks
                    .points
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|p| p.boundary == "after")
                    .map(|p| p.count)
                    .collect::<Vec<_>>();
                assert_eq!(after, vec![1, 1, 1, 2]);
            });
        }

        #[test]
        fn permission_response_failure_after_its_first_stage_keeps_its_one_written_byte() {
            with_inspection(|h, _, _| {
                let (_, _, id) = admitted(h);
                first_stage(h, id);
                form(h, "PRIVATE_INSPECTION_OPERATION", "synthetic-other");
                let result = response(
                    h.try_advance()
                        .unwrap()
                        .expect("a changed focus ends the answer uncertain"),
                );
                assert_eq!(
                    (result.submission.status, result.submission.stage),
                    (SubmissionStatus::Uncertain, SubmissionStage::Partial)
                );
                assert_eq!(h.pty.offers, vec![b"y".to_vec()]);
            });
        }

        #[test]
        fn permission_response_failed_later_stage_write_reports_write_failed() {
            with_inspection(|h, _, _| {
                let (_, _, id) = admitted(h);
                first_stage(h, id);
                arm_stage(h, 2);
                h.pty.failure = Some(io::ErrorKind::BrokenPipe);
                h.drain();
                let result = response(
                    h.try_advance()
                        .unwrap()
                        .expect("an actual PTY write failure ends the answer uncertain"),
                );
                assert_eq!(result.submission.status, SubmissionStatus::Uncertain);
                assert_eq!(result.submission.reason.as_deref(), Some("write_failed"));
            });
        }

        #[test]
        fn permission_response_positive_short_later_stage_keeps_cumulative_uncertainty_without_tail()
         {
            let mut definition = inspection_fixture_definition();
            definition["codex"]["profile"]["capabilities"]["answers"][0]["stages"][1]["bytes_hex"] =
                serde_json::json!("6f6b");
            with_definition(definition, b"ok".to_vec(), |h, _, _| {
                let (_, _, id) = admitted(h);
                first_stage(h, id);
                arm_stage(h, 2);
                h.pty.short = Some(1);
                h.drain();
                let result = response(h.advance().expect("positive short ends the answer plan"));
                assert_eq!(
                    (
                        result.submission.status,
                        result.submission.stage,
                        result.submission.input_id
                    ),
                    (SubmissionStatus::Uncertain, SubmissionStage::Partial, None)
                );
                assert_eq!(h.pty.offers, vec![b"y".to_vec(), b"ok".to_vec()]);
                assert!(h.try_advance().unwrap().is_none());
                assert_eq!(h.pty.offers.len(), 2);
            });
        }

        mod ask_user_question {
            use crate::runtime::input::tests::permission_response_contracts::*;

            const IDLE: &str = "claude-2.1.302-auto-idle-composer-1";
            const FORM: &str = "claude-2.1.322-ask-single-tmux-120-1";
            const LITERAL: &str = "queued behind the AskUserQuestion form";

            fn fixture(id: &str) -> Vec<u8> {
                native_fixture_bytes(
                    &crate::coding_agent::detector::test_support::bundled_screen(id),
                )
            }

            fn opened_ids(h: &mut Host) -> (i64, i64, i64, i64) {
                loop {
                    h.drain();
                    let ids =
                        crate::runtime::input::tests::permission_inspection_contracts::current_ids(
                            h,
                        );
                    if let Some(ids) = ids {
                        return ids;
                    }
                    assert!(
                        h.clock.now() < h.until,
                        "the AskUserQuestion form opens within the fixture deadline"
                    );
                    h.clock.advance(Duration::from_millis(2));
                }
            }

            fn interaction(h: &Host, interaction_id: i64) -> (String, Option<String>) {
                h.fixture
                    .conn
                    .query_row(
                        "SELECT classification,close_reason FROM member_interactions WHERE interaction_id=?1",
                        [interaction_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .unwrap()
            }

            #[test]
            fn ask_user_question_inspection_lists_no_choice_and_reports_no_tested_answer() {
                with_claude_host("2.1.322", IDLE, |h, calls, _| {
                    h.child_output(fixture(FORM));
                    let ids = opened_ids(h);
                    let value = inspect(h, ids);
                    assert_eq!(
                        value.classification,
                        Some(storage::InteractionClass::Question)
                    );
                    assert_eq!(value.visibility, Visibility::Visible);
                    assert_eq!(value.answer_capability, storage::Coverage::Unknown);
                    assert_eq!(
                        value.capability_reason.as_deref(),
                        Some("question has no tested answer")
                    );
                    assert!(value.supported_choices.is_empty());
                    assert!(value.supported_decisions.is_empty());
                    assert!(value.request_token.is_none());
                    assert!(value.answer_rule_id.is_none());
                    assert_eq!(value.evidence["rule_id"], "claude-ask-user-question");
                    assert_eq!(
                        calls.load(Ordering::SeqCst),
                        0,
                        "no request token is minted"
                    );
                    assert_eq!(input_rows(h), 0);
                    assert!(h.pty.offers.is_empty());
                });
            }

            #[test]
            fn a_prompt_during_the_form_queues_with_zero_bytes_and_drains_once_after_it_closes() {
                with_claude_host("2.1.322", IDLE, |h, _, _| {
                    h.child_output(fixture(FORM));
                    let (_, interaction_id, _, _) = opened_ids(h);
                    assert!(matches!(
                        h.controller.health(&h.writer).eligibility,
                        InputEligibility::Hold(_)
                    ));
                    let mut program = LITERAL.as_bytes().to_vec();
                    program.push(b'\r');
                    h.pty.expect_program(program.clone());
                    h.confirm_after_programs([program.clone()]);
                    let mut prompt = h.request("prompt:ask-user-question");
                    prompt.operation = InputControlOperation::SubmitPrompt(SubmitInput {
                        operation_key: "prompt:ask-user-question".into(),
                        input_kind: storage::InputKind::Prompt,
                        literal: LITERAL.into(),
                    });
                    let Some(InputControlReply::Submission(queued)) = h.handle(prompt).unwrap()
                    else {
                        panic!("a prompt during the form returns a Submission reply")
                    };
                    assert_eq!(
                        (queued.status, queued.stage),
                        (SubmissionStatus::Queued, SubmissionStage::ZeroBytes)
                    );
                    assert_eq!(
                        queued
                            .delivery
                            .as_ref()
                            .and_then(|delivery| delivery.reason.as_deref()),
                        Some("interaction_open")
                    );
                    let id = queued.input_id.expect("queued work has a durable input ID");
                    for _ in 0..20 {
                        h.drain();
                        h.advance();
                    }
                    assert!(
                        h.pty.offers.is_empty(),
                        "no byte, Escape or Enter included, reaches the form: {:?}",
                        h.pty.offers
                    );
                    assert_eq!(
                        interaction(h, interaction_id),
                        ("question".to_owned(), None)
                    );
                    h.show(fixture(IDLE));
                    while !matches!(
                        storage::get_input(&h.fixture.conn, id).unwrap().state,
                        storage::InputState::Accepted | storage::InputState::Settled
                    ) {
                        assert!(h.clock.now() < h.until, "the queued prompt drains in time");
                        h.drain();
                        h.advance();
                        h.clock.advance(Duration::from_millis(5));
                    }
                    assert_eq!(
                        interaction(h, interaction_id),
                        ("question".to_owned(), Some("not_visible".to_owned()))
                    );
                    for _ in 0..20 {
                        h.drain();
                        h.advance();
                    }
                    assert_eq!(h.pty.program, vec![program], "the prompt is delivered once");
                    assert!(h.pty.manual.is_empty(), "{:?}", h.pty.manual);
                    let input = storage::get_input(&h.fixture.conn, id).unwrap();
                    assert_eq!(input.state, storage::InputState::Accepted);
                    assert_eq!(input.defer_reason.as_deref(), Some("interaction_open"));
                });
            }
        }

        mod question {
            use crate::coding_agent::catalog::test_support::QUESTION_DECLINE_PLAN;
            use crate::coding_agent::catalog::test_support::QUESTION_LATER_PLAN;
            use crate::coding_agent::catalog::test_support::inspection_fixture_form;
            use crate::coding_agent::catalog::test_support::question_fixture_definition;
            use crate::coding_agent::catalog::test_support::question_fixture_form;
            use crate::coding_agent::catalog::test_support::question_notice_form;
            use crate::runtime::input::tests::permission_response_contracts::*;

            fn with_question(program: &[u8], body: impl FnOnce(&mut Host)) {
                with_definition(
                    question_fixture_definition(),
                    program.to_vec(),
                    |h, _, _| body(h),
                );
            }

            fn opened_ids(h: &mut Host) -> (i64, i64, i64, i64) {
                loop {
                    h.drain();
                    let ids =
                        crate::runtime::input::tests::permission_inspection_contracts::current_ids(
                            h,
                        );
                    if let Some(ids) = ids {
                        return ids;
                    }
                    assert!(
                        h.clock.now() < h.until,
                        "the question opens within the fixture deadline"
                    );
                    h.clock.advance(Duration::from_millis(2));
                }
            }

            fn question(h: &mut Host, focused: &[&str]) -> (i64, i64, i64, i64) {
                h.show(question_fixture_form(focused));
                settled_ids(h)
            }

            fn choice(id: &str) -> AnswerKey {
                AnswerKey::Choice(id.into())
            }

            #[test]
            fn question_inspection_lists_its_tested_choices_in_rule_order_with_a_token() {
                with_question(b"3", |h| {
                    let ids = question(h, &["accept"]);
                    let value = inspect(h, ids);
                    assert_eq!(
                        value.classification,
                        Some(storage::InteractionClass::Question)
                    );
                    assert_eq!(value.visibility, Visibility::Visible);
                    assert_eq!(value.answer_capability, storage::Coverage::Tested);
                    assert!(value.supported_decisions.is_empty());
                    assert_eq!(
                        serde_json::to_value(&value.supported_choices).unwrap(),
                        serde_json::json!([
                            {"choice_id":"decline","label":"Keep current","scope":"persistent"},
                            {"choice_id":"later","label":"Ask later","scope":"persistent"}
                        ])
                    );
                    assert!(
                        value.answer_rule_id.is_none(),
                        "distinct choice plans have no unique common rule"
                    );
                    assert!(value.capability_reason.is_none());
                    assert!(value.missing_evidence.is_empty());
                    let token = value.request_token.expect("a tested question token");
                    assert_eq!(token.len(), 64);
                    assert_eq!(input_rows(h), 0);
                    assert!(h.pty.offers.is_empty());
                });
            }

            #[test]
            fn question_with_one_tested_plan_names_its_answer_rule() {
                let mut definition = question_fixture_definition();
                definition["codex"]["profile"]["capabilities"]["answers"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|answer| answer["answer_rule_id"] != QUESTION_LATER_PLAN);
                with_definition(definition, b"\x0e\r".to_vec(), |h, _, _| {
                    let ids = question(h, &["accept"]);
                    let value = inspect(h, ids);
                    assert_eq!(value.answer_rule_id.as_deref(), Some(QUESTION_DECLINE_PLAN));
                    assert_eq!(
                        serde_json::to_value(&value.supported_choices).unwrap(),
                        serde_json::json!([
                            {"choice_id":"decline","label":"Keep current","scope":"persistent"}
                        ])
                    );
                });
            }

            #[test]
            fn question_without_a_tested_plan_reports_unknown_capability_and_no_token() {
                with_question(b"3", |h| {
                    h.show(question_notice_form());
                    let ids = opened_ids(h);
                    let value = inspect(h, ids);
                    assert_eq!(
                        value.classification,
                        Some(storage::InteractionClass::Question)
                    );
                    assert_eq!(value.answer_capability, storage::Coverage::Unknown);
                    assert_eq!(
                        value.capability_reason.as_deref(),
                        Some("question has no tested answer")
                    );
                    assert!(value.request_token.is_none());
                    assert!(value.answer_rule_id.is_none());
                    assert!(value.supported_decisions.is_empty());
                    assert!(value.supported_choices.is_empty());
                    assert!(value.missing_evidence.is_empty());
                });
            }

            #[test]
            fn a_non_fresh_question_with_tested_plans_keeps_the_generic_reason() {
                with_question(b"3", |h| {
                    let ids = question(h, &["accept"]);
                    let first = inspect(h, ids)
                        .request_token
                        .expect("a fresh tested question token");
                    let stale = inspect_request(h, inspection_target(h, ids), h.until).unwrap();
                    assert_eq!(
                        stale.classification,
                        Some(storage::InteractionClass::Question)
                    );
                    assert_eq!(stale.visibility, Visibility::Visible);
                    assert_eq!(
                        stale.capability_reason.as_deref(),
                        Some("current executable permission request unavailable"),
                        "a question with tested plans is reinspected, not unanswerable"
                    );
                    assert_eq!(stale.answer_capability, storage::Coverage::Unknown);
                    assert!(stale.request_token.is_none());
                    assert!(stale.answer_rule_id.is_none());
                    assert!(stale.supported_choices.is_empty());
                    let reinspected = inspect(h, ids);
                    assert_eq!(reinspected.request_token.as_deref(), Some(first.as_str()));
                    assert!(reinspected.capability_reason.is_none());
                    assert!(h.pty.offers.is_empty());
                });
            }

            #[test]
            fn an_ungated_choice_writes_its_stage_and_reports_the_choice() {
                with_question(b"3", |h| {
                    let ids = question(h, &["accept"]);
                    let inspected = inspect(h, ids);
                    let input = keyed_command(h, &inspected, choice("later"));
                    assert!(h.respond(&input).unwrap().is_none());
                    arm_stage(h, 1);
                    h.drain();
                    let result = response(h.advance().expect("the single choice stage completes"));
                    assert_eq!(
                        (
                            result.submission.status,
                            result.submission.stage,
                            result.submission.input_id
                        ),
                        (SubmissionStatus::Accepted, SubmissionStage::Submitted, None)
                    );
                    assert_eq!(result.key, choice("later"));
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"3"])
                    );
                });
            }

            #[test]
            fn a_second_answer_for_the_same_episode_is_refused_with_zero_bytes() {
                with_question(b"3", |h| {
                    let ids = question(h, &["accept"]);
                    let inspected = inspect(h, ids);
                    let first = keyed_command(h, &inspected, choice("later"));
                    assert!(h.respond(&first).unwrap().is_none());
                    arm_stage(h, 1);
                    h.drain();
                    let answered = response(h.advance().expect("the first answer completes"));
                    assert_eq!(answered.submission.status, SubmissionStatus::Accepted);
                    let offers = h.pty.offers.clone();
                    let second = keyed_command(h, &inspected, choice("later"));
                    let mut replies = Vec::new();
                    match h.respond(&second) {
                        Err(_) => {}
                        Ok(Some(reply)) => replies.push(response(reply)),
                        Ok(None) => {
                            for _ in 0..16 {
                                h.drain();
                                match h.try_advance() {
                                    Err(_) => break,
                                    Ok(Some(reply)) => {
                                        replies.push(response(reply));
                                        break;
                                    }
                                    Ok(None) => {}
                                }
                            }
                        }
                    }
                    assert!(
                        replies
                            .iter()
                            .all(|reply| reply.submission.status != SubmissionStatus::Accepted),
                        "the episode accepts one answer"
                    );
                    assert_eq!(h.pty.offers, offers, "the second answer writes no byte");
                });
            }

            #[test]
            fn a_gated_choice_writes_each_stage_on_its_marker_focus() {
                with_question(b"\x0e\r", |h| {
                    let ids = question(h, &["accept"]);
                    let inspected = inspect(h, ids);
                    let input = keyed_command(h, &inspected, choice("decline"));
                    assert!(h.respond(&input).unwrap().is_none());
                    arm_stage(h, 1);
                    h.drain();
                    assert!(
                        h.advance().is_none(),
                        "the first choice stage keeps the response open"
                    );
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"\x0e"])
                    );
                    h.show(question_fixture_form(&["decline"]));
                    arm_stage(h, 2);
                    h.drain();
                    let result = response(h.advance().expect("the second choice stage completes"));
                    assert_eq!(
                        (result.submission.status, result.submission.stage),
                        (SubmissionStatus::Accepted, SubmissionStage::Submitted)
                    );
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[
                            b"\x0e", b"\r"
                        ])
                    );
                });
            }

            fn rejected(h: &mut Host, input: &PermissionRespondInput, reason: &str) {
                let before = input_rows(h);
                let result = response(
                    h.respond(input)
                        .unwrap()
                        .expect("an answer-kind mismatch replies at once"),
                );
                assert_eq!(
                    (
                        result.submission.status,
                        result.submission.stage,
                        result.submission.input_id
                    ),
                    (SubmissionStatus::Rejected, SubmissionStage::ZeroBytes, None)
                );
                assert_eq!(result.submission.reason.as_deref(), Some(reason));
                assert_eq!(result.key, input.key);
                assert_eq!(input_rows(h), before, "a rejection reserves nothing");
                assert!(h.pty.offers.is_empty(), "a rejection writes no byte");
            }

            #[test]
            fn a_choice_on_a_permission_request_is_rejected_with_zero_bytes() {
                with_question(b"y\r", |h| {
                    h.show(inspection_fixture_form(
                        "PRIVATE_QUESTION_PROFILE",
                        "synthetic-only",
                    ));
                    let ids = settled_ids(h);
                    let inspected = inspect(h, ids);
                    assert!(inspected.supported_choices.is_empty());
                    let input = keyed_command(h, &inspected, choice("decline"));
                    rejected(
                        h,
                        &input,
                        "choice answers apply only to question interactions",
                    );
                });
            }

            #[test]
            fn a_decision_on_a_question_is_rejected_with_zero_bytes() {
                with_question(b"3", |h| {
                    let ids = question(h, &["accept"]);
                    let inspected = inspect(h, ids);
                    for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                        let input = command(h, &inspected, decision);
                        rejected(
                            h,
                            &input,
                            "decision answers apply only to permission requests",
                        );
                    }
                });
            }

            #[test]
            fn a_choice_without_a_tested_plan_is_rejected_with_zero_bytes() {
                with_question(b"3", |h| {
                    let ids = question(h, &["accept"]);
                    let inspected = inspect(h, ids);
                    for id in ["accept", "missing"] {
                        let input = keyed_command(h, &inspected, choice(id));
                        rejected(
                            h,
                            &input,
                            &format!("choice {id} has no tested answer for this question"),
                        );
                    }
                });
            }
        }

        mod gated {
            use crate::coding_agent::catalog::test_support::gated_fixture_definition;
            use crate::coding_agent::catalog::test_support::gated_fixture_form;
            use crate::coding_agent::catalog::test_support::gated_reason_dialog;
            use crate::runtime::input::tests::permission_inspection_contracts::with_opencode_inspection;
            use crate::runtime::input::tests::permission_response_contracts::*;
            use std::sync::atomic::AtomicUsize;
            use std::sync::atomic::Ordering;

            const IDLE_COMPOSER: &[u8] = b"\x1b[0m\x1b[2J\x1b[23;1HSynthetic state\r\nState end";
            const OPERATION: &str = "PRIVATE_GATED_OPERATION";
            type Outcome = std::result::Result<Option<PermissionResponseResult>, InputFailure>;

            fn with_gated(body: impl FnOnce(&mut Host, Arc<AtomicUsize>)) {
                with_definition(gated_fixture_definition(), b"\r".to_vec(), |h, calls, _| {
                    body(h, calls)
                });
            }

            fn gated_form(h: &mut Host, focus: &str) -> (i64, i64, i64, i64) {
                h.show(gated_fixture_form(OPERATION, focus));
                settled_ids(h)
            }

            fn admit(
                h: &mut Host,
                ids: (i64, i64, i64, i64),
                decision: PermissionDecision,
                deadline: Instant,
            ) -> PermissionRespondInput {
                let inspected = inspect(h, ids);
                let input = command(h, &inspected, decision);
                assert!(h.respond_until(&input, deadline).unwrap().is_none());
                input
            }

            fn write_stage(h: &mut Host, before: usize) -> AttemptKey {
                let id = arm_stage(h, before);
                h.drain();
                assert!(
                    h.advance().is_none(),
                    "a nonfinal stage keeps the response open"
                );
                assert_eq!(h.hooks.count("after"), before);
                id
            }

            // Drives the pending response until it ends or `until` passes; `None` means still open.
            fn settle(h: &mut Host, until: Instant) -> Outcome {
                loop {
                    h.drain();
                    match h.try_advance() {
                        Ok(None) if h.clock.now() >= until => return Ok(None),
                        Ok(None) => h.clock.advance(Duration::from_millis(2)),
                        Ok(Some(reply)) => return Ok(Some(response(reply))),
                        Err(failure) => return Err(failure),
                    }
                }
            }

            fn assert_uncertain(outcome: Outcome) {
                match outcome {
                    Err(failure) => assert_eq!(failure.context.input_id, None),
                    Ok(Some(result)) => {
                        assert_eq!(result.submission.status, SubmissionStatus::Uncertain)
                    }
                    Ok(None) => panic!("the response ends instead of waiting"),
                }
            }

            fn opened(h: &Host) -> i64 {
                h.fixture
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM member_runtime_events WHERE run_id=?1 AND kind='interaction_opened'",
                    [h.fixture.run.run_id],
                    |row| row.get(0),
                )
                .unwrap()
            }

            fn events(h: &Host) -> i64 {
                h.fixture
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM member_runtime_events WHERE run_id=?1",
                        [h.fixture.run.run_id],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            fn interaction_open(h: &Host, interaction_id: i64) -> bool {
                h.fixture
                    .conn
                    .query_row(
                        "SELECT closed_at IS NULL FROM member_interactions WHERE interaction_id=?1",
                        [interaction_id],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            fn soon(h: &Host, millis: u64) -> Instant {
                h.clock.now() + Duration::from_millis(millis)
            }

            // Writes deny stages one and two on the synthetic form, leaving the response open.
            fn deny_through_stage_two(
                h: &mut Host,
                deadline: Instant,
            ) -> (PermissionRespondInput, AttemptKey) {
                let ids = gated_form(h, "allow");
                let input = admit(h, ids, PermissionDecision::Deny, deadline);
                let id = write_stage(h, 1);
                h.show(gated_fixture_form(OPERATION, "deny"));
                write_stage(h, 2);
                assert_eq!(
                    h.pty.offers,
                    crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"h", b"\r"])
                );
                (input, id)
            }

            #[test]
            fn gated_allow_writes_its_stage_on_the_matching_focus() {
                with_gated(|h, _| {
                    let ids = gated_form(h, "allow");
                    admit(h, ids, PermissionDecision::Allow, h.until);
                    arm_stage(h, 1);
                    h.drain();
                    let result = response(h.advance().expect("the single gated stage completes"));
                    assert_eq!(
                        (result.submission.status, result.submission.stage),
                        (SubmissionStatus::Accepted, SubmissionStage::Submitted)
                    );
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"\r"])
                    );
                });
            }

            #[test]
            fn gated_deny_rebinds_each_expected_transition_without_a_new_token() {
                with_gated(|h, calls| {
                    let ids = gated_form(h, "allow");
                    admit(h, ids, PermissionDecision::Deny, h.until);
                    let minted = calls.load(Ordering::SeqCst);
                    let id = write_stage(h, 1);
                    let point = h.coordinator.retained_checkpoint(id).unwrap();
                    assert_eq!(
                        (point.stage, point.written_bytes),
                        (SubmissionStage::Partial, 1)
                    );
                    h.show(gated_fixture_form(OPERATION, "deny"));
                    write_stage(h, 2);
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[
                            b"h", b"\r"
                        ])
                    );
                    let before = events(h);
                    h.show(gated_reason_dialog(None));
                    assert_eq!(events(h), before, "the continuation emits no event");
                    assert!(interaction_open(h, ids.1));
                    arm_stage(h, 3);
                    h.drain();
                    let result = response(h.advance().expect("the continuation stage completes"));
                    assert_eq!(
                        (result.submission.status, result.submission.stage),
                        (SubmissionStatus::Accepted, SubmissionStage::Submitted)
                    );
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[
                            b"h", b"\r", b"\r"
                        ])
                    );
                    assert_eq!(
                        calls.load(Ordering::SeqCst),
                        minted,
                        "rebinding between stages mints no request token"
                    );
                    assert_eq!(opened(h), 1, "every stage stays in the original episode");
                });
            }

            #[test]
            fn gated_first_stage_is_never_written_while_its_focus_gate_is_unmet() {
                with_gated(|h, _| {
                    let ids = gated_form(h, "deny");
                    let deadline = soon(h, 600);
                    let inspected = inspect(h, ids);
                    let input = command(h, &inspected, PermissionDecision::Allow);
                    let outcome = match h.respond_until(&input, deadline) {
                        Ok(None) => settle(h, deadline + Duration::from_millis(400)),
                        Ok(Some(reply)) => Ok(Some(response(reply))),
                        Err(refused) => Err(refused),
                    };
                    assert!(h.pty.offers.is_empty(), "an unmet gate writes no byte");
                    assert!(h.pty.program.is_empty());
                    if let Ok(Some(result)) = &outcome {
                        assert_ne!(result.submission.status, SubmissionStatus::Accepted);
                    }
                    assert_eq!(input_rows(h), 0, "an answer stores no input row");
                });
            }

            #[test]
            fn gated_stage_waits_while_the_previous_focus_persists_until_the_deadline() {
                with_gated(|h, _| {
                    let ids = gated_form(h, "allow");
                    let deadline = soon(h, 900);
                    admit(h, ids, PermissionDecision::Deny, deadline);
                    write_stage(h, 1);
                    let waiting = settle(h, deadline - Duration::from_millis(150));
                    assert!(
                        matches!(waiting, Ok(None)),
                        "the unchanged previous focus keeps the response waiting"
                    );
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"h"])
                    );
                    assert_eq!(
                        h.hooks.count("before"),
                        1,
                        "no later stage reaches BeforeWrite"
                    );
                    let ended = settle(h, deadline + Duration::from_millis(500));
                    assert_uncertain(ended);
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"h"])
                    );
                });
            }

            #[test]
            fn gated_unexpected_change_between_stages_fails_uncertain_without_another_byte() {
                for (case, screen) in [
                    (
                        "focus resolved to no choice",
                        gated_fixture_form(OPERATION, "none"),
                    ),
                    (
                        "a different operation",
                        gated_fixture_form("PRIVATE_OTHER_OPERATION", "deny"),
                    ),
                    ("an unexpected continuation", gated_reason_dialog(None)),
                ] {
                    with_gated(|h, _| {
                        let ids = gated_form(h, "allow");
                        let deadline = soon(h, 3000);
                        admit(h, ids, PermissionDecision::Deny, deadline);
                        write_stage(h, 1);
                        h.show(screen);
                        let outcome = settle(h, deadline);
                        assert_uncertain(outcome);
                        assert_eq!(
                            h.pty.offers,
                            crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"h"]),
                            "{case}"
                        );
                    });
                }
            }

            #[test]
            fn gated_continuation_binds_only_by_succession_in_the_same_episode() {
                type Disturbance = fn(&mut Host);
                let cases: [(&str, Disturbance); 5] = [
                    ("human input", |h| {
                        h.type_human(b"x");
                        h.drain();
                    }),
                    ("pointer input", |h| {
                        h.type_human(b"\x1b[<0;10;20M");
                        h.drain();
                    }),
                    ("an observation gap", |h| {
                        h.controller
                            .observer_failed(
                                crate::runtime::ObservationFailure::Parser,
                                h.clock.as_ref(),
                            )
                            .unwrap();
                    }),
                    ("the episode closing", |h| {
                        h.show(IDLE_COMPOSER.to_vec());
                        h.clock.advance(Duration::from_millis(300));
                        h.drain();
                    }),
                    ("a different episode", |h| {
                        h.show(gated_fixture_form("PRIVATE_OTHER_OPERATION", "deny"));
                        h.clock.advance(Duration::from_millis(150));
                        h.drain();
                    }),
                ];
                for (case, disturb) in cases {
                    with_gated(|h, _| {
                        let deadline = soon(h, 2500);

                        deny_through_stage_two(h, deadline);
                        disturb(h);
                        h.show(gated_reason_dialog(None));
                        let outcome = settle(h, deadline);
                        assert_uncertain(outcome);
                        assert_eq!(
                            h.pty
                                .offers
                                .iter()
                                .filter(|offer| offer.as_slice() == b"\r")
                                .count(),
                            1,
                            "{case}: the continuation stage is never written"
                        );
                    });
                }
            }

            #[test]
            fn gated_continuation_with_a_reason_never_satisfies_the_screen_gate() {
                with_gated(|h, _| {
                    let deadline = soon(h, 1500);
                    deny_through_stage_two(h, deadline);
                    h.show(gated_reason_dialog(Some("typed reason")));
                    let outcome = settle(h, deadline + Duration::from_millis(500));
                    assert_uncertain(outcome);
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[
                            b"h", b"\r"
                        ])
                    );
                });
            }

            #[test]
            fn gated_inspection_of_a_continuation_offers_no_token_and_keeps_the_episode() {
                with_gated(|h, _| {
                    let ids = gated_form(h, "deny");
                    let token = inspect(h, ids).request_token;
                    assert!(token.is_some());
                    let before = events(h);
                    h.show(gated_reason_dialog(None));
                    h.clock.advance(Duration::from_millis(150));
                    h.drain();
                    let reason = blocked_reason(h, ids);
                    assert!(!reason.is_empty());
                    assert_eq!(events(h), before, "the continuation emits no event");
                    assert!(interaction_open(h, ids.1));
                    assert_eq!(opened(h), 1);
                    assert!(h.pty.offers.is_empty());
                });
            }

            #[test]
            fn gated_styling_only_focus_change_starts_a_new_request_generation() {
                with_gated(|h, _| {
                    let ids = gated_form(h, "allow");
                    let first = inspect(h, ids);
                    let stale = command(h, &first, PermissionDecision::Deny);
                    let generation = h.controller.request_generation();
                    let moved = gated_form(h, "deny");
                    assert_eq!(moved, ids, "a focus move keeps the episode");
                    assert!(h.controller.request_generation() > generation);
                    let second = inspect(h, ids);
                    assert!(second.request_token.is_some());
                    assert_ne!(second.request_token, first.request_token);
                    assert!(h.respond(&stale).is_err(), "the pre-move token is revoked");
                    assert_eq!(opened(h), 1);
                    assert!(h.pty.offers.is_empty());
                });
            }

            fn opencode_screen(fixture: &str, lines_from: &str) -> Vec<u8> {
                let mut screen: serde_json::Value = serde_json::from_str(fixture).unwrap();
                let source: serde_json::Value = serde_json::from_str(lines_from).unwrap();
                screen["lines"] = source["lines"].clone();
                native_fixture_bytes(&screen.to_string())
            }

            #[test]
            fn opencode_allow_enters_on_the_focused_allow_once() {
                with_opencode_inspection(|h, _, _| {
                    h.show(native_fixture_bytes(
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-allow-pre-stage-1",
                        ),
                    ));
                    let ids = settled_ids(h);
                    let inspected = inspect(h, ids);
                    assert!(inspected.request_token.is_some());
                    assert_eq!(
                        inspected.supported_decisions,
                        [PermissionDecision::Allow, PermissionDecision::Deny]
                    );
                    let input = command(h, &inspected, PermissionDecision::Allow);
                    assert!(h.respond(&input).unwrap().is_none());
                    arm_stage(h, 1);
                    h.drain();
                    let result = response(h.advance().expect("the allow stage completes"));
                    assert_eq!(result.submission.status, SubmissionStatus::Accepted);
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"\r"])
                    );
                });
            }

            #[test]
            fn opencode_deny_moves_the_focus_selects_reject_and_submits_the_empty_reason() {
                with_opencode_inspection(|h, calls, _| {
                    h.show(native_fixture_bytes(
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-deny-pre-stage-1",
                        ),
                    ));
                    let ids = settled_ids(h);
                    let inspected = inspect(h, ids);
                    let input = command(h, &inspected, PermissionDecision::Deny);
                    assert!(h.respond(&input).unwrap().is_none());
                    let minted = calls.load(Ordering::SeqCst);
                    write_stage(h, 1);
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"h"])
                    );
                    h.show(opencode_screen(
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-deny-pre-stage-2",
                        ),
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-deny-pre-stage-1",
                        ),
                    ));
                    write_stage(h, 2);
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[
                            b"h", b"\r"
                        ])
                    );
                    h.show(native_fixture_bytes(
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-deny-pre-stage-3",
                        ),
                    ));
                    assert!(interaction_open(h, ids.1));
                    arm_stage(h, 3);
                    h.drain();
                    let result = response(h.advance().expect("the empty-reason stage completes"));
                    assert_eq!(
                        (result.submission.status, result.submission.stage),
                        (SubmissionStatus::Accepted, SubmissionStage::Submitted)
                    );
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[
                            b"h", b"\r", b"\r"
                        ])
                    );
                    assert_eq!(calls.load(Ordering::SeqCst), minted);
                    assert_eq!(opened(h), 1);
                });
            }

            #[test]
            fn opencode_focus_on_always_allow_after_the_first_deny_stage_fails_uncertain() {
                with_opencode_inspection(|h, _, _| {
                    h.show(native_fixture_bytes(
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-deny-pre-stage-1",
                        ),
                    ));
                    let ids = settled_ids(h);
                    let deadline = soon(h, 3000);
                    admit(h, ids, PermissionDecision::Deny, deadline);
                    write_stage(h, 1);
                    h.show(opencode_screen(
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-focus-always-1",
                        ),
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-deny-pre-stage-1",
                        ),
                    ));
                    let outcome = settle(h, deadline);
                    assert_uncertain(outcome);
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"h"])
                    );
                });
            }

            /// The bundled OpenCode fixture `id` with the command box row `row` showing `command`.
            fn opencode_command(
                id: &str,
                row: usize,
                command: &str,
                trailer_col: usize,
            ) -> Vec<u8> {
                let mut screen: serde_json::Value = serde_json::from_str(
                    &crate::coding_agent::detector::test_support::bundled_screen(id),
                )
                .unwrap();
                let cols = usize::try_from(screen["cols"].as_u64().unwrap()).unwrap();
                for (offset, text) in [command, ""].into_iter().enumerate() {
                    let line = &mut screen["lines"][row + offset];
                    *line = serde_json::json!(format!(
                        "{text:<trailer_col$}█{}",
                        " ".repeat(cols - trailer_col - 1)
                    ));
                }
                native_fixture_bytes(&screen.to_string())
            }

            #[test]
            fn opencode_resize_across_w_split_between_deny_stages_fails_uncertain() {
                with_opencode_inspection(|h, _, _| {
                    let command = "  $ /tmp/x/permission-probe deny";
                    h.show(opencode_command(
                        "opencode-2.1.4-deny-pre-stage-1",
                        14,
                        command,
                        116,
                    ));
                    let ids = settled_ids(h);
                    let deadline = soon(h, 3000);
                    admit(h, ids, PermissionDecision::Deny, deadline);
                    write_stage(h, 1);
                    let generation = h.controller.request_generation();
                    h.transport
                        .resize(
                            &mut h.pty,
                            crate::runtime::TerminalSize { rows: 36, cols: 57 },
                        )
                        .unwrap();
                    h.show(opencode_command(
                        "opencode-2.1.4-narrow-deny-pre-stage-2-057-1",
                        17,
                        command,
                        53,
                    ));
                    let outcome = settle(h, deadline);
                    assert_uncertain(outcome);
                    assert_eq!(
                        h.pty.offers,
                        crate::runtime::input::tests::ordinary_prompt::support::offers(&[b"h"]),
                        "the second stage is never written after the layout changes"
                    );
                    assert!(h.controller.request_generation() > generation);
                    assert_eq!(opened(h), 1, "unchanged command rows keep the episode");
                });
            }

            #[test]
            fn opencode_reject_dialog_reached_by_human_input_offers_no_token() {
                with_opencode_inspection(|h, _, _| {
                    h.show(native_fixture_bytes(
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-deny-pre-stage-1",
                        ),
                    ));
                    let ids = settled_ids(h);
                    assert!(inspect(h, ids).request_token.is_some());
                    h.show(native_fixture_bytes(
                        &crate::coding_agent::detector::test_support::bundled_screen(
                            "opencode-2.1.4-deny-pre-stage-3",
                        ),
                    ));
                    h.clock.advance(Duration::from_millis(150));
                    h.drain();
                    blocked_reason(h, ids);
                    assert!(interaction_open(h, ids.1));
                    assert_eq!(opened(h), 1);
                });
            }
        }
    }
    mod retirement_contracts {
        use crate::runtime::ReceiptAction;
        use crate::runtime::ReceiptReply;
        use crate::runtime::input::tests::ordinary_prompt::support::Host;
        use crate::runtime::input::tests::ordinary_prompt::support::with_host;
        use crate::runtime::input::tests::ordinary_prompt::support::with_host_until;
        use crate::runtime::input::*;
        use std::time::Duration;

        /// Fills the receipt cache with `count` completed entries modelled on the real retained
        /// entry `template`, under input IDs no durable row uses.
        fn prefill_completed(h: &mut Host, template: i64, count: usize) {
            let real = h
                .coordinator
                .operations
                .get(&AttemptKey::Receipt(template))
                .expect("real completed template");
            let RetainedSelection::Composer {
                method,
                stages,
                offset,
                closing,
                ..
            } = &real.selection
            else {
                panic!("an ordinary prompt retains its composer selection")
            };
            let fillers = (0..count)
                .map(|index| {
                    let input_id = 1_000_000 + i64::try_from(index).unwrap();
                    let mut operation = real.operation.receipt().clone();
                    operation.input_id = input_id;
                    operation.operation_key = format!("prompt:prefilled:{index}");
                    (
                        AttemptKey::Receipt(input_id),
                        RetainedInput {
                            operation: AttemptRecord::Receipt(operation),
                            bytes: real.bytes.clone(),
                            selection: RetainedSelection::Composer {
                                method: *method,
                                stages: stages.clone(),
                                next_stage: stages.len(),
                                offset: *offset,
                                closing: *closing,
                            },
                            stage: real.stage,
                            written_bytes: real.written_bytes,
                            output_seq: real.output_seq,
                            attempt_available: false,
                            leased: false,
                        },
                    )
                })
                .collect::<Vec<_>>();
            h.coordinator.operations.extend(fillers);
        }

        fn complete(h: &mut Host, key: &str) -> i64 {
            let request = h.request(key);
            let accepted =
                crate::runtime::input::tests::ordinary_prompt::support::settle(h, request);
            assert_eq!(accepted.status, SubmissionStatus::Accepted);
            assert_eq!(accepted.stage, SubmissionStage::Submitted);
            assert!(h.coordinator.pending.is_none());
            accepted.input_id.expect("actual completed input ID")
        }

        #[test]
        fn completed_coordinator_settlement_and_retirement_exceeds_cache_capacity_without_replay() {
            let budget = Instant::now() + Duration::from_secs(30);
            with_host_until(budget, |h| {
                let until = h.until;
                let run = h.fixture.run.clone();
                let first_key = "prompt:capacity:0";
                let first_request = h.request(first_key);
                let expected_program = "ordinary fixture λ~".as_bytes();
                let evidence = "owned completed coordinator input";
                let mut first_settled = None;
                for index in 0..3 {
                    let detailed = index == 0;
                    let id = complete(h, &format!("prompt:capacity:{index}"));
                    if index == 0 {
                        let retained = cached(h, id);
                        assert_eq!(retained.0.state, storage::InputState::Accepted);
                        assert_eq!(retained.1, SubmissionStage::Submitted);
                        assert_eq!(retained.2, u64::try_from(expected_program.len()).unwrap());
                        assert!(!retained.4 && !retained.5);
                        prefill_completed(h, id, RECEIPT_CACHE_CAPACITY - 1);
                        assert_eq!(h.coordinator.operations.len(), RECEIPT_CACHE_CAPACITY);
                        let overflow = h.request("prompt:capacity:overflow");
                        assert!(
                            h.handle_until(overflow, h.until).is_err(),
                            "a full receipt cache refuses a new input"
                        );
                        assert!(
                            storage::find_input(
                                &h.fixture.conn,
                                run.run_id,
                                "prompt:capacity:overflow"
                            )
                            .unwrap()
                            .is_none()
                        );
                    }
                    assert_eq!(h.coordinator.operations.len(), RECEIPT_CACHE_CAPACITY);
                    assert_eq!(h.pty.program.len(), index + 1);
                    assert_eq!(h.pty.program.last().unwrap(), expected_program);
                    assert!(h.pty.manual.is_empty());
                    let settled_reply = h
                        .receipt(ReceiptAction::Reconcile {
                            input_id: id,
                            expected: storage::InputState::Accepted,
                            disposition: storage::InputDisposition::Submitted,
                            evidence_ref: evidence.into(),
                        })
                        .unwrap();
                    assert!(
                        matches!(settled_reply, InputControlReply::Receipt(ReceiptReply::Settled { input_id }) if input_id == id)
                    );
                    let settled = detailed.then(|| {
                        let settled = storage::get_input(&h.fixture.conn, id).unwrap();
                        assert_eq!(settled.run_id, run.run_id);
                        assert_eq!(settled.operation_key, format!("prompt:capacity:{index}"));
                        assert_eq!(settled.kind, storage::InputKind::Prompt);
                        assert_eq!(settled.state, storage::InputState::Settled);
                        assert_eq!(
                            settled.disposition,
                            Some(storage::InputDisposition::Submitted)
                        );
                        assert_eq!(settled.evidence_ref.as_deref(), Some(evidence));
                        assert_eq!(cached(h, id).0, settled);
                        settled
                    });
                    assert_retired(
                        h.receipt(ReceiptAction::Retire { input_id: id }).unwrap(),
                        id,
                    );
                    assert_eq!(
                        h.coordinator.operations.len(),
                        RECEIPT_CACHE_CAPACITY - 1,
                        "retirement releases exactly its own cache slot"
                    );
                    assert!(h.coordinator.pending.is_none());
                    if let Some(settled) = settled {
                        assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), settled);
                        first_settled = Some(settled);
                    }
                    h.hooks.points.lock().unwrap().clear();
                }
                let (completed, unresolved): (i64, i64) = h.fixture.conn.query_row(
                "SELECT COUNT(*),COUNT(CASE WHEN state IN ('in_progress','accepted','uncertain') THEN 1 END) FROM member_input_operations WHERE run_id=?1",
                [run.run_id], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
                assert_eq!((completed, unresolved), (3, 0));
                let first =
                    first_settled.expect("first real completed operation retained as history");
                let changes = h.fixture.conn.total_changes();
                let reply = h
                    .handle_until(first_request, until)
                    .unwrap()
                    .expect("settled key returns history immediately");
                let InputControlReply::Submission(replayed) = reply else {
                    panic!("historical Prompt submission reply")
                };
                assert_eq!(replayed.status, SubmissionStatus::Accepted);
                assert_eq!(replayed.stage, SubmissionStage::Submitted);
                assert_eq!(replayed.input_id, Some(first.input_id));
                assert_eq!(h.coordinator.operations.len(), RECEIPT_CACHE_CAPACITY - 1);
                assert!(h.coordinator.pending.is_none());
                assert_eq!(h.fixture.conn.total_changes(), changes);
                assert_eq!(
                    storage::get_input(&h.fixture.conn, first.input_id).unwrap(),
                    first
                );
                assert_eq!(h.pty.offers.len(), 6, "three staged inputs, never replayed");
                assert_eq!(h.pty.program.len(), 3);
                assert!(h.pty.manual.is_empty());
                assert!(h.hooks.points.lock().unwrap().is_empty());
            });
        }

        fn assert_retired(reply: InputControlReply, expected: i64) {
            assert!(
                matches!(reply, InputControlReply::Receipt(ReceiptReply::Retired { input_id }) if input_id == expected)
            );
        }

        #[test]
        fn live_receipt_query_rejects_changed_creation_stamp_before_effects() {
            with_host(|h| {
                let key = "prompt:receipt-cache-created-at";
                let id = h.arm(key);
                let cache = cached(h, id);
                let pending = h.pending_snapshot();
                let mut durable = storage::get_input(&h.fixture.conn, id).unwrap();
                assert_ne!(durable.created_at, "2000-01-02T03:04:05.000000+00:00");
                durable.created_at = "2000-01-02T03:04:05.000000+00:00".into();
                assert_eq!(
                    h.fixture
                        .conn
                        .execute(
                            "UPDATE member_input_operations SET created_at=?1 WHERE input_id=?2",
                            rusqlite::params![durable.created_at, id],
                        )
                        .unwrap(),
                    1
                );
                assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), durable);
                let changes = h.fixture.conn.total_changes();
                let hooks = h.hooks.points.lock().unwrap().len();
                let failure = match h.receipt(ReceiptAction::Query {
                    operation_key: key.into(),
                }) {
                    Err(failure) => failure,
                    Ok(_) => panic!("the receipt cache binds the original creation stamp"),
                };
                let CafleetError::WithDiagnostics { cause, diagnostics } = &failure.source else {
                    panic!("the selected receipt identity remains diagnostic context: {failure:?}");
                };
                assert!(
                    matches!(cause.as_ref(), CafleetError::App(message) if message == "receipt cache identity changed")
                );
                assert_eq!(diagnostics.len(), 1);
                assert_eq!(
                    diagnostics[0],
                    format!(
                        "run_id={} input_id={} operation_key={}",
                        h.fixture.run.run_id,
                        id,
                        serde_json::to_string(key).unwrap()
                    )
                );
                assert_eq!(failure.context.run_id, Some(h.fixture.run.run_id));
                assert_eq!(failure.context.input_id, None);
                assert_eq!(failure.context.operation_key.as_deref(), Some(key));
                assert!(h.pending_snapshot() == pending);
                assert_eq!(cached(h, id), cache);
                assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), durable);
                assert_eq!(h.fixture.conn.total_changes(), changes);
                assert_eq!(h.hooks.points.lock().unwrap().len(), hooks);
                assert!(h.pty.offers.is_empty());
                assert!(h.pty.stages.is_empty());
                assert!(h.pty.program.is_empty());
                assert!(h.pty.manual.is_empty());
            });
        }

        #[test]
        fn live_receipt_query_preserves_the_real_zero_byte_checkpoint_and_pending_writer() {
            with_host(|h| {
                let key = "prompt:live-receipt-query";
                let id = h.arm(key);
                let point = cached(h, id);
                assert!(matches!(point.1, SubmissionStage::ZeroBytes));
                assert!(point.4 && !point.5);
                h.child_output(b"\x1b[2J\x1b[HLater unclassified output");
                h.drain();
                assert!(h.transport.snapshot().screen_seq > point.3);
                let writer = h.pending_snapshot();
                let changes = h.fixture.conn.total_changes();
                let hooks = h.hooks.points.lock().unwrap().len();
                let reply = h
                    .receipt(ReceiptAction::Query {
                        operation_key: key.into(),
                    })
                    .expect("Query projects actual retained facts even while a writer is Armed");
                let InputControlReply::Receipt(ReceiptReply::Present {
                    input_id,
                    submission,
                }) = reply
                else {
                    panic!("actual retained input is Present")
                };
                assert_eq!(input_id, id);
                assert_eq!(submission.input_id, Some(id));
                assert_eq!(submission.status, SubmissionStatus::Uncertain);
                assert_eq!(submission.stage, SubmissionStage::ZeroBytes);
                assert_eq!(submission.output_seq, Some(point.3));
                assert!(matches!(
                    h.receipt(ReceiptAction::Query {
                        operation_key: "prompt:absent-receipt".into()
                    })
                    .unwrap(),
                    InputControlReply::Receipt(ReceiptReply::Missing)
                ));
                let mut stale = h.request("unused-receipt-key");
                stale.operation = InputControlOperation::Receipt(ReceiptAction::Query {
                    operation_key: key.into(),
                });
                stale.identity.owner_epoch += 1;
                assert!(h.handle(stale).is_err());
                assert!(
                    h.receipt(ReceiptAction::Reconcile {
                        input_id: id,
                        expected: storage::InputState::InProgress,
                        disposition: storage::InputDisposition::NotSubmitted,
                        evidence_ref: "fixture:active-writer-is-not-zero-proof".into(),
                    })
                    .is_err(),
                    "reconciliation preserves the actual Armed writer and its available permit"
                );
                assert!(
                    h.pending_snapshot() == writer,
                    "Query preserves exact request, bytes, phase and original deadline"
                );
                assert_eq!(cached(h, id), point);
                assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), point.0);
                assert_eq!(h.fixture.conn.total_changes(), changes);
                assert_eq!(h.hooks.points.lock().unwrap().len(), hooks);
                assert!(h.pty.offers.is_empty());
                h.fixture
                    .conn
                    .execute(
                        "UPDATE member_input_operations SET payload_digest=?1 WHERE input_id=?2",
                        rusqlite::params!["f".repeat(64), id],
                    )
                    .unwrap();
                assert!(
                    h.receipt(ReceiptAction::Query {
                        operation_key: key.into()
                    })
                    .is_err(),
                    "cached immutable identity must match its actual durable reservation"
                );
                h.fixture
                    .conn
                    .execute(
                        "UPDATE member_input_operations SET payload_digest=?1 WHERE input_id=?2",
                        rusqlite::params![point.0.payload_digest, id],
                    )
                    .unwrap();
                assert_eq!(
                    h.fixture
                        .conn
                        .execute(
                            "DELETE FROM member_input_operations WHERE input_id=?1",
                            [id]
                        )
                        .unwrap(),
                    1
                );
                let changes = h.fixture.conn.total_changes();
                assert!(
                    h.receipt(ReceiptAction::Query {
                        operation_key: key.into()
                    })
                    .is_err(),
                    "a retained attempt without its actual reservation is an invariant error"
                );
                assert!(h.pending_snapshot() == writer);
                assert_eq!(cached(h, id), point);
                assert_eq!(h.fixture.conn.total_changes(), changes);
                assert!(h.pty.offers.is_empty());
            });
        }

        #[test]
        fn live_receipt_reconciliation_uses_cas_rolls_back_and_keeps_real_stage_until_retirement() {
            with_host(|h| {
                let key = "prompt:live-receipt-partial";
                let id = h.arm(key);
                h.pty.short = Some(3);
                h.drain();
                assert!(h.advance().is_none());
                assert!(h.coordinator.pending.is_some());
                let written = cached(h, id);
                assert_eq!(written.1, SubmissionStage::Partial);
                assert_eq!(written.2, 3);
                h.pty.failure = Some(std::io::ErrorKind::BrokenPipe);
                let failure = (0..4)
                    .find_map(|_| {
                        h.drain();
                        match h.try_advance() {
                            Err(failure) => Some(failure),
                            Ok(None) => None,
                            Ok(Some(_)) => panic!("the pending suffix fails before submission"),
                        }
                    })
                    .expect("the subsequent PTY write fails within bounded drained turns");
                assert!(
                    failure
                        .source
                        .message()
                        .contains("injected PTY write failure")
                );
                let original = storage::get_input(&h.fixture.conn, id).unwrap();
                assert_eq!(original.state, storage::InputState::Uncertain);
                assert_eq!(original.stop_cause, Some(storage::StopCause::WriteFailed));
                let point = cached(h, id);
                assert_eq!(point.1, SubmissionStage::Partial);
                assert_eq!(point.2, 3);
                let offers = h.pty.offers.clone();
                let action = |expected| ReceiptAction::Reconcile {
                    input_id: id,
                    expected,
                    disposition: storage::InputDisposition::AbandonedUncertain,
                    evidence_ref: "fixture:observed-partial".into(),
                };
                let Err(stale) = h.receipt(action(storage::InputState::Accepted)) else {
                    panic!("actual state CAS rejects stale expected state")
                };
                assert!(
                    stale.source.to_string().contains("state"),
                    "{}",
                    stale.source
                );
                assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), original);
                assert_eq!(cached(h, id), point);
                h.fixture.conn.execute_batch("CREATE TRIGGER receipt_settlement_failure BEFORE UPDATE OF state ON member_input_operations WHEN NEW.state='settled' BEGIN SELECT RAISE(ABORT,'owned receipt settlement failure'); END").unwrap();
                let failed = h.receipt(action(storage::InputState::Uncertain));
                let removed = h
                    .fixture
                    .conn
                    .execute_batch("DROP TRIGGER receipt_settlement_failure");
                assert!(
                    failed.as_ref().is_err_and(|failure| failure
                        .source
                        .to_string()
                        .contains("owned receipt settlement failure")),
                    "settlement_error={:?}; trigger_cleanup={removed:?}",
                    failed.as_ref().err()
                );
                removed.unwrap();
                assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), original);
                assert_eq!(cached(h, id), point);
                assert!(
                    matches!(h.receipt(action(storage::InputState::Uncertain)).unwrap(), InputControlReply::Receipt(ReceiptReply::Settled { input_id }) if input_id == id)
                );
                let settled = storage::get_input(&h.fixture.conn, id).unwrap();
                assert_eq!(settled.state, storage::InputState::Settled);
                assert_eq!(
                    settled.disposition,
                    Some(storage::InputDisposition::AbandonedUncertain)
                );
                assert_eq!(
                    settled.evidence_ref.as_deref(),
                    Some("fixture:observed-partial")
                );
                let changes = h.fixture.conn.total_changes();
                assert!(
                    matches!(h.receipt(ReceiptAction::Reconcile { input_id: id, expected: storage::InputState::Settled, disposition: storage::InputDisposition::AbandonedUncertain, evidence_ref: "fixture:preserve-first-evidence".into() }).unwrap(), InputControlReply::Receipt(ReceiptReply::Settled { input_id }) if input_id == id)
                );
                assert!(
                    h.receipt(ReceiptAction::Reconcile {
                        input_id: id,
                        expected: storage::InputState::Settled,
                        disposition: storage::InputDisposition::Submitted,
                        evidence_ref: "fixture:conflicting-wire-disposition".into()
                    })
                    .is_err()
                );
                assert_eq!(h.fixture.conn.total_changes(), changes);
                assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), settled);
                let retained = cached(h, id);
                assert_eq!(
                    (retained.1, retained.2, retained.3),
                    (point.1, point.2, point.3)
                );
                let hooks = h.hooks.points.lock().unwrap().len();
                let InputControlReply::Receipt(ReceiptReply::Present {
                    input_id,
                    submission,
                }) = h
                    .receipt(ReceiptAction::Query {
                        operation_key: key.into(),
                    })
                    .unwrap()
                else {
                    panic!("settled cache retains its actual prior facts")
                };
                assert_eq!(input_id, id);
                assert_eq!(submission.status, SubmissionStatus::Rejected);
                assert_eq!(submission.stage, SubmissionStage::Partial);
                assert_eq!(submission.output_seq, Some(point.3));
                assert_eq!(h.hooks.points.lock().unwrap().len(), hooks);
                assert_retired(
                    h.receipt(ReceiptAction::Retire { input_id: id }).unwrap(),
                    id,
                );
                assert!(
                    !h.coordinator
                        .operations
                        .contains_key(&AttemptKey::Receipt(id))
                );
                let InputControlReply::Receipt(ReceiptReply::Present {
                    input_id,
                    submission,
                }) = h
                    .receipt(ReceiptAction::Query {
                        operation_key: key.into(),
                    })
                    .unwrap()
                else {
                    panic!("retired cache preserves durable Present history")
                };
                assert_eq!(input_id, id);
                assert_eq!(submission.input_id, Some(id));
                assert_eq!(submission.status, SubmissionStatus::Rejected);
                assert_eq!(submission.stage, SubmissionStage::Unknown);
                assert_eq!(submission.output_seq, None);
                let repeat = h.request(key);
                let InputControlReply::Submission(repeat) = h.handle(repeat).unwrap().unwrap()
                else {
                    panic!("consumed key returns its submission retry projection")
                };
                assert_eq!(repeat.status, SubmissionStatus::Rejected);
                assert_eq!(repeat.stage, SubmissionStage::ZeroBytes);
                assert!(h.coordinator.pending.is_none());
                assert_eq!(h.pty.offers, offers);
                assert_eq!(storage::get_input(&h.fixture.conn, id).unwrap(), settled);
                assert_eq!(h.hooks.count("reserved"), 1);
                assert_eq!(h.hooks.count("before"), 2);
                assert_eq!(h.hooks.count("after"), 2);
            });
        }

        fn cached(
            h: &Host,
            id: i64,
        ) -> (
            storage::InputOperation,
            SubmissionStage,
            u64,
            u64,
            bool,
            bool,
        ) {
            let retained = h
                .coordinator
                .operations
                .get(&AttemptKey::Receipt(id))
                .expect("actual retained reservation");
            (
                retained.operation.receipt().clone(),
                retained.stage,
                retained.written_bytes,
                retained.output_seq,
                retained.attempt_available,
                retained.leased,
            )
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
    fn clock_capture_equal_bracket_preserves_one_nanosecond() {
        let t = anchor();
        let clock = ScriptClock::one(sample(ms(t, 10), 1_000_000_000, ms(t, 10)));
        captured(ns(ms(t, 10), 1), &clock, 1_000_000_001);
        let origin = ScriptClock::one(sample(t, 0, t));
        captured(ns(t, 1), &origin, 1);
    }

    #[test]
    fn clock_capture_accepts_exact_unsigned_expiration_upper_bound() {
        let t = anchor();
        let clock = ScriptClock::one(sample(t, u64::MAX - 5, t));
        captured(ns(t, 5), &clock, u64::MAX);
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
    fn clock_capture_rejects_reversed_instant_bracket() {
        let t = anchor();
        let clock = ScriptClock::one(sample(ms(t, 30), 1_000_000_000, ms(t, 10)));
        one_failure(InputExpiration::capture(ms(t, 100), &clock), &clock, 0);
    }

    #[test]
    fn clock_capture_source_failure_consumes_one_sample_without_fallback() {
        let t = anchor();
        let clock = ScriptClock::new(vec![Err(unavailable()), Ok(sample(t, 1_000_000_000, t))]);
        one_failure(InputExpiration::capture(ms(t, 100), &clock), &clock, 1);
    }

    #[test]
    fn clock_receive_uses_earlier_instant_for_conservative_deadline() {
        let t = anchor();
        let expiration = expiration(t);
        let clock = ScriptClock::one(sample(ms(t, 1000), EXPIRATION - 2_000_000_000, ms(t, 1100)));
        received(&expiration, t, &clock, ms(t, 3000));
    }

    #[test]
    fn clock_receive_caps_expiration_at_original_five_second_admission() {
        let t = anchor();
        let expiration = expiration(t);
        let clock = ScriptClock::one(sample(ms(t, 1000), EXPIRATION - 9_000_000_000, ms(t, 1100)));
        received(&expiration, t, &clock, ms(t, 5000));
    }

    #[test]
    fn clock_receive_rejects_equal_or_past_monotonic_expiration() {
        for monotonic_ns in [EXPIRATION, EXPIRATION + 1] {
            let t = anchor();
            let expiration = expiration(t);
            let clock = ScriptClock::one(sample(ms(t, 1000), monotonic_ns, ms(t, 1100)));
            one_failure(expiration.receive(t, &clock), &clock, 0);
        }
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
    fn clock_receive_rejects_reversed_instant_bracket() {
        let t = anchor();
        let expiration = expiration(t);
        let clock = ScriptClock::one(sample(ms(t, 2000), EXPIRATION - 2_000_000_000, ms(t, 1000)));
        one_failure(expiration.receive(t, &clock), &clock, 0);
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

    #[test]
    fn clock_receive_reuses_immutable_expiration_without_phase_extension() {
        let t = anchor();
        let expiration = expiration(t);
        let clock = ScriptClock::new(vec![
            Ok(sample(ms(t, 1000), EXPIRATION - 2_000_000_000, ms(t, 1100))),
            Ok(sample(ms(t, 2000), EXPIRATION - 1_000_000_000, ms(t, 2100))),
            Ok(sample(ms(t, 3000), EXPIRATION, ms(t, 3100))),
        ]);
        assert_eq!(expiration.receive(t, &clock).unwrap(), ms(t, 3000));
        clock.consumed(1, 2);
        assert_eq!(expiration.monotonic_ns(), EXPIRATION);
        assert_eq!(expiration.receive(t, &clock).unwrap(), ms(t, 3000));
        clock.consumed(2, 1);
        assert_eq!(expiration.monotonic_ns(), EXPIRATION);
        assert!(expiration.receive(t, &clock).is_err());
        clock.consumed(3, 0);
        assert_eq!(expiration.monotonic_ns(), EXPIRATION);
    }

    #[test]
    fn clock_receive_preserves_positive_single_nanosecond() {
        let t = anchor();
        let expiration = expiration(t);
        let clock = ScriptClock::one(sample(ms(t, 1000), EXPIRATION - 1, ms(t, 1000)));
        received(&expiration, t, &clock, ns(ms(t, 1000), 1));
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
