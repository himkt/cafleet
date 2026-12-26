import Spec.Runner.Ordinary
import Spec.Runner.Delivery

namespace Runner.InputService

@[spec_entry] def settlementCheck (actual expected : Input.Row) (selected : Input.Disposition)
    (activeWriter attemptLeasedOrAvailable : Bool) : Except String Unit := do
  if activeWriter then throw "reconciliation requires no active input writer"
  if attemptLeasedOrAvailable then throw "reconciliation requires an unleased consumed attempt"
  if actual != expected then throw "input state changed"
  match actual with
  | .absent => throw "reconciliation requires an existing input receipt"
  | .settled prior =>
      if prior != selected then throw "settled input disposition changed"
  | _ => pure ()

private theorem appendTrace (first : Input.Trace identity source left middle)
    (second : Input.Trace identity middle right target) :
    Input.Trace identity source (left ++ right) target := by
  induction first with
  | nil => exact second
  | cons step _ ih => exact .cons step (ih second)

abbrev AttemptGroup := Nat × Nat

def groupCount (group : Option AttemptGroup) : Nat :=
  if group.isSome then 1 else 0

private theorem appendAttempts (left right : List Input.Event) :
    Input.attempts (left ++ right) = Input.attempts left + Input.attempts right := by
  simp [Input.attempts]

private theorem groupCount_or (left right : Option AttemptGroup)
    (bounded : groupCount right + groupCount left ≤ 1) :
    groupCount (left.or right) = groupCount right + groupCount left := by
  cases left <;> cases right <;> simp [groupCount] at bounded ⊢

structure Entry where
  key : OperationKey
  identity : Input.Identity
  current : Input.State
  history : List Input.Event
  reachable : Input.Trace identity (Input.initial identity) history current
  group : Option AttemptGroup := none
  groupExact : Input.attempts history = groupCount group
  payload : Submission
  deadline : Nat
  metadata : ReceiptMetadata := {}
  pendingProgram : Option Delivery.Program := none
  deferredAttemptStarted : Bool := false
  literal : Option ActiveWrite := none
  profile : Option Delivery.Program := none
  delivery : Option Delivery.Active := none
  literalCompletedAt : Option Nat := none
  closing : Option Closing := none
  verification : Option Verification := none
  submittedEpisode : Option Nat := none
  fatalDrainReason : Option String := none
  finishReason : Option String := none
  submitted : Bool := false
  awaitingRead : Bool := false
  finalizationRetryAt : Option Nat := none
  recordRead : Option Input.Row := none
  recordAttempted : Bool := false
  outputSequence : Option Nat := none
  retainedStage : Option Events.Stage := none


def Entry.receipt (entry : Entry) : Receipt := ⟨entry.key, entry.identity, entry.current.row, entry.metadata⟩

def Entry.active (entry : Entry) : Bool := entry.literal.isSome || entry.delivery.isSome

private def Entry.advanceGroup (entry : Entry)
    (transition : Input.Step entry.identity entry.current event next)
    (newGroup : Option AttemptGroup) (effectiveness : event.attempts = groupCount newGroup) :
    Entry := by
  let reached := appendTrace entry.reachable (.cons transition .nil)
  have attempts : Input.attempts (entry.history ++ [event]) =
      groupCount entry.group + groupCount newGroup := by
    rw [appendAttempts, entry.groupExact]
    simpa [Input.attempts] using effectiveness
  have bounded : groupCount entry.group + groupCount newGroup ≤ 1 :=
    attempts ▸ Input.atMostOneAttempt reached
  exact { entry with
    current := next
    history := entry.history ++ [event]
    reachable := reached
    group := newGroup.or entry.group
    groupExact := attempts.trans (groupCount_or _ _ bounded).symm }

def Entry.advance (entry : Entry) (transition : Input.Step entry.identity entry.current event next)
    (zero : event.attempts = 0 := by rfl) : Entry :=
  entry.advanceGroup transition none zero

inductive AdmissionGate where
  | unavailable | candidate | visibleInteraction | obscuredInteraction | composerEmpty | geometry | unknown
  deriving DecidableEq

structure AdmissionRetry where
  gate : AdmissionGate
  nextAt : Nat

structure PendingAdmission where
  key : OperationKey
  payload : Submission
  digest : String
  reason : String
  retry : Option AdmissionRetry := none

structure State where
  entries : List Entry := []
  fifo : List OperationKey := []
  nextInputId : Nat := 1
  pendingAdmission : Option PendingAdmission := none
  admissionFenced : Bool := false

def State.receipts (state : State) : List Receipt := state.entries.map Entry.receipt

def State.inputFenced (state : State) : Bool :=
  state.admissionFenced || state.entries.any fun entry => match entry.current.live with
    | .fenced => true
    | _ => false

def Entry.finalizing (entry : Entry) : Bool :=
  match entry.current.live with
  | .pending (.settle _) _ => true
  | _ => false

def State.bookkeepingPending (state : State) : Bool :=
  state.pendingAdmission.isSome || state.entries.any fun entry => entry.finalizing || entry.recordRead.isSome

private def State.unresolved (state : State) (owner : Lifecycle.Ownership) : Bool :=
  state.entries.any fun entry =>
    entry.key.database == owner.database && entry.key.run == owner.runId &&
      (entry.current.row == .inProgress || entry.current.row == .uncertain)

def State.entry (state : State) (key : OperationKey) : Option Entry :=
  state.entries.find? (fun entry => entry.key == key)

private def State.replace (state : State) (entry : Entry) : State :=
  { state with entries := state.entries.map (fun stored => if stored.key == entry.key then entry else stored) }

structure Context where
  scenario : Scenario
  snapshot : Terminal.Snapshot
  occurrence : Nat
  editorEligible : Input.Kind → Bool
  notificationOccupied : Bool
  synchronized : Bool
  manualPending : Bool
  fenced : Bool
  comparison : Submission → ComposerComparison := fun _ => .unreadable
  verifiedComposer : Input.Kind → Bool := fun _ => false
  editorFits : Submission → Bool := fun _ => true
  submitBytes : Input.Kind → List UInt8 := fun _ => [13]
  acquiredAt : Option Nat := none
  drainedChildOutput : Bool := false
  observerReady : Bool := true
  bareEditor : Option BareEditor := none
  activeEpisode : Option Nat := none
  measuredInteraction : Option (Nat × String) := none
  retainedInteraction : Delivery.Interaction := .clear
  fatalDrain : Option String := none
  deliveryCapability : Input.Kind → Delivery.Capability :=
    fun kind => Delivery.productionCapability scenario.backend none kind

private def Context.key (context : Context) (payload : Submission) : OperationKey :=
  ⟨context.scenario.owner.database, context.scenario.owner.runId, payload.operationKey⟩

private def Context.owns (context : Context) (turn : Turn) : Bool :=
  !turn.shutdown && !context.fenced && turn.owner == .verified context.scenario.owner

private def Context.drain (context : Context) (turn : Turn) : Bool :=
  context.synchronized && !context.manualPending && turn.paneLocked &&
    turn.drainedAt == some context.snapshot.screenSeq

private def Context.screen (context : Context) : Detector.Screen :=
  let frame := context.snapshot
  Detector.Screen.fromSnapshot frame frame.cols (some frame.cursor) (some frame.alternateScreen)

private def Context.structuralMenu (context : Context) : Bool :=
  Detector.nativeMenu context.scenario.backend context.screen

private def Context.interaction (context : Context) : Delivery.Interaction :=
  if context.retainedInteraction != .clear then context.retainedInteraction
  else if !(Detector.interactionMatches context.scenario.backend context.screen).isEmpty then .candidate
  else .clear

private def Context.deliveryInteraction (context : Context) : Delivery.Interaction :=
  let interaction := context.interaction
  if interaction == .clear && context.structuralMenu then .openForm else interaction

private def Context.admissionGate (context : Context) (kind : Input.Kind) : AdmissionGate :=
  if !context.observerReady then .unavailable else
  match context.interaction with
  | .candidate => .candidate
  | .openForm => .visibleInteraction
  | .obscured => .obscuredInteraction
  | .clear =>
    let geometry := Detector.geometry context.scenario.backend
    if context.editorEligible kind then .composerEmpty
    else if context.snapshot.rows < geometry.minRows || context.snapshot.cols < geometry.minCols then .geometry
    else .unknown

@[spec_entry] def verifyMeasuredInteraction (context : Context) (payload : Submission)
    (verification : Verification) (submittedEpisode : Option Nat) (acquiredAt now : Nat) : Bool := Id.run do
  let some (episode, ruleId) := context.measuredInteraction | return false
  unless submittedEpisode.all (· < episode) do return false
  let editor := Editor.inspect context.scenario.backend .member context.snapshot
  let literal := Editor.renderLiteral context.scenario.backend .member payload.kind payload.literal
  unless editor.measuredReplacement ruleId literal do return false
  return (Detector.verifySubmission verification.cutoff {} {
    acquiredAt
    evaluatedAt := now
    afterSubmitOutput := context.drainedChildOutput && verification.submittedSeq < context.snapshot.screenSeq
    healthy := context.observerReady
    retention := .clear
    suggestion := false
    bare := false
    blocking := true
    newMeasuredInteraction := true }).accepted

private def Context.selection (context : Context) (turn : Turn) (payload : Submission)
    (deadline : Nat) (earlier : Bool) : Except String Delivery.Selection :=
  Delivery.select (context.deliveryCapability payload.kind)
    ⟨context.scenario.backend, context.snapshot, context.deliveryInteraction, context.observerReady,
      earlier || context.notificationOccupied, deadline - turn.now⟩ payload.kind payload.literal

private def Context.stageObservation (context : Context) (turn : Turn) : Delivery.StageObservation :=
  ⟨turn.now, context.owns turn, turn.paneLocked,
    context.drain turn && !context.notificationOccupied, context.observerReady, context.deliveryInteraction⟩

private def Context.composerEligible (context : Context) (payload : Submission) : Bool :=
  context.deliveryInteraction == .clear &&
    ((context.deliveryCapability payload.kind).plan.isNone ||
      (context.editorEligible payload.kind && context.editorFits payload))

private def Context.check (context : Context) (turn : Turn) (state : State) (entry : Entry)
    (zero : Bool) : Input.Check :=
  let clear := context.deliveryInteraction == .clear
  let composerReady := match entry.pendingProgram with
    | some program => clear && (program.method == .fallback ||
        (context.editorEligible entry.payload.kind && context.editorFits entry.payload))
    | none => if entry.profile.isSome then
        clear && context.editorEligible entry.payload.kind && context.editorFits entry.payload
      else context.composerEligible entry.payload
  { observed := entry.identity
    now := turn.now
    exclusive := context.owns turn &&
      entry.key.database == context.scenario.owner.database &&
      entry.identity.run == context.scenario.owner.runId &&
      entry.identity.epoch == context.scenario.owner.epoch
    zeroBytes := zero
    fifoHead := state.fifo.head? == some entry.key
    unsuspended := if zero then clear && (!context.observerReady || composerReady) else !context.manualPending
    eligible := context.owns turn && !context.notificationOccupied && context.drain turn && composerReady &&
      (!zero || context.observerReady)
    paneLocked := turn.paneLocked
    synchronized := context.synchronized }

private inductive Prewrite where
  | ready (program : Delivery.Program)
  | wait
  | suspend (reason : String)
  | plainLimit

private def Prewrite.suspended : Prewrite → Bool
  | .suspend _ => true
  | _ => false

private def Prewrite.needsReread : Prewrite → Bool
  | .suspend _ | .plainLimit => true
  | _ => false

private def Context.prewrite (context : Context) (turn : Turn) (entry : Entry) :
    Except String Prewrite := do
  if let some reason := context.deliveryInteraction.reason then return .suspend reason
  if !context.observerReady then return .wait
  let kind := entry.payload.kind
  let current := context.deliveryCapability kind
  let pinned := entry.pendingProgram.or (entry.profile.or (entry.delivery.map (·.program)))
  if let some program := pinned then
    if let some evidence := turn.nativeCapability then
      let versionChanged := program.nativeVersion.any fun old => evidence.nativeVersion.any (· != old)
      if versionChanged || evidence.executableProfiles.contains kind != (program.method == .profile) then
        return .suspend "submission_plan_unavailable"
  let capability := match pinned with
    | none => current
    | some program =>
      let shipped := Delivery.productionCapability context.scenario.backend program.nativeVersion kind
      { shipped with
        plan := if program.method == .profile then shipped.plan else none
        verifiedComposer := program.verified }
  let observation : Delivery.Observation :=
    ⟨context.scenario.backend, context.snapshot, .clear, true,
      context.notificationOccupied, attemptDeadline 0 none⟩
  match ← Delivery.select capability observation kind entry.payload.literal with
  | .ready program =>
    if program.method == .profile then
      if !context.editorEligible kind then return .wait
      if !context.editorFits entry.payload then return .suspend "composer_too_small"
    return .ready program
  | .plainLimit _ => return if context.editorEligible kind then .plainLimit else .wait
  | .queued "earlier_input" | .queued "delivery_budget_exhausted" | .held _ => return .wait
  | .queued reason => return .suspend reason

