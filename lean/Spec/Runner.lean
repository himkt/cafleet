import Spec.Runner.Ordinary
import Spec.Runner.Notification
import Spec.Runner.Editor
import Spec.Runner.InputService
import Spec.Runner.Housekeeping
import Spec.Runner.Delivery
import Spec.Runner.Snapshot
import Spec.OuterInput

namespace Runner

structure Occupied where
  target : MessageTarget
  submittedAt : Option Nat := none
  savedClear : Bool := false
  deriving DecidableEq, Repr

structure Notification where
  reservation : Queue.Reservation
  write : ActiveWrite
  initialFrame : Terminal.Snapshot
  insertion : String
  editorGeneration : Nat
  echoed : Nat := 0
  effective : Bool := false
  attemptedAt : Option String := none
  plan : NotificationPlan

structure FrozenNotification where
  reservation : Queue.Reservation
  plan : NotificationPlan
  deriving DecidableEq, Repr

inductive DeliveryState where
  | unreserved (closing : Option Closing)
  | reserved (frozen : FrozenNotification)
  | writing (active : Notification)
  | accounting (pending : Accounting) (plan : NotificationPlan)

namespace DeliveryState

def pending : DeliveryState → Option Accounting
  | .accounting account _ => some account
  | _ => none

def notification : DeliveryState → Option Notification
  | .writing active => some active
  | _ => none

def frozen : DeliveryState → Option FrozenNotification
  | .unreserved _ => none
  | .reserved saved => some saved
  | .writing active => some ⟨active.reservation, active.plan⟩
  | .accounting account plan => some ⟨account.reservation, plan⟩

def closing : DeliveryState → Option Closing
  | .unreserved cleanup => cleanup
  | _ => none

def abandon (delivery : DeliveryState) (write : WriteRequest) : DeliveryState :=
  match delivery with
  | .writing active =>
    .writing (if write.stage == .literal && active.write.target == write.target then
      { active with effective := true } else active)
  | _ => delivery

@[simp] theorem abandon_pending (delivery : DeliveryState) (write : WriteRequest) :
    (delivery.abandon write).pending = delivery.pending := by
  cases delivery <;> rfl

@[simp] theorem abandon_closing (delivery : DeliveryState) (write : WriteRequest) :
    (delivery.abandon write).closing = delivery.closing := by
  cases delivery <;> rfl

@[simp] theorem abandon_frozen (delivery : DeliveryState) (write : WriteRequest) :
    (delivery.abandon write).frozen = delivery.frozen := by
  cases delivery <;> simp only [abandon] <;> first | rfl | split <;> rfl

@[simp] theorem abandon_notification (delivery : DeliveryState) (write : WriteRequest) :
    (delivery.abandon write).notification = delivery.notification.map (fun active =>
      if write.stage == .literal && active.write.target == write.target then
        { active with effective := true } else active) := by
  cases delivery <;> rfl

end DeliveryState

structure EnterAuthority where
  target : MessageTarget
  sender : Int
  literal : String
  attempt : Nat
  literalBoundary : Nat
  bracketed : Bool
  zeroAttempts : Nat := 0
  deriving DecidableEq, Repr

inductive Status where
  | running | completed (exitStatus : Int) | lost
  deriving DecidableEq, Repr

inductive MessagePhase where
  | idle | reserved (reservation : Queue.Reservation) | writing (reservation : Queue.Reservation)
  | pending (accounting : Accounting) | fenced | down
  deriving DecidableEq, Repr

inductive MessageAction where
  | insert (row : Storage.MessageRow)
  | reserve (reservation : Queue.Reservation) (result : TransactionResult)
  | write (record : WriteRecord)
  | complete (accounting : Accounting)
  | account (accounting : Accounting) (reply : Response)
  | release (reservation : Queue.Reservation) (result : TransactionResult)
  | interrupt (reservation : Queue.Reservation) (attemptedAt : String) (result : TransactionResult)
  | fence | crash | retire | restart
  deriving DecidableEq, Repr

inductive MessageRows (before : List Storage.MessageRow) : MessageAction → List Storage.MessageRow → Prop where
  | unchanged : MessageRows before action before
  | inserted {row : Storage.MessageRow} (positive : 0 < row.id) (queued : row.status = "queued") (unreserved : row.previewReservedAt = none)
      (fresh : ∀ prior ∈ before, prior.id ≠ row.id) :
      MessageRows before (.insert row) (before ++ [row])
  | reserved {result : TransactionResult} (committed : result.didCommit = true)
      (updated : Queue.reserve before reservation = .ok after) :
      MessageRows before (.reserve reservation result) after
  | accounted {reply : Response} {pending : Accounting}
      (committed : reply.accountingDecision = .committed ∨
        reply.accountingDecision = .committedWithoutReply)
      (updated : Queue.complete before pending.reservation pending.completedAt = .ok after) :
      MessageRows before (.account pending reply) after
  | released {result : TransactionResult} (committed : result.didCommit = true)
      (updated : Queue.release before reservation = .ok after) :
      MessageRows before (.release reservation result) after
  | interrupted {result : TransactionResult} (committed : result.didCommit = true)
      (updated : Queue.uncertain before reservation attemptedAt = .ok after) :
      MessageRows before (.interrupt reservation attemptedAt result) after
  | retired {id : Option Int} (updated : Queue.retire before recipient attempt = .ok (after, id)) :
      MessageRows before .retire after

structure ValidatedPreview (owner : Lifecycle.Ownership) (observedOwner : OwnerObservation) (paneLocked : Bool) where
  reservation : Queue.Reservation
  rows : List Storage.MessageRow
  snapshot : ∀ recipient, Queue.Snapshot rows recipient
  validated : Queue.validate rows reservation = .ok ()
  verified : observedOwner = .verified owner
  exclusive : paneLocked = true
  deriving DecidableEq, Repr

structure RequestAuthority where
  owner : Lifecycle.Ownership
  observedOwner : OwnerObservation
  paneLocked : Bool
  atTime : Nat
  drainAcquiredAt : Option Nat
  validatedPreview : Option (ValidatedPreview owner observedOwner paneLocked) := none
  deriving DecidableEq, Repr

structure DirectorRelay where
  platform : Lifecycle.HostPlatform
  uid : Nat
  status : DirectorStatus.State := {}

structure MessageMicrostep where
  beforeRows : List Storage.MessageRow
  afterRows : List Storage.MessageRow
  beforeSnapshot : ∀ recipient, Queue.Snapshot beforeRows recipient
  afterSnapshot : ∀ recipient, Queue.Snapshot afterRows recipient
  beforePhase : MessagePhase
  afterPhase : MessagePhase
  owner : Lifecycle.Ownership
  afterOwner : Lifecycle.Ownership
  recipient : Int
  observedOwner : OwnerObservation
  priorOwner : Lifecycle.ProcessEvidence
  paneLocked : Bool
  attemptEvidence : Option Queue.Attempt
  requestAuthority : Option RequestAuthority
  priorWrites : List WriteRecord
  action : MessageAction
  rowEffect : MessageRows beforeRows action afterRows
  deriving DecidableEq, Repr

theorem emptyQueueSnapshot (recipient : Int) : Queue.Snapshot [] recipient := by
  constructor <;> simp [Messaging.sqlQueue]

structure State where
  scenario : Scenario
  terminal : Terminal.State
  ptySize : Nat × Nat := (scenario.rows, scenario.cols)
  resizeSeq : Nat := 0
  clock : Nat := 0
  deadlines : Deadlines := {}
  queued : List Storage.MessageRow := []
  queueSnapshot : ∀ recipient, Queue.Snapshot queued recipient := by exact emptyQueueSnapshot
  occupied : Option Occupied := none
  enter : Option EnterAuthority := none
  delivery : DeliveryState := .unreserved none
  attemptEvidence : Option Queue.Attempt := none
  outer : OuterInput.State := {}
  childOutputWatermark : Nat := 0
  drainState : Option Drain.State := none
  drainProof : Option Drain.Proof := none
  fatalDrain : Option String := none
  interactionEpisodes : Detector.EpisodeState := {}
  input : InputService.State := {}
  housekeeping : Housekeeping.State := {}
  directorRelay : Option DirectorRelay := none
  ordinaryBarrier : Option Nat := none
  messages : List MessageMicrostep := []
  writes : List WriteRecord := []
  awaiting : List (RequestId × Request) := []
  requestAuthorities : List (RequestId × RequestAuthority) := []
  notificationCheckpoints : List (RequestId × WriteRequest × Due × State) := []
  requestChannel : Nat
  occurrence : Nat := 0
  fenced : Bool := false
  transportStopped : Bool := false
  processLost : Bool := false
  status : Status := .running

def State.pending (state : State) : Option Accounting := state.delivery.pending
def State.notification (state : State) : Option Notification := state.delivery.notification
def State.frozen (state : State) : Option FrozenNotification := state.delivery.frozen
def State.closing (state : State) : Option Closing := state.delivery.closing

theorem State.delivery_eq_writing {state : State} {active : Notification}
    (installed : state.notification = some active) :
    state.delivery = .writing active := by
  cases delivery : state.delivery <;> simp_all [State.notification, DeliveryState.notification]

structure Visible where
  queued : List Storage.MessageRow
  occupied : Option Occupied
  pending : Option Accounting
  fenced : Bool
  awaiting : List (RequestId × Request)
  receipts : List Receipt
  writes : List WriteRecord
  deriving DecidableEq, Repr

structure Observation where
  effects : List Effect
  visible : Visible
  status : Status
  deriving DecidableEq, Repr

def State.visible (state : State) : Visible :=
  ⟨state.queued, state.occupied, state.pending, state.fenced, state.awaiting, state.input.receipts, state.writes⟩

def State.messagePhase (state : State) : MessagePhase :=
  if state.status != .running then .down
  else if state.fenced then .fenced
  else if let some pending := state.pending then .pending pending
  else if let some active := state.notification then
    if active.effective then .writing active.reservation else .reserved active.reservation
  else if let some frozen := state.frozen then .reserved frozen.reservation
  else .idle

def messageMicrostep (before after : State) (turn : Turn) (action : MessageAction)
    (rowEffect : MessageRows before.queued action after.queued) : MessageMicrostep :=
  let authority := match action with
    | .write record => (before.requestAuthorities.find? (·.1 == record.requestId)).map (·.2)
    | _ => none
  {
    beforeRows := before.queued
    afterRows := after.queued
    beforeSnapshot := before.queueSnapshot
    afterSnapshot := after.queueSnapshot
    beforePhase := before.messagePhase
    afterPhase := after.messagePhase
    owner := before.scenario.owner
    afterOwner := after.scenario.owner
    recipient := before.scenario.recipient
    observedOwner := turn.owner
    priorOwner := turn.priorOwner
    paneLocked := turn.paneLocked
    attemptEvidence := before.attemptEvidence
    requestAuthority := authority
    priorWrites := before.writes
    action := action
    rowEffect := rowEffect }

def journal (before after : State) (turn : Turn) (action : MessageAction)
    (rowEffect : MessageRows before.queued action after.queued := by exact .unchanged) : State :=
  { after with messages := after.messages ++ [messageMicrostep before after turn action rowEffect] }

def journalCrash (before after : State) (turn : Turn) (same : after.queued = before.queued := by rfl) : State :=
  journal before after turn .crash (same.symm ▸ MessageRows.unchanged)

def create (scenario : Scenario) : Except String State := do
  if scenario.recipient ≤ 0 then throw "runner recipient must be positive"
  let terminal ← Terminal.initial scenario.rows scenario.cols
  let outer ← OuterInput.configureSubmit {} [13]
  return { scenario, terminal, outer, requestChannel := scenario.invocation }

theorem create_eq {scenario : Scenario} {state : State} (created : create scenario = .ok state) :
    ∃ terminal outer, state = { scenario, terminal, outer, requestChannel := scenario.invocation } := by
  unfold create at created
  split at created
  · contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause => rw [terminal] at created; cases created
  | ok value =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause => rw [terminal, outer] at created; cases created
    | ok configured =>
      rw [terminal, outer] at created
      cases created
      exact ⟨value, configured, rfl⟩

def State.owns (state : State) (turn : Turn) : Bool :=
  turn.owner == .verified state.scenario.owner && !state.fenced

private def State.matchesDirectorBinding (state : State) (binding : DirectorStatus.Identity) : Bool :=
  binding.database == state.scenario.owner.database && binding.runner == state.scenario.owner.process &&
    binding.director == state.scenario.recipient

@[spec_entry] def State.verifiedDirectorBinding (state : State) : Option DirectorStatus.Identity := do
  let relay ← state.directorRelay
  if relay.status.verified && !relay.status.stopped then
    relay.status.binding.filter state.matchesDirectorBinding
  else none

@[spec_entry] def State.directorBound (state : State) : Bool :=
  match state.scenario.role with
  | .member => true
  | .director => state.verifiedDirectorBinding.isSome

@[spec_entry] theorem directorBound_director_iff (state : State) (role : state.scenario.role = .director) :
    state.directorBound = true ↔
      ∃ relay binding, state.directorRelay = some relay ∧ relay.status.verified = true ∧
        relay.status.stopped = false ∧ relay.status.binding = some binding ∧
        binding.database = state.scenario.owner.database ∧ binding.runner = state.scenario.owner.process ∧
        binding.director = state.scenario.recipient := by
  cases installed : state.directorRelay with
  | none => simp [State.directorBound, State.verifiedDirectorBinding, role, installed]
  | some relay =>
    cases binding : relay.status.binding with
    | none => simp [State.directorBound, State.verifiedDirectorBinding, role, installed, binding]
    | some identity =>
      simp [State.directorBound, State.verifiedDirectorBinding, State.matchesDirectorBinding, role, installed,
        binding, Option.filter]
      split
      · rename_i ready
        split
        · rename_i matching
          exact ⟨fun _ => ⟨ready.1, ready.2, matching.1.1, matching.1.2, matching.2⟩, fun _ => rfl⟩
        · rename_i foreign
          exact ⟨fun impossible => Bool.noConfusion impossible, fun holds =>
            False.elim (foreign ⟨⟨holds.2.2.1, holds.2.2.2.1⟩, holds.2.2.2.2⟩)⟩
      · rename_i unavailable
        exact ⟨fun impossible => Bool.noConfusion impossible, fun holds =>
          False.elim (unavailable ⟨holds.1, holds.2.1⟩)⟩

