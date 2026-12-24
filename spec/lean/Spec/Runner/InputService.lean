import Spec.Runner.Ordinary
import Spec.Runner.Delivery

namespace Runner.InputService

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
  deferredAttemptStarted : Bool := false
  literal : Option ActiveWrite := none
  profile : Option Delivery.Program := none
  delivery : Option Delivery.Active := none
  literalCompletedAt : Option Nat := none
  closing : Option Closing := none
  verification : Option Verification := none
  finishReason : Option String := none
  submitted : Bool := false
  awaitingRead : Bool := false

def Entry.receipt (entry : Entry) : Receipt := ⟨entry.key, entry.identity, entry.current.row⟩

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

structure State where
  entries : List Entry := []
  fifo : List OperationKey := []
  nextInputId : Nat := 1

def State.receipts (state : State) : List Receipt := state.entries.map Entry.receipt

private def State.unresolved (state : State) : Bool :=
  state.entries.any fun entry => entry.current.row == .inProgress || entry.current.row == .uncertain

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
  deliveryCapability : Input.Kind → Delivery.Capability :=
    fun kind => Delivery.productionCapability scenario.backend none kind

private def Context.key (context : Context) (payload : Submission) : OperationKey :=
  ⟨context.scenario.owner.database, context.scenario.owner.runId, payload.operationKey⟩

private def Context.owns (context : Context) (turn : Turn) : Bool :=
  !turn.shutdown && !context.fenced && turn.owner == .verified context.scenario.owner

private def Context.drain (context : Context) (turn : Turn) : Bool :=
  context.synchronized && !context.manualPending && turn.paneLocked &&
    turn.drainedAt == some context.snapshot.screenSeq

private def Context.interaction (context : Context) : Delivery.Interaction :=
  let editor := Editor.inspect context.scenario.backend .member context.snapshot
  if Detector.nativeMenu context.scenario.backend editor.screen then .openForm
  else if editor.blocked then .candidate
  else .clear

private def Context.selection (context : Context) (turn : Turn) (payload : Submission)
    (deadline : Nat) (earlier : Bool) : Except String Delivery.Selection :=
  Delivery.select (context.deliveryCapability payload.kind)
    ⟨context.scenario.backend, context.snapshot, context.interaction, context.observerReady,
      earlier || context.notificationOccupied, deadline - turn.now⟩ payload.kind payload.literal

private def Context.stageObservation (context : Context) (turn : Turn) : Delivery.StageObservation :=
  ⟨turn.now, context.owns turn, turn.paneLocked,
    context.drain turn && !context.notificationOccupied, context.observerReady, context.interaction⟩

private def Context.composerEligible (context : Context) (payload : Submission) : Bool :=
  if (context.deliveryCapability payload.kind).plan.isNone then context.interaction == .clear
  else context.editorEligible payload.kind && context.editorFits payload

private def Context.eligible (context : Context) (turn : Turn) (payload : Submission) : Bool :=
  context.owns turn && !context.notificationOccupied && context.drain turn &&
    context.composerEligible payload

private def Context.check (context : Context) (turn : Turn) (state : State) (entry : Entry)
    (zero : Bool) : Input.Check :=
  { observed := entry.identity
    now := turn.now
    exclusive := context.owns turn &&
      entry.key.database == context.scenario.owner.database &&
      entry.identity.run == context.scenario.owner.runId &&
      entry.identity.epoch == context.scenario.owner.epoch
    zeroBytes := zero
    fifoHead := state.fifo.head? == some entry.key
    unsuspended := !context.manualPending
    eligible := if entry.profile.isSome then
      context.owns turn && !context.notificationOccupied && context.drain turn &&
        context.editorEligible entry.payload.kind && context.editorFits entry.payload
      else context.eligible turn entry.payload
    paneLocked := turn.paneLocked
    synchronized := context.synchronized }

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
      awaitingRead := false }
  else entry

def retire (state : State) : State :=
  { state with entries := state.entries.map Entry.retire, fifo := [] }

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

private def Emission.toEffect : Emission state → Effect
  | .receipt id request => .request id (.receipt request)
  | .write record _ => .request record.requestId (.ptyWrite record.request)
  | .inputResult key row diagnostic => .inputResult key row diagnostic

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