private def Context.prewriteCheck (context : Context) (turn : Turn) (state : State)
    (entry : Entry) (assessment : Prewrite) : Input.Check :=
  { context.check turn state entry true with
    unsuspended := !assessment.suspended
    eligible := context.owns turn && context.drain turn &&
      (match assessment with | .ready _ => true | _ => false) }

private instance (check : Input.Check) (identity : Input.Identity) :
    Decidable (check.zero identity) := by
  unfold Input.Check.zero Input.Check.excludes
  infer_instance

private instance (check : Input.Check) (identity : Input.Identity) (deadline : Nat) :
    Decidable (check.writable identity deadline) := by
  unfold Input.Check.writable Input.Check.excludes
  infer_instance

private instance (change : Input.Change) (check : Input.Check) (deadline : Nat) :
    Decidable (change.due check deadline) := by
  cases change <;> unfold Input.Change.due <;> infer_instance

def State.authorizes (state : State) (request : WriteRequest) : Prop :=
  ∃ entry ∈ state.entries,
    request.target = .ordinary entry.key entry.identity.inputId ∧ entry.current.live.permit = true

structure EntryChange (old : Entry) where
  next : Entry
  suffix : List Input.Event
  sameKey : next.key = old.key
  sameIdentity : next.identity = old.identity
  samePrefix : next.history = old.history ++ suffix
  trace : Input.Trace old.identity old.current suffix next.current
  newGroup : Option AttemptGroup
  groupExtended : next.group = newGroup.or old.group
  groupAdded : Input.attempts suffix = groupCount newGroup

private def EntryChange.same (entry : Entry) : EntryChange entry :=
  ⟨entry, [], rfl, rfl, (List.append_nil _).symm, .nil, none, rfl, rfl⟩

private def EntryChange.stepGroup (entry : Entry) {event : Input.Event} {target : Input.State}
    (transition : Input.Step entry.identity entry.current event target) (group : Option AttemptGroup)
    (count : event.attempts = groupCount group) : EntryChange entry :=
  ⟨entry.advanceGroup transition group count, [event], rfl, rfl, rfl, .cons transition .nil,
    group, rfl, by simpa [Input.attempts] using count⟩

private def EntryChange.step (entry : Entry) {event : Input.Event} {target : Input.State}
    (transition : Input.Step entry.identity entry.current event target)
    (zero : event.attempts = 0 := by rfl) : EntryChange entry :=
  EntryChange.stepGroup entry transition none zero

private def EntryChange.update (change : EntryChange old) (next : Entry)
    (key : next.key = change.next.key) (identity : next.identity = change.next.identity)
    (history : next.history = change.next.history) (current : next.current = change.next.current)
    (sameGroup : next.group = change.next.group := by rfl) :
    EntryChange old :=
  ⟨next, change.suffix, key.trans change.sameKey, identity.trans change.sameIdentity,
    history.trans change.samePrefix, current.symm ▸ change.trace, change.newGroup,
    sameGroup.trans change.groupExtended, change.groupAdded⟩

private def EntryChange.trans (change : EntryChange old) (later : EntryChange change.next) :
    EntryChange old := by
  have size : Input.attempts later.next.history =
      Input.attempts old.history + groupCount change.newGroup + groupCount later.newGroup := by
    rw [later.samePrefix, change.samePrefix, appendAttempts, appendAttempts,
      change.groupAdded, later.groupAdded]
  have bounded := Input.atMostOneAttempt later.next.reachable
  rw [size] at bounded
  have groupsBound : groupCount change.newGroup + groupCount later.newGroup ≤ 1 := by omega
  exact ⟨later.next, change.suffix ++ later.suffix, later.sameKey.trans change.sameKey,
    later.sameIdentity.trans change.sameIdentity,
    by rw [later.samePrefix, change.samePrefix, List.append_assoc],
    appendTrace change.trace (change.sameIdentity ▸ later.trace),
    later.newGroup.or change.newGroup,
    by rw [later.groupExtended, change.groupExtended, Option.or_assoc],
    by rw [appendAttempts, change.groupAdded, later.groupAdded, groupCount_or _ _ groupsBound]⟩

def Entry.retire (entry : Entry) : Entry :=
  if entry.current.owner.isSome then
    { entry.advance Input.Step.crash with
      literal := none, profile := none, delivery := none, closing := none, verification := none,
      pendingProgram := none
      awaitingRead := false, finalizationRetryAt := none, recordRead := none }
  else entry

def retire (state : State) : State :=
  { state with entries := state.entries.map Entry.retire, fifo := [], pendingAdmission := none }

inductive TableEdit (before after : State) : Prop where
  | same (entries : after.entries = before.entries)
  | insert (fresh : Entry) (payload : Submission) (target epoch inputId : Nat) (created : Int)
      (checked : preflight fresh.key payload target epoch inputId created before.receipts =
        .ok (.new fresh.identity))
      (entries : after.entries = before.entries ++ [fresh])
  | replace (old : Entry) (stored : old ∈ before.entries) (edit : EntryChange old)
      (entries : after.entries =
        before.entries.map (fun stored => if stored.key == edit.next.key then edit.next else stored))
  | retired (entries : after.entries = (retire before).entries)

private inductive Emission (state : State) where
  | receipt (id : RequestId) (request : ReceiptRequest)
  | write (record : WriteRecord) (authority : state.authorizes record.request)
  | inputResult (key : OperationKey) (row : Input.Row) (diagnostic : Option String)
      (metadata : ReceiptMetadata := {})
  | diagnostic (message : String)
  | controlResult (key : OperationKey) (result : ReceiptControlResult)

private def Emission.toEffect : Emission state → Effect
  | .receipt id request => .request id (.receipt request)
  | .write record _ => .request record.requestId (.ptyWrite record.request)
  | .inputResult key row note metadata => .inputResult key row note metadata
  | .diagnostic message => .diagnostic message
  | .controlResult key result => .receiptControlResult key result

private def Emission.toWriteRecord : Emission state → Option WriteRecord
  | .write record _ => some record
  | _ => none

def _root_.Runner.WriteRecord.groupId (record : WriteRecord) : AttemptGroup :=
  (record.requestId.invocation, record.request.attempt)

def NoEffectiveWrites (writes : List WriteRecord) : Prop :=
  writes.filter WriteRecord.possiblyEffective = []

inductive EntryAccounting (old : Entry) (edit : EntryChange old) : List WriteRecord → Prop where
  | quiet (uncharged : edit.newGroup = none) (writes : NoEffectiveWrites records) :
      EntryAccounting old edit records
  | first (addressed : record.request.target = .ordinary old.key old.identity.inputId)
      (effective : record.possiblyEffective = true) (charged : edit.newGroup = some record.groupId)
      (unstarted : old.group = none) :
      EntryAccounting old edit [record]
  | continued (addressed : record.request.target = .ordinary old.key old.identity.inputId)
      (retained : old.group = some record.groupId) (uncharged : edit.newGroup = none) :
      EntryAccounting old edit [record]

inductive AccountingEdit (before after : State) : List WriteRecord → Prop where
  | same (entries : after.entries = before.entries) (writes : NoEffectiveWrites records) :
      AccountingEdit before after records
  | repeatWrite (entries : after.entries = before.entries) (old : Entry) (stored : old ∈ before.entries)
      (addressed : record.request.target = .ordinary old.key old.identity.inputId)
      (retained : old.group = some record.groupId) :
      AccountingEdit before after [record]
  | insert (fresh : Entry) (empty : fresh.group = none)
      (entries : after.entries = before.entries ++ [fresh]) (writes : NoEffectiveWrites records) :
      AccountingEdit before after records
  | replace (old : Entry) (stored : old ∈ before.entries) (edit : EntryChange old)
      (entries : after.entries =
        before.entries.map (fun stored => if stored.key == edit.next.key then edit.next else stored))
      (accounted : EntryAccounting old edit records) :
      AccountingEdit before after records
  | retired (entries : after.entries = (retire before).entries) (writes : NoEffectiveWrites records) :
      AccountingEdit before after records

private theorem EntryChange.noPrevious (edit : EntryChange old)
    (started : edit.newGroup = some group) : old.group = none := by
  have bounded := Input.atMostOneAttempt edit.next.reachable
  rw [edit.samePrefix, appendAttempts, old.groupExact, edit.groupAdded, started] at bounded
  cases prior : old.group
  · rfl
  · simp [prior, groupCount] at bounded

private structure ChangeSet (before : State) where
  after : State
  edit : TableEdit before after
  effects : List (Emission before)
  accounted : AccountingEdit before after (effects.filterMap Emission.toWriteRecord)

private def ChangeSet.same (state : State) (effects : List (Emission state) := [])
    (quiet : NoEffectiveWrites (effects.filterMap Emission.toWriteRecord) := by rfl) :
    ChangeSet state :=
  ⟨state, .same rfl, effects, .same rfl quiet⟩

private def ChangeSet.retired (state : State) : ChangeSet state :=
  ⟨retire state, .retired rfl, [], .retired rfl rfl⟩

private def ChangeSet.replace (state : State) (old : Entry) (stored : old ∈ state.entries)
    (edit : EntryChange old) (effects : List (Emission state) := []) (fifo := state.fifo)
    (charge : edit.newGroup = none := by rfl)
    (quiet : NoEffectiveWrites (effects.filterMap Emission.toWriteRecord) := by rfl) :
    ChangeSet state :=
  ⟨{ state.replace edit.next with fifo }, .replace old stored edit rfl, effects,
    .replace old stored edit rfl (.quiet charge quiet)⟩

private def ChangeSet.written (state : State) (old : Entry) (stored : old ∈ state.entries) (screenSeq : Nat)
    (edit : EntryChange old) (record : WriteRecord) (authority : state.authorizes record.request)
    (accounted : EntryAccounting old edit [record]) :
    ChangeSet state := by
  let updated := edit.update { edit.next with outputSequence := some screenSeq } rfl rfl rfl rfl
  have appended : EntryAccounting old updated [record] := by
    cases accounted with
    | quiet uncharged writes => exact .quiet uncharged writes
    | first target effective charged unstarted => exact .first target effective charged unstarted
    | continued target retained uncharged => exact .continued target retained uncharged
  exact ⟨state.replace updated.next, .replace old stored updated rfl, [.write record authority],
    .replace old stored updated rfl appended⟩

private def ChangeSet.repeated (state : State) (old : Entry) (stored : old ∈ state.entries)
    (record : WriteRecord) (target : record.request.target = .ordinary old.key old.identity.inputId)
    (permit : old.current.live.permit = true) (retained : old.group = some record.groupId) :
    ChangeSet state :=
  ⟨state, .same rfl, [.write record ⟨old, stored, target, permit⟩],
    .repeatWrite rfl old stored target retained⟩

private def replyTo (context : Context) (turn : Turn) (request : Request) :
    RequestId × Response :=
  let id := RequestId.mk context.scenario.invocation context.occurrence
  let reply := turn.replies.find? (fun reply => reply.id == id && reply.request == request)
  (id, reply.elim .noResponse Reply.response)

private structure ReceiptExchange where
  id : RequestId
  request : ReceiptRequest
  response : Response

private def exchange (context : Context) (turn : Turn) (request : ReceiptRequest) : ReceiptExchange :=
  let (id, response) := replyTo context turn (.receipt request)
  ⟨id, request, response⟩

private def authorizeWrite (entry : Entry) (request : WriteRequest) :
    Except String (PLift (request.target = .ordinary entry.key entry.identity.inputId)) :=
  if target : request.target = .ordinary entry.key entry.identity.inputId then
    .ok ⟨target⟩
  else .error "ordinary PTY request target changed"

private def transaction : Response → TransactionResult
  | .storage outcome => outcome
  | _ => .failed

private def settling : Input.Change → Bool
  | .settle _ => true
  | _ => false

private def pendingLiteral (context : Context) (entry : Entry) (attempt : Nat) : ActiveWrite :=
  let target := WriteTarget.ordinary entry.key entry.identity.inputId
  let literal := ordinaryLiteral context.scenario.backend context.snapshot entry.payload.kind entry.payload.literal
  ⟨target, attempt, literal, 0, entry.deadline⟩

def selectionMetadata (before : ReceiptMetadata) (program : Delivery.Program) : ReceiptMetadata :=
  before.select (match program.method with | .profile => .profile | .fallback => .fallback) program.reason

def stopMetadata (entry : Entry) : ReceiptMetadata :=
  let cause : Events.StopCause := match entry.finishReason with
    | some "interaction_open" => .interactionOpen
    | some "interaction_candidate" => .interactionCandidate
    | some "literal_mismatch" => .literalMismatch
    | some "composer_clipped" => .composerClipped
    | some "composer_unreadable" => .composerUnreadable
    | some "submit_unconfirmed" => .submitUnconfirmed
    | some "deadline_expired" | some "delivery_budget_exhausted" => .deadlineExpired
    | some "short_write" => .shortWrite
    | some "runner_stopped" => .runnerStopped
    | _ => .writeFailed
  { entry.metadata with stopCause := some cause }

private def startDelivery (context : Context) (turn : Turn) (entry : Entry)
    (program : Delivery.Program) : Entry :=
  let fallback := program.method == .fallback
  { entry with
    literal := if fallback then none else some (pendingLiteral context entry context.occurrence)
    profile := if fallback then none else some program
    delivery := if fallback then some (Delivery.Active.start program entry.key entry.identity.inputId
      context.occurrence turn.now entry.deadline) else none }