def State.nextId (state : State) : RequestId := ⟨state.requestChannel, state.occurrence⟩

def Response.matches (request : Request) (reply : Response) : Bool :=
  match request, reply with
  | _, .noResponse | _, .processLost => true
  | .ptyWrite pty, .write (.accepted count) => count ≤ pty.bytes.length
  | .reserve .., .storage _ | .release .., .storage _ | .uncertain .., .storage _
  | .account .., .accounting _ | .ptyWrite _, .write _
  | .ptyWrite _, .outstanding => true
  | .receipt (.read ..), .receipt .. | .receipt (.lookupAdmission ..), .receipt .. => true
  | .receipt (.insert ..), .storage _ | .receipt (.deferred ..), .storage _
  | .receipt (.record ..), .storage _ => true
  | _, _ => false

def Turn.validReplySupply (turn : Turn) : Bool :=
  let ids := turn.replies.map (·.id)
  ids.eraseDups.length == ids.length &&
    turn.replies.all (fun reply => reply.response.matches reply.request)

def canReopen (state : State) (scenario : Scenario) (turn : Turn) : Bool :=
  turn.owner == .verified scenario.owner && state.scenario.owner.database == scenario.owner.database &&
    state.scenario.recipient == scenario.recipient && state.scenario.invocation < scenario.invocation &&
    ((!state.processLost && state.scenario.owner == scenario.owner) ||
      (state.scenario.owner.epoch < scenario.owner.epoch &&
        Lifecycle.verifiedTerminated state.scenario.owner.process turn.priorOwner))

private def directorOwnershipConsistent (state : State) (turn : Turn) : Bool :=
  match state.directorRelay, turn.directorStatus.bind (·.bindingObservation) with
  | some relay, some (_, .verified binding) =>
    relay.status.binding == binding || state.pending.isNone || turn.owner != .verified state.scenario.owner
  | _, _ => true

private def directorObservationsAdmissible (state : State) (turn : Turn) : Bool :=
  if state.scenario.role != .director then turn.directorStatus.isNone
  else if !turn.service || turn.shutdown then true
  else
    let status := state.directorRelay.elim ({} : DirectorStatus.State) (·.status)
    let binding := turn.directorStatus.bind (·.bindingObservation)
    let due := decide (status.nextBinding ≤ turn.now)
    let (verified, bound) := match binding with
      | some (_, .verified value) => (true, value.isSome)
      | some (_, .unavailable) => (false, false)
      | none => (status.verified, status.binding.isSome)
    let identityMatches := match binding with
      | some (_, .verified (some identity)) => state.matchesDirectorBinding identity
      | _ => true
    let hostMatches := state.directorRelay.all fun relay =>
      turn.directorStatus.all fun host => host.platform == relay.platform && host.uid == relay.uid
    hostMatches && status.now ≤ turn.now && identityMatches && due == binding.isSome &&
      ((verified && bound && status.publisher.next ≤ turn.now) ==
        (turn.directorStatus.bind (·.publication)).isSome)

structure Exchange where
  state : State
  id : RequestId
  effect : Effect
  response : Response

private def notificationCheckpointRequired (write : WriteRequest) : Bool :=
  match write.target, write.stage with
  | .message _, .literal | .message _, .submit => true
  | _, _ => false

def request (state : State) (turn : Turn) (operation : Request)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked) := none)
    (due : Due := ⟨false, false⟩) : Exchange :=
  let id := state.nextId
  let reply := turn.replies.find? (fun entry => entry.id == id && entry.request == operation)
  let response := reply.elim .noResponse (·.response)
  let awaiting := if response == .outstanding then state.awaiting ++ [(id, operation)]
    else state.awaiting
  let drainProof := match operation with
    | .ptyWrite write => if write.target == .human then state.drainProof else none
    | _ => state.drainProof
  let requestAuthorities := match operation with
    | .ptyWrite _ => state.requestAuthorities ++ [(id,
        ⟨state.scenario.owner, turn.owner, turn.paneLocked, turn.now, state.drainProof.map (·.acquiredAt), preview⟩)]
    | _ => state.requestAuthorities
  let notificationCheckpoints := match operation with
    | .ptyWrite write =>
      if notificationCheckpointRequired write then
        (id, write, due, { state with notificationCheckpoints := [] }) :: state.notificationCheckpoints
      else state.notificationCheckpoints
    | _ => state.notificationCheckpoints
  ⟨{ state with
      occurrence := state.occurrence + 1
      awaiting
      drainProof
      requestAuthorities
      notificationCheckpoints
      processLost := state.processLost || response == .processLost }, id,
    .request id operation, response⟩

theorem request_queued (state : State) (turn : Turn) (operation : Request) :
    (request state turn operation).state.queued = state.queued := rfl

@[spec_entry] def observedResize (state : State) (report : Option (Nat × Nat)) :
    Except String (Option (Terminal.State × (Nat × Nat))) := do
  let some size := report | return none
  if size == state.ptySize then return none
  let terminal ← Terminal.resize state.terminal size.1 size.2
  return some (terminal, size)

private def observeInteraction (scenario : Scenario) (episodes : Detector.EpisodeState)
    (now : Nat) (frame : Terminal.Snapshot) : Detector.EpisodeState :=
  let role := if scenario.role == .member then Detector.Role.member else .director
  (Detector.observeFrame scenario.backend role episodes now frame).1

private def recheckInteraction (scenario : Scenario) (episodes : Detector.EpisodeState)
    (now : Nat) (terminal : Terminal.State) : Detector.EpisodeState :=
  if Detector.recheckDue episodes now then observeInteraction scenario episodes now (Terminal.snapshot terminal)
  else episodes

def ingest (state : State) (turn : Turn) : State × List Effect :=
  let resized := observedResize state turn.resize
  let updated := resized.toOption.join
  let initial := updated.map Prod.fst |>.getD state.terminal
  let ptySize := updated.map Prod.snd |>.getD state.ptySize
  let resizeSeq := updated.elim state.resizeSeq fun result => (Terminal.snapshot result.1).screenSeq
  let observedAt := turn.drain.elim turn.now (fun drain => min turn.now drain.request.startedAt)
  let episodes := updated.elim state.interactionEpisodes fun result =>
    observeInteraction state.scenario state.interactionEpisodes observedAt (Terminal.snapshot result.1)
  let (terminal, episodes) := turn.ptyReads.foldl (fun (terminal, episodes) bytes =>
    let (next, frames) := Terminal.feed terminal ⟨bytes.toArray⟩
    (next, frames.foldl (fun current frame => observeInteraction state.scenario current observedAt frame) episodes))
    (initial, episodes)
  let interactionEpisodes := if turn.drain.isNone then recheckInteraction state.scenario episodes turn.now terminal
    else episodes
  let seq := (Terminal.snapshot terminal).screenSeq
  let (outer, _) := OuterInput.step state.outer turn.now .tick seq
  let outer := turn.outerReads.foldl
    (fun outer bytes => (OuterInput.step outer turn.now (.read bytes) seq).1) outer
  let childOutputWatermark := if turn.ptyReads.any (fun bytes => !bytes.isEmpty) then seq
    else state.childOutputWatermark
  let diagnostics := match resized with
    | .error cause => [.diagnostic cause]
    | .ok _ => []
  ({ state with
      clock := turn.now
      terminal
      ptySize
      resizeSeq
      outer
      enter := if outer.editorGeneration != state.outer.editorGeneration then none else state.enter
      childOutputWatermark
      interactionEpisodes
      fatalDrain := none
      drainProof := none },
    diagnostics ++ turn.ptyReads.map .forwardedOutput)

@[spec_entry] def resizeOutputCurrent (state : State) : Bool :=
  state.resizeSeq == 0 || state.resizeSeq < state.childOutputWatermark

def insertMessage (state : State) (turn : Turn) (row : Storage.MessageRow) :
    State × List Effect :=
  if invalid : row.id ≤ 0 || row.sender ≤ 0 || row.recipient ≤ 0 || row.status ≠ "queued" ||
      row.previewReservedAt ≠ none ||
      state.queued.any (·.id == row.id) then
    (state, [.diagnostic "invalid concurrent queued message insertion"])
  else
    have positive : 0 < row.id := by
      by_cases nonpositive : row.id ≤ 0
      · exact False.elim (invalid (by simp [nonpositive]))
      · omega
    have unreserved : row.previewReservedAt = none := by
      by_cases reserved : row.previewReservedAt = none
      · exact reserved
      · exact False.elim (invalid (by simp [reserved]))
    have queued : row.status = "queued" := by
      by_cases ordinary : row.status = "queued"
      · exact ordinary
      · exact False.elim (invalid (by simp [ordinary]))
    have fresh : ∀ prior ∈ state.queued, prior.id ≠ row.id := by
      intro prior member same
      have conflict : state.queued.any (·.id == row.id) = true :=
        List.any_eq_true.mpr ⟨prior, member, by simp [same]⟩
      exact invalid (by simp [conflict])
    let next := { state with
      queued := state.queued ++ [row]
      queueSnapshot := fun key => Queue.insert_preserves_snapshot row (state.queueSnapshot key) positive fresh unreserved }
    (journal state next turn (.insert row) (.inserted positive queued unreserved fresh), [])

theorem insertMessage_journal (state : State) (turn : Turn) (row : Storage.MessageRow) :
    let next := (insertMessage state turn row).1
    next.scenario = state.scenario ∧ next.messagePhase = state.messagePhase ∧ next.writes = state.writes ∧
    ((next.messages = state.messages ∧ next.queued = state.queued) ∨
      (∃ entry, next.messages = state.messages ++ [entry] ∧ entry.action = .insert row ∧
        entry.beforeRows = state.queued ∧ entry.afterRows = next.queued ∧ entry.owner = state.scenario.owner ∧
        next.queued = state.queued ++ [row] ∧
        0 < row.id ∧ row.status = "queued" ∧ row.previewReservedAt = none ∧
        (∀ old ∈ state.queued, old.id ≠ row.id))) := by
  dsimp only
  unfold insertMessage
  split
  · exact ⟨rfl, rfl, rfl, Or.inl ⟨rfl, rfl⟩⟩
  · next allowed =>
    refine ⟨rfl, rfl, rfl, Or.inr ⟨_, rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_, ?_, ?_⟩⟩
    · by_cases h : row.id ≤ 0
      · exact False.elim (allowed (by simp [h]))
      · omega
    · by_cases h : row.status = "queued"
      · exact h
      · exact False.elim (allowed (by simp [h]))
    · by_cases h : row.previewReservedAt = none
      · exact h
      · exact False.elim (allowed (by simp [h]))
    · intro old present same
      apply allowed
      have existsRow : state.queued.any (·.id == row.id) = true :=
        List.any_eq_true.mpr ⟨old, present, by simp [same]⟩
      simp [existsRow]

def accountingRequest (state : State) (turn : Turn) (due : Due) : Option Request := do
  let pending ← state.pending
  if state.status == .running && due.regular && !turn.shutdown && state.owns turn &&
      turn.owner == .verified pending.owner then
    some (.account pending 0)
  else none

theorem accountingRequest_completed (state : State) (turn : Turn) (due : Due) (code : Int)
    (completed : state.status = .completed code) :
    accountingRequest state turn due = none := by
  cases waiting : state.pending <;> simp [accountingRequest, completed, waiting]

def fence (state : State) (owner : Lifecycle.Ownership) : State × List Effect :=
  ({ state with delivery := .unreserved state.closing, enter := none, fenced := true },
    [.ownerFenced owner])

def applyAccounting (state : State) (pending : Accounting) (reply : Response) :
    State × List Effect :=
  match reply.accountingDecision with
  | .committed | .committedWithoutReply =>
    match committed : Queue.complete state.queued pending.reservation pending.completedAt with
    | .error _ => fence state pending.owner
    | .ok rows =>
      let recorded := { state with
        queued := rows
        queueSnapshot := fun key => Queue.complete_preserves_snapshot pending.reservation pending.completedAt
          (state.queueSnapshot key) committed
        delivery := .unreserved none }
      if reply.accountingDecision == .committed then (recorded, []) else fence recorded pending.owner
  | .retry => (state, [])
  | .fenced discard _ =>
    let stopped := fence state pending.owner
    (stopped.1, (if discard then [.discardAccountingConnection] else []) ++ stopped.2)

theorem applyAccounting_result (state : State) (pending : Accounting) (reply : Response) :
    let next := (applyAccounting state pending reply).1
    next.messages = state.messages ∧ next.writes = state.writes ∧ next.scenario = state.scenario ∧
      (next.queued = state.queued ∨
        ((reply.accountingDecision = .committed ∨
            reply.accountingDecision = .committedWithoutReply) ∧
          Queue.complete state.queued pending.reservation pending.completedAt = .ok next.queued)) := by
  dsimp only
  unfold applyAccounting
  split <;> try exact ⟨rfl, rfl, rfl, Or.inl rfl⟩
  all_goals split <;> simp_all
  all_goals simp [fence]

theorem applyAccounting_rowEffect (state : State) (pending : Accounting) (reply : Response) :
    MessageRows state.queued (.account pending reply) (applyAccounting state pending reply).1.queued := by
  rcases (applyAccounting_result state pending reply).2.2.2 with unchanged | ⟨committed, updated⟩
  · rw [unchanged]
    exact .unchanged
  · exact .accounted committed updated

def notificationOutputCurrent (state : State) : Bool :=
  (Terminal.snapshot state.terminal).screenSeq == state.childOutputWatermark && resizeOutputCurrent state &&
    state.drainState.all fun drain => !drain.parserFenced && drain.observationRemainder.isNone

def EnterAuthority.compare (authority : EnterAuthority) (state : State)
    (editor : Editor.Inspection) : ComposerComparison :=
  if state.childOutputWatermark > authority.literalBoundary && notificationOutputCurrent state then
    editor.compareNotification s!"[cafleet #{authority.target.id} from #{authority.sender}]"
      authority.literal
  else .unreadable