private def ChangeSet.written (state : State) (old : Entry) (stored : old ∈ state.entries)
    (edit : EntryChange old) (record : WriteRecord) (authority : state.authorizes record.request)
    (accounted : EntryAccounting old edit [record]) :
    ChangeSet state :=
  ⟨state.replace edit.next, .replace old stored edit rfl, [.write record authority],
    .replace old stored edit rfl accounted⟩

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

private def startDelivery (context : Context) (turn : Turn) (entry : Entry)
    (program : Delivery.Program) : Entry :=
  let fallback := program.method == .fallback
  { entry with
    literal := if fallback then none else some (pendingLiteral context entry context.occurrence)
    profile := if fallback then none else some program
    delivery := if fallback then some (Delivery.Active.start program entry.key entry.identity.inputId
      context.occurrence turn.now entry.deadline) else none }

private def inputResult (entry : Entry) (reason : Option String := none) : Emission state :=
  .inputResult entry.key entry.current.row reason

private def hold (key : OperationKey) (reason : String) : Emission state :=
  .inputResult key .absent (some reason)

private def terminalZeroByte (entry : Entry) (reason : String) : Entry :=
  { entry with
    payload := { entry.payload with literal := "" }
    literal := none
    profile := none
    delivery := none
    awaitingRead := false
    finishReason := some reason }

private def intake (state : State) (context : Context) (turn : Turn)
    (payload : Submission) : Except String (ChangeSet state) := do
  let key := context.key payload
  let deadline := min payload.expires (turn.now + 5000)
  match checked : preflight key payload context.scenario.recipient.toNat context.scenario.owner.epoch
      state.nextInputId (Int.ofNat turn.now) state.receipts with
  | .error failure => throw failure
  | .ok (.bound receipt same) =>
      return .same state [.inputResult key receipt.row
        (if same then none else some "conflicting input operation key reuse")]
  | .ok (.new identity) =>
    if deadline ≤ turn.now || !context.owns turn || !context.synchronized then
      return .same state [hold key "ordinary input is held before insertion"]
    let entry : Entry := {
      key, identity, payload, deadline
      current := Input.initial identity, history := [], reachable := .nil, groupExact := rfl }
    let check := context.check turn state entry true
    let selection ← context.selection turn payload deadline (!state.fifo.isEmpty || state.unresolved)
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
        let exchanged := exchange context turn (.insert identity .immediate)
        let effect : Emission state := .receipt exchanged.id exchanged.request
        let response := exchanged.response
        match transaction response with
        | .committed =>
            let entry := entry.advance (.immediate (g := check) writable)
            return commit (startDelivery context turn entry program) rfl rfl rfl [effect] rfl
        | .lostReply true =>
          let entry := entry.advance (.lostInsert (g := check) rfl .immediate true)
          return commit entry rfl rfl rfl [effect, inputResult entry (some "receipt insertion reply lost")] rfl
        | _ => return .same state [effect, hold key "ordinary input insertion did not commit"]
    let exchanged := exchange context turn (.insert identity .deferred)
    let effect : Emission state := .receipt exchanged.id exchanged.request
    let response := exchanged.response
    match transaction response with
    | .committed =>
        let entry := entry.advance (.enqueue (g := check) rfl)
        return commit entry rfl rfl rfl [effect, inputResult entry] rfl (state.fifo ++ [key])
    | .lostReply true =>
        let entry := entry.advance (.lostInsert (g := check) rfl .deferred true)
        return commit entry rfl rfl rfl [effect, inputResult entry (some "receipt insertion reply lost")] rfl
    | _ => return .same state [effect, hold key "ordinary input insertion did not commit"]