private def inputResult (entry : Entry) (reason : Option String := none) : Emission state :=
  .inputResult entry.key entry.current.row reason entry.metadata

private def hold (key : OperationKey) (reason : String) : Emission state :=
  .inputResult key .absent (some reason)

private def reconcileAdmission (state : State) (context : Context) (turn : Turn)
    (pending : PendingAdmission) : Except String (ChangeSet state) := do
  let gate := context.admissionGate pending.payload.kind
  if pending.retry.any (fun retry => retry.gate == gate && turn.now < retry.nextAt) then
    return .same state
  let exchanged := exchange context turn (.lookupAdmission pending.key)
  let effect := Emission.receipt exchanged.id exchanged.request
  let cleared := {state with pendingAdmission := none}
  let fenced : ChangeSet state :=
    ⟨{cleared with admissionFenced := true}, .same rfl,
      [effect, .diagnostic "deferred reservation lookup conflicts with the pending request"], .same rfl rfl⟩
  let lookup := match exchanged.response with
    | .receipt none _ => Input.DeferredAdmissionLookup.absent
    | .receipt (some (identity, .ready)) metadata =>
      if identity.digest == pending.digest && identity.inputId > 0 &&
          !state.entries.any (fun entry => entry.identity.inputId == identity.inputId) &&
          metadata.deferred.any (fun (_, reason) => reason == pending.reason) &&
          metadata.method.isNone && metadata.reason.isNone && metadata.stopCause.isNone then
        .ready identity.inputId
      else .conflict
    | .receipt (some _) _ => .conflict
    | _ => .unavailable
  match Input.resolveDeferredAdmission .back lookup with
  | .retain =>
    let waiting := {state with pendingAdmission := some {pending with retry := some ⟨gate, turn.now + 100⟩}}
    return ⟨waiting, .same rfl, [effect], .same rfl rfl⟩
  | .discard => return ⟨cleared, .same rfl, [effect], .same rfl rfl⟩
  | .fence => return fenced
  | .enqueue id position =>
    let .receipt (some (observed, .ready)) metadata := exchanged.response
      | throw "ready admission requires an observed receipt"
    let target := context.scenario.recipient.toNat
    let epoch := context.scenario.owner.epoch
    match checked : preflight pending.key pending.payload target epoch id observed.createdAt state.receipts with
    | .ok (.new identity) =>
      if identity != observed then return fenced
      let fresh : Entry := {
        key := pending.key, identity, payload := pending.payload, deadline := 0, metadata
        current := Input.initial identity, history := [], reachable := .nil, groupExact := rfl }
      let queued := fresh.advance (.enqueue (g := context.check turn state fresh true) rfl)
      let fifo := match position with
        | .front => pending.key :: state.fifo
        | .back => state.fifo ++ [pending.key]
      return ⟨{cleared with entries := state.entries ++ [queued], fifo, nextInputId := max state.nextInputId (id + 1)},
        .insert queued pending.payload target epoch id observed.createdAt checked rfl, [effect],
        .insert queued rfl rfl rfl⟩
    | _ => return fenced

private def terminalZeroByte (entry : Entry) (reason : String) : Entry :=
  { entry with
    payload := { entry.payload with literal := "" }
    literal := none
    profile := none
    delivery := none
    pendingProgram := none
    awaitingRead := false
    finishReason := some reason }

private def Entry.resetDeferredAttempt (entry : Entry) : Entry :=
  { entry with
    deadline := 0
    deferredAttemptStarted := false
    pendingProgram := none
    awaitingRead := false }

private def intake (state : State) (context : Context) (turn : Turn)
    (payload : Submission) : Except String (ChangeSet state) := do
  let key := context.key payload
  let deadline := min payload.expires (turn.now + 5000)
  match checked : preflight key payload context.scenario.recipient.toNat context.scenario.owner.epoch
      state.nextInputId (Int.ofNat turn.now) state.receipts with
  | .error failure => throw failure
  | .ok (.bound receipt same) =>
      return .same state [.inputResult key receipt.row
        (if same then none else some "conflicting input operation key reuse")
        (if same then receipt.metadata else {})]
  | .ok .capacity => return .same state [hold key "input receipt cache is at capacity"]
  | .ok (.new identity) =>
    if deadline ≤ turn.now || !context.owns turn || !context.synchronized then
      return .same state [hold key "ordinary input is held before insertion"]
    let entry : Entry := {
      key, identity, payload, deadline
      current := Input.initial identity, history := [], reachable := .nil, groupExact := rfl }
    let check := context.check turn state entry true
    let selection ← context.selection turn payload deadline
      (!state.fifo.isEmpty || state.unresolved context.scenario.owner)
    let commit (fresh : Entry) (sameKey : fresh.key = key) (sameIdentity : fresh.identity = identity)
        (empty : fresh.group = none) (effects : List (Emission state))
        (quiet : NoEffectiveWrites (effects.filterMap Emission.toWriteRecord)) (fifo := state.fifo) :
        ChangeSet state :=
      ⟨{ state with entries := state.entries ++ [fresh], nextInputId := state.nextInputId + 1, fifo },
        .insert fresh payload _ _ _ _ (by rw [sameKey, sameIdentity]; exact checked) rfl,
        effects, .insert fresh empty rfl quiet⟩
    if let .plainLimit detail := selection then return .same state [hold key detail]
    if let .held reason := selection then return .same state [hold key reason]
    if let .ready program := selection then
      if writable : check.writable identity deadline then
        let metadata := selectionMetadata entry.metadata program
        let exchanged := exchange context turn (.insert identity .immediate metadata)
        let effect : Emission state := .receipt exchanged.id exchanged.request
        let response := exchanged.response
        if response == .processLost then return .same state [effect]
        match transaction response with
        | .committed =>
            let inserted := entry.advance (.immediate (g := check) writable)
            return commit (startDelivery context turn { inserted with metadata } program) rfl rfl rfl [effect] rfl
        | .lostReply true =>
          let inserted := entry.advance (.lostInsert (g := check) rfl .immediate true)
          let entry := { inserted with metadata }
          return commit entry rfl rfl rfl [effect, inputResult entry (some "receipt insertion reply lost")] rfl
        | _ => return .same state [effect, hold key "ordinary input insertion did not commit"]
    let reason := match selection with
      | .queued reason => reason
      | _ => if !turn.paneLocked then "pane_input_busy"
        else if !context.drain turn then "observer_unavailable" else "composer_busy"
    let metadata := entry.metadata.enqueue turn.wallStamp reason
    let exchanged := exchange context turn (.insert identity .deferred metadata)
    let effect : Emission state := .receipt exchanged.id exchanged.request
    let response := exchanged.response
    if response == .processLost then return .same state [effect]
    if response == .noResponse || response == .storage (.lostReply false) then
      let pending := {state with pendingAdmission := some {key, payload, digest := identity.digest, reason}}
      return ⟨pending, .same rfl, [effect, hold key "deferred reservation lookup is pending"], .same rfl rfl⟩
    match transaction response with
    | .committed =>
        let inserted := entry.advance (.enqueue (g := check) rfl)
        let entry := { inserted with metadata }
        return commit entry rfl rfl rfl [effect, inputResult entry] rfl (state.fifo ++ [key])
    | .lostReply true =>
        let inserted := entry.advance (.lostInsert (g := check) rfl .deferred true)
        let entry := { inserted with metadata, awaitingRead := true }
        return commit entry rfl rfl rfl [effect, inputResult entry (some "receipt insertion reply lost")]
          rfl (state.fifo ++ [key])
    | _ => return .same state [effect, hold key "ordinary input insertion did not commit"]