def inspectOccupied (state : State) (due : Due) (editor : Editor.Inspection) : State :=
  match state.occupied with
  | some occupied =>
    if due.occupied && occupied.savedClear && state.pending.isNone then
      { state with occupied := none, enter := none }
    else if occupied.submittedAt.any (· < state.childOutputWatermark) &&
        notificationOutputCurrent state && editor.notificationCleared then
      if !due.occupied || state.pending.isSome then
        { state with occupied := some { occupied with savedClear := true } }
      else { state with occupied := none, enter := none }
    else if state.enter.any (fun authority => authority.compare state editor == .retained) then
      { state with enter := none }
    else state
  | none => state

def observedLost (state : State) (turn : Turn) : Bool :=
  match turn.owner with
  | .lost => true
  | .verified owner => owner ≠ state.scenario.owner
  | .unverified => false

def servicePending (state : State) (turn : Turn) (due : Due) : State × List Effect := Id.run do
  if let some pending := state.pending then
    if observedLost state turn then
      let fenced := fence state pending.owner
      return (journal state fenced.1 turn .fence, fenced.2)
    if let some operation := accountingRequest state turn due then
      let exchanged := request state turn operation
      let accounted := applyAccounting exchanged.state pending exchanged.response
      return (journal exchanged.state accounted.1 turn (.account pending exchanged.response)
        (applyAccounting_rowEffect exchanged.state pending exchanged.response),
        exchanged.effect :: accounted.2)
  return (state, [])

theorem pending_accounting_due (state : State) (turn : Turn) (due : Due) (pending : Accounting)
    (waiting : state.pending = some pending) (regular : due.regular = true)
    (owner : turn.owner = .verified state.scenario.owner)
    (original : pending.owner = state.scenario.owner) (live : state.fenced = false)
    (active : state.status = .running) (running : turn.shutdown = false) :
    ∃ next rest, servicePending state turn due =
      (next, .request state.nextId (.account pending 0) :: rest) := by
  have required : accountingRequest state turn due = some (.account pending 0) := by
    simp [accountingRequest, waiting, regular, owner, original, live, active, running, State.owns]
  have ownership : observedLost state turn = false := by simp [observedLost, owner]
  simp only [servicePending, Id.run, waiting, ownership, Bool.false_eq_true, ↓reduceIte, required]
  exact ⟨_, _, rfl⟩

def snapshot (state : State) : Terminal.Snapshot := Terminal.snapshot state.terminal

def inspectEditor (state : State) : Editor.Inspection :=
  let inspected := Editor.inspect state.scenario.backend state.scenario.role (snapshot state)
  inspected.withCurrentOutput (notificationOutputCurrent state)

def Notification.echoedPrefix (active : Notification) (state : State) : Option Nat := do
  guard (active.editorGeneration == state.outer.editorGeneration)
  let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
  original.continuationPrefix (inspectEditor state) active.insertion active.echoed
    (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)

def drainTransport (state : State) (turn : Turn) : State × List Effect := Id.run do
  let some input := turn.drain | return (state, [])
  if input.request.mode != .retain || turn.now < input.request.startedAt ||
      input.rounds.any (fun round => turn.now < round.checkedAt) then
    return (state, [.diagnostic "runner drain evidence has invalid mode or times"])
  let transport := state.drainState.getD ⟨state.requestChannel, state.terminal, state.outer,
    [], [], none, false, false, state.childOutputWatermark, 0, 0, none⟩
  let transport := { transport with
    terminal := state.terminal
    outer := state.outer
    childOutputSeq := state.childOutputWatermark
    resizeSeq := state.resizeSeq }
  match Drain.runObserved input.config transport input.request input.rounds with
  | .error reason => return (state, [.diagnostic reason])
  | .ok (result, observations) =>
    let (drainState, drainProof) := Drain.take result.state
    let output := input.rounds.flatMap fun round => round.facts.filterMap fun fact =>
      match fact.endpoint, fact.reply with
      | .displayWrite bytes, .write (.bytes count) => some (bytes.take count)
      | _, _ => none
    let output := output.map Effect.forwardedOutput
    let effects := match result.outcome with
      | .failed reason diagnostics => output ++ (reason :: diagnostics).map .diagnostic
      | _ => output
    let episodes := observations.frames.foldl (fun current (atTime, frame) =>
      observeInteraction state.scenario current atTime frame) state.interactionEpisodes
    let interactionEpisodes := match result.outcome with
      | .failed .. => episodes
      | _ => recheckInteraction state.scenario episodes turn.now drainState.terminal
    return ({ state with
      terminal := drainState.terminal
      outer := drainState.outer
      enter := if drainState.outer.editorGeneration != state.outer.editorGeneration then none else state.enter
      childOutputWatermark := drainState.childOutputSeq
      drainState := some drainState
      interactionEpisodes
      fatalDrain := observations.fatalFailure
      drainProof }, effects)

private def quiescentDrain (state : State) (turn : Turn) : Bool :=
  match state.drainState, state.drainProof, turn.drain with
  | some transport, some proof, some input =>
    !turn.resizePending && resizeOutputCurrent state && turn.drainedAt.all (· == proof.outputSeq) &&
      turn.drainAcquiredAt.all (· == proof.acquiredAt) &&
      match Drain.validate input.config { transport with terminal := state.terminal, outer := state.outer }
          proof .verified turn.now input.request.deadline with
      | .ok () => true
      | .error _ => false
  | _, _, _ => false

private def humanPending (entry : RequestId × Request) : Bool :=
  match entry.2 with
  | .ptyWrite write => write.target == .human
  | _ => false

@[spec_entry] def transportDrainReady (state : State) (turn : Turn) : Bool :=
  !state.awaiting.any humanPending && quiescentDrain state turn

@[spec_entry] theorem transportDrainReady_resize {state : State} {turn : Turn}
    (ready : transportDrainReady state turn = true) :
    turn.resizePending = false ∧ (0 < state.resizeSeq → state.resizeSeq < state.childOutputWatermark) := by
  simp only [transportDrainReady, Bool.and_eq_true] at ready
  have current := ready.2
  cases transport : state.drainState <;> cases proof : state.drainProof <;> cases input : turn.drain <;>
    simp [quiescentDrain, transport, proof, input, resizeOutputCurrent] at current
  exact ⟨current.1.1.1.1, fun changed => current.1.1.1.2.resolve_left (Nat.ne_of_gt changed)⟩

@[spec_entry] def State.retainedInteraction (state : State) : Delivery.Interaction :=
  if state.interactionEpisodes.candidate.isSome then .candidate
  else match state.interactionEpisodes.active with
  | some episode => if episode.visible then .openForm else .obscured
  | none => .clear

@[spec_entry] def requestDrainReady (state : State) (turn : Turn) : Bool :=
  transportDrainReady state turn && state.retainedInteraction == .clear

@[spec_entry] theorem drained_no_human (state : State) (turn : Turn) (ready : requestDrainReady state turn = true)
    (id : RequestId) (write : WriteRequest) (human : write.target = .human) :
    (id, Request.ptyWrite write) ∉ state.awaiting := by
  intro waiting
  have present : state.awaiting.any humanPending = true :=
    List.any_eq_true.mpr ⟨_, waiting, by simp [humanPending, human]⟩
  simp [requestDrainReady, transportDrainReady, present] at ready

def writeResult (response : Response) : Option WriteResult :=
  match response with
  | .write result => some result
  | .noResponse => some .possibleIO
  | .processLost => some .possibleIO
  | _ => none

def recordWrite (state : State) (id : RequestId) (write : WriteRequest)
    (result : WriteResult) : State × WriteRecord :=
  let record : WriteRecord := ⟨id, write, result⟩
  let zero := write.stage == .literal && !record.possiblyEffective &&
    state.notification.any (fun active => active.write.target == write.target && !active.effective)
  ({ state with
    writes := state.writes ++ [record]
    attemptEvidence := if zero then none else state.attemptEvidence }, record)

def abandonOutstandingStep (turn : Turn) (state : State) (entry : RequestId × Request) : State :=
  let (id, request) := entry
  match request with
  | .ptyWrite write =>
    let logged := recordWrite state id write .possibleIO
    let recorded := logged.1
    let evidence := logged.2
    match write.target with
    | .message _ =>
      let next := { recorded with delivery := recorded.delivery.abandon write }
      journal state next turn (.write evidence)
    | _ => recorded
  | _ => state

theorem recordWrite_fields (state : State) (id : RequestId) (write : WriteRequest) (result : WriteResult) :
    let (next, record) := recordWrite state id write result
    record = ⟨id, write, result⟩ ∧ next.writes = state.writes ++ [record] ∧
      next.queued = state.queued ∧ next.messagePhase = state.messagePhase :=
  ⟨rfl, rfl, rfl, rfl⟩

def humanWrite (state : State) (count : Nat) : Except String State := do
  let seq := (snapshot state).screenSeq
  let outer ← OuterInput.forward state.outer count seq (inspectEditor state).verifiedChat
  let occupied := state.occupied.map fun occupied =>
    if outer.verifiedSubmit != state.outer.verifiedSubmit then
      { occupied with submittedAt := outer.verifiedSubmit.map (·.2) }
    else occupied
  let submitted := state.outer.pendingSubmits.length > outer.pendingSubmits.length
  return { state with outer, occupied, enter := if submitted then none else state.enter }

def forwardHuman (state : State) (turn : Turn) : State × List Effect := Id.run do
  if state.outer.retained.isEmpty || state.closing.isSome || state.notification.isSome ||
      state.awaiting.any (fun entry => match entry.2 with | .ptyWrite _ => true | _ => false) then
    return (state, [])
  let write : WriteRequest := ⟨.human, .forward, state.occurrence, 0, state.outer.retained⟩
  let sent := request state turn (.ptyWrite write)
  let some result := writeResult sent.response | return (sent.state, [sent.effect])
  let (state, _) := recordWrite sent.state sent.id write result
  match result with
  | .accepted count =>
    match humanWrite state count with
    | .ok next => return (next, [sent.effect])
    | .error cause => return (state, [sent.effect, .diagnostic cause])
  | .failed | .possibleIO =>
    return ({ state with transportStopped := true }, [sent.effect])
  | .noIO => return (state, [sent.effect])

def notificationEnterAuthority (state : State) (active : Notification) (target : MessageTarget) :
    Option EnterAuthority :=
  if active.editorGeneration == state.outer.editorGeneration then
    (state.queued.find? (·.id == target.id)).map fun row => {
      target
      sender := row.sender
      literal := active.insertion
      attempt := active.write.attempt
      literalBoundary := (snapshot state).screenSeq
      bracketed := active.write.literal.bracketed }
  else none

theorem notificationEnterAuthority_fields
    (found : notificationEnterAuthority state active target = some authority) :
    authority.target = target ∧ authority.attempt = active.write.attempt := by
  unfold notificationEnterAuthority at found
  split at found
  · obtain ⟨_, _, rfl⟩ := Option.map_eq_some_iff.mp found
    exact ⟨rfl, rfl⟩
  · contradiction

def completeNotification (state : State) (turn : Turn) (active : Notification)
    (target : MessageTarget) : State × List Effect :=
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
  let occupied : Occupied := { target }
  let enter := notificationEnterAuthority state active target
  let next := { state with delivery := .accounting pending active.plan, occupied := some occupied, enter }
  let installed := journal state next turn (.complete pending)
  if installed.owns turn && !turn.shutdown then
    let sent := request installed turn (.account pending 0)
    let accounted := applyAccounting sent.state pending sent.response
    (journal sent.state accounted.1 turn (.account pending sent.response)
      (applyAccounting_rowEffect sent.state pending sent.response), sent.effect :: accounted.2)
  else (installed, [])

def stopNotification (state : State) (turn : Turn) (active : Notification)
    (unknown : Bool) : State × List Effect := Id.run do
  if !state.owns turn || turn.shutdown then
    let fenced := fence state state.scenario.owner
    return (journal state fenced.1 turn .fence, fenced.2)
  let reservation := active.reservation
  let possible := unknown || active.effective
  let attempt := if possible then active.attemptedAt else none
  if possible && attempt.isNone then
    let fenced := fence state state.scenario.owner
    return (journal state fenced.1 turn .fence, .diagnostic "possible PTY write lacks its attempt timestamp" :: fenced.2)
  let owner := state.scenario.owner
  let planned := match attempt with
    | some stamp => (Request.uncertain owner reservation stamp, Queue.uncertain state.queued reservation stamp)
    | none => (.release owner reservation, Queue.release state.queued reservation)
  let sent := request state turn planned.1
  if sent.response == .processLost then
    let fenced := fence sent.state owner
    return (journal sent.state fenced.1 turn .fence, [sent.effect])
  let result : TransactionResult := match sent.response with | .storage result => result | _ => .failed
  let action := match attempt with
    | some stamp => MessageAction.interrupt reservation stamp result
    | none => .release reservation result
  let (updated, recorded) : { next : State // MessageRows sent.state.queued action next.queued } × List Effect :=
    match stored : planned.2 with
    | .ok queued =>
      have snapshot : ∀ key, Queue.Snapshot queued key := by
        intro key
        cases stamp : attempt with
        | none => exact Queue.release_preserves_snapshot reservation (state.queueSnapshot key) (by simpa [planned, stamp] using stored)
        | some timestamp =>
          exact Queue.uncertain_preserves_snapshot reservation timestamp (state.queueSnapshot key)
            (by simpa [planned, stamp] using stored)
      have rowEffect (persisted : result.didCommit = true) : MessageRows sent.state.queued action queued := by
        change MessageRows (request state turn planned.1).state.queued action queued
        rw [request_queued]
        cases stamp : attempt with
        | none =>
          simpa [action, stamp] using
            (MessageRows.released persisted (by simpa [planned, stamp] using stored) :
              MessageRows state.queued (.release reservation result) queued)
        | some timestamp =>
          simpa [action, stamp] using
            (MessageRows.interrupted persisted (by simpa [planned, stamp] using stored) :
              MessageRows state.queued (.interrupt reservation timestamp result) queued)
      if confirmed : result = .committed then
        (⟨{ sent.state with queued, queueSnapshot := snapshot, delivery := .unreserved none },
          rowEffect (by simp [confirmed, TransactionResult.didCommit])⟩, [])
      else if persisted : result.didCommit then
        let fenced := fence { sent.state with queued, queueSnapshot := snapshot } owner
        (⟨fenced.1, rowEffect persisted⟩, fenced.2)
      else
        let fenced := fence sent.state owner
        (⟨fenced.1, .unchanged⟩, fenced.2)
    | .error cause =>
      let fenced := fence sent.state owner
      (⟨fenced.1, .unchanged⟩, .diagnostic cause.message :: fenced.2)
  let next := journal sent.state updated.val turn action updated.property
  let next := if possible then
    match active.write.target with
    | .message target => { next with occupied := some { target }, enter := none }
    | _ => next
    else next
  match closeInterrupted active.write turn.now unknown with
  | .ok closing => return ({ next with delivery := .unreserved closing }, sent.effect :: recorded)
  | .error cause =>
    return (journalCrash next { next with status := .completed 1 } turn,
      sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])