private def begin (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (source : entry.current = Input.owned entry.identity .ready .queued) :
    ChangeSet state := Id.run do
  if state.unresolved then return .same state
  if !entry.deferredAttemptStarted &&
      (context.notificationOccupied || context.manualPending ||
       !context.composerEligible entry.payload) then
    return .same state
  let deadline := if entry.deferredAttemptStarted then entry.deadline else attemptDeadline turn.now none
  let started := { entry with deadline, deferredAttemptStarted := true }
  let check := context.check turn state entry true
  if deadline ≤ turn.now then
    if proof : check.zero entry.identity then
      let transition : Input.Step entry.identity entry.current (.retain (.settle .ready))
          (Input.owned entry.identity .ready (.pending (.settle .ready) check.now)) := by
        rw [source]
        exact .cancelQueued proof
      let reason := if !turn.paneLocked then "pane_input_busy"
        else if !context.synchronized then "observer_unavailable"
        else "delivery_budget_exhausted"
      let edit := EntryChange.step entry transition
      let updated := terminalZeroByte { edit.next with deadline, deferredAttemptStarted := true } reason
      return .replace state entry stored (edit.update updated rfl rfl rfl rfl)
  if guard : check.writable entry.identity deadline ∧ check.fifoHead = true then
    let transition : Input.Step entry.identity entry.current (.retain .beginAttempt)
        (Input.owned entry.identity .ready (.pending .beginAttempt deadline)) := by
      rw [source]
      exact .beginAttempt guard.2 guard.1
    let edit := EntryChange.step entry transition
    let updated := { edit.next with deadline, deferredAttemptStarted := true }
    return .replace state entry stored (edit.update updated rfl rfl rfl rfl)
  return .replace state entry stored ((EntryChange.same entry).update started rfl rfl rfl rfl)

private def deferredChange (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (change : Input.Change) (deadline : Nat)
    (source : entry.current = Input.owned entry.identity change.source (.pending change deadline)) :
    ChangeSet state := Id.run do
  let check := context.check turn state entry true
  if guard : check.zero entry.identity ∧ change.due check deadline then
    let exchanged := exchange context turn (.deferred entry.identity change)
    let effect : Emission state := .receipt exchanged.id exchanged.request
    let response := exchanged.response
    let stepTo := fun next event (transition :
        Input.Step entry.identity (Input.owned entry.identity change.source (.pending change deadline))
          event next) (zero : event.attempts = 0) => EntryChange.step entry (source.symm ▸ transition) zero
    let next : EntryChange entry := match transaction response with
      | .committed => stepTo _ _ (.commit guard.1 guard.2) rfl
      | .lostReply true => stepTo _ _ (.lostAck guard.1 guard.2) rfl
      | .lostReply false => stepTo _ _ (.lostSource guard.1 guard.2) rfl
      | _ => stepTo _ _ (.rollback guard.1 guard.2) rfl
    let updated := { next.next with awaitingRead := true }
    have quiet : next.newGroup = none := by
      cases outcome : transaction response <;> try simp [next, outcome, stepTo, EntryChange.step, EntryChange.stepGroup]
      case lostReply committed =>
        cases committed <;> rfl
    return .replace state entry stored (next.update updated rfl rfl rfl rfl) [effect] (charge := quiet)
  return .same state

private def deferredRecovery (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (row : Input.Row) (change : Input.Change) (deadline : Nat)
    (source : entry.current = Input.owned entry.identity row (.pending change deadline)) :
    Except String (ChangeSet state) := do
  let check := context.check turn state entry true
  let exchanged := exchange context turn (.read entry.identity)
  let effect : Emission state := .receipt exchanged.id exchanged.request
  let response := exchanged.response
  let save := fun next (quiet : next.newGroup = none) => ChangeSet.replace state entry stored next [effect] (charge := quiet)
  let advance := fun next event (transition :
      Input.Step entry.identity (Input.owned entry.identity row (.pending change deadline))
        event next) (zero : event.attempts = 0) => EntryChange.step entry (source.symm ▸ transition) zero
  let .receipt (some (actual, observed)) := response
    | return save (advance _ _ .unavailable rfl) rfl
  let observedCheck := { check with observed := actual }
  if bad : observedCheck.observed ≠ entry.identity ∨
      (observed ≠ change.source ∧ observed ≠ change.destination) then
    let next := advance _ _ (.fence (g := observedCheck) observed bad) rfl
    return .replace state entry stored next [effect, inputResult next.next (some "deferred input state changed")]
  if observed ≠ row then
    return .same state [effect, inputResult entry (some "deferred input state changed")]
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
  if original : row = change.source then
    return save ((EntryChange.same entry).update { entry with awaitingRead := false } rfl rfl rfl rfl) rfl
  match selected : change with
  | .beginAttempt =>
    if branch : row = .inProgress then
      if guard : check.writable entry.identity deadline then
        let .ready program ← context.selection turn entry.payload deadline false
          | return .same state [effect]
        let transition : Input.Step entry.identity
            (Input.owned entry.identity row (.pending .beginAttempt deadline)) .confirmBegin
            (Input.owned entry.identity .inProgress (.armed .deferred deadline)) := by
          rw [branch]
          exact .confirmBegin guard
        let edit := advance _ _ (by rw [selected]; exact transition) rfl
        let updated := startDelivery context turn { edit.next with awaitingRead := false } program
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
        return save (edit.update { edit.next with awaitingRead := false } rfl rfl rfl rfl) rfl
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
        let exchanged := exchange context turn (.record entry.identity .ready)
        let effect : Emission state := .receipt exchanged.id exchanged.request
        let response := exchanged.response
        let stepTo := fun next event (transition : Input.Step entry.identity
          (Input.owned entry.identity .inProgress (.armed .immediate deadline)) event next)
          (uncharged : event.attempts = 0) => EntryChange.step entry (source.symm ▸ transition) uncharged
        match transaction response with
        | .committed =>
          let edit := stepTo _ _ (.requeueImmediate zero) rfl
          let next := { edit.next with delivery := none }
          return .replace state entry stored (edit.update next rfl rfl rfl rfl)
            [effect, inputResult next (some reason)]
            (entry.key :: state.fifo)
        | .lostReply committed =>
          let edit := stepTo _ _ (.lostRequeue zero committed) rfl
          let next := { edit.next with delivery := none }
          return .replace state entry stored (edit.update next rfl rfl rfl rfl) [effect,
            inputResult next (some "receipt requeue reply lost")]
        | _ => return .same state [effect]
      let edit := EntryChange.step entry (source.symm ▸ Input.Step.stopImmediate (d := deadline) zero)
      let next := { edit.next with delivery := none, finishReason := some reason }
      return replace (edit.update next rfl rfl rfl rfl) rfl
    | .deferred =>
      have source : entry.current = Input.owned entry.identity .inProgress (.armed .deferred deadline) :=
        selected ▸ source
      if before : requeue = true ∧ check.now < deadline then
        let edit := EntryChange.step entry (source.symm ▸ Input.Step.restore zero before.2)
        let next := { edit.next with delivery := none, awaitingRead := false }
        return replace (edit.update next rfl rfl rfl rfl) rfl
      let edit := EntryChange.step entry (source.symm ▸ Input.Step.cancelActive (d := deadline) zero)
      return replace (edit.update (terminalZeroByte edit.next reason) rfl rfl rfl rfl) rfl
  return .same state

private def writeFallbackFirst (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries) (active : Delivery.Active) (path : Input.Path) (deadline : Nat)
    (source : entry.current = Input.owned entry.identity .inProgress (.armed path deadline)) :
    Except String (ChangeSet state) := do
  let screen := context.stageObservation turn
  match Delivery.nextRequest active screen with
  | .wait => return .same state
  | .requeue reason => return pauseFallbackFirst state context turn entry stored path deadline source reason true
  | .stop reason => return pauseFallbackFirst state context turn entry stored path deadline source reason false
  | .complete => throw "armed ordinary fallback has already completed"
  | .write request =>
    let check := { context.check turn state entry true with eligible := true }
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
        ChangeSet.written state entry stored edit record authority
          (.first addressed.down effective charged (edit.noPrevious charged))
      let untouched := fun (edit : EntryChange entry) (uncharged : edit.newGroup = none)
          (quiet : record.possiblyEffective = false) =>
        ChangeSet.written state entry stored edit record authority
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
    (source : entry.current = Input.owned entry.identity .inProgress (.armed path deadline)) :
    Except String (ChangeSet state) := do
  let check := context.check turn state entry true
  if guard : check.writable entry.identity deadline then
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
        ChangeSet.written state entry stored edit record authority
          (.first addressed.down effective charged (edit.noPrevious charged))
      let untouched := fun (edit : EntryChange entry) (uncharged : edit.newGroup = none)
          (quiet : record.possiblyEffective = false) =>
        ChangeSet.written state entry stored edit record authority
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
  if suspended : path = .deferred ∧ check.zero entry.identity ∧ check.now < deadline then
    if context.synchronized && !context.editorEligible entry.payload.kind then
      let transition : Input.Step entry.identity entry.current (.retain .restore)
          (Input.owned entry.identity .inProgress (.pending .restore deadline)) := by
        rw [source, suspended.1]
        exact .restore suspended.2.1 suspended.2.2
      let edit := EntryChange.step entry transition
      let next := { edit.next with literal := none, profile := none, awaitingRead := false }
      return .replace state entry stored (edit.update next rfl rfl rfl rfl)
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

private def recordStop (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (progress : Input.Progress)
    (source : entry.current = Input.owned entry.identity .inProgress (.stopped progress)) :
    ChangeSet state :=
  let exchanged := exchange context turn (.record entry.identity .uncertain)
  let effect : Emission state := .receipt exchanged.id exchanged.request
  let response := exchanged.response
  if (transaction response).didCommit then
    let check := context.check turn state entry false
    let transition : Input.Step entry.identity entry.current .uncertain
        (Input.owned entry.identity .uncertain (.stopped progress)) :=
      source.symm ▸ Input.Step.uncertain (g := check) rfl
    let edit := EntryChange.step entry transition
    .replace state entry stored edit [effect, inputResult edit.next entry.finishReason]
      (state.fifo.filter (· != entry.key))
  else .same state [effect]

private def recordSubmit (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (deadline offset : Nat)
    (source : entry.current = Input.owned entry.identity .inProgress (.writing deadline offset)) :
    ChangeSet state :=
  let exchanged := exchange context turn (.record entry.identity .accepted)
  let effect : Emission state := .receipt exchanged.id exchanged.request
  let response := exchanged.response
  if (transaction response).didCommit then
    let check := context.check turn state entry false
    let transition : Input.Step entry.identity entry.current .accepted
        (Input.owned entry.identity .accepted (.stopped (.positive offset))) :=
      source.symm ▸ Input.Step.accepted (g := check) rfl
    let edit := EntryChange.step entry transition
    let next := { edit.next with literal := none, profile := none, delivery := none, verification := none }
    .replace state entry stored (edit.update next rfl rfl rfl rfl) [effect, inputResult next]
      (state.fifo.filter (· != entry.key))
  else .same state [effect]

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
        ChangeSet.written state entry stored edit record authority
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
          let next := { edit.next with delivery := some advanced.next }
          return written (edit.update next rfl rfl rfl rfl) rfl
        throw "fallback suffix has no bytes"
      | .noEffect =>
        if let some reason := advanced.next.stopped then
          return written (writerInterrupted entry deadline offset reason source) rfl
        return ChangeSet.repeated state entry stored record addressed.down permit pinned.down
      | .unknownSuffix => return written (writerInterrupted entry deadline offset "write_failed" source) rfl
      | _ => throw "fallback suffix does not belong to the armed attempt"
    return .same state

private def serviceWriting (state : State) (context : Context) (turn : Turn) (entry : Entry)
    (stored : entry ∈ state.entries)
    (active : ActiveWrite) (deadline offset : Nat)
    (source : entry.current = Input.owned entry.identity .inProgress (.writing deadline offset)) :
    Except String (ChangeSet state) := do
  let replace := fun edit (charge : edit.newGroup = none) => ChangeSet.replace state entry stored edit (charge := charge)
  let stop := fun reason => replace (writerInterrupted entry deadline offset reason source) rfl
  let keep := fun updated (key ident history current group) =>
    replace ((EntryChange.same entry).update updated key ident history current group) rfl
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
        ChangeSet.written state entry stored edit record authority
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
      let some acquiredAt := context.acquiredAt
        | return keep { entry with verification := some { verification with firstBare := none } } rfl rfl rfl rfl rfl
      if !context.drain turn || !context.drainedChildOutput || acquiredAt > turn.now then
        return keep { entry with verification := some { verification with firstBare := none } } rfl rfl rfl rfl rfl
      match verifySubmit verification acquiredAt turn.now context.snapshot.screenSeq
          (context.comparison entry.payload) with
      | .wait next => return keep { entry with verification := some next } rfl rfl rfl rfl rfl
      | .submitUnconfirmed => return stop "submit_unconfirmed"
      | .accepted => pure ()
    return recordSubmit state context turn entry stored deadline offset source
  let literalDone := active.offset == active.literal.bytes.length
  let verified := (entry.profile.map (·.verified)).getD (context.verifiedComposer entry.payload.kind)
  let submitBytes := (entry.profile.bind (fun profile => profile.stages[1]?)).map (·.bytes)
  let submitBytes := submitBytes.getD (context.submitBytes entry.payload.kind)
  let canContinue := context.drain turn && !context.notificationOccupied &&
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
        ChangeSet.written state entry stored edit record authority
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
                some ⟨verificationCutoff turn.now deadline, context.snapshot.screenSeq, none⟩
                else none
              let next := { edit.next with submitted := true, verification }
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
  if turn.now < literalCutoff deadline && canContinue then return .same state
  match closeInterrupted active turn.now false with
  | .ok (some closing) =>
    let written := ByteArray.mk (active.literal.bytes.take active.offset).toArray
    let completePrefix := active.offset ≤ active.literal.bytes.length - pasteClose.length &&
      (String.fromUTF8? written).isSome
    let reason := if !completePrefix then "short_write"
      else if literalCutoff deadline ≤ turn.now then "deadline_expired"
      else "composer_unreadable"
    return keep { entry with closing := some closing, finishReason := some reason } rfl rfl rfl rfl rfl
  | .ok none => return stop "short_write"
  | .error _ => return stop "write_failed"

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

private def serviceRaw (state : State) (context : Context) (turn : Turn) :
    Except String (ChangeSet state) := do
  if turn.shutdown || context.fenced || turn.owner == .lost then
    return .retired state
  if !turn.service || !context.owns turn then return .same state
  if stored : (state.entries.find? Entry.active).isSome then
    let entry := (state.entries.find? Entry.active).get stored
    have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get stored).symm
    match phase : entry.current with
    | ⟨.inProgress, .armed path deadline, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        if let some fallback := entry.delivery then
          return ← writeFallbackFirst state context turn entry member fallback path deadline
            (by simpa [Input.owned, same] using phase)
        if let some active := entry.literal then
          return ← writeFirst state context turn entry member active path deadline
            (by simpa [Input.owned, same] using phase)
    | ⟨.inProgress, .writing deadline offset, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        if let some fallback := entry.delivery then
          return ← serviceFallbackWriting state context turn entry member fallback deadline offset
            (by simpa [Input.owned, same] using phase)
        if let some active := entry.literal then
          return ← serviceWriting state context turn entry member active deadline offset
            (by simpa [Input.owned, same] using phase)
    | _ => pure ()
  let stopped := state.entries.find? (fun entry =>
      match entry.current.row, entry.current.live with
      | .inProgress, .stopped _ => true
      | _, _ => false)
  if known : stopped.isSome then
    let entry := stopped.get known
    have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get known).symm
    match phase : entry.current with
    | ⟨.inProgress, .stopped progress, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        return recordStop state context turn entry member progress
          (by simpa [Input.owned, same] using phase)
    | _ => pure ()
  if let some payload := turn.submissions.head? then
    return ← intake state context turn payload
  if let some key := state.fifo.head? then
    if present : (state.entry key).isSome then
      let entry := (state.entry key).get present
      have member : entry ∈ state.entries := List.mem_of_find?_eq_some (Option.some_get present).symm
      match phase : entry.current with
      | ⟨.ready, .queued, some epoch⟩ =>
        if same : epoch = entry.identity.epoch then
          return begin state context turn entry member (by simpa [Input.owned, same] using phase)
      | ⟨row, .pending change deadline, some epoch⟩ =>
        if same : epoch = entry.identity.epoch then
          if original : row = change.source ∧ entry.awaitingRead = false ∧
              (turn.now < deadline ∨ settling change = true) then
            return deferredChange state context turn entry member change deadline
              (by simpa [Input.owned, same, original.1] using phase)
          return ← deferredRecovery state context turn entry member row change deadline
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
      | receipt _ _ | inputResult _ _ _ => exact ih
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
  | receipt _ _ | inputResult _ _ _ => cases addressed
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