private def begin (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (source : entry.current = Input.owned entry.identity .ready .queued) :
    Except String (ChangeSet state) := do
  if state.unresolved context.scenario.owner then return .same state
  let assessment ← context.prewrite turn entry
  if assessment.suspended then
    if !entry.deferredAttemptStarted then return .same state
    let edit := EntryChange.same entry
    return .replace state entry stored (edit.update entry.resetDeferredAttempt rfl rfl rfl rfl)
  if !entry.deferredAttemptStarted && (context.notificationOccupied || context.manualPending) then
    return .same state
  let deadline := if entry.deferredAttemptStarted then entry.deadline else attemptDeadline turn.now none
  let started := { entry with deadline, deferredAttemptStarted := true }
  let check := context.prewriteCheck turn state entry assessment
  let refusal := match assessment with
    | .plainLimit => some "plain_limit_exceeded"
    | _ => if turn.now < deadline then none
      else if !turn.paneLocked then some "pane_input_busy"
      else if !context.observerReady || !context.synchronized then some "observer_unavailable"
      else some "delivery_budget_exhausted"
  if let some reason := refusal then
    if proof : check.zero entry.identity then
      let transition : Input.Step entry.identity entry.current (.retain (.settle .ready))
          (Input.owned entry.identity .ready (.pending (.settle .ready) check.now)) := by
        rw [source]
        exact .cancelQueued proof
      let edit := EntryChange.step entry transition
      let updated := terminalZeroByte { edit.next with deadline, deferredAttemptStarted := true } reason
      return .replace state entry stored (edit.update updated rfl rfl rfl rfl)
  if let .ready program := assessment then
    if program.minimumAttemptMs ≤ deadline - turn.now then
      if guard : check.writable entry.identity deadline ∧ check.fifoHead = true then
        let transition : Input.Step entry.identity entry.current (.retain .beginAttempt)
            (Input.owned entry.identity .ready (.pending .beginAttempt deadline)) := by
          rw [source]
          exact .beginAttempt guard.2 guard.1
        let edit := EntryChange.step entry transition
        let updated := { edit.next with deadline, deferredAttemptStarted := true }
        return .replace state entry stored (edit.update updated rfl rfl rfl rfl)
  return .replace state entry stored ((EntryChange.same entry).update started rfl rfl rfl rfl)

private def finalizationWaitMs (change : Input.Change) : Nat :=
  if settling change then 1000 else 0

private def retryFinalizationAt (change : Input.Change) (now : Nat) : Option Nat :=
  if settling change then some (now + 100) else none

private def receiptEffects (exchanged : ReceiptExchange) (diagnostic : Option String) : List (Emission state) :=
  .receipt exchanged.id exchanged.request :: diagnostic.toList.map Emission.diagnostic

private theorem receiptEffects_quiet (exchanged : ReceiptExchange) (diagnostic : Option String) :
    NoEffectiveWrites ((receiptEffects exchanged diagnostic : List (Emission state)).filterMap Emission.toWriteRecord) := by
  cases diagnostic <;> rfl

private def fenceBookkeeping (state : State) (entry : Entry) (stored : entry ∈ state.entries)
    (inactive : entry.current.live.permit = false) (failure : Input.BookkeepingFailure)
    (exchanged : ReceiptExchange) (reason : String) : ChangeSet state :=
  let edit := EntryChange.step entry (Input.Step.bookkeepingFence failure inactive)
  let halted := { edit.next with
    literal := none, profile := none, delivery := none, closing := none
    pendingProgram := none, verification := none, awaitingRead := false
    finalizationRetryAt := none, recordRead := none }
  .replace state entry stored (edit.update halted rfl rfl rfl rfl)
    [ .receipt exchanged.id exchanged.request, .diagnostic s!"input {entry.identity.inputId}: {reason}" ]

private def confirmReadyHandoff (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (source : entry.current = Input.owned entry.identity .ready .queued) : ChangeSet state := Id.run do
  let exchanged := exchange context turn (.read entry.identity)
  let effect := Emission.receipt exchanged.id exchanged.request
  let halt := fenceBookkeeping state entry stored (by rw [source]; rfl)
  match exchanged.response with
  | .receipt (some (identity, row)) metadata =>
    if identity != entry.identity || row != .ready || metadata != entry.metadata then
      return halt .conflicting exchanged "queued receipt conflicts with its expected row, identity or metadata"
    let next := { entry with awaitingRead := false }
    return .replace state entry stored ((EntryChange.same entry).update next rfl rfl rfl rfl) [effect]
  | .receipt none _ => return halt .missing exchanged "queued receipt is missing"
  | _ => return .same state [effect]

private def deferredChange (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (change : Input.Change) (deadline : Nat) (assessment : Prewrite)
    (source : entry.current = Input.owned entry.identity change.source (.pending change deadline)) :
    Except String (ChangeSet state) := do
  let check := context.prewriteCheck turn state entry assessment
  if guard : check.zero entry.identity ∧ change.due check deadline then
    let proposal ← match change with
      | .beginAttempt =>
        match assessment with
        | .ready program => pure (if check.eligible && program.minimumAttemptMs ≤ deadline - turn.now
            then some (selectionMetadata entry.metadata program, some program) else none)
        | _ => pure none
      | .restore => pure (some (entry.metadata.clearSelection, none))
      | .settle _ =>
        let some reason := entry.finishReason | throw "deferred finalization has no stop reason"
        pure (some (entry.metadata.cancel reason, none))
    let some (metadata, program) := proposal | return .same state
    let exchanged := exchange context turn (.deferred entry.identity change metadata (finalizationWaitMs change))
    let response := exchanged.response
    let stepTo := fun next event (transition :
        Input.Step entry.identity (Input.owned entry.identity change.source (.pending change deadline))
          event next) (zero : event.attempts = 0) => EntryChange.step entry (source.symm ▸ transition) zero
    let save (edit : EntryChange entry) (quiet : edit.newGroup = none) (committed awaitingRead : Bool)
        (retryAt : Option Nat) (diagnostic : Option String := none) : ChangeSet state :=
      let updated := { edit.next with
        awaitingRead, finalizationRetryAt := retryAt
        metadata := if committed then metadata else entry.metadata
        pendingProgram := if committed then program else entry.pendingProgram }
      .replace state entry stored (edit.update updated rfl rfl rfl rfl) (receiptEffects exchanged diagnostic)
        (charge := quiet) (quiet := receiptEffects_quiet exchanged diagnostic)
    match response with
    | .storage .committed => return save (stepTo _ _ (.commit guard.1 guard.2) rfl) rfl true true none
    | .storage (.lostReply true) => return save (stepTo _ _ (.lostAck guard.1 guard.2) rfl) rfl true true none
    | .storage (.lostReply false) => return save (stepTo _ _ (.lostSource guard.1 guard.2) rfl) rfl false true none
    | .storage .contention | .storage .rolledBack | .noResponse | .outstanding =>
      let diagnostic := if settling change then some s!"input {entry.identity.inputId} result is pending storage"
        else none
      return save (stepTo _ _ (.rollback guard.1 guard.2) rfl) rfl false
        (response == .noResponse || response == .outstanding) (retryFinalizationAt change turn.now) diagnostic
    | _ =>
      return fenceBookkeeping state entry stored (by rw [source]; rfl) .permanent exchanged
        "deferred receipt transaction failed permanently"
  return .same state

private def deferredRecovery (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (row : Input.Row) (change : Input.Change) (deadline : Nat) (assessment : Prewrite)
    (source : entry.current = Input.owned entry.identity row (.pending change deadline)) :
    Except String (ChangeSet state) := do
  let check := context.prewriteCheck turn state entry assessment
  let exchanged := exchange context turn (.read entry.identity (finalizationWaitMs change))
  let effect : Emission state := .receipt exchanged.id exchanged.request
  let response := exchanged.response
  let save := fun next (quiet : next.newGroup = none) => ChangeSet.replace state entry stored next [effect] (charge := quiet)
  let advance := fun next event (transition :
      Input.Step entry.identity (Input.owned entry.identity row (.pending change deadline))
        event next) (zero : event.attempts = 0) => EntryChange.step entry (source.symm ▸ transition) zero
  let halt := fenceBookkeeping state entry stored (by rw [source]; rfl)
  let .receipt (some (actual, observed)) metadata := response
    | match response with
      | .receipt none _ => return halt .missing exchanged "deferred receipt is missing"
      | .processLost => return halt .permanent exchanged "deferred receipt owner was lost"
      | _ =>
        let edit := advance _ _ .unavailable rfl
        let retryAt := retryFinalizationAt change turn.now
        let updated := { edit.next with finalizationRetryAt := retryAt }
        let diagnostic := if settling change then some s!"input {entry.identity.inputId} result is pending storage"
          else none
        return .replace state entry stored (edit.update updated rfl rfl rfl rfl) (receiptEffects exchanged diagnostic)
          (quiet := receiptEffects_quiet exchanged diagnostic)
  if actual ≠ entry.identity || observed ≠ row || metadata ≠ entry.metadata ||
      (observed ≠ change.source && observed ≠ change.destination) then
    return halt .conflicting exchanged "deferred receipt conflicts with its expected row, identity or metadata"
  if cancel : check.zero entry.identity ∧ deadline ≤ check.now ∧
      (change = .beginAttempt ∨ change = .restore) then
    if ready : row = .ready then
      let temporary : Input.Step entry.identity
          (Input.owned entry.identity row (.pending change deadline)) .expire
          (Input.owned entry.identity .ready (.pending (.settle .ready) deadline)) := by
        rw [ready]
        refine .expire (src := .ready) cancel.1 cancel.2.1 cancel.2.2 ?_
        rcases cancel.2.2 with h | h
        · exact Or.inl (by rw [h]; rfl)
        · exact Or.inr (by rw [h]; rfl)
      let edit := advance _ _ temporary rfl
      return save (edit.update (terminalZeroByte edit.next "storage_unavailable") rfl rfl rfl rfl) rfl
    if running : row = .inProgress then
      let temporary : Input.Step entry.identity
          (Input.owned entry.identity row (.pending change deadline)) .expire
          (Input.owned entry.identity .inProgress (.pending (.settle .inProgress) deadline)) := by
        rw [running]
        refine .expire (src := .inProgress) cancel.1 cancel.2.1 cancel.2.2 ?_
        rcases cancel.2.2 with h | h
        · exact Or.inr (by rw [h]; rfl)
        · exact Or.inl (by rw [h]; rfl)
      let edit := advance _ _ temporary rfl
      return save (edit.update (terminalZeroByte edit.next "storage_unavailable") rfl rfl rfl rfl) rfl
  if let .plainLimit := assessment then
    if settle : check.zero entry.identity ∧ change = .beginAttempt then
      if ready : row = .ready then
        let transition : Input.Step entry.identity
            (Input.owned entry.identity row (.pending change deadline)) (.retain (.settle .ready))
            (Input.owned entry.identity .ready (.pending (.settle .ready) deadline)) := by
          rw [ready, settle.2]
          exact .cancelPendingBegin (src := .ready) settle.1 (Or.inl rfl)
        let edit := advance _ _ transition rfl
        return save (edit.update (terminalZeroByte edit.next "plain_limit_exceeded") rfl rfl rfl rfl) rfl
      if running : row = .inProgress then
        let transition : Input.Step entry.identity
            (Input.owned entry.identity row (.pending change deadline)) (.retain (.settle .inProgress))
            (Input.owned entry.identity .inProgress (.pending (.settle .inProgress) deadline)) := by
          rw [running, settle.2]
          exact .cancelPendingBegin (src := .inProgress) settle.1 (Or.inr rfl)
        let edit := advance _ _ transition rfl
        return save (edit.update (terminalZeroByte edit.next "plain_limit_exceeded") rfl rfl rfl rfl) rfl
  if suspended : check.zero entry.identity ∧ check.now < deadline ∧ check.unsuspended = false then
    if beginning : change = .beginAttempt then
      if ready : row = .ready then
        let transition : Input.Step entry.identity
            (Input.owned entry.identity row (.pending change deadline)) .suspend
            (Input.owned entry.identity .ready .queued) := by
          rw [ready, beginning]
          exact .suspendQueued suspended.1 suspended.2.1 suspended.2.2
        let edit := advance _ _ transition rfl
        return save (edit.update edit.next.resetDeferredAttempt rfl rfl rfl rfl) rfl
      if running : row = .inProgress then
        let transition : Input.Step entry.identity
            (Input.owned entry.identity row (.pending change deadline)) .suspend
            (Input.owned entry.identity .inProgress (.pending .restore deadline)) := by
          rw [running, beginning]
          exact .suspendBegin suspended.1 suspended.2.1 suspended.2.2
        let edit := advance _ _ transition rfl
        let updated := { edit.next with awaitingRead := false, pendingProgram := none }
        return save (edit.update updated rfl rfl rfl rfl) rfl
  if original : row = change.source then
    return save ((EntryChange.same entry).update { entry with awaitingRead := false } rfl rfl rfl rfl) rfl
  match selected : change with
  | .beginAttempt =>
    if branch : row = .inProgress then
      if guard : check.writable entry.identity deadline then
        let some program := entry.pendingProgram
          | return halt .conflicting exchanged "committed deferred begin has no pinned delivery plan"
        let transition : Input.Step entry.identity
            (Input.owned entry.identity row (.pending .beginAttempt deadline)) .confirmBegin
            (Input.owned entry.identity .inProgress (.armed .deferred deadline)) := by
          rw [branch]
          exact .confirmBegin guard
        let edit := advance _ _ (by rw [selected]; exact transition) rfl
        let updated := startDelivery context turn { edit.next with awaitingRead := false, pendingProgram := none } program
        return save (edit.update updated rfl rfl rfl rfl) rfl
  | .restore =>
    if branch : row = .ready then
      if guard : check.zero entry.identity ∧ check.now < deadline then
        let transition : Input.Step entry.identity
            (Input.owned entry.identity row (.pending .restore deadline)) .confirmRestore
            (Input.owned entry.identity .ready .queued) := by
          rw [branch]
          exact .confirmRestore guard.1 guard.2
        let edit := advance _ _ (by rw [selected]; exact transition) rfl
        return save (edit.update edit.next.resetDeferredAttempt rfl rfl rfl rfl) rfl
  | .settle prior =>
    if branch : row = .settled .notSubmitted then
      let transition : Input.Step entry.identity
          (Input.owned entry.identity row (.pending (.settle prior) deadline)) .publish
          (Input.owned entry.identity (.settled .notSubmitted) .cached) := by
        rw [branch]
        exact .publish (g := check) rfl
      let edit := advance _ _ (by rw [selected]; exact transition) rfl
      let updated := { edit.next with awaitingRead := false }
      return .replace state entry stored (edit.update updated rfl rfl rfl rfl)
        [effect, inputResult updated updated.finishReason] (state.fifo.filter (· != entry.key))
  return .same state [effect]

private def serviceDeferred (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries) (row : Input.Row) (change : Input.Change) (deadline : Nat)
    (source : entry.current = Input.owned entry.identity row (.pending change deadline)) :
    Except String (ChangeSet state) := do
  if entry.finalizationRetryAt.any (turn.now < ·) then return .same state
  let assessment ← if change == .beginAttempt then context.prewrite turn entry else pure .wait
  if original : row = change.source ∧ entry.awaitingRead = false ∧
      (turn.now < deadline ∨ settling change = true) ∧ assessment.needsReread = false then
    return ← deferredChange state context turn entry stored change deadline assessment
      (by simpa [original.1] using source)
  deferredRecovery state context turn entry stored row change deadline assessment source

private def writeResult : Response → WriteResult
  | .write result => result
  | .processLost | .noResponse | .outstanding => .possibleIO
  | _ => .failed

private def checkWriteGroup (entry : Entry) (id : RequestId) (request : WriteRequest) :
    Except String (PLift (entry.group = some (id.invocation, request.attempt))) :=
  if same : entry.group = some (id.invocation, request.attempt) then .ok ⟨same⟩
  else .error "ordinary PTY write changed its pinned attempt group"

private def pauseFallbackFirst (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries) (path : Input.Path) (deadline : Nat)
    (source : entry.current = Input.owned entry.identity .inProgress (.armed path deadline))
    (reason : String) (requeue : Bool) : ChangeSet state := Id.run do
  let check := context.check turn state entry true
  let replace := fun edit (charge : edit.newGroup = none) =>
    ChangeSet.replace state entry stored edit (charge := charge)
  if zero : check.zero entry.identity then
    match selected : path with
    | .immediate =>
      have source : entry.current = Input.owned entry.identity .inProgress (.armed .immediate deadline) :=
        selected ▸ source
      if requeue then
        let metadata := entry.metadata.enqueue turn.wallStamp reason
        let exchanged := exchange context turn (.record entry.identity .ready metadata)
        let effect : Emission state := .receipt exchanged.id exchanged.request
        let response := exchanged.response
        let stepTo := fun next event (transition : Input.Step entry.identity
          (Input.owned entry.identity .inProgress (.armed .immediate deadline)) event next)
          (uncharged : event.attempts = 0) => EntryChange.step entry (source.symm ▸ transition) uncharged
        match transaction response with
        | .committed =>
          let edit := stepTo _ _ (.requeueImmediate zero) rfl
          let next := { edit.next with
            metadata
            literal := none
            profile := none
            delivery := none
            pendingProgram := none }
          return .replace state entry stored (edit.update next rfl rfl rfl rfl)
            [effect, inputResult next (some reason)]
            (entry.key :: state.fifo)
        | .lostReply committed =>
          let edit := stepTo _ _ (.lostRequeue zero committed) rfl
          let next := { edit.next with
            metadata := if committed then metadata else entry.metadata
            literal := none
            profile := none
            delivery := none
            pendingProgram := none
            awaitingRead := committed }
          return .replace state entry stored (edit.update next rfl rfl rfl rfl) [effect,
            inputResult next (some "receipt requeue reply lost")]
            (if committed then entry.key :: state.fifo else state.fifo)
        | _ => return .same state [effect]
      let edit := EntryChange.step entry (source.symm ▸ Input.Step.stopImmediate (d := deadline) zero)
      let next := { edit.next with
        literal := none
        profile := none
        delivery := none
        pendingProgram := none
        finishReason := some reason }
      return replace (edit.update next rfl rfl rfl rfl) rfl
    | .deferred =>
      have source : entry.current = Input.owned entry.identity .inProgress (.armed .deferred deadline) :=
        selected ▸ source
      if before : requeue = true ∧ check.now < deadline then
        let edit := EntryChange.step entry (source.symm ▸ Input.Step.restore zero before.2)
        let next := { edit.next with
          literal := none
          profile := none
          delivery := none
          pendingProgram := none
          awaitingRead := false }
        return replace (edit.update next rfl rfl rfl rfl) rfl
      let edit := EntryChange.step entry (source.symm ▸ Input.Step.cancelActive (d := deadline) zero)
      return replace (edit.update (terminalZeroByte edit.next reason) rfl rfl rfl rfl) rfl
  return .same state

private def writeFallbackFirst (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries) (active : Delivery.Active) (path : Input.Path) (deadline : Nat)
    (source : entry.current = Input.owned entry.identity .inProgress (.armed path deadline))
    (targetReady : Bool) :
    Except String (ChangeSet state) := do
  let assessment ← if turn.now < deadline then context.prewrite turn entry else pure .wait
  if turn.now < deadline then
    match assessment with
    | .suspend reason => return pauseFallbackFirst state context turn entry stored path deadline source reason true
    | .plainLimit =>
      return pauseFallbackFirst state context turn entry stored path deadline source "plain_limit_exceeded" false
    | .wait => return .same state
    | .ready _ => pure ()
  let screen := context.stageObservation turn
  match Delivery.nextRequest active screen with
  | .wait => return .same state
  | .requeue reason =>
    if path == .deferred && reason == "delivery_budget_exhausted" then return .same state
    return pauseFallbackFirst state context turn entry stored path deadline source reason true
  | .stop reason => return pauseFallbackFirst state context turn entry stored path deadline source reason false
  | .complete => throw "armed ordinary fallback has already completed"
  | .write request =>
    unless targetReady do return .same state
    let check := context.prewriteCheck turn state entry assessment
    if guard : check.writable entry.identity deadline then
      let (id, reply) := replyTo context turn (.ptyWrite request)
      let result := writeResult reply
      let record : WriteRecord := ⟨id, request, result⟩
      let addressed ← authorizeWrite entry request
      have authority : state.authorizes request := ⟨entry, stored, addressed.down, by rw [source]; rfl⟩
      let advanced ← Delivery.advance active screen request result
      let stepTo := fun next event (transition : Input.Step entry.identity
        (Input.owned entry.identity .inProgress (.armed path deadline)) event next)
        (group : Option AttemptGroup) (count : event.attempts = groupCount group) =>
          EntryChange.stepGroup entry (source.symm ▸ transition) group count
      let started := fun (edit : EntryChange entry) (charged : edit.newGroup = some record.groupId)
          (effective : record.possiblyEffective = true) =>
        ChangeSet.written state entry stored context.snapshot.screenSeq edit record authority
          (.first addressed.down effective charged (edit.noPrevious charged))
      let untouched := fun (edit : EntryChange entry) (uncharged : edit.newGroup = none)
          (quiet : record.possiblyEffective = false) =>
        ChangeSet.written state entry stored context.snapshot.screenSeq edit record authority
          (.quiet uncharged (by simp [NoEffectiveWrites, quiet]))
      match advanced.progress with
        | .firstBytes count =>
          if seen : 0 < count ∧ record.possiblyEffective = true then
            let edit := stepTo _ _ (.firstBytes guard seen.1) (some record.groupId) rfl
            let next := { edit.next with delivery := some advanced.next }
            return started (edit.update next rfl rfl rfl rfl) rfl seen.2
          else throw "fallback first effect has no bytes"
        | .unknownFirst =>
          if seen : record.possiblyEffective = true then
            let edit := stepTo _ _ (.unknownWrite guard) (some record.groupId) rfl
            let next := { edit.next with delivery := none, finishReason := some "write_failed" }
            return started (edit.update next rfl rfl rfl rfl) rfl seen
          else throw "fallback write reported an inconsistent possible effect"
        | .noEffect =>
          if quiet : record.possiblyEffective = false then
            let edit := stepTo _ _ (.zeroWrite guard rfl) none rfl
            let next := { edit.next with delivery := some advanced.next }
            return untouched (edit.update next rfl rfl rfl rfl) rfl quiet
          else throw "fallback write reported inconsistent zero progress"
        | _ => throw "armed fallback already has a write offset"
    return .same state

private def writeFirst (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (active : ActiveWrite) (path : Input.Path) (deadline : Nat)
    (source : entry.current = Input.owned entry.identity .inProgress (.armed path deadline))
    (targetReady : Bool) :
    Except String (ChangeSet state) := do
  let assessment ← if turn.now < deadline then context.prewrite turn entry else pure .wait
  if turn.now < deadline then
    match assessment with
    | .suspend reason => return pauseFallbackFirst state context turn entry stored path deadline source reason true
    | .plainLimit =>
      return pauseFallbackFirst state context turn entry stored path deadline source "plain_limit_exceeded" false
    | .wait => return .same state
    | .ready program =>
      if deadline - turn.now < program.minimumAttemptMs then
        if path == .deferred then return .same state
        return pauseFallbackFirst state context turn entry stored path deadline source "delivery_budget_exhausted" true
  let check := context.prewriteCheck turn state entry assessment
  if guard : check.writable entry.identity deadline then
    unless targetReady do return .same state
    let refreshed := ordinaryLiteral context.scenario.backend context.snapshot entry.payload.kind entry.payload.literal
    let active := { active with literal := refreshed }
    if let some request := active.request turn.now then
      let (id, reply) := replyTo context turn (.ptyWrite request)
      let result := writeResult reply
      let record : WriteRecord := ⟨id, request, result⟩
      let addressed ← authorizeWrite entry request
      have authority : state.authorizes request :=
        ⟨entry, stored, addressed.down, by rw [source]; rfl⟩
      let advance ← active.advance request result
      let onStep := fun next event (transition :
          Input.Step entry.identity (Input.owned entry.identity .inProgress (.armed path deadline))
            event next) (group : Option AttemptGroup) (count : event.attempts = groupCount group) =>
          EntryChange.stepGroup entry (source.symm ▸ transition) group count
      let actualGroup := some (id.invocation, request.attempt)
      let started := fun (edit : EntryChange entry) (charged : edit.newGroup = some record.groupId)
          (effective : record.possiblyEffective = true) =>
        ChangeSet.written state entry stored context.snapshot.screenSeq edit record authority
          (.first addressed.down effective charged (edit.noPrevious charged))
      let untouched := fun (edit : EntryChange entry) (uncharged : edit.newGroup = none)
          (quiet : record.possiblyEffective = false) =>
        ChangeSet.written state entry stored context.snapshot.screenSeq edit record authority
          (.quiet uncharged (by simp [NoEffectiveWrites, quiet]))
      match outcome : result with
        | .accepted count =>
          if positive : 0 < count then
            let edit := onStep _ _ (.firstBytes guard positive) actualGroup rfl
            have effective : record.possiblyEffective = true := by
              simp [record, WriteRecord.possiblyEffective, outcome, positive]
            match advance with
            | .pending literal =>
                return started (edit.update { edit.next with literal := some literal } rfl rfl rfl rfl)
                  rfl effective
            | .complete literal =>
                let updated := { edit.next with literal := some literal, literalCompletedAt := some turn.now }
                return started (edit.update updated rfl rfl rfl rfl) rfl effective
            | .stopped _ => return started edit rfl effective
          else
            return untouched (onStep _ _ (.zeroWrite guard rfl) none rfl) rfl
              (by simp [record, WriteRecord.possiblyEffective, outcome, positive])
        | .possibleIO =>
            let edit := onStep _ _ (.unknownWrite guard) actualGroup rfl
            let updated := { edit.next with literal := none, profile := none, finishReason := some "write_failed" }
            return started (edit.update updated rfl rfl rfl rfl) rfl
              (by simp [record, WriteRecord.possiblyEffective, outcome])
        | .noIO | .failed =>
            return untouched (onStep _ _ (.zeroWrite guard rfl) none rfl) rfl
              (by simp [record, WriteRecord.possiblyEffective, outcome])
  if deadline ≤ turn.now then
    if proof : check.zero entry.identity then
      match selected : path with
      | .immediate =>
        let transition : Input.Step entry.identity entry.current .stopImmediate
            (Input.owned entry.identity .inProgress (.stopped .zero)) := by
          rw [source, selected]
          exact .stopImmediate proof
        let edit := EntryChange.step entry transition
        let next := { edit.next with
          literal := none
          profile := none
          finishReason := some "deadline_expired" }
        return .replace state entry stored (edit.update next rfl rfl rfl rfl)
      | .deferred =>
        let transition : Input.Step entry.identity entry.current (.retain (.settle .inProgress))
            (Input.owned entry.identity .inProgress (.pending (.settle .inProgress) deadline)) := by
          rw [source, selected]
          exact .cancelActive proof
        let reason := if !turn.paneLocked then "pane_input_busy"
          else if !context.synchronized then "observer_unavailable"
          else "delivery_budget_exhausted"
        let edit := EntryChange.step entry transition
        return .replace state entry stored
          (edit.update (terminalZeroByte edit.next reason) rfl rfl rfl rfl)
  return .same state

private def writerInterrupted (entry : Entry) (deadline offset : Nat) (reason : String)
    (source : entry.current = Input.owned entry.identity .inProgress (.writing deadline offset)) :
    EntryChange entry :=
  let transition : Input.Step entry.identity entry.current .interrupt
      (Input.owned entry.identity .inProgress (.stopped (.positive offset))) :=
    source.symm ▸ Input.Step.interrupt
  let edit := EntryChange.step entry transition
  let next := { edit.next with
    literal := none
    profile := none
    delivery := none
    closing := none
    verification := none
    finishReason := some reason }
  edit.update next rfl rfl rfl rfl

@[spec_entry] def _root_.Runner.Housekeeping.bookkeepingDeadline (now deadline : Nat) : Nat :=
  if now < deadline then deadline else now + 1000

structure ImmediateFailurePlan (entry : Entry) where
  edit : EntryChange entry
  uncharged : edit.newGroup = none
  progress : Input.Progress
  stopped : edit.next.current = Input.owned edit.next.identity .inProgress (.stopped progress)
  deadline : Nat

@[spec_entry] def _root_.Runner.Housekeeping.immediateFailure (entry : Entry) : Option (ImmediateFailurePlan entry) := Id.run do
  if entry.deferredAttemptStarted || entry.recordAttempted then return none
  match phase : entry.current with
  | ⟨.inProgress, .writing deadline count, some epoch⟩ =>
    if same : epoch = entry.identity.epoch then
      if 0 < count then
        let source : entry.current = Input.owned entry.identity .inProgress (.writing deadline count) := by
          simpa [Input.owned, same] using phase
        return some ⟨writerInterrupted entry deadline count "write_failed" source, rfl, .positive count, rfl, deadline⟩
    return none
  | ⟨.inProgress, .stopped progress, some epoch⟩ =>
    if same : epoch = entry.identity.epoch then
      let wrote := match progress with | .zero => false | _ => true
      if wrote then
        let source : entry.current = Input.owned entry.identity .inProgress (.stopped progress) := by
          simpa [Input.owned, same] using phase
        let edit := (EntryChange.same entry).update { entry with
          literal := none, profile := none, delivery := none, closing := none, verification := none,
          finishReason := some "write_failed" } rfl rfl rfl rfl
        return some ⟨edit, rfl, progress, source, entry.deadline⟩
    return none
  | _ => return none

private def recordImmediateFailure (state : State) (context : Context) (turn : Turn)
    (entry : Entry) (stored : entry ∈ state.entries) (plan : ImmediateFailurePlan entry)
    (original : String) : ChangeSet state :=
  let waitMs := Housekeeping.bookkeepingDeadline turn.now plan.deadline - turn.now
  let metadata := stopMetadata plan.edit.next
  let exchanged := exchange context turn (.record entry.identity .uncertain metadata waitMs)
  let receipt : Emission state := .receipt exchanged.id exchanged.request
  let result := transaction exchanged.response
  let read := match result with | .lostReply _ => some Input.Row.uncertain | _ => none
  let stopped := { plan.edit.next with
    recordAttempted := true, recordRead := read, fatalDrainReason := some original }
  let initial := plan.edit.update stopped rfl rfl rfl rfl
  if result.didCommit then
    let check := context.check turn state stopped false
    let transition : Input.Step stopped.identity stopped.current .uncertain
        (Input.owned stopped.identity .uncertain (.stopped plan.progress)) :=
      plan.stopped.symm ▸ Input.Step.uncertain (g := check) rfl
    let change := EntryChange.step stopped transition
    let next := { change.next with metadata }
    let edit := initial.trans (change.update next rfl rfl rfl rfl)
    let charge : edit.newGroup = none := plan.uncharged
    if result == .committed then
      .replace state entry stored edit [receipt, inputResult next next.finishReason]
        (state.fifo.filter (· != entry.key)) charge
    else .replace state entry stored edit [receipt] (state.fifo.filter (· != entry.key)) charge
  else
    let transition : Input.Step stopped.identity stopped.current .bookkeepingFailed stopped.current := by
      rw [show stopped.current = Input.owned stopped.identity .inProgress (.stopped plan.progress) from plan.stopped]
      exact .bookkeepingFailed
    let edit := initial.trans (EntryChange.step stopped transition)
    let diagnostic : Emission state := .diagnostic s!"immediate input failure bookkeeping: {repr exchanged.response}"
    .replace state entry stored edit [receipt, diagnostic] (state.fifo.filter (· != entry.key)) plan.uncharged

private def finishRecord (state : State) (entry : Entry) (stored : entry ∈ state.entries)
    (exchanged : ReceiptExchange) (selected : Input.Row)
    (committed uncommitted : EntryChange entry)
    (quiet : committed.newGroup = none ∧ uncommitted.newGroup = none) : ChangeSet state :=
  let save (edit : EntryChange entry) (uncharged : edit.newGroup = none) (read : Option Input.Row)
      (publish : Bool) (diagnostic : Option String := none) : ChangeSet state :=
    let retained := { edit.next with
      literal := none, profile := none, delivery := none, closing := none
      pendingProgram := none, verification := none, recordAttempted := true, recordRead := read }
    let fifo := if publish then state.fifo.filter (· != entry.key) else state.fifo
    .replace state entry stored (edit.update retained rfl rfl rfl rfl)
      (receiptEffects exchanged diagnostic ++ if publish then [inputResult retained retained.finishReason] else [])
      fifo (charge := uncharged) (quiet := by cases diagnostic <;> cases publish <;> rfl)
  match exchanged.response with
  | .storage .committed => save committed quiet.1 none true
  | .storage (.lostReply true) => save committed quiet.1 (some selected) false
  | .storage (.lostReply false) => save uncommitted quiet.2 (some selected) false
  | _ => save uncommitted quiet.2 none false
      (some s!"input {entry.identity.inputId}: receipt outcome could not be recorded")

private def recordStop (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (progress : Input.Progress)
    (source : entry.current = Input.owned entry.identity .inProgress (.stopped progress)) :
    ChangeSet state :=
  let metadata := stopMetadata entry
  let exchanged := exchange context turn (.record entry.identity .uncertain metadata)
  let check := context.check turn state entry false
  let transition : Input.Step entry.identity entry.current .uncertain
      (Input.owned entry.identity .uncertain (.stopped progress)) :=
    source.symm ▸ Input.Step.uncertain (g := check) rfl
  let edit := EntryChange.step entry transition
  finishRecord state entry stored exchanged .uncertain
    (edit.update { edit.next with metadata } rfl rfl rfl rfl) (EntryChange.same entry) ⟨rfl, rfl⟩

private def recordSubmit (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (deadline offset : Nat)
    (source : entry.current = Input.owned entry.identity .inProgress (.writing deadline offset)) :
    ChangeSet state :=
  let exchanged := exchange context turn (.record entry.identity .accepted entry.metadata)
  let check := context.check turn state entry false
  let transition : Input.Step entry.identity entry.current .accepted
      (Input.owned entry.identity .accepted (.stopped (.positive offset))) :=
    source.symm ▸ Input.Step.accepted (g := check) rfl
  let retained : Input.Step entry.identity entry.current .interrupt
      (Input.owned entry.identity .inProgress (.stopped (.positive offset))) :=
    source.symm ▸ Input.Step.interrupt
  finishRecord state entry stored exchanged .accepted (EntryChange.step entry transition)
    (EntryChange.step entry retained) ⟨rfl, rfl⟩

private def recordRecovery (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries) (selected : Input.Row) : ChangeSet state := Id.run do
  let exchanged := exchange context turn (.read entry.identity 1000)
  let effect : Emission state := .receipt exchanged.id exchanged.request
  if inactive : entry.current.live.permit = false then
    let halt := fenceBookkeeping state entry stored inactive
    match exchanged.response with
    | .receipt none _ => return halt .missing exchanged "recorded receipt is missing"
    | .processLost => return halt .permanent exchanged "recorded receipt owner was lost"
    | .receipt (some (identity, row)) metadata =>
      if identity ≠ entry.identity || row ≠ entry.current.row || metadata ≠ entry.metadata then
        return halt .conflicting exchanged "recorded receipt conflicts with its expected row, identity or metadata"
      let edit := (EntryChange.same entry).update { entry with recordRead := none } rfl rfl rfl rfl
      if row == selected then
        match selected with
        | .settled disposition =>
          return .replace state entry stored edit [effect, .controlResult entry.key (.settled identity disposition)]
            (state.fifo.filter (· != entry.key))
        | _ =>
          return .replace state entry stored edit [effect, inputResult edit.next edit.next.finishReason]
            (state.fifo.filter (· != entry.key))
      return .replace state entry stored edit
        [effect, .diagnostic s!"input {entry.identity.inputId}: receipt outcome did not commit"]
    | _ => return .same state [effect]
  return .same state [.diagnostic s!"input {entry.identity.inputId}: record recovery requires a stopped writer"]

private def recordZeroCancellation (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (source : entry.current = Input.owned entry.identity .inProgress (.stopped .zero)) :
    Except String (ChangeSet state) := do
  let check := context.check turn state entry true
  if guard : check.zero entry.identity ∧ check.paneLocked = true ∧ check.synchronized = true then
    let some reason := entry.finishReason | throw "zero-byte cancellation has no outcome reason"
    have locked : check.locked entry.identity := ⟨guard.1.1, guard.2.1, guard.2.2⟩
    if reason == "plain_limit_exceeded" && entry.metadata.deferred.isNone then
      let metadata := entry.metadata.clearSelection
      let exchanged := exchange context turn (.record entry.identity .ready metadata)
      let transition : Input.Step entry.identity entry.current .releaseImmediate
          (Input.owned entry.identity .ready .empty) :=
        source.symm ▸ Input.Step.releaseImmediate guard.1 locked
      let edit := EntryChange.step entry transition
      let released := terminalZeroByte edit.next reason
      let next := { released with metadata, retainedStage := some .zeroBytes }
      return finishRecord state entry stored exchanged .ready
        (edit.update next rfl rfl rfl rfl) (EntryChange.same entry) ⟨rfl, rfl⟩
    let metadata := entry.metadata.cancel reason
    let selected := Input.Row.settled .notSubmitted
    let exchanged := exchange context turn (.record entry.identity selected metadata)
    let transition : Input.Step entry.identity entry.current (.reconcile .notSubmitted)
        (Input.owned entry.identity selected .cached) :=
      source.symm ▸ Input.Step.reconcile locked .inProgress rfl trivial rfl (by intro impossible; cases impossible)
    let edit := EntryChange.step entry transition
    return finishRecord state entry stored exchanged selected
      (edit.update { edit.next with metadata } rfl rfl rfl rfl) (EntryChange.same entry) ⟨rfl, rfl⟩
  return .same state

private def serviceFallbackWriting (state : State) (context : Context) (turn : Turn)
    (entry : Entry) (stored : entry ∈ state.entries) (active : Delivery.Active) (deadline offset : Nat)
    (source : entry.current = Input.owned entry.identity .inProgress (.writing deadline offset)) :
    Except String (ChangeSet state) := do
  let stop := fun reason =>
    ChangeSet.replace state entry stored (writerInterrupted entry deadline offset reason source)
  let screen := context.stageObservation turn
  match Delivery.nextRequest active screen with
  | .wait => return .same state
  | .requeue reason | .stop reason => return stop reason
  | .complete => return recordSubmit state context turn entry stored deadline offset source
  | .write request =>
    let check := { context.check turn state entry false with eligible := true }
    if guard : check.writable entry.identity deadline then
      let (id, reply) := replyTo context turn (.ptyWrite request)
      let pinned ← checkWriteGroup entry id request
      let result := writeResult reply
      let record : WriteRecord := ⟨id, request, result⟩
      let addressed ← authorizeWrite entry request
      have permit : entry.current.live.permit = true := by rw [source]; rfl
      have authority : state.authorizes request := ⟨entry, stored, addressed.down, permit⟩
      let written := fun (edit : EntryChange entry) (quiet : edit.newGroup = none) =>
        ChangeSet.written state entry stored context.snapshot.screenSeq edit record authority
          (.continued addressed.down pinned.down quiet)
      let advanced ← Delivery.advance active screen request result
      match advanced.progress with
      | .suffix count =>
        if positive : 0 < count then
          let transition : Input.Step entry.identity entry.current (.suffix count)
              (Input.owned entry.identity .inProgress (.writing deadline (offset + count))) :=
            source.symm ▸ Input.Step.suffix guard offset positive
          let edit := EntryChange.step entry transition
          if let some reason := advanced.next.stopped then
            let stopped := writerInterrupted edit.next deadline (offset + count) reason rfl
            return written (edit.trans stopped) rfl
          let next := { edit.next with
            delivery := some advanced.next
            submitted := edit.next.submitted || request.stage == .submit }
          return written (edit.update next rfl rfl rfl rfl) rfl
        throw "fallback suffix has no bytes"
      | .noEffect =>
        if let some reason := advanced.next.stopped then
          return written (writerInterrupted entry deadline offset reason source) rfl
        return ChangeSet.repeated state entry stored record addressed.down permit pinned.down
      | .unknownSuffix => return written (writerInterrupted entry deadline offset "write_failed" source) rfl
      | _ => throw "fallback suffix does not belong to the armed attempt"
    return .same state

private def completeProfilePrefix (context : Context) (kind : Input.Kind) (active : ActiveWrite) : Bool :=
  let operation := if kind == .exec then Detector.Operation.exec else .prompt
  let prefixBytes := (Detector.submissionPlan context.scenario.backend .member operation).operationPrefix.utf8ByteSize
  let written := ByteArray.mk (active.literal.bytes.take active.offset).toArray
  (String.fromUTF8? written).isSome &&
    (!active.literal.bracketed || active.offset ≤ prefixBytes ||
      (prefixBytes + pasteOpen.length ≤ active.offset &&
        active.offset ≤ active.literal.bytes.length - pasteClose.length) ||
      active.offset == active.literal.bytes.length)

private def serviceWriting (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (active : ActiveWrite) (deadline offset : Nat)
    (source : entry.current = Input.owned entry.identity .inProgress (.writing deadline offset)) :
    Except String (ChangeSet state) := do
  let replace := fun edit (charge : edit.newGroup = none) => ChangeSet.replace state entry stored edit (charge := charge)
  let stop := fun reason => replace (writerInterrupted entry deadline offset reason source) rfl
  let keep := fun updated (key ident history current group) =>
    replace ((EntryChange.same entry).update updated key ident history current group) rfl
  let interrupt := fun cause =>
    let reason := if completeProfilePrefix context entry.payload.kind active then cause else "short_write"
    match closeInterrupted active turn.now false with
    | .ok (some closing) =>
      keep { entry with closing := some closing, finishReason := some reason } rfl rfl rfl rfl rfl
    | .ok none => stop reason
    | .error _ => stop "write_failed"
  if let some closing := entry.closing then
    if let some request := closing.request turn.now then
      if !context.drain turn then return .same state
      let (id, reply) := replyTo context turn (.ptyWrite request)
      let pinned ← checkWriteGroup entry id request
      let result := writeResult reply
      let record : WriteRecord := ⟨id, request, result⟩
      let addressed ← authorizeWrite entry request
      have authority : state.authorizes request :=
        ⟨entry, stored, addressed.down, by rw [source]; rfl⟩
      let written := fun (edit : EntryChange entry) (quiet : edit.newGroup = none) =>
        ChangeSet.written state entry stored context.snapshot.screenSeq edit record authority
          (.continued addressed.down pinned.down quiet)
      let outcome ← closing.advance request result
      match outcome with
      | .resume next =>
        let retry := (EntryChange.same entry).update { entry with closing := some next } rfl rfl rfl rfl
        return written retry rfl
      | .shortWrite =>
        let some reason := entry.finishReason | throw "paste cleanup is missing its original stop cause"
        return written (writerInterrupted entry deadline offset reason source) rfl
      | .writeFailed | .relayFailed =>
        return written (writerInterrupted entry deadline offset "write_failed" source) rfl
    return stop "write_failed"
  if entry.submitted then
    if let some verification := entry.verification then
      if verification.cutoff ≤ turn.now then return stop "submit_unconfirmed"
      if turn.resizePending then
        return keep { entry with verification := some verification.clearBare } rfl rfl rfl rfl rfl
      let some acquiredAt := context.acquiredAt
        | return .same state
      if !context.drain turn then return .same state
      if !context.drainedChildOutput || !context.observerReady || acquiredAt > turn.now then
        return keep { entry with verification := some verification.clearBare } rfl rfl rfl rfl rfl
      let outcome := if verifyMeasuredInteraction context entry.payload verification entry.submittedEpisode acquiredAt turn.now then
        .accepted
        else if context.interaction != .clear then .wait verification.clearBare
        else verifySubmit verification acquiredAt turn.now context.snapshot.screenSeq
          (context.comparison entry.payload) context.bareEditor
      match outcome with
      | .wait next => return keep { entry with verification := some next } rfl rfl rfl rfl rfl
      | .submitUnconfirmed => return stop "submit_unconfirmed"
      | .accepted =>
        let commitAt := turn.submissionCommitAt.getD turn.now
        if commitAt < turn.now then throw "submission commit sample precedes evaluation"
        if verification.cutoff ≤ commitAt then return .same state
    return recordSubmit state context turn entry stored deadline offset source
  let verified := (entry.profile.map (·.verified)).getD (context.verifiedComposer entry.payload.kind)
  let interruption := context.interaction.reason.orElse fun _ =>
    if context.structuralMenu then
      some "composer_unreadable"
    else none
  if let some blocked := interruption then return interrupt blocked
  let literalDone := active.offset == active.literal.bytes.length
  let submitBytes := (entry.profile.bind (fun profile => profile.stages[1]?)).map (·.bytes)
  let submitBytes := submitBytes.getD (context.submitBytes entry.payload.kind)
  let drained := context.drain turn
  let canContinue := drained && !context.notificationOccupied &&
    (context.comparison entry.payload != .unreadable || !verified)
  let check := { context.check turn state entry false with eligible := canContinue }
  let request : Option WriteRequest ←
    if literalDone then do
      let some completedAt := entry.literalCompletedAt
        | throw "completed ordinary literal has no completion time"
      let settledAt := completedAt + Detector.literalSettleMs context.scenario.backend
      let acquiredAfterSettle := context.acquiredAt.any fun acquiredAt =>
        settledAt ≤ acquiredAt && acquiredAt ≤ turn.now
      let comparisonWindow := settledAt ≤ turn.now && turn.now < settledAt + 1000
      pure (submitRequest active turn.now (context.comparison entry.payload)
        verified
        (canContinue && settledAt ≤ turn.now &&
          (!verified || (comparisonWindow && acquiredAfterSettle)))
        submitBytes)
    else pure (if canContinue then active.request turn.now else none)
  if let some request := request then
    if guard : check.writable entry.identity deadline then
      let (id, reply) := replyTo context turn (.ptyWrite request)
      let pinned ← checkWriteGroup entry id request
      let result := writeResult reply
      let record : WriteRecord := ⟨id, request, result⟩
      let addressed ← authorizeWrite entry request
      have permit : entry.current.live.permit = true := by rw [source]; rfl
      have authority : state.authorizes request := ⟨entry, stored, addressed.down, permit⟩
      let written := fun (edit : EntryChange entry) (quiet : edit.newGroup = none) =>
        ChangeSet.written state entry stored context.snapshot.screenSeq edit record authority
          (.continued addressed.down pinned.down quiet)
      let repeated :=
        ChangeSet.repeated state entry stored record addressed.down permit pinned.down
      if let .accepted count := result then
        if request.bytes.length < count then throw "PTY accepted more bytes than requested"
        if positive : 0 < count then
          let transition : Input.Step entry.identity entry.current (.suffix count)
              (Input.owned entry.identity .inProgress (.writing deadline (offset + count))) :=
            source.symm ▸ Input.Step.suffix guard offset positive
          let edit := EntryChange.step entry transition
          if literalDone then
            if count = request.bytes.length then
              let verification := if verified then
                some { cutoff := verificationCutoff turn.now deadline
                       submittedSeq := context.snapshot.screenSeq }
                else none
              let next := { edit.next with
                submitted := true
                verification
                submittedEpisode := context.activeEpisode }
              return written (edit.update next rfl rfl rfl rfl) rfl
            let stopped := writerInterrupted edit.next deadline (offset + count) "short_write" rfl
            return written (edit.trans stopped) rfl
          let advanced ← active.advance request result
          match advanced with
          | .pending literal =>
              let next := { edit.next with literal := some literal }
              return written (edit.update next rfl rfl rfl rfl) rfl
          | .complete literal =>
              let finished := { edit.next with literal := some literal, literalCompletedAt := some turn.now }
              return written (edit.update finished rfl rfl rfl rfl) rfl
          | .stopped _ => throw "positive literal result did not advance its offset"
        return repeated
      if result == .noIO then return repeated
      return written (writerInterrupted entry deadline offset "write_failed" source) rfl
  if literalDone then
    if deadline ≤ turn.now ||
        (verified && !submitHasMargin turn.now deadline) then
      return stop "deadline_expired"
    let some completedAt := entry.literalCompletedAt
      | throw "completed ordinary literal has no completion time"
    let settledAt := completedAt + Detector.literalSettleMs context.scenario.backend
    if verified && settledAt + 1000 ≤ turn.now then
      let reason := match context.comparison entry.payload with
        | .incomplete => "composer_clipped"
        | .retained | .bare | .suggestion => "literal_mismatch"
        | .complete | .unreadable => "composer_unreadable"
      return stop reason
    return .same state
  if literalCutoff deadline ≤ turn.now then return interrupt "deadline_expired"
  if canContinue || (!drained && context.fatalDrain.isNone) then return .same state
  return interrupt "composer_unreadable"

theorem retire_entry (state : State) (key : OperationKey) :
    (retire state).entry key = (state.entry key).map Entry.retire := by
  have sameKey (entry : Entry) : entry.retire.key = entry.key := by
    unfold Entry.retire
    split <;> rfl
  simp [retire, State.entry, List.find?_map, Function.comp_def, sameKey]

theorem retire_fragment (entry : Entry) :
    entry.retire.key = entry.key ∧ entry.retire.identity = entry.identity ∧
      ∃ suffix, entry.retire.history = entry.history ++ suffix ∧
        Input.Trace entry.identity entry.current suffix entry.retire.current ∧
        Input.attempts suffix = 0 := by
  unfold Entry.retire
  split
  · refine ⟨rfl, rfl, [.crash], rfl, .cons .crash .nil, rfl⟩
  · exact ⟨rfl, rfl, [], (List.append_nil _).symm, .nil, rfl⟩

private def serviceBookkeeping (state : State) (context : Context) (turn : Turn) :
    Except String (Option (ChangeSet state)) := do
  let finalization := state.entries.find? Entry.finalizing
  if known : finalization.isSome then
    let entry := finalization.get known
    have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get known).symm
    match phase : entry.current with
    | ⟨row, .pending change deadline, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        return some (← serviceDeferred state context turn entry member row change deadline
          (by simpa [Input.owned, same] using phase))
    | _ => pure ()
  let recorded := state.entries.find? (fun entry => entry.recordRead.isSome)
  if known : recorded.isSome then
    let entry := recorded.get known
    have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get known).symm
    if let some selected := entry.recordRead then
      return some (recordRecovery state context turn entry member selected)
  return none

private def validateControlTarget (context : Context) (turn : Turn) (key : OperationKey)
    (identity : Input.Identity) (deadline : Nat) : Except String Unit := do
  unless turn.now < deadline && key.database == context.scenario.owner.database &&
      key.run == context.scenario.owner.runId && identity.run == key.run && identity.key == key.key &&
      identity.target == context.scenario.recipient.toNat do
    throw "receipt control target or deadline changed"

private def Entry.cachePresent (entry : Entry) : Bool :=
  match entry.current.live with
  | .empty => false
  | _ => true

private def State.hasWriter (state : State) : Bool :=
  state.entries.any fun entry => entry.active || entry.current.live.permit

private instance (check : Input.Check) (identity : Input.Identity) : Decidable (check.locked identity) := by
  unfold Input.Check.locked Input.Check.excludes
  infer_instance

private instance (row : Input.Row) : Decidable row.openForSettlement := by
  cases row <;> simp [Input.Row.openForSettlement] <;> infer_instance

private instance (live : Input.Live) : Decidable (live = .cached ∨ live = .empty) := by
  cases live <;> simp <;> infer_instance

private def durableStage : Input.Row → Events.Stage
  | .ready => .zeroBytes
  | .accepted | .settled .submitted => .submitted
  | _ => .unknown

def Entry.observedStage (entry : Entry) : Events.Stage :=
  if let some recorded := entry.retainedStage then recorded
  else if entry.submitted || entry.current.row == .accepted then .submitted
  else match entry.current.live with
  | .writing .. | .stopped (.positive _) => .partialWrite
  | .stopped .unknown => .unknown
  | _ => if entry.group.isNone then .zeroBytes else .unknown

private def rejectedControl (state : State) (key : OperationKey) (exchanged : ReceiptExchange)
    (cause : String) : ChangeSet state :=
  .same state [.receipt exchanged.id exchanged.request, .controlResult key (.rejected cause), .diagnostic cause]

private def validateDurableReceipt (receipt : Receipt) : Except String Unit := do
  let some durable := receipt.eventReceipt
    | throw (Events.invalid "member_input_operations.state" "an absent input has no durable receipt")
  let mayHaveStopped := match durable.state with
    | .uncertain | .settledSubmitted | .settledNotSubmitted | .settledAbandoned => true
    | _ => false
  Events.require (durable.stopCause.isNone || mayHaveStopped) "member_input_operations.stop_cause"
    "a stop cause requires an uncertain or settled input"
  if let some reason := durable.reason then
    Events.require (reason.toList.any (· != ' ')) "member_input_operations.delivery_reason"
      "a recorded delivery reason must contain a non-space character"
  let _ ← Events.projectDelivery durable
  pure ()

private def Entry.validateReadMetadata (entry : Entry) (receipt : Receipt) : Except String Unit := do
  let prior := entry.metadata
  let observed := receipt.metadata
  let priorRow := entry.current.row
  if let .settled _ := priorRow then
    Events.require (priorRow == receipt.row) "member_input_operations.state"
      "retained settlement changed"
  let knownZero := priorRow == .ready || (match entry.current.live with
    | .stopped .zero => true
    | _ => false)
  let requeued := priorRow == .inProgress && knownZero && receipt.row == .ready
  let cancelled := knownZero && prior.deferred.isSome && receipt.row == .settled .notSubmitted &&
    observed.method.isNone && observed.reason.isSome
  Events.require (prior.deferred == observed.deferred || (requeued && prior.deferred.isNone))
    "member_input_operations.defer_reason" "retained deferral timestamp and reason changed"
  let choseMethod := priorRow == .ready && receipt.row == .inProgress
  Events.require ((prior.method == observed.method && prior.reason == observed.reason) ||
    requeued || cancelled || choseMethod) "member_input_operations.delivery_method"
    "retained delivery method or reason changed"
  let recordedStop := priorRow == .inProgress && prior.stopCause.isNone && receipt.row == .uncertain
  Events.require (prior.stopCause == observed.stopCause || recordedStop)
    "member_input_operations.stop_cause" "retained stop cause changed"

private def receiptQuery (state : State) (context : Context) (turn : Turn) (key : OperationKey)
    (identity : Input.Identity) (deadline : Nat) : Except String (ChangeSet state) := do
  validateControlTarget context turn key identity deadline
  let exchanged := exchange context turn (.read identity (deadline - turn.now))
  let sent : Emission state := .receipt exchanged.id exchanged.request
  let retained := (state.entry key).filter (·.current.row != .absent)
  let cached := retained.filter Entry.cachePresent
  match exchanged.response with
  | .receipt none _ =>
    if retained.isSome then
      return rejectedControl state key exchanged "retained input receipt has no durable row"
    return .same state [sent, .controlResult key .missing]
  | .receipt (some (actual, row)) metadata =>
    if actual != identity || retained.any (fun entry => entry.identity != actual) then
      return rejectedControl state key exchanged "receipt query identity changed"
    let receipt : Receipt := ⟨key, actual, row, metadata⟩
    if let .error cause := validateDurableReceipt receipt then
      return rejectedControl state key exchanged cause
    if let some entry := retained then
      if let .error cause := entry.validateReadMetadata receipt then
        return rejectedControl state key exchanged cause
    let stage := cached.elim (durableStage row) Entry.observedStage
    let sequence := cached.bind (·.outputSequence)
    return .same state [sent, .controlResult key (.present receipt stage sequence)]
  | _ => return rejectedControl state key exchanged "durable input receipt is unavailable"

private def receiptSettle (state : State) (context : Context) (turn : Turn) (key : OperationKey)
    (identity : Input.Identity) (expected : Input.Row) (disposition : Input.Disposition)
    (evidenceRef : String) (deadline : Nat) : Except String (ChangeSet state) := do
  validateControlTarget context turn key identity deadline
  let some entry := state.entry key | throw "reconciliation requires the current input receipt"
  unless entry.identity == identity do throw "reconciliation receipt identity changed"
  if entry.current.row == .settled disposition then
    if entry.recordRead.isSome then throw "settlement is awaiting its durable reread"
    return .same state [.controlResult key (.settled identity disposition)]
  unless identity.epoch == context.scenario.owner.epoch do throw "reconciliation owner epoch changed"
  settlementCheck entry.current.row expected disposition state.hasWriter entry.current.live.permit
  if entry.current.row == .ready && disposition != .notSubmitted then
    throw "queued input can only settle as not submitted"
  if evidenceRef.isEmpty then throw "settlement evidence reference is empty"
  if stored : (state.entry key).isSome then
    let old := (state.entry key).get stored
    have member : old ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get stored).symm
    let check := context.check turn state old old.group.isNone
    match phase : old.current with
    | ⟨row, live, some epoch⟩ =>
      if guard : epoch = old.identity.epoch ∧ check.locked old.identity ∧ live.idle = true ∧
          row.openForSettlement ∧ (row = .ready → check.zeroBytes = true) then
        let request := ReceiptRequest.record identity (.settled disposition) old.metadata
          (deadline - turn.now) (some (expected, evidenceRef))
        let exchanged := exchange context turn request
        let sent : Emission state := .receipt exchanged.id exchanged.request
        let transition : Input.Step old.identity old.current (.reconcile disposition)
            (Input.owned old.identity (.settled disposition) .cached) := by
          rw [phase]
          simpa [Input.owned, guard.1] using (Input.Step.reconcile (a := disposition)
            guard.2.1 row rfl guard.2.2.2.1 guard.2.2.1 guard.2.2.2.2)
        let edit := EntryChange.step old transition
        let settled := { edit.next with
          payload := { old.payload with literal := "" }
          literal := none, delivery := none, profile := none, pendingProgram := none
          closing := none, verification := none, awaitingRead := false, finalizationRetryAt := none
          retainedStage := some old.observedStage }
        let fifo := state.fifo.filter (· != old.key)
        match exchanged.response with
        | .storage .committed =>
          return .replace state old member (edit.update settled rfl rfl rfl rfl)
            [sent, .controlResult key (.settled identity disposition)] fifo
        | .storage (.lostReply true) =>
          let pending := { settled with recordRead := some (.settled disposition) }
          return .replace state old member (edit.update pending rfl rfl rfl rfl)
            [sent, .controlResult key (.rejected "settlement reply lost; awaiting durable reread")] fifo
        | _ => return rejectedControl state key exchanged "settlement transaction was not confirmed"
    | _ => pure ()
  throw "settlement requires the original pane lock and an idle, owned receipt"

private def receiptRetire (state : State) (context : Context) (turn : Turn) (key : OperationKey)
    (identity : Input.Identity) (disposition : Input.Disposition) (deadline : Nat) :
    Except String (ChangeSet state) := do
  validateControlTarget context turn key identity deadline
  unless identity.epoch == context.scenario.owner.epoch do throw "retirement owner epoch changed"
  unless turn.paneLocked && context.synchronized && !state.hasWriter do
    throw "receipt retirement requires the original pane lock and no active writer"
  let exchanged := exchange context turn (.read identity (deadline - turn.now))
  let sent : Emission state := .receipt exchanged.id exchanged.request
  let .receipt (some (actual, row)) metadata := exchanged.response
    | return rejectedControl state key exchanged "settled receipt is unavailable for retirement"
  if actual != identity || row != .settled disposition then
    return rejectedControl state key exchanged "durable settlement changed before retirement"
  if let .error cause := validateDurableReceipt ⟨key, actual, row, metadata⟩ then
    return rejectedControl state key exchanged cause
  let effects := [sent, Emission.controlResult key (.retired identity)]
  if found : (state.entry key).isSome then
    let entry := (state.entry key).get found
    have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get found).symm
    if entry.identity != actual || entry.metadata != metadata || entry.recordRead.isSome then
      return rejectedControl state key exchanged "retained settlement changed before retirement"
    if !entry.cachePresent then
      if entry.current.row != row then
        return rejectedControl state key exchanged "retained settlement changed before retirement"
      return .same state effects
    let check := context.check turn state entry false
    match phase : entry.current with
    | ⟨retained, live, some epoch⟩ =>
      if guard : epoch = entry.identity.epoch ∧ check.locked entry.identity ∧
          retained = .settled disposition ∧ (live = .cached ∨ live = .empty) then
        let transition : Input.Step entry.identity entry.current .retire
            (Input.owned entry.identity (.settled disposition) .empty) := by
          rw [phase, guard.2.2.1]
          simpa [Input.owned, guard.1] using (Input.Step.retire guard.2.1 guard.2.2.2)
        let edit := EntryChange.step entry transition
        let retired := { edit.next with outputSequence := none, retainedStage := none, submitted := false }
        return .replace state entry member (edit.update retired rfl rfl rfl rfl) effects
    | _ => pure ()
    return rejectedControl state key exchanged "retirement requires an idle settled receipt"
  return .same state effects

private def serviceReceiptControl (state : State) (context : Context) (turn : Turn) :
    ReceiptControl → Except String (ChangeSet state)
  | .query key identity deadline => receiptQuery state context turn key identity deadline
  | .reconcile key identity expected disposition evidenceRef deadline =>
    receiptSettle state context turn key identity expected disposition evidenceRef deadline
  | .retire key identity disposition deadline => receiptRetire state context turn key identity disposition deadline

private def serviceRaw (state : State) (context : Context) (turn : Turn) :
    Except String (ChangeSet state) := do
  if turn.shutdown || context.fenced || turn.owner == .lost then
    return .retired state
  if !turn.service || !context.owns turn then return .same state
  if let some control := turn.receiptControl then
    unless turn.submissions.isEmpty do throw "receipt control owns this service turn"
    match serviceReceiptControl state context turn control with
    | .ok change => return change
    | .error cause => return .same state [.controlResult control.key (.rejected cause), .diagnostic cause]
  if state.admissionFenced then
    if let [payload] := turn.submissions then
      return .same state [hold (context.key payload) "deferred reservation lookup conflicts with the pending request"]
    return .same state
  if state.inputFenced then return .same state
  if let some pending := state.pendingAdmission then
    match turn.submissions with
    | [] => return ← reconcileAdmission state context turn pending
    | [payload] =>
      let key := context.key payload
      if key != pending.key then return .same state [hold key "earlier_input"]
      let digest ← payloadDigest key.run payload.kind payload.literal
      if payload.kind != pending.payload.kind || digest != pending.digest then
        return .same state [hold key "conflicting input operation key reuse"]
      return .same state [hold key "deferred reservation lookup is pending"]
    | _ => throw "ordinary input service accepts one submission per turn"
  if let some bookkeeping ← serviceBookkeeping state context turn then
    unless turn.submissions.isEmpty do throw "receipt bookkeeping owns this service turn"
    return bookkeeping
  let stopped := state.entries.find? (fun entry =>
      match entry.current.row, entry.current.live with
      | .inProgress, .stopped _ => !entry.recordAttempted
      | _, _ => false)
  match turn.submissions with
  | [] => pure ()
  | [payload] =>
    if context.fatalDrain.isSome || state.entries.any Entry.active || stopped.isSome then
      throw "ordinary input service is occupied"
    return ← intake state context turn payload
  | _ => throw "ordinary input service accepts one submission per turn"
  if let some original := context.fatalDrain then
    let affected := state.entries.find? (fun entry => (Housekeeping.immediateFailure entry).isSome)
    if found : affected.isSome then
      let entry := affected.get found
      have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get found).symm
      if let some plan := Housekeeping.immediateFailure entry then
        return recordImmediateFailure state context turn entry member plan original
  if stored : (state.entries.find? Entry.active).isSome then
    let entry := (state.entries.find? Entry.active).get stored
    have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get stored).symm
    match phase : entry.current with
    | ⟨.inProgress, .armed path deadline, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        let source : entry.current = Input.owned entry.identity .inProgress (.armed path deadline) :=
          by simpa [Input.owned, same] using phase
        let target := if path == .deferred then
          Housekeeping.recheckTarget context.scenario.owner turn.housekeeping else .ok none
        if let .ok (some reason) := target then
          return pauseFallbackFirst state context turn entry member path deadline source reason false
        if let .error (.fatal cause) := target then throw cause
        let targetReady := match target with | .ok none => true | _ => false
        if let some fallback := entry.delivery then
          return ← writeFallbackFirst state context turn entry member fallback path deadline source targetReady
        if let some active := entry.literal then
          return ← writeFirst state context turn entry member active path deadline source targetReady
    | ⟨.inProgress, .writing deadline offset, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        if let some fallback := entry.delivery then
          return ← serviceFallbackWriting state context turn entry member fallback deadline offset
            (by simpa [Input.owned, same] using phase)
        if let some active := entry.literal then
          return ← serviceWriting state context turn entry member active deadline offset
            (by simpa [Input.owned, same] using phase)
    | _ => pure ()
  if known : stopped.isSome then
    let entry := stopped.get known
    have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get known).symm
    match phase : entry.current with
    | ⟨.inProgress, .stopped .zero, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        return ← recordZeroCancellation state context turn entry member
          (by simpa [Input.owned, same] using phase)
    | ⟨.inProgress, .stopped progress, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        return recordStop state context turn entry member progress
          (by simpa [Input.owned, same] using phase)
    | _ => pure ()
  if let some key := state.fifo.head? then
    if present : (state.entry key).isSome then
      let entry := (state.entry key).get present
      have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get present).symm
      match phase : entry.current with
      | ⟨.ready, .queued, some epoch⟩ =>
        if same : epoch = entry.identity.epoch then
          let source : entry.current = Input.owned entry.identity .ready .queued :=
            by simpa [Input.owned, same] using phase
          if entry.awaitingRead then return confirmReadyHandoff state context turn entry member source
          return ← begin state context turn entry member source
      | ⟨row, .pending change deadline, some epoch⟩ =>
        if same : epoch = entry.identity.epoch then
          return ← serviceDeferred state context turn entry member row change deadline
            (by simpa [Input.owned, same] using phase)
      | _ => pure ()
  return .same state

def service (state : State) (context : Context) (turn : Turn) :
    Except String (State × List Effect × List WriteRecord) :=
  match serviceRaw state context turn with
  | .error cause => .error cause
  | .ok update =>
      .ok (update.after, update.effects.map Emission.toEffect,
        update.effects.filterMap Emission.toWriteRecord)

theorem service_table_edit (result : service state context turn = .ok (next, effects, writes)) :
    TableEdit state next := by
  unfold service at result
  split at result
  · cases result
  rename_i _ update _
  cases result
  exact update.edit

theorem service_accounting_edit (result : service state context turn = .ok (next, effects, writes)) :
    AccountingEdit state next writes := by
  unfold service at result
  split at result
  · cases result
  rename_i _ update _
  cases result
  exact update.accounted

theorem service_no_account (result : service state context turn = .ok (next, effects, writes))
    (id : RequestId) (pending : Accounting) (waitMs : Nat) :
    Effect.request id (.account pending waitMs) ∉ effects := by
  unfold service at result
  split at result
  · cases result
  · injection result with equal
    have emitted := congrArg (fun output : State × List Effect × List WriteRecord => output.2.1) equal
    change List.map Emission.toEffect _ = effects at emitted
    rw [← emitted]
    intro present
    obtain ⟨observation, _, account⟩ := List.mem_map.mp present
    cases observation <;> cases account

def writeRequestOfEffect : Effect → Option (RequestId × WriteRequest)
  | .request id (.ptyWrite request) => some (id, request)
  | _ => none

private theorem correlatedWrites (emitted : List (Emission state)) :
    (emitted.map Emission.toEffect).filterMap writeRequestOfEffect =
      (emitted.filterMap Emission.toWriteRecord).map (fun record => (record.requestId, record.request)) := by
  induction emitted with
  | nil => rfl
  | cons effect rest ih =>
      cases effect with
      | receipt _ _ | inputResult _ _ _ _ | diagnostic _ | controlResult _ _ => exact ih
      | write record _ => exact congrArg ((record.requestId, record.request) :: ·) ih

theorem service_write_requests (result : service state context turn = .ok (next, effects, writes)) :
    effects.filterMap writeRequestOfEffect = writes.map (fun record => (record.requestId, record.request)) := by
  unfold service at result
  split at result
  · cases result
  rename_i _ update _
  cases result
  exact correlatedWrites update.effects

theorem service_write_authorized {id : RequestId}
    (result : service state context turn = .ok (next, effects, writes))
    (request : Effect.request id (.ptyWrite write) ∈ effects) :
    state.authorizes write := by
  unfold service at result
  split at result
  · cases result
  cases result
  obtain ⟨effect, _, addressed⟩ := List.mem_map.mp request
  cases effect with
  | receipt _ _ | inputResult _ _ _ _ | diagnostic _ | controlResult _ _ => cases addressed
  | write record authority =>
      cases addressed
      exact authority

theorem service_unbound_no_write {id : RequestId}
    (result : service state context turn = .ok (next, effects, writes))
    (unbound : state.entry key = none) (target : write.target = .ordinary key inputId) :
    Effect.request id (.ptyWrite write) ∉ effects := by
  intro emitted
  obtain ⟨entry, present, addressed, _⟩ := service_write_authorized result emitted
  have absent := List.find?_eq_none.mp (show
    state.entries.find? (fun entry => entry.key == key) = none from unbound)
  rw [target] at addressed
  have same := (WriteTarget.ordinary.inj addressed).1
  exact absent entry present (by simp [same])

theorem service_settled_no_write {id : RequestId}
    (result : service state context turn = .ok (next, effects, writes))
    (settled : ∀ entry ∈ state.entries, entry.key = key →
      entry.current.row = .settled disposition)
    (target : write.target = .ordinary key inputId) :
    Effect.request id (.ptyWrite write) ∉ effects := by
  intro emitted
  obtain ⟨entry, present, addressed, permit⟩ := service_write_authorized result emitted
  rw [target] at addressed
  have same : entry.key = key := (WriteTarget.ordinary.inj addressed).1.symm
  have closed := Input.settledContinuation entry.reachable (settled entry present same)
    (Input.Trace.nil (s := entry.current))
  simp [closed.2.1] at permit

attribute [spec_entry] Entry.receipt State.receipts State.authorizes retire retire_entry retire_fragment
  service TableEdit service_table_edit AccountingEdit service_accounting_edit service_no_account
  service_write_requests service_write_authorized service_unbound_no_write service_settled_no_write

#print axioms service_no_account
#print axioms service_write_requests
#print axioms service_write_authorized
#print axioms service_unbound_no_write
#print axioms service_settled_no_write

end Runner.InputService

attribute [guide_entry] Runner.InputService.verifyMeasuredInteraction
  Runner.InputService.settlementCheck Runner.InputService.retire Runner.InputService.AccountingEdit
  Runner.Housekeeping.bookkeepingDeadline Runner.Housekeeping.immediateFailure