def resolveNotificationWrite (state : State) (turn : Turn) (active : Notification)
    (id : RequestId) (write : WriteRequest) (result : WriteResult) : State × List Effect :=
  match active.write.advance write result with
  | .ok (.pending next) =>
    let logged := recordWrite state id write result
    let observed := logged.1
    let record := logged.2
    let advanced := { active with write := next, effective := active.effective || record.possiblyEffective }
    (journal state { observed with delivery := .writing advanced } turn
      (.write record), [])
  | .ok (.complete next) =>
    let logged := recordWrite state id write result
    let observed := logged.1
    let record := logged.2
    let active := { active with write := next, effective := true }
    let written := journal state { observed with delivery := .writing active } turn (.write record)
    match write.target with
    | .message target => completeNotification written turn active target
    | _ => (written, [.diagnostic "notification literal lost its recipient"])
  | .ok (.stopped unknown) =>
    let logged := recordWrite state id write result
    let observed := logged.1
    let record := logged.2
    let active := { active with effective := active.effective || record.possiblyEffective }
    let written := journal state { observed with delivery := .writing active } turn (.write record)
    stopNotification written turn active unknown
  | .error cause =>
    let (next, effects) := stopNotification state turn active true
    (next, .diagnostic cause :: effects)

def advanceNotification (state : State) (turn : Turn) (active : Notification)
    (echoChecked : Bool) : State × List Effect := Id.run do
  if state.awaiting.any (fun entry => match entry.2 with
      | .ptyWrite write => write.target == active.write.target
      | _ => false) then return (state, [])
  if unowned : !state.owns turn then
    if observedLost state turn || active.write.deadline ≤ turn.now then
      let fenced := fence state state.scenario.owner
      return (journal state fenced.1 turn .fence, fenced.2)
    return (state, [])
  else if unready : !state.directorBound || !turn.paneLocked || !requestDrainReady state turn then
    if active.write.offset > 0 || active.write.deadline ≤ turn.now then
      return stopNotification state turn active false
    return (state, [])
  else
    match checkedReservation : Queue.validate state.queued active.reservation with
    | .error cause =>
      let fenced := fence state state.scenario.owner
      return (journal state fenced.1 turn .fence, .diagnostic cause.message :: fenced.2)
    | .ok () =>
      have verified : turn.owner = .verified state.scenario.owner := by
        by_cases different : turn.owner = .verified state.scenario.owner
        · exact different
        · exact False.elim (unowned (by simp [State.owns, different]))
      have exclusive : turn.paneLocked = true := by
        cases held : turn.paneLocked with
        | true => rfl
        | false => exact False.elim (unready (by simp [held]))
      let preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked :=
        ⟨active.reservation, state.queued, state.queueSnapshot, checkedReservation, verified, exclusive⟩
      let checked ← if echoChecked then pure (some active) else pure <| do
        let echoed ← active.echoedPrefix state
        return { active with echoed }
      let some active := checked | return stopNotification state turn active false
      let some write := active.write.request turn.now | return stopNotification state turn active false
      let active := if active.attemptedAt.isSome then active
        else { active with attemptedAt := some turn.previewAttemptStamp }
      let attemptEvidence := active.attemptedAt.map fun attemptedAt =>
        (⟨active.reservation, attemptedAt⟩ : Queue.Attempt)
      let sent := request { state with delivery := .writing active, attemptEvidence } turn (.ptyWrite write) (some preview)
      if sent.response == .processLost then
        return (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
      let some result := writeResult sent.response | return (sent.state, [sent.effect])
      let (next, effects) := resolveNotificationWrite sent.state turn active sent.id write result
      return (next, sent.effect :: effects)

def startLiteral (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) : State × List Effect :=
  let reservation := frozen.reservation
  let target : MessageTarget := ⟨⟨state.scenario.owner.database, reservation.recipient⟩, reservation.id⟩
  let frame := snapshot state
  let byteFrame := Literal.pin frame (state.scenario.backend == .codex) insertion
  let active : Notification := ⟨reservation,
    { target := .message target, attempt := state.occurrence, literal := byteFrame, deadline := turn.now + 200 },
    frame, insertion, state.outer.editorGeneration, 0, false, none, frozen.plan⟩
  advanceNotification { state with delivery := .writing active } turn active true

def freshNotificationPlan (database : Lifecycle.DatabaseIdentity) (row : Storage.MessageRow)
    (turn : Turn) (editor : Editor.Inspection) :
    Option NotificationPlan :=
  planNotification database row turn.headAssociation turn.preReserveAssociation
    (fun text => (editor.notificationInsertion text).isSome)

def startNotification (state : State) (turn : Turn) (editor : Editor.Inspection) :
    State × List Effect := Id.run do
  if !state.owns turn || !state.directorBound || !turn.paneLocked || !requestDrainReady state turn then return (state, [])
  if state.scenario.role == .director && state.scenario.backend == .codex &&
      !editor.frame.bracketedPaste then return (state, [])
  if state.frozen.isSome then return (state, [])
  let some id := Messaging.select state.scenario.recipient state.queued | return (state, [])
  let some row := state.queued.find? (fun row => row.id == id && row.recipient == state.scenario.recipient) |
    return (state, [.diagnostic "selected preview head is absent from its snapshot"])
  let some plan := freshNotificationPlan state.scenario.owner.database row turn editor | return (state, [])
  let some insertion := editor.notificationInsertion plan.literal | return (state, [])
  let reservation : Queue.Reservation := ⟨row.recipient, row.id, turn.previewReservationStamp⟩
  match committed : Queue.reserve state.queued reservation with
  | .error _ => return (state, [])
  | .ok nextRows =>
    let sent := request state turn (.reserve state.scenario.owner reservation)
    let .storage outcome := sent.response | return (sent.state, [sent.effect])
    if persisted : outcome.didCommit then
      have rowsEffect : MessageRows sent.state.queued (.reserve reservation outcome) nextRows := by
        change MessageRows (request state turn (.reserve state.scenario.owner reservation)).state.queued
          (.reserve reservation outcome) nextRows
        rw [request_queued]
        exact .reserved persisted committed
      let frozen : FrozenNotification := ⟨reservation, plan⟩
      let next := { sent.state with
        queued := nextRows
        queueSnapshot := fun key => Queue.reserve_preserves_snapshot reservation (state.queueSnapshot key) committed
        delivery := .reserved frozen }
      if outcome == .committed then
        let next := journal sent.state next turn (.reserve reservation outcome) rowsEffect
        let (next, effects) := startLiteral next turn frozen insertion
        return (next, sent.effect :: effects)
      let fenced := fence next state.scenario.owner
      return (journal sent.state fenced.1 turn (.reserve reservation outcome) rowsEffect, sent.effect :: fenced.2)
    return (sent.state, [sent.effect])

def resolveClosing (state : State) (turn : Turn) (closing : Closing) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) : State × List Effect := Id.run do
  let logged := recordWrite state id write result
  let observed := logged.1
  let record := logged.2
  let observed := journal state observed turn (.write record)
  match closing.advance write result with
  | .ok (.resume next) => return ({ observed with delivery := .unreserved (some next) }, [])
  | .ok .shortWrite => return ({ observed with delivery := .unreserved none }, [])
  | .ok .writeFailed | .ok .relayFailed =>
    return (journalCrash observed { observed with delivery := .unreserved none, status := .completed 1 } turn, [.exit 1])
  | .error cause =>
    return (journalCrash observed { observed with delivery := .unreserved none, status := .completed 1 } turn,
      [.diagnostic cause, .exit 1])

def serviceClosing (state : State) (turn : Turn) : State × List Effect := Id.run do
  let some closing := state.closing | return (state, [])
  if !state.owns turn then return (state, [])
  if state.awaiting.any (fun entry => match entry.2 with
      | .ptyWrite write => write.stage == .closePaste
      | _ => false) then return (state, [])
  let some write := closing.request turn.now |
    return (journalCrash state { state with delivery := .unreserved none, status := .completed 1 } turn, [.exit 1])
  let sent := request state turn (.ptyWrite write)
  if sent.response == .processLost then
    return (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
  let some result := writeResult sent.response | return (sent.state, [sent.effect])
  let (next, effects) := resolveClosing sent.state turn closing sent.id write result
  return (next, sent.effect :: effects)

def resolveEnter (state : State) (turn : Turn) (id : RequestId) (write : WriteRequest)
    (result : WriteResult) : State :=
  let logged := recordWrite state id write result
  let observed := logged.1
  let record := logged.2
  let next := if record.possiblyEffective then
    let occupied := state.occupied.map fun occupied =>
      { occupied with submittedAt := some (snapshot state).screenSeq }
    { observed with enter := none, occupied }
  else
    let enter := observed.enter.bind fun authority =>
      if authority.zeroAttempts ≥ 1 then none
      else some { authority with zeroAttempts := authority.zeroAttempts + 1 }
    { observed with enter }
  journal state next turn (.write record) (by dsimp only [next]; split <;> exact .unchanged)

def serviceEnter (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    State × List Effect × Bool := Id.run do
  let some authority := state.enter | return (state, [], false)
  if !due.occupied then return (state, [], false)
  if observedLost state turn || state.occupied.isNone then
    return ({ state with enter := none }, [], false)
  if !state.owns turn || !state.directorBound then return (state, [], false)
  let current := !turn.resizePending &&
    !OuterInput.manualPending state.outer editor.frame.screenSeq &&
    state.outer.manualOutputBoundary.all (· < editor.frame.screenSeq)
  if !current || state.pending.isSome then return (state, [], false)
  if (authority.bracketed && !editor.frame.bracketedPaste) || authority.compare state editor != .complete then
    return (state, [], false)
  if !turn.paneLocked || !requestDrainReady state turn || state.awaiting.any (fun entry =>
      match entry.2 with | .ptyWrite _ => true | _ => false) then return (state, [], true)
  let role := if state.scenario.role == .member then Detector.Role.member else .director
  let submit := (Detector.submissionPlan state.scenario.backend role .prompt).submit
  let write : WriteRequest := ⟨.message authority.target, .submit, authority.attempt, 0, submit⟩
  let sent := request state turn (.ptyWrite write) (due := due)
  let some result := writeResult sent.response | return (sent.state, [sent.effect], true)
  return (resolveEnter sent.state turn sent.id write result, [sent.effect], true)

def lateReply (state : State) (turn : Turn) (reply : Reply)
    (allowLiteralCompletion : Bool) : State × List Effect := Id.run do
  if state.processLost then return (state, [])
  if !state.awaiting.contains (reply.id, reply.request) then return (state, [])
  if reply.response == .processLost then
    let state := { state with
      processLost := true
      awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
    return (abandonOutstandingStep turn state (reply.id, reply.request), [])
  let .ptyWrite write := reply.request | return (state, [])
  let some result := writeResult reply.response | return (state, [])
  let state := { state with awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
  match write.target, write.stage with
  | .message _, .literal =>
    if allowLiteralCompletion then
      if let some active := state.notification then
        return resolveNotificationWrite state turn active reply.id write result
  | .message _, .closePaste =>
    if let some closing := state.closing then
      return resolveClosing state turn closing reply.id write result
  | .message _, .submit => return (resolveEnter state turn reply.id write result, [])
  | .human, .forward =>
    let (state, _) := recordWrite state reply.id write result
    match result with
    | .accepted n =>
      match humanWrite state n with
      | .ok next => return (next, [])
      | .error cause => return (state, [.diagnostic cause])
    | .failed | .possibleIO => return ({ state with transportStopped := true }, [])
    | .noIO => return (state, [])
  | _, _ => pure ()
  return (state, [.diagnostic "PTY response arrived after its stage authority ended"])

def abandonOutstanding (state : State) (turn : Turn) : State :=
  state.awaiting.foldl (abandonOutstandingStep turn) { state with awaiting := [] }

def finishProcessLoss (state : State) (turn : Turn) : State :=
  let observed := abandonOutstanding state turn
  journalCrash observed { observed with
    status := .lost
    processLost := true
    fenced := true
    transportStopped := false
    delivery := .unreserved none
    enter := none
    drainProof := none
    input := InputService.retire observed.input } turn

theorem abandonOutstandingStep_queued (turn : Turn) (state : State) (entry : RequestId × Request) :
    (abandonOutstandingStep turn state entry).queued = state.queued := by
  obtain ⟨id, request⟩ := entry
  cases request <;> try rfl
  next write =>
    cases target : write.target <;> simp [abandonOutstandingStep, target, recordWrite, journal]

theorem abandonOutstanding_queued (state : State) (turn : Turn) :
    (abandonOutstanding state turn).queued = state.queued := by
  have invariant (entries : List (RequestId × Request)) (start : State) :
      (entries.foldl (abandonOutstandingStep turn) start).queued = start.queued := by
    induction entries generalizing start with
    | nil => rfl
    | cons entry rest induction =>
      rw [List.foldl_cons, induction, abandonOutstandingStep_queued]
  exact invariant state.awaiting { state with awaiting := [] }

theorem abandonOutstandingStep_scenario (turn : Turn) (state : State) (entry : RequestId × Request) :
    (abandonOutstandingStep turn state entry).scenario = state.scenario := by
  obtain ⟨id, request⟩ := entry
  cases request <;> try rfl
  next write =>
    cases target : write.target <;> simp [abandonOutstandingStep, target, recordWrite, journal]

theorem abandonOutstanding_scenario (state : State) (turn : Turn) :
    (abandonOutstanding state turn).scenario = state.scenario := by
  have invariant (entries : List (RequestId × Request)) (start : State) :
      (entries.foldl (abandonOutstandingStep turn) start).scenario = start.scenario := by
    induction entries generalizing start with
    | nil => rfl
    | cons entry rest induction =>
      rw [List.foldl_cons, induction, abandonOutstandingStep_scenario]
  exact invariant state.awaiting { state with awaiting := [] }

theorem abandonOutstanding_awaiting (state : State) (turn : Turn) :
    (abandonOutstanding state turn).awaiting = [] := by
  have invariant (entries : List (RequestId × Request)) (start : State) :
      (entries.foldl (abandonOutstandingStep turn) start).awaiting = start.awaiting := by
    induction entries generalizing start with
    | nil => rfl
    | cons entry rest induction =>
      rw [List.foldl_cons, induction]
      obtain ⟨id, operation⟩ := entry
      cases operation <;> try rfl
      case ptyWrite write =>
        cases target : write.target <;> simp [abandonOutstandingStep, target, recordWrite, journal]
  exact invariant state.awaiting { state with awaiting := [] }

theorem finishProcessLoss_queued (state : State) (turn : Turn) :
    (finishProcessLoss state turn).queued = state.queued :=
  abandonOutstanding_queued state turn

theorem finishProcessLoss_down (state : State) (turn : Turn) :
    (finishProcessLoss state turn).messagePhase = .down := rfl

theorem finishProcessLoss_scenario (state : State) (turn : Turn) :
    (finishProcessLoss state turn).scenario = state.scenario :=
  abandonOutstanding_scenario state turn

theorem finishProcessLoss_awaiting (state : State) (turn : Turn) :
    (finishProcessLoss state turn).awaiting = [] :=
  abandonOutstanding_awaiting state turn

inductive ShutdownInputTrail (before : InputService.State) : InputService.State → Prop where
  | same : ShutdownInputTrail before before
  | replace {input : InputService.State} {entry : InputService.Entry}
      (prior : ShutdownInputTrail before input) (found : input.entry entry.key = some entry)
      (edit : Housekeeping.ShutdownEdit entry) :
      ShutdownInputTrail before (Housekeeping.replaceEntry input edit.next)

inductive ShutdownInputEffect where
  | request (id : RequestId) (receipt : ReceiptRequest)
  | result (receipt : Receipt) (cause : Option String)
  | diagnostic (cause : String)

def ShutdownInputEffect.toEffect : ShutdownInputEffect → Effect
  | .request id receipt => .request id (.receipt receipt)
  | .result receipt cause => .inputResult receipt.key receipt.row cause receipt.metadata
  | .diagnostic cause => .diagnostic cause

structure ShutdownInputs (before : InputService.State) (first : Nat) where
  input : InputService.State
  trail : ShutdownInputTrail before input
  occurrence : Nat
  monotone : first ≤ occurrence
  effects : List ShutdownInputEffect := []
  failed : Bool := false
  lost : Bool := false

private def ShutdownInputs.fail (work : ShutdownInputs before first) (cause : String) :
    ShutdownInputs before first :=
  { work with failed := true, effects := work.effects ++ [.diagnostic cause] }

private def shutdownReceipt (turn : Turn) (channel : Nat) (work : ShutdownInputs before first)
    (receipt : ReceiptRequest) : ShutdownInputs before first × Response :=
  let id : RequestId := ⟨channel, work.occurrence⟩
  let response := ((turn.replies.find? fun reply =>
    reply.id == id && reply.request == .receipt receipt).map (·.response)).getD .noResponse
  ({ work with
    occurrence := work.occurrence + 1
    monotone := Nat.le_succ_of_le work.monotone
    effects := work.effects ++ [.request id receipt]
    lost := response == Response.processLost }, response)

private def installShutdownEntry (work : ShutdownInputs before first)
    (found : work.input.entry entry.key = some entry) (edit : Housekeeping.ShutdownEdit entry)
    (publish : Bool) : ShutdownInputs before first :=
  { work with
    input := Housekeeping.replaceEntry work.input edit.next
    trail := .replace work.trail found edit
    effects := if publish then
      work.effects ++ [.result edit.next.receipt edit.next.finishReason]
      else work.effects }

private theorem shutdownEntryKey {input : InputService.State} {key : OperationKey}
    {entry : InputService.Entry} (found : input.entry key = some entry) : entry.key = key := by
  have compared : (entry.key == key) = true :=
    List.find?_some (p := fun (stored : InputService.Entry) => stored.key == key) found
  exact beq_iff_eq.mp compared

private def readShutdownSource (owner : Lifecycle.Ownership) (turn : Turn) (channel : Nat)
    (work : ShutdownInputs before first) (key : OperationKey) : ShutdownInputs before first :=
  match found : work.input.entry key with
  | none => work.fail "queued shutdown receipt is missing"
  | some entry =>
    match entry.current.live with
    | .pending .beginAttempt _ | .pending .restore _ =>
      let (issued, response) := shutdownReceipt turn channel work (.read entry.identity)
      match response with
      | .processLost => issued
      | .receipt (some (identity, row)) metadata =>
        match Housekeeping.shutdownPending entry owner turn.now ⟨key, identity, row, metadata⟩ with
        | .ok edit =>
          installShutdownEntry { issued with input := work.input, trail := work.trail }
            ((shutdownEntryKey found).symm ▸ found) edit false
        | .error cause => issued.fail cause
      | _ => issued.fail "ordinary shutdown requires a confirmed deferred receipt row"
    | .queued =>
      if !entry.awaitingRead then work else
        let (issued, response) := shutdownReceipt turn channel work (.read entry.identity)
        match response with
        | .processLost => issued
        | .receipt (some (identity, row)) metadata =>
          match Housekeeping.confirmShutdownReady entry owner ⟨key, identity, row, metadata⟩ with
          | .ok () => issued
          | .error cause => issued.fail cause
        | _ => issued.fail "ordinary shutdown requires a confirmed queued receipt row"
    | _ => work

private def closeOrdinaryEntry (owner : Lifecycle.Ownership) (turn : Turn) (channel : Nat)
    (work : ShutdownInputs before first) (key : OperationKey) : ShutdownInputs before first := Id.run do
  if work.failed || work.lost then return work
  let work := readShutdownSource owner turn channel work key
  if work.failed || work.lost then return work
  let ⟨entry, found⟩ ← match found : work.input.entry key with
    | none => return work.fail "queued shutdown receipt is missing"
    | some entry => pure (⟨entry, found⟩ : {entry // work.input.entry key = some entry})
  have atEntry : work.input.entry entry.key = some entry := (shutdownEntryKey found).symm ▸ found
  let possible := entry.group.isSome
  let (source, reason) := match entry.current.live with
    | .pending (.settle source) _ => (source, entry.finishReason.getD "runner_stopped")
    | _ => (if entry.current.row == Input.Row.ready then Input.Source.ready else Input.Source.inProgress, "runner_stopped")
  let alreadySettled := entry.current.row == Input.Row.settled .notSubmitted
  let row := if possible then Input.Row.uncertain else .settled .notSubmitted
  let metadata := if possible then { entry.metadata with stopCause := some .runnerStopped }
    else entry.metadata.cancel reason
  let operation := if possible then ReceiptRequest.record entry.identity row metadata
    else if alreadySettled then .read entry.identity
    else .deferred entry.identity (.settle source) metadata
  let expected : Receipt := ⟨entry.key, entry.identity, row, metadata⟩
  let planned ← match
      (if possible then Housekeeping.shutdownPossible entry owner expected
       else Housekeeping.shutdownZeroByte entry owner turn.now expected) with
    | .error cause => return work.fail cause
    | .ok edit => pure edit
  let (issued, response) := shutdownReceipt turn channel work operation
  if issued.lost then return issued
  let install := fun (output : ShutdownInputs before first)
      (edit : Housekeeping.ShutdownEdit entry) (publish : Bool) =>
    installShutdownEntry { output with input := work.input, trail := work.trail } atEntry edit publish
  let (observed, confirmed, lostAck) ← match response with
    | .storage .committed => pure (issued, some expected, false)
    | .receipt (some (identity, row)) metadata =>
      if alreadySettled then pure (issued, some (Receipt.mk key identity row metadata), false)
      else return issued.fail "ordinary shutdown expected a receipt transaction result"
    | .storage (.lostReply true) =>
      let (checked, observed) := shutdownReceipt turn channel issued (.read entry.identity)
      let confirmed : Option Receipt := match observed with
        | .receipt (some (identity, row)) metadata => some ⟨key, identity, row, metadata⟩
        | _ => none
      pure (checked, confirmed, true)
    | _ => return issued.fail "ordinary shutdown receipt transaction did not commit"
  if lostAck && confirmed != some expected then
    let committed := if possible then Housekeeping.shutdownPossible entry owner expected
      else Housekeeping.shutdownZeroByteCommitted entry owner turn.now expected
    match committed with
    | .error cause => return if observed.lost then observed else observed.fail cause
    | .ok edit =>
      let preserved := install observed edit false
      return if preserved.lost then preserved else preserved.fail "ordinary shutdown receipt could not be confirmed"
  let some confirmed := confirmed | return observed.fail "ordinary shutdown receipt could not be confirmed"
  unless confirmed == expected do return observed.fail "shutdown receipt differs from the exact committed result"
  if possible || !lostAck then return install observed planned true
  match Housekeeping.shutdownZeroByte entry owner turn.now confirmed true with
  | .error cause => return observed.fail cause
  | .ok edit => return install observed edit true

def shutdownOrdinary (state : State) (turn : Turn) : ShutdownInputs state.input state.occurrence :=
  let initial : ShutdownInputs state.input state.occurrence :=
    ⟨state.input, .same, state.occurrence, Nat.le_refl _, [], false, false⟩
  let active := state.input.entries.filterMap fun entry =>
    if ((entry.metadata.deferred.isSome || entry.group.isSome) && entry.current.row == .inProgress) ||
        entry.finalizing then some entry.key
    else none
  let keys := (active ++ state.input.fifo).eraseDups
  if keys.isEmpty then initial
  else if turn.owner == .verified state.scenario.owner then
    keys.foldl (closeOrdinaryEntry state.scenario.owner turn state.requestChannel) initial
  else initial.fail "ordinary shutdown receipt transaction requires the live owner"

@[spec_entry] theorem shutdownOrdinary_occurrence (state : State) (turn : Turn) :
    state.occurrence ≤ (shutdownOrdinary state turn).occurrence :=
  (shutdownOrdinary state turn).monotone

def shutdown (state : State) (turn : Turn) : State × List Effect :=
  let state := abandonOutstanding state turn
  let stopped := shutdownOrdinary state turn
  let ordinaryEffects := stopped.effects.map ShutdownInputEffect.toEffect
  let state := { state with input := stopped.input, occurrence := stopped.occurrence }
  if stopped.lost then (finishProcessLoss state turn, ordinaryEffects) else
  let (snapshot, errors) : { rows : List Storage.MessageRow //
      (∀ key, Queue.Snapshot rows key) ∧ MessageRows state.queued .retire rows } × List Effect :=
    if turn.owner == .verified state.scenario.owner ||
      Lifecycle.verifiedTerminated state.scenario.owner.process turn.priorOwner then
      match committed : Queue.retire state.queued state.scenario.recipient state.attemptEvidence with
      | .ok (queued, _) =>
        (⟨queued, (fun key => Queue.retire_preserves_snapshot state.attemptEvidence (state.queueSnapshot key) committed),
          MessageRows.retired committed⟩, [])
      | .error cause => (⟨state.queued, state.queueSnapshot, .unchanged⟩, [Effect.diagnostic cause.message])
    else (⟨state.queued, state.queueSnapshot, .unchanged⟩, [.diagnostic "preview retirement requires verified prior owner termination"])
  let result := Lifecycle.runnerExitStatus turn.nativeExit
    (turn.cleanupComplete && errors.isEmpty && !stopped.failed)
  let (status, errors) := match result with
    | .ok code => (code, errors)
    | .error cause => (1, errors ++ [Effect.diagnostic cause])
  let next := { state with
    queued := snapshot.val
    queueSnapshot := snapshot.property.1
    delivery := .unreserved none
    enter := none
    attemptEvidence := if errors.isEmpty then none else state.attemptEvidence
    input := InputService.retire state.input
    status := .completed status }
  (journal state next turn .retire snapshot.property.2, ordinaryEffects ++ errors ++ [Effect.exit status])

def restartCompleted (state : State) (scenario : Scenario) : State :=
  { state with
    scenario
    status := .running
    fenced := false
    transportStopped := false
    delivery := .unreserved none
    awaiting := []
    occupied := none
    enter := none
    attemptEvidence := none
    drainProof := none
    fatalDrain := none
    interactionEpisodes := {}
    directorRelay := none
    input := InputService.retire state.input }

def reopen (state : State) (turn : Turn) : State × List Effect := Id.run do
  let some scenario := turn.reopen | return (state, [])
  if scenario.owner == state.scenario.owner then
    if state.status == .running then return ({ state with scenario }, [])
    let state := abandonOutstanding state turn
    if (Messaging.sqlQueue state.scenario.recipient state.queued).any (·.previewReservedAt.isSome) then
      match committed : Queue.retire state.queued state.scenario.recipient state.attemptEvidence with
      | .error _ => return (state, [.diagnostic "could not retire the previous preview before reopening"])
      | .ok (queued, _) =>
        let retired := journal state { state with
          queued
          queueSnapshot := fun key => Queue.retire_preserves_snapshot state.attemptEvidence (state.queueSnapshot key) committed }
          turn .retire (.retired committed)
        let next := restartCompleted retired scenario
        return (journal retired next turn .restart, [])
    return (journal state (restartCompleted state scenario) turn .restart, [])
  let retired := Queue.retire state.queued state.scenario.recipient none
  match committed : retired, create scenario with
  | .ok (queued, _), .ok fresh =>
    have snapshot := fun key => Queue.retire_preserves_snapshot none (state.queueSnapshot key) committed
    have rowEffect : MessageRows (abandonOutstanding state turn).queued .retire queued := by
      rw [abandonOutstanding_queued]
      exact .retired committed
    let state := abandonOutstanding state turn
    let old := { state with
      queued
      queueSnapshot := snapshot
      status := .completed 1
      delivery := .unreserved none }
    let old := journal state old turn .retire rowEffect
    let next := { old with
      scenario
      terminal := fresh.terminal
      ptySize := fresh.ptySize
      resizeSeq := fresh.resizeSeq
      status := .running
      processLost := false
      fenced := false
      occupied := none
      enter := none
      deadlines := {}
      outer := fresh.outer
      childOutputWatermark := 0
      drainState := none
      drainProof := none
      fatalDrain := none
      interactionEpisodes := {}
      awaiting := []
      attemptEvidence := none
      ordinaryBarrier := none
      input := InputService.retire old.input
      housekeeping := {}
      directorRelay := none
      requestChannel := scenario.invocation
      occurrence := 0 }
    return (journal old next turn .restart, [])
  | .error cause, _ => return (state, [.diagnostic cause.message])
  | _, .error cause => return (state, [.diagnostic cause])

def entryAdmissible (state : State) (turn : Turn) : Bool :=
  let active := match turn.reopen with
    | none => state.status == .running
    | some scenario => canReopen state scenario turn
  let replacement := turn.reopen.filter (·.owner != state.scenario.owner)
  let invocation := replacement.elim state.requestChannel (·.invocation)
  let first := if replacement.isSome then 0 else state.occurrence
  let opened := if turn.reopen.isSome then (reopen state turn).1 else state
  active && state.clock ≤ turn.now && !(turn.paneLocked && turn.paneBusy) &&
    turn.drain.all (fun drain => state.clock ≤ drain.request.startedAt) &&
    turn.validReplySupply && directorOwnershipConsistent opened turn && directorObservationsAdmissible opened turn &&
    (turn.replies.all (fun reply => state.awaiting.contains (reply.id, reply.request) ||
      (reply.id.invocation == invocation && first ≤ reply.id.occurrence)) &&
      turn.resize.all (fun (rows, cols) => 0 < rows && rows ≤ 65535 && 0 < cols && cols ≤ 65535))

def deliveryCapability (scenario : Scenario) (turn : Turn) (kind : Input.Kind) : Delivery.Capability :=
  let version := match turn.nativeCapability with
    | some evidence => evidence.nativeVersion
    | none => turn.housekeeping.bind (·.expected.nativeVersion)
  Delivery.productionCapability scenario.backend version kind

def ordinaryContext (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) : InputService.Context :=
  let frame := snapshot state
  let capability := deliveryCapability state.scenario turn
  let synchronized := transportDrainReady state turn
  let rendered (input : Submission) :=
    Editor.renderLiteral state.scenario.backend state.scenario.role input.kind input.literal
  {
    scenario := { state.scenario with invocation := state.requestChannel }
    snapshot := frame
    occurrence := state.occurrence
    editorEligible := editor.ordinaryEligible
    editorFits := fun input => editor.fitsOrdinary input.kind (rendered input)
    deliveryCapability := capability
    activeEpisode := state.interactionEpisodes.active.map (·.sequence)
    measuredInteraction := Detector.measuredInteraction state.interactionEpisodes
    retainedInteraction := state.retainedInteraction
    fatalDrain := state.fatalDrain
    observerReady := state.drainProof.all (fun proof => !proof.health.degraded) &&
      state.drainState.all (fun drain => !drain.parserFenced && drain.observationRemainder.isNone)
    bareEditor := editor.editor.map fun region =>
      ⟨state.resizeSeq, turn.observationGaps, frame.rows, frame.cols, editor.screen.painted,
        region.layout, region.top, region.bottom⟩
    notificationOccupied := notificationOwns
    synchronized
    acquiredAt := if synchronized then state.drainProof.map (·.acquiredAt) else none
    drainedChildOutput := synchronized && state.childOutputWatermark > 0 &&
      state.childOutputWatermark == frame.screenSeq
    manualPending := OuterInput.manualPending state.outer frame.screenSeq
    fenced := observedLost state turn || state.housekeeping.fenced
    requireVisibleLiteral := editor.occupancy == .empty
    comparison := fun input requireVisible =>
      if editor.occupancy == .suggestion then .suggestion
      else editor.compareWithVisibility input.kind (rendered input) requireVisible
  }

def ordinaryRequestTurn (context : InputService.Context) (turn : Turn) : Turn :=
  { turn with drainedAt := if context.synchronized then some context.snapshot.screenSeq else none }

def serviceOrdinary (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) : State × List Effect :=
  let frame := snapshot state
  let context := ordinaryContext state turn editor notificationOwns
  if state.scenario.role != .member || !turn.service || state.transportStopped || state.processLost then (state, [])
  else match InputService.service state.input context (ordinaryRequestTurn context turn) with
    | .error cause => (state, [.diagnostic cause])
    | .ok (input, effects, writes) =>
      let requests := effects.countP (fun effect => match effect with | .request .. => true | _ => false)
      let ordinaryBarrier := if writes.any (fun record => record.request.stage == .literal &&
          record.possiblyEffective) then some frame.screenSeq else state.ordinaryBarrier
      let usedDrain := !writes.isEmpty || state.input.entries.any InputService.Entry.active
      ({ state with
        input
        occurrence := state.occurrence + requests
        writes := state.writes ++ writes
        drainProof := if usedDrain then none else state.drainProof
        ordinaryBarrier
        processLost := effects.any (fun effect =>
          match effect with
          | .request id request => turn.replies.any fun reply =>
            reply.id == id && reply.request == request && reply.response == .processLost
          | _ => false) }, effects)

def ordinaryBlocksPreview (state : State) : Bool :=
  state.input.inputFenced || state.input.bookkeepingPending

def ordinaryOwns (state : State) : Bool :=
  ordinaryBlocksPreview state || state.housekeeping.fenced || !state.input.fifo.isEmpty ||
    state.input.entries.any InputService.Entry.active ||
    Housekeeping.dispatchBlocked state.input state.scenario.owner

def State.notificationOwns (state : State) : Bool :=
  state.occupied.isSome || state.frozen.isSome

def freshStageEligible (state : State) (due : Due) (released : Bool) : Bool :=
  state.occupied.isNone && state.ordinaryBarrier.isNone &&
    (due.regular || released) && !ordinaryOwns state

def serviceHousekeeping (state : State) (turn : Turn) : State × List Effect :=
  if state.scenario.role != .member || turn.owner != .verified state.scenario.owner ||
      !turn.service || turn.shutdown then (state, [])
  else if turn.housekeeping.any (fun evidence => evidence.expected.owner != state.scenario.owner) then
    (state, [.diagnostic "housekeeping target does not match the runner"])
  else
    let outcome := match turn.housekeeping with
      | none => Housekeeping.serviceWithoutResponse state.housekeeping state.input turn.now state.scenario.owner
      | some evidence => Housekeeping.service state.housekeeping state.input turn.now evidence
    ({ state with input := outcome.input, housekeeping := outcome.state },
      outcome.actions.map .housekeeping ++ outcome.failure.toList.map .diagnostic)

private def lastUncertain (before after : State) : Option Int :=
  (after.queued.find? fun row => row.recipient == after.scenario.recipient && row.status == "uncertain" &&
    !(before.queued.any fun old => old.id == row.id && old.status == "uncertain")).map (·.id)

private def statusFacts (state : State) (turn : Turn) (drainedAtDecision : Bool) : DirectorStatus.Facts :=
  let editor := inspectEditor state
  let occupied := state.occupied.map (·.target.id)
  let staged := state.frozen.map (·.reservation.id)
  let affected := (state.attemptEvidence.map (·.reservation.id)).orElse fun _ => occupied.orElse fun _ =>
    ((Messaging.sqlHead state.scenario.recipient state.queued).filter (·.previewReservedAt.isSome)).map (·.id)
  let pasteDisabled := state.scenario.backend == .codex && !editor.frame.bracketedPaste
  let nextFits := match state.frozen with
    | some frozen => (editor.notificationInsertion frozen.plan.literal).isSome
    | none =>
      (Messaging.sqlHead state.scenario.recipient state.queued).all fun row =>
        (freshNotificationPlan state.scenario.owner.database row turn editor).isSome
  { pending := state.pending.map (·.reservation.id)
    fenced := if state.fenced then affected else none
    storageAvailable := state.directorRelay.all (·.status.verified)
    paneBusy := turn.paneBusy
    draining := turn.drain.isSome && !drainedAtDecision && occupied.isNone
    eligibleChat := if occupied.isSome then editor.verifiedChat else editor.emptyChat && !pasteDisabled
    occupied
    nextFits
    pasteDisabled
    preview := occupied.or staged }

private def statusTurn (state : State) (turn : Turn) (host : DirectorHost)
    (before : State) (drainedAtDecision : Bool) : DirectorStatus.Turn :=
  let frame := snapshot state
  let geometry := Detector.geometry state.scenario.backend
  { now := turn.now
    wallTime := turn.wallStamp
    facts := statusFacts state turn drainedAtDecision
    size := ⟨frame.rows, frame.cols⟩
    minimum := some ⟨geometry.minRows, geometry.minCols⟩
    uncertainty := lastUncertain before state
    bindingObservation := host.bindingObservation
    publication := host.publication
    bind := host.bind
    socketAtClose := host.socketAtClose
    accept := host.accept
    clients := host.clients
    stopping := turn.shutdown }

private def directorHost (state : State) (turn : Turn) : Option (DirectorRelay × DirectorHost) :=
  match state.directorRelay, turn.directorStatus with
  | some relay, some host => some (relay, host)
  | some relay, none => some (relay, { platform := relay.platform, uid := relay.uid })
  | none, some host => some ({ platform := host.platform, uid := host.uid }, host)
  | none, none => none

def beginDirectorStatus (state : State) (turn : Turn) : State × List Effect := Id.run do
  if state.scenario.role != .director || (!turn.service && !turn.shutdown) then return (state, [])
  let some (relay, host) := directorHost state turn | return (state, [])
  if host.platform != relay.platform || host.uid != relay.uid then
    return (state, [.diagnostic "Director status host identity changed"])
  let input := statusTurn state turn host state (transportDrainReady state turn)
  match DirectorStatus.beginTurn relay.platform relay.uid relay.status input with
  | .error cause => return ({ state with directorRelay := some { relay with status := { relay.status with verified := false } } },
      [.diagnostic cause])
  | .ok (status, effects) =>
    let enter := if effects.any (fun effect => match effect with | .disarmEnter _ => true | _ => false) then
      none else state.enter
    return ({ state with directorRelay := some { relay with status }, enter }, effects.map .directorStatus)

def finishDirectorStatus (before state : State) (turn : Turn) (drainedAtDecision : Bool) :
    State × List Effect := Id.run do
  if state.scenario.role != .director || !turn.service || turn.shutdown then return (state, [])
  let some relay := state.directorRelay | return (state, [])
  let some (_, host) := directorHost state turn | return (state, [])
  let input := statusTurn state turn host before drainedAtDecision
  match DirectorStatus.finishTurn relay.status input with
  | .error cause => return (state, [.diagnostic cause])
  | .ok (status, effects) =>
    return ({ state with directorRelay := some { relay with status } }, effects.map .directorStatus)

def finishPrepared (before state : State) (turn : Turn) (drainedAtDecision : Bool) : State × List Effect :=
  if state.processLost then (finishProcessLoss state turn, [])
  else if state.transportStopped then
    let director := beginDirectorStatus state { turn with shutdown := true }
    let stopped := { director.1 with
      status := .completed 1
      transportStopped := false
      input := InputService.retire director.1.input }
    (journalCrash director.1 stopped turn, director.2 ++ [.exit 1])
  else finishDirectorStatus before state turn drainedAtDecision

def prepareTransport (before : State) (turn : Turn) : State × List Effect :=
  let opening := reopen before turn
  if opening.1.processLost then opening else
  let housekeeping := serviceHousekeeping opening.1 turn
  let output := ingest housekeeping.1 turn
  let state := if observedLost output.1 turn then
    { output.1 with input := InputService.retire output.1.input } else output.1
  let inserted := turn.inserts.foldl (fun accumulated row =>
    let emitted := insertMessage accumulated.1 turn row
    (emitted.1, accumulated.2 ++ emitted.2)) (state, [])
  let resumed := turn.replies.foldl (fun accumulated reply =>
    let emitted := lateReply accumulated.1 turn reply before.pending.isNone
    (emitted.1, accumulated.2 ++ emitted.2)) (inserted.1, [])
  (resumed.1, opening.2 ++ housekeeping.2 ++ output.2 ++ inserted.2 ++ resumed.2)

structure PreparedInbox where
  state : State
  effects : List Effect
  due : Due
  editor : Editor.Inspection
  released : Bool
  drainReady : Bool

def drainInbox (state : State) (turn : Turn) : State × List Effect :=
  if state.transportStopped || state.processLost then (state, []) else drainTransport state turn

def beginInboxStatus (state : State) (turn : Turn) : State × List Effect :=
  if state.transportStopped || state.processLost then (state, []) else beginDirectorStatus state turn

@[spec_entry] def ordinaryBarrierCleared (state : State) (editor : Editor.Inspection) : Bool :=
  editor.cleared && state.ordinaryBarrier.any (· < state.childOutputWatermark) &&
    resizeOutputCurrent state

def prepareInbox (state : State) (turn : Turn) : PreparedInbox :=
  let closed := serviceClosing state turn
  let human := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  let drainedOutput := drainInbox human.1 turn
  let status := beginInboxStatus drainedOutput.1 turn
  let state := status.1
  let (due, deadlines) := schedule state.deadlines (state.occupied.map (·.target)) turn.now turn.service
  let state := { state with deadlines }
  let beforeInspection := state.occupied
  let editor := inspectEditor state
  let state := inspectOccupied state due editor
  let state := if ordinaryBarrierCleared state editor then
    { state with ordinaryBarrier := none } else state
  ⟨state, closed.2 ++ human.2 ++ drainedOutput.2 ++ status.2, due, editor,
    beforeInspection.isSome && state.occupied.isNone, transportDrainReady state turn⟩

def serviceMandatory (prepared : PreparedInbox) (turn : Turn) (pending : Accounting) :
    State × List Effect :=
  let sent := request prepared.state turn (.account pending 0)
  let accounted := applyAccounting sent.state pending sent.response
  let state := journal sent.state accounted.1 turn (.account pending sent.response)
    (applyAccounting_rowEffect sent.state pending sent.response)
  let ordinary := serviceOrdinary state turn prepared.editor true
  (ordinary.1, sent.effect :: (accounted.2 ++ ordinary.2))

def isZeroWaitAccounting : Effect → Bool
  | .request _ (.account _ 0) => true
  | _ => false

private theorem filter_accounting_free (effects : List Effect)
    (absent : ∀ id pending, Effect.request id (.account pending 0) ∉ effects) :
    effects.filter isZeroWaitAccounting = [] := by
  apply List.filter_eq_nil_iff.mpr
  intro effect belongs selected
  cases effect <;> try contradiction
  case request id operation =>
    cases operation <;> try contradiction
    case account pending wait =>
      cases wait with
      | zero => exact absent id pending belongs
      | succ _ => contradiction

private theorem ordinary_accounting_free (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) :
    (serviceOrdinary state turn editor notificationOwns).2.filter isZeroWaitAccounting = [] := by
  apply filter_accounting_free
  intro id pending
  by_cases blocked : (state.scenario.role != .member || !turn.service ||
      state.transportStopped || state.processLost) = true
  · simp [serviceOrdinary, blocked]
  · cases observed : InputService.service state.input
      (ordinaryContext state turn editor notificationOwns)
      (ordinaryRequestTurn (ordinaryContext state turn editor notificationOwns) turn) with
    | error cause => simp [serviceOrdinary, blocked, observed]
    | ok results =>
      obtain ⟨next, effects, writes⟩ := results
      simpa [serviceOrdinary, blocked, observed] using
        (InputService.service_no_account observed id pending 0)

private theorem reply_accounting_free (state : State) (pending : Accounting) (reply : Response) :
    (applyAccounting state pending reply).2.filter isZeroWaitAccounting = [] := by
  unfold applyAccounting
  repeat' first | rfl | split

theorem serviceMandatory_single_request (prepared : PreparedInbox) (turn : Turn) (pending : Accounting) :
    (serviceMandatory prepared turn pending).2.filter isZeroWaitAccounting =
      [.request prepared.state.nextId (.account pending 0)] := by
  simp [serviceMandatory, request, isZeroWaitAccounting, List.filter_append,
    reply_accounting_free, ordinary_accounting_free]

private theorem filter_output (reads : List (List UInt8)) :
    (reads.map Effect.forwardedOutput).filter isZeroWaitAccounting = [] := by
  induction reads with
  | nil => rfl
  | cons data reads ih => exact ih

private theorem ingest_accounting_free (state : State) (turn : Turn) :
    (ingest state turn).2.filter isZeroWaitAccounting = [] := by
  unfold ingest
  simp only [List.filter_append, filter_output, List.append_nil]
  split <;> rfl

private theorem filter_diagnostics (diagnostics : List String) :
    (diagnostics.map Effect.diagnostic).filter isZeroWaitAccounting = [] := by
  induction diagnostics with
  | nil => rfl
  | cons cause diagnostics ih => exact ih

private theorem filter_housekeeping (actions : List Housekeeping.Action) :
    (actions.map Effect.housekeeping).filter isZeroWaitAccounting = [] := by
  induction actions with
  | nil => rfl
  | cons action actions ih => exact ih

private theorem filter_director_status (effects : List DirectorStatus.Effect) :
    (effects.map Effect.directorStatus).filter isZeroWaitAccounting = [] := by
  induction effects with
  | nil => rfl
  | cons effect effects ih => exact ih

private theorem director_begin_accounting_free (state : State) (turn : Turn) :
    (beginDirectorStatus state turn).2.filter isZeroWaitAccounting = [] := by
  unfold beginDirectorStatus
  repeat' first | rfl | apply filter_director_status | (dsimp only) | split

private theorem director_finish_accounting_free (before state : State) (turn : Turn) (drained : Bool) :
    (finishDirectorStatus before state turn drained).2.filter isZeroWaitAccounting = [] := by
  unfold finishDirectorStatus
  repeat' first | rfl | apply filter_director_status | (dsimp only) | split

private theorem finishPrepared_accounting_free (before state : State) (turn : Turn) (drained : Bool) :
    (finishPrepared before state turn drained).2.filter isZeroWaitAccounting = [] := by
  unfold finishPrepared
  split
  · rfl
  · split
    · simp [List.filter_append, director_begin_accounting_free, isZeroWaitAccounting]
    · exact director_finish_accounting_free before state turn drained

private theorem housekeeping_accounting_free (state : State) (turn : Turn) :
    (serviceHousekeeping state turn).2.filter isZeroWaitAccounting = [] := by
  unfold serviceHousekeeping
  repeat' first | rfl | (dsimp only) | split
  all_goals simp [List.filter_append, filter_housekeeping, filter_diagnostics]

private theorem manual_accounting_free (state : State) (turn : Turn) :
    (forwardHuman state turn).2.filter isZeroWaitAccounting = [] := by
  unfold forwardHuman
  repeat' first | rfl | (dsimp only) | split

private theorem closingReply_accounting_free (state : State) (turn : Turn) (closing : Closing)
    (id : RequestId) (write : WriteRequest) (result : WriteResult) :
    (resolveClosing state turn closing id write result).2.filter isZeroWaitAccounting = [] := by
  unfold resolveClosing
  repeat' first | rfl | (dsimp only) | split

private theorem closing_accounting_free (state : State) (turn : Turn) :
    (serviceClosing state turn).2.filter isZeroWaitAccounting = [] := by
  unfold serviceClosing
  repeat' first | rfl | apply closingReply_accounting_free | (dsimp only) | split

private theorem drain_accounting_free (state : State) (turn : Turn) :
    (drainTransport state turn).2.filter isZeroWaitAccounting = [] := by
  unfold drainTransport
  repeat' first | rfl | (dsimp only) | split
  all_goals dsimp [Id.run, Pure.pure]
  all_goals simp only [List.filter_append, filter_output, filter_diagnostics, List.nil_append]

private theorem inbox_accounting_free (state : State) (turn : Turn) :
    (prepareInbox state turn).effects.filter isZeroWaitAccounting = [] := by
  have drained (current : State) : (drainInbox current turn).2.filter isZeroWaitAccounting = [] := by
    unfold drainInbox
    split
    · rfl
    · exact drain_accounting_free _ _
  have status (current : State) : (beginInboxStatus current turn).2.filter isZeroWaitAccounting = [] := by
    unfold beginInboxStatus
    split
    · rfl
    · exact director_begin_accounting_free _ _
  unfold prepareInbox
  simp only [List.filter_append, closing_accounting_free, List.nil_append, drained, status, List.append_nil]
  split
  · exact manual_accounting_free _ _
  · rfl

private theorem opening_accounting_free (state : State) (turn : Turn) :
    (reopen state turn).2.filter isZeroWaitAccounting = [] := by
  unfold reopen
  repeat' first | rfl | (dsimp only) | split

private theorem insertion_accounting_free (state : State) (turn : Turn) (row : Storage.MessageRow) :
    (insertMessage state turn row).2.filter isZeroWaitAccounting = [] := by
  unfold insertMessage
  split <;> rfl

private theorem late_accounting_free (state : State) (turn : Turn) (reply : Reply) :
    (lateReply state turn reply false).2.filter isZeroWaitAccounting = [] := by
  unfold lateReply
  repeat' first | rfl | apply closingReply_accounting_free | (dsimp only) | split

private theorem append_accounting_free {first second : List Effect}
    (before : first.filter isZeroWaitAccounting = [])
    (after : second.filter isZeroWaitAccounting = []) :
    (first ++ second).filter isZeroWaitAccounting = [] := by
  simp [List.filter_append, before, after]

private theorem transport_accounting_free (state : State) (turn : Turn)
    (waiting : state.pending.isSome = true) :
    (prepareTransport state turn).2.filter isZeroWaitAccounting = [] := by
  unfold prepareTransport
  dsimp only
  split
  · exact opening_accounting_free _ _
  have noLiteral : state.pending.isNone = false := by
    cases h : state.pending <;> simp [h] at waiting ⊢
  simp only [noLiteral]
  apply append_accounting_free
  · apply append_accounting_free
    · apply append_accounting_free
      · exact append_accounting_free (opening_accounting_free _ _) (housekeeping_accounting_free _ _)
      · exact ingest_accounting_free _ _
    · apply List.foldlRecOn (motive := fun acc : State × List Effect =>
        acc.2.filter isZeroWaitAccounting = [])
      · rfl
      · intro acc clean row _
        exact append_accounting_free clean (insertion_accounting_free acc.1 turn row)
  · apply List.foldlRecOn (motive := fun acc : State × List Effect =>
        acc.2.filter isZeroWaitAccounting = [])
    · rfl
    · intro acc clean reply _
      exact append_accounting_free clean (late_accounting_free acc.1 turn reply)

def serviceInbox (prepared : PreparedInbox) (turn : Turn) : State × List Effect := Id.run do
  let ⟨state, _, due, editor, released, _⟩ := prepared
  if state.transportStopped || state.processLost then return (state, [])
  if state.pending.isSome then
    let (next, accounted) := servicePending state turn { due with regular := false }
    let (next, ordinary) := serviceOrdinary next turn editor true
    return (next, accounted ++ ordinary)
  if state.status != .running || !turn.service || state.closing.isSome || state.fenced then
    if state.fenced && state.status == .running && turn.service && state.closing.isNone then
      return serviceOrdinary state turn editor state.notificationOwns
    return (state, [])
  if turn.receiptControl.isSome || ordinaryBlocksPreview state then
    return serviceOrdinary state turn editor state.notificationOwns
  let (state, entered, consumesTurn) := serviceEnter state turn due editor
  if consumesTurn then return (state, entered)
  let (state, ordinary) := serviceOrdinary state turn editor state.notificationOwns
  let effects := entered ++ ordinary
  if state.processLost || ordinaryBlocksPreview state then return (state, effects)
  if let some active := state.notification then
    let (next, written) := advanceNotification state turn active false
    return (next, effects ++ written)
  if freshStageEligible state due released then
    let (next, staged) := startNotification state turn editor
    return (next, effects ++ staged)
  return (state, effects)

def entryDue (state : State) (turn : Turn) : Due :=
  (schedule state.deadlines (state.occupied.map (·.target)) turn.now turn.service).1

def service (before : State) (turn : Turn) : State × List Effect :=
  let transported := prepareTransport before turn
  if transported.1.processLost then
    (finishProcessLoss transported.1 turn, transported.2)
  else if turn.shutdown then
    let director := beginDirectorStatus transported.1 turn
    let ended := shutdown director.1 turn
    (ended.1, transported.2 ++ director.2 ++ ended.2)
  else
    let prepared := prepareInbox transported.1 turn
    let worked := match if prepared.state.processLost then none
        else accountingRequest before turn (entryDue before turn) with
      | some (.account pending _) => serviceMandatory prepared turn pending
      | _ => serviceInbox prepared turn
    let published := finishPrepared before worked.1 turn prepared.drainReady
    (published.1, transported.2 ++ prepared.effects ++ worked.2 ++ published.2)

@[spec_entry] def intakeObserved (effects : List Effect) (turn : Turn) : Bool :=
  match turn.receiptControl, turn.submissions with
  | none, [] => true
  | some control, [] => !turn.shutdown && effects.any fun
    | .receiptControlResult key _ => key == control.key
    | .request _ (.receipt (.read identity ..))
    | .request _ (.receipt (.record identity ..)) =>
      identity.key == control.key.key && identity.run == control.key.run
    | _ => false
  | none, [payload] => !turn.shutdown && effects.any fun
    | .request _ (.receipt (.insert identity ..)) => identity.key == payload.operationKey
    | .inputResult key .. => key.key == payload.operationKey
    | _ => false
  | _, _ => false

def correlatedResponses (state : State) (effects : List Effect) (turn : Turn) : Bool :=
  let prior := (reopen state turn).1.awaiting
  let supplied := turn.replies.map fun reply => (reply.id, reply.request)
  let resolving := prior.filter (fun entry => supplied.contains entry)
  let issued := effects.filterMap fun
    | .request id operation => some (id, operation)
    | _ => none
  supplied == resolving ++ issued &&
    (turn.replies.take resolving.length).all (fun reply => (writeResult reply.response).isSome) &&
    (turn.replies.dropLast.all (fun reply => reply.response != .processLost)) &&
    intakeObserved effects turn

def admissible (state : State) (turn : Turn) : Bool :=
  entryAdmissible state turn && correlatedResponses state (service state turn).2 turn

def Admissible (state : State) (turn : Turn) : Prop := admissible state turn = true

def evaluate (state : State) (turn : Turn) : Except String (State × List Effect) :=
  if admissible state turn then .ok (service state turn) else .error "inadmissible runner turn"

private def evaluateOnce (state : State) (turn : Turn) : Except String (State × List Effect) :=
  if entryAdmissible state turn then
    let served := service state turn
    if correlatedResponses state served.2 turn then .ok served else .error "inadmissible runner turn"
  else .error "inadmissible runner turn"

@[csimp] theorem evaluate_eq_evaluateOnce : @evaluate = @evaluateOnce := by
  funext state turn
  cases entry : entryAdmissible state turn <;>
    simp [evaluate, admissible, evaluateOnce, entry]

theorem evaluate_service {before after : State} {turn : Turn} {effects : List Effect}
    (accepted : evaluate before turn = .ok (after, effects)) :
    service before turn = (after, effects) := by
  by_cases valid : admissible before turn = true
  · simpa only [evaluate, valid, ite_true, Except.ok.injEq] using accepted
  · simp [evaluate, valid] at accepted

def step (state : State) (turn : Turn) (effects : List Effect) (next : State) : Prop :=
  evaluate state turn = .ok (next, effects)

theorem pending_accounting_exact (state : State) (turn : Turn) (pending : Accounting)
    (waiting : state.pending = some pending) (regular : (entryDue state turn).regular = true)
    (owner : turn.owner = .verified state.scenario.owner)
    (original : pending.owner = state.scenario.owner) (live : state.fenced = false)
    (active : state.status = .running) (running : turn.shutdown = false)
    (transportLive : (prepareTransport state turn).1.processLost = false)
    (inboxLive : (prepareInbox (prepareTransport state turn).1 turn).state.processLost = false)
    (advanced : step state turn effects next) :
    ∃ id, effects.filter isZeroWaitAccounting = [Effect.request id (.account pending 0)] := by
  have required : accountingRequest state turn (entryDue state turn) = some (.account pending 0) := by
    simp [accountingRequest, waiting, regular, owner, original, live, active, running, State.owns]
  let transported := prepareTransport state turn
  let prepared := prepareInbox transported.1 turn
  let worked := serviceMandatory prepared turn pending
  let published := finishPrepared state worked.1 turn prepared.drainReady
  have serviced : service state turn =
      (published.1, transported.2 ++ prepared.effects ++ worked.2 ++ published.2) := by
    simp [service, running, required, transportLive, inboxLive, transported, prepared, worked, published]
  unfold step evaluate at advanced
  by_cases valid : admissible state turn = true
  · have exactResult : service state turn = (next, effects) := by
      rw [valid] at advanced
      exact Except.ok.inj advanced
    rw [serviced] at exactResult
    have sameEffects : transported.2 ++ prepared.effects ++ worked.2 ++ published.2 = effects :=
      congrArg (fun pair : State × List Effect => pair.2) exactResult
    have preparedTransport : transported.2.filter isZeroWaitAccounting = [] :=
      transport_accounting_free state turn (by simp [waiting])
    have preparedInbox : prepared.effects.filter isZeroWaitAccounting = [] :=
      inbox_accounting_free _ turn
    have publishedFree : published.2.filter isZeroWaitAccounting = [] :=
      finishPrepared_accounting_free state worked.1 turn prepared.drainReady
    refine ⟨prepared.state.nextId, ?_⟩
    rw [← sameEffects]
    simp only [List.filter_append, preparedInbox, preparedTransport, publishedFree,
      List.nil_append, List.append_nil]
    simpa using serviceMandatory_single_request prepared turn pending
  · simp [valid] at advanced

def run (state : State) : List Turn → Except String (State × List Effect)
  | [] => .ok (state, [])
  | turn :: turns => do
    let (next, effects) ← evaluate state turn
    let (last, rest) ← run next turns
    return (last, effects ++ rest)

def Trace (state : State) (turns : List Turn) (effects : List Effect) (next : State) : Prop :=
  run state turns = .ok (next, effects)

theorem Trace.cons_cases (following : Trace start (turn :: turns) effects last) :
    ∃ next emitted rest, step start turn emitted next ∧
      Trace next turns rest last ∧ effects = emitted ++ rest := by
  unfold Trace run at following
  cases advanced : evaluate start turn with
  | error cause =>
    rw [advanced] at following
    cases following
  | ok outcome =>
    obtain ⟨next, emitted⟩ := outcome
    rw [advanced] at following
    change (do
      let (finish, rest) ← run next turns
      pure (finish, emitted ++ rest)) = .ok (last, effects) at following
    cases remaining : run next turns with
    | error cause =>
      rw [remaining] at following
      cases following
    | ok outcome =>
      obtain ⟨finish, rest⟩ := outcome
      rw [remaining] at following
      have equal : (finish, emitted ++ rest) = (last, effects) := Except.ok.inj following
      cases equal
      exact ⟨next, emitted, rest, advanced, remaining, rfl⟩

inductive Reachable : List Turn → List Effect → State → Prop where
  | initial (created : create scenario = .ok state) : Reachable [] [] state
  | extend (previous : Reachable turns effects state) (advanced : step state turn emitted next) :
      Reachable (turns ++ [turn]) (effects ++ emitted) next

theorem Reachable.extend_trace (previous : Reachable before priorEffects start)
    (following : Trace start turns effects last) :
    Reachable (before ++ turns) (priorEffects ++ effects) last := by
  induction turns generalizing before priorEffects start effects with
  | nil =>
    have one : (start, []) = (last, effects) := Except.ok.inj following
    cases one
    simpa using previous
  | cons turn turns ih =>
    obtain ⟨_, _, _, advanced, remaining, rfl⟩ := following.cons_cases
    simpa [List.append_assoc] using ih (.extend previous advanced) remaining

def Start (scenario : Scenario) (before after : State) (effects : List Effect) : Prop :=
  (before.scenario = scenario ∧ after = before ∧ effects = []) ∨
    ∃ first, first.reopen = some scenario ∧
      step before first effects after ∧ after.scenario = scenario

theorem step_exists (state : State) (turn : Turn) (allowed : Admissible state turn) :
    ∃ next effects, step state turn effects next := by
  have accepted : admissible state turn = true := allowed
  let result := service state turn
  refine ⟨result.1, result.2, ?_⟩
  unfold step evaluate
  rw [accepted] <;> rfl

def check (scenario : Scenario) (state : State) (turns : List Turn)
    (observed : Observation) : Except String Unit := do
  let opening := turns.head?.bind (·.reopen)
  if state.scenario ≠ scenario && opening ≠ some scenario then
    throw "runner invocation does not match its inherited state"
  let (next, effects) ← run state turns
  if observed.effects ≠ effects then throw "runner effects differ from the required requests and effects"
  if observed.visible ≠ next.visible then throw "runner visible state differs"
  if observed.status ≠ next.status then throw "runner completion differs"

def Accepts (scenario : Scenario) (state : State) (turns : List Turn)
    (observed : Observation) : Prop :=
  (∃ inherited inheritedEffects, Reachable inherited inheritedEffects state) ∧
    check scenario state turns observed = .ok ()

structure Example where
  scenario : Scenario
  start : State
  turns : List Turn
  observation : Observation

namespace Witness

def directorTestIdentity (owner : Lifecycle.Ownership) (recipient : Int) : DirectorStatus.Identity :=
  ⟨owner.database, "fixture-director", owner.process, ⟨6, "fixture-native"⟩, 1, recipient⟩

def directorTestHost (identity : DirectorStatus.Identity) (now : Nat) (publish : Bool) : DirectorHost :=
  let namespaceEvidence : DirectorStatus.NamespaceEvidence :=
    ⟨⟨"directory", false, 1000, 0o755, ⟨1, 20⟩⟩,
      ⟨"directory", false, 1000, 0o700, ⟨1, 21⟩⟩,
      ⟨"regular", false, 1000, 0o600, ⟨1, 22⟩⟩, ByteArray.empty⟩
  { platform := .linux
    uid := 1000
    bindingObservation := some (now, .verified (some identity))
    publication := if publish then
      some ⟨.ok identity.database, identity.session, identity.fleet, .ok 1, now⟩ else none
    bind := some ⟨namespaceEvidence, true, false, .error "fixture listener unavailable"⟩ }

def directorTestOpening (identity : DirectorStatus.Identity) (now : Nat) : List Effect :=
  let binding := [DirectorStatus.Effect.readBinding (now + 200), .finishBindingRead]
  let namespaceEffect := match DirectorStatus.namespacePath .linux identity,
      Lifecycle.runtimePaths identity.database 1 with
    | .ok _, .ok paths => [.initializeNamespace paths.namespaceDir]
    | _, _ => []
  (binding ++ namespaceEffect).map .directorStatus

def directorTestPublicationEffects (identity : DirectorStatus.Identity) (now : Nat)
    (sample : DirectorStatus.Sample) : List Effect :=
  [.directorStatus (.updateSample identity.session identity.fleet (now + 200) sample),
    .directorStatus .commitSample]

private def owner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "instance", ⟨1, 2⟩⟩, 3, 4, .runner, ⟨5, "start"⟩,
    ⟨1, 6⟩, ⟨1, 7⟩, "runner"⟩

private def scenario (role : Role) : Scenario := ⟨role, .codex, owner, 2, 1, 8, 80⟩

private def created (role : Role) : { state : State // create (scenario role) = .ok state } :=
  match h : create (scenario role) with
  | .ok state => ⟨state, rfl⟩
  | .error _ => False.elim (by
      have succeeds : (match create (scenario role) with | .ok _ => true | .error _ => false) = true := by
        cases role <;> rfl
      simp [h] at succeeds)

private def frame (text : String) (caret : Nat) : List UInt8 :=
  let border := String.ofList (List.replicate 80 '─')
  s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[5;1H{border}\r\n\x1b[1m›\x1b[0m {text}\r\n{border}\r\n  GPT-6\x1b[6;{caret + 3}H".toUTF8.data.toList

private def inlineLiteral : String := "[cafleet #1 from #3] resume your work if something was running | body: hi"

private def emptyFrame : List UInt8 := frame "\x1b[2mAsk Codex\x1b[0m" 0

private def testRow : Storage.MessageRow :=
  { id := 1, sender := 3, recipient := 2, createdAt := "2026-02-03T01:02:00+00:00",
    status := "queued", statusTimestamp := "2026-02-03T01:02:00+00:00", text := "hi" }

private def reservation : Queue.Reservation :=
  ⟨2, 1, "2026-02-03T01:02:01+00:00"⟩

private def pending : Accounting := ⟨owner, reservation, reservation.reservedAt⟩

private def target : MessageTarget := ⟨⟨owner.database, 2⟩, 1⟩

private def literal : WriteRequest :=
  ⟨.message target, .literal, 1, 0, ("\x1b[200~" ++ inlineLiteral ++ "\x1b[201~").toUTF8.data.toList⟩

private def manual : WriteRequest := ⟨.human, .forward, 3, 0, [13]⟩

private def turn (now : Nat) : Turn := { now, owner := .verified owner, wallStamp := reservation.reservedAt }

private def reply (occurrence : Nat) (request : Request) (response : Response) : Reply :=
  ⟨⟨1, occurrence⟩, request, response⟩

def pendingAccounting (role : Role) : Example :=
  let start := (created role).val
  let proposedOutput := (Terminal.feed start.terminal ⟨emptyFrame.toArray⟩).1
  let writtenOutput := frame inlineLiteral inlineLiteral.length
  let submitFrame := (Terminal.feed proposedOutput ⟨writtenOutput.toArray⟩).1
  let submitSeq := (Terminal.snapshot submitFrame).screenSeq
  let accepted : WriteResult := .accepted literal.bytes.length
  let reserve := Request.reserve owner reservation
  let stage := Request.ptyWrite literal
  let writeAccounting := Request.account pending 0
  let enter := Request.ptyWrite manual
  let due := Request.account pending 0
  let director := role == .director
  let binding := directorTestIdentity owner 2
  let initial := { (turn 0) with
    ptyReads := [emptyFrame]
    inserts := [testRow]
    headAssociation := some (.ordinary owner.database testRow.id)
    preReserveAssociation := some (.ordinary owner.database testRow.id)
    paneLocked := true
    drainedAt := some (Terminal.snapshot proposedOutput).screenSeq
    drainAcquiredAt := some 0
    drain := some (DrainInput.quiescent 0)
    directorStatus := if director then some (directorTestHost binding 0 true) else none
    replies := [reply 0 reserve (.storage .committed), reply 1 stage (.write accepted),
      reply 2 writeAccounting (.accounting (.failure .commit .busy false (.succeeded true)))] }
  let submit := { (turn 50) with
    ptyReads := [writtenOutput]
    outerReads := [[13]]
    replies := [reply 3 enter (.write (.accepted 1))] }
  let clear := { turn 100 with ptyReads := [emptyFrame] }
  let resolve := { turn 250 with
    directorStatus := if director then some (directorTestHost binding 250 false) else none
    replies := [reply 4 due (.accounting (.committed true))] }
  let initialEffects := if director then directorTestOpening binding 0 else []
  let resolveEffects := if director then directorTestOpening binding 250 else []
  let geometry := Detector.geometry .codex
  let sample : DirectorStatus.Sample :=
    ⟨reservation.reservedAt, ⟨8, 80⟩, some ⟨geometry.minRows, geometry.minCols⟩,
      ⟨.held, "accounting_pending", some 1⟩, none⟩
  let published := if director then directorTestPublicationEffects binding 0 sample else []
  let observed := [Effect.forwardedOutput emptyFrame] ++ initialEffects ++
    [.request ⟨1, 0⟩ reserve, .request ⟨1, 1⟩ stage, .request ⟨1, 2⟩ writeAccounting] ++ published ++
    [.forwardedOutput writtenOutput, .request ⟨1, 3⟩ enter, .forwardedOutput emptyFrame] ++ resolveEffects ++
    [.request ⟨1, 4⟩ due]
  let row := { testRow with status := "sent", statusTimestamp := reservation.reservedAt }
  let occupied : Occupied := { target, submittedAt := some submitSeq, savedClear := true }
  ⟨scenario role, start, [initial, submit, clear, resolve],
    ⟨observed, ⟨[row], some occupied, none, false, [], [],
      [⟨⟨1, 1⟩, literal, accepted⟩, ⟨⟨1, 3⟩, manual, .accepted 1⟩]⟩, .running⟩⟩

def withoutAccounting (observation : Observation) : Observation :=
  let (later, rest) := observation.effects.reverse.span fun effect =>
    match effect with
    | .request _ (.account _ 0) => false
    | _ => true
  { observation with effects := (rest.drop 1).reverse ++ later.reverse }

theorem pendingAccounting_start (role : Role) : Reachable [] [] (pendingAccounting role).start := by
  change Reachable [] [] (created role).val
  exact .initial (created role).property

end Witness

attribute [spec_entry] State Observation create entryAdmissible correlatedResponses admissible Admissible request
  finishProcessLoss shutdownOrdinary shutdown ordinaryBlocksPreview
  freshNotificationPlan
  MessageMicrostep State.messagePhase canReopen accountingRequest accountingRequest_completed applyAccounting
  beginDirectorStatus finishDirectorStatus finishPrepared ordinaryRequestTurn serviceHousekeeping
  deliveryCapability
  servicePending pending_accounting_due entryDue isZeroWaitAccounting
  serviceMandatory_single_request pending_accounting_exact
  evaluate step run Trace Reachable Reachable.extend_trace
  Start step_exists check Accepts Witness.pendingAccounting
  Witness.withoutAccounting Witness.pendingAccounting_start

end Runner
