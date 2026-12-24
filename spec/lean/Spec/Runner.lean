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
  part : MessagePart
  submittedAt : Option Nat := none
  savedClear : Bool := false
  deriving DecidableEq, Repr

structure Notification where
  reservation : Queue.Reservation
  write : ActiveWrite
  initialFrame : Terminal.Snapshot
  insertion : String
  echoed : Nat := 0
  effective : Bool := false
  attemptedAt : Option String := none

structure FrozenNotification where
  reservation : Queue.Reservation
  plan : NotificationPlan
  deriving DecidableEq, Repr

structure QuietDraft where
  screen : List (Option String × Option Bool)
  cursor : Nat × Nat
  size : Nat × Nat
  alternate : Bool
  extent : Nat × Nat
  clipping : Bool × Bool
  activity : Nat × Nat
  resizeSeq : Nat
  deriving DecidableEq, Repr

structure EnterAuthority where
  part : MessagePart
  sender : Int
  attempt : Nat
  literalBoundary : Nat
  bracketed : Bool
  zeroAttempts : Nat := 0
  quiet : Option (QuietDraft × Nat) := none
  deriving DecidableEq, Repr

inductive Status where
  | running | completed (exitStatus : Int)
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
  | inserted {row : Storage.MessageRow} (positive : 0 < row.id) (queued : row.status = "queued") (unreserved : row.previewTotal = 0)
      (fresh : ∀ prior ∈ before, prior.id ≠ row.id) :
      MessageRows before (.insert row) (before ++ [row])
  | reserved {result : TransactionResult} (committed : result.didCommit = true)
      (updated : Queue.reserve before reservation = .ok after) :
      MessageRows before (.reserve reservation result) after
  | accounted {reply : Response} {pending : Accounting}
      (committed : reply = .storage .committed ∨ reply = .storage (.lostReply true))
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
  pending : Option Accounting := none
  attemptEvidence : Option Queue.Attempt := none
  notification : Option Notification := none
  frozen : Option FrozenNotification := none
  closing : Option Closing := none
  outer : OuterInput.State := {}
  childOutputWatermark : Nat := 0
  drainState : Option Drain.State := none
  drainProof : Option Drain.Proof := none
  input : InputService.State := {}
  housekeeping : Housekeeping.State := {}
  directorRelay : Option DirectorRelay := none
  ordinaryBarrier : Option Nat := none
  messages : List MessageMicrostep := []
  writes : List WriteRecord := []
  awaiting : List (RequestId × Request) := []
  requestAuthorities : List (RequestId × RequestAuthority) := []
  requestChannel : Nat
  occurrence : Nat := 0
  fenced : Bool := false
  transportStopped : Bool := false
  status : Status := .running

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

theorem journal_fields (before after : State) (turn : Turn) (action : MessageAction)
    (rowEffect : MessageRows before.queued action after.queued) :
    let next := journal before after turn action rowEffect
    next.messages = after.messages ++ [messageMicrostep before after turn action rowEffect] ∧
      next.queued = after.queued ∧ next.messagePhase = after.messagePhase ∧
      next.writes = after.writes ∧ next.scenario = after.scenario :=
  ⟨rfl, rfl, rfl, rfl, rfl⟩

def journalCrash (before after : State) (turn : Turn) (same : after.queued = before.queued := by rfl) : State :=
  journal before after turn .crash (same.symm ▸ MessageRows.unchanged)

def create (scenario : Scenario) : Except String State := do
  if scenario.recipient ≤ 0 then throw "runner recipient must be positive"
  let terminal ← Terminal.initial scenario.rows scenario.cols
  let outer ← OuterInput.configureSubmit {} [13]
  return { scenario, terminal, outer, requestChannel := scenario.invocation }

theorem create_message_fields {scenario : Scenario} {state : State} (created : create scenario = .ok state) :
    state.scenario = scenario ∧ state.queued = [] ∧ state.writes = [] ∧
      state.messages = [] ∧ state.messagePhase = .idle := by
  by_cases invalid : scenario.recipient ≤ 0
  · simp [create, invalid] at created
    contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause =>
    simp [create, invalid, terminal] at created
    contradiction
  | ok value =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause =>
      simp [create, invalid, terminal, outer] at created
      contradiction
    | ok outerState =>
      simp [create, invalid, terminal, outer] at created
      let expected : State := { scenario := scenario, terminal := value, outer := outerState, requestChannel := scenario.invocation }
      change Except.ok expected = Except.ok state at created
      have assigned := (Except.ok.inj created).symm
      rw [assigned]
      exact ⟨rfl, rfl, rfl, rfl, rfl⟩

def State.owns (state : State) (turn : Turn) : Bool :=
  turn.owner == .verified state.scenario.owner && !state.fenced

private def State.matchesDirectorBinding (state : State) (binding : DirectorStatus.Identity) : Bool :=
  binding.database == state.scenario.owner.database && binding.runner == state.scenario.owner.process &&
    binding.director == state.scenario.recipient

def State.directorBound (state : State) : Bool :=
  state.directorRelay.all fun relay => relay.status.verified &&
    relay.status.binding.any state.matchesDirectorBinding

def State.nextId (state : State) : RequestId := ⟨state.requestChannel, state.occurrence⟩

def Response.matches (request : Request) (reply : Response) : Bool :=
  match request, reply with
  | _, .noResponse | _, .processLost => true
  | .ptyWrite pty, .write (.accepted count) => count ≤ pty.bytes.length
  | .reserve .., .storage _ | .release .., .storage _ | .uncertain .., .storage _
  | .account .., .storage _ | .ptyWrite _, .write _
  | .ptyWrite _, .outstanding => true
  | .receipt (.read _), .receipt _ => true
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
    (state.scenario.owner == scenario.owner ||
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
    match state.directorRelay, turn.directorStatus with
    | none, none => true
    | relay, observations =>
      let status := relay.elim ({} : DirectorStatus.State) (·.status)
      let binding := observations.bind (·.bindingObservation)
      let due := decide (status.nextBinding ≤ turn.now)
      let (verified, bound) := match binding with
        | some (_, .verified value) => (true, value.isSome)
        | some (_, .unavailable) => (false, false)
        | none => (status.verified, status.binding.isSome)
      let identityMatches := match binding with
        | some (_, .verified (some identity)) => state.matchesDirectorBinding identity
        | _ => true
      identityMatches && due == binding.isSome &&
        ((verified && bound && status.publisher.next ≤ turn.now) ==
          (observations.bind (·.publication)).isSome)

def entryAdmissible (state : State) (turn : Turn) : Bool :=
  let active := match turn.reopen with
    | none => state.status == .running
    | some scenario => canReopen state scenario turn
  let replacement := turn.reopen.filter (·.owner != state.scenario.owner)
  let invocation := replacement.elim state.requestChannel (·.invocation)
  let first := if replacement.isSome then 0 else state.occurrence
  active && state.clock ≤ turn.now && !(turn.paneLocked && turn.paneBusy) &&
    turn.drain.all (fun drain => state.clock ≤ drain.request.startedAt) &&
    turn.validReplySupply && directorOwnershipConsistent state turn && directorObservationsAdmissible state turn &&
    (turn.replies.all (fun reply => state.awaiting.contains (reply.id, reply.request) ||
      (reply.id.invocation == invocation && first ≤ reply.id.occurrence)) &&
      turn.resize.all (fun (rows, cols) => 0 < rows && rows ≤ 65535 && 0 < cols && cols ≤ 65535))

structure Exchange where
  state : State
  id : RequestId
  effect : Effect
  response : Response

def request (state : State) (turn : Turn) (operation : Request)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked) := none) : Exchange :=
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
  ⟨{ state with occurrence := state.occurrence + 1, awaiting, drainProof, requestAuthorities }, id,
    .request id operation, response⟩

theorem request_queued (state : State) (turn : Turn) (operation : Request) :
    (request state turn operation).state.queued = state.queued := rfl

@[spec_entry] def observedResize (state : State) (report : Option (Nat × Nat)) :
    Except String (Option (Terminal.State × (Nat × Nat))) := do
  let some size := report | return none
  if size == state.ptySize then return none
  let terminal ← Terminal.resize state.terminal size.1 size.2
  return some (terminal, size)

def ingest (state : State) (turn : Turn) : State × List Effect :=
  let resized := observedResize state turn.resize
  let updated := resized.toOption.join
  let initial := updated.map Prod.fst |>.getD state.terminal
  let ptySize := updated.map Prod.snd |>.getD state.ptySize
  let resizeSeq := updated.elim state.resizeSeq fun result => (Terminal.snapshot result.1).screenSeq
  let terminal := turn.ptyReads.foldl
    (fun terminal bytes => Terminal.feedFinal terminal ⟨bytes.toArray⟩) initial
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
      childOutputWatermark
      drainProof := none },
    diagnostics ++ turn.ptyReads.map .forwardedOutput)

@[spec_entry] def resizeOutputCurrent (state : State) : Bool :=
  state.resizeSeq == 0 || state.resizeSeq < state.childOutputWatermark

def insertMessage (state : State) (turn : Turn) (row : Storage.MessageRow) :
    State × List Effect :=
  if invalid : row.id ≤ 0 || row.sender ≤ 0 || row.recipient ≤ 0 || row.status ≠ "queued" ||
      row.previewTotal ≠ 0 || row.previewWritten ≠ 0 || row.previewReservedAt ≠ none ||
      state.queued.any (·.id == row.id) then
    (state, [.diagnostic "invalid concurrent queued message insertion"])
  else
    have positive : 0 < row.id := by
      by_cases nonpositive : row.id ≤ 0
      · exact False.elim (invalid (by simp [nonpositive]))
      · omega
    have unreserved : row.previewTotal = 0 := by
      by_cases reserved : row.previewTotal = 0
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
        0 < row.id ∧ row.status = "queued" ∧ row.previewTotal = 0 ∧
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
    · by_cases h : row.previewTotal = 0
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
  ({ state with pending := none, notification := none, frozen := none, enter := none, fenced := true },
    [.ownerFenced owner])

def applyAccounting (state : State) (pending : Accounting) (reply : Response) :
    State × List Effect :=
  match reply with
  | .storage .committed | .storage (.lostReply true) =>
    match committed : Queue.complete state.queued pending.reservation pending.completedAt with
    | .error _ => fence state pending.owner
    | .ok rows =>
      let frozen := state.frozen.bind fun prior =>
        let next := { prior.reservation with written := prior.reservation.written + 1 }
        if next.written < next.total then some { prior with reservation := next } else none
      let recorded := { state with
        queued := rows
        queueSnapshot := fun key => Queue.complete_preserves_snapshot pending.reservation pending.completedAt
          (state.queueSnapshot key) committed
        pending := none
        frozen }
      if reply == .storage .committed then (recorded, []) else fence recorded pending.owner
  | .storage .contention | .storage .rolledBack | .noResponse => (state, [])
  | _ => fence state pending.owner

theorem applyAccounting_result (state : State) (pending : Accounting) (reply : Response) :
    let next := (applyAccounting state pending reply).1
    next.messages = state.messages ∧ next.writes = state.writes ∧ next.scenario = state.scenario ∧
      (next.queued = state.queued ∨
        ((reply = .storage .committed ∨ reply = .storage (.lostReply true)) ∧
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

def inspectOccupied (state : State) (due : Due) (editor : Editor.Inspection) : State :=
  match state.occupied with
  | some occupied =>
    if !due.occupied then state
    else if occupied.savedClear && state.pending.isNone then { state with occupied := none, enter := none }
    else if occupied.submittedAt.any (· < state.childOutputWatermark) &&
        resizeOutputCurrent state && editor.cleared then
      if state.pending.isSome then
        { state with occupied := some { occupied with savedClear := true } }
      else { state with occupied := none, enter := none }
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
  inspected.withCurrentOutput (resizeOutputCurrent state)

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
  match Drain.run input.config transport input.request input.rounds with
  | .error reason => return (state, [.diagnostic reason])
  | .ok result =>
    let (drainState, drainProof) := Drain.take result.state
    let output := input.rounds.flatMap fun round => round.facts.filterMap fun fact =>
      match fact.endpoint, fact.reply with
      | .displayWrite bytes, .write (.bytes count) => some (bytes.take count)
      | _, _ => none
    let output := output.map Effect.forwardedOutput
    let effects := match result.outcome with
      | .failed reason diagnostics => output ++ (reason :: diagnostics).map .diagnostic
      | _ => output
    return ({ state with
      terminal := drainState.terminal
      outer := drainState.outer
      childOutputWatermark := drainState.childOutputSeq
      drainState := some drainState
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

@[spec_entry] def requestDrainReady (state : State) (turn : Turn) : Bool :=
  !state.awaiting.any humanPending && quiescentDrain state turn

@[spec_entry] theorem drained_no_human (state : State) (turn : Turn) (ready : requestDrainReady state turn = true)
    (id : RequestId) (write : WriteRequest) (human : write.target = .human) :
    (id, Request.ptyWrite write) ∉ state.awaiting := by
  intro waiting
  have present : state.awaiting.any humanPending = true :=
    List.any_eq_true.mpr ⟨_, waiting, by simp [humanPending, human]⟩
  simp [requestDrainReady, present] at ready

def writeResult (response : Response) : Option WriteResult :=
  match response with
  | .write result => some result
  | .noResponse => some .possibleIO
  | .processLost => some .possibleIO
  | _ => none

def recordWrite (state : State) (id : RequestId) (write : WriteRequest)
    (result : WriteResult) : State × WriteRecord :=
  let record : WriteRecord := ⟨id, write, result⟩
  ({ state with writes := state.writes ++ [record] }, record)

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

def completeNotification (state : State) (turn : Turn) (active : Notification)
    (part : MessagePart) : State × List Effect :=
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.wallStamp⟩
  let occupied : Occupied := { part }
  let sender := (state.queued.find? (·.id == part.message)).map (·.sender)
  let enter := sender.map fun sender =>
    { part, sender, attempt := active.write.attempt, literalBoundary := (snapshot state).screenSeq,
      bracketed := active.write.literal.bracketed : EnterAuthority }
  let next := { state with pending := some pending, notification := none, occupied := some occupied, enter }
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
  if !possible && reservation.written > 0 then
    return ({ state with notification := none }, [])
  let attempt := if possible then active.attemptedAt else none
  if possible && attempt.isNone then
    let fenced := fence state state.scenario.owner
    return (journal state fenced.1 turn .fence, .diagnostic "possible PTY write lacks its attempt timestamp" :: fenced.2)
  let owner := state.scenario.owner
  let planned := match attempt with
    | some stamp => (Request.uncertain owner reservation stamp, Queue.uncertain state.queued reservation stamp)
    | none => (.release owner reservation, Queue.release state.queued reservation)
  let sent := request state turn planned.1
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
        (⟨{ sent.state with queued, queueSnapshot := snapshot, notification := none, frozen := none },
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
    | .message part => { next with occupied := some { part }, enter := none }
    | _ => next
    else next
  match closeInterrupted active.write turn.now unknown with
  | .ok closing => return ({ next with closing }, sent.effect :: recorded)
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
    (journal state { observed with notification := some advanced } turn
      (.write record), [])
  | .ok (.complete next) =>
    let logged := recordWrite state id write result
    let observed := logged.1
    let record := logged.2
    let active := { active with write := next, effective := true }
    let written := journal state { observed with notification := some active } turn (.write record)
    match write.target with
    | .message part => completeNotification written turn active part
    | _ => (written, [.diagnostic "notification literal lost its recipient"])
  | .ok (.stopped unknown) =>
    let logged := recordWrite state id write result
    let observed := logged.1
    let record := logged.2
    let active := { active with effective := active.effective || record.possiblyEffective }
    let written := journal state { observed with notification := some active } turn (.write record)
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
        let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
        let echoed ← original.continuationPrefix (inspectEditor state) active.insertion
          active.echoed (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
        return { active with echoed }
      let some active := checked | return stopNotification state turn active false
      let some write := active.write.request turn.now | return stopNotification state turn active false
      let active := if active.attemptedAt.isSome then active
        else { active with attemptedAt := some turn.wallStamp }
      let attemptEvidence := active.attemptedAt.map fun attemptedAt =>
        (⟨active.reservation, attemptedAt⟩ : Queue.Attempt)
      let sent := request { state with notification := some active, attemptEvidence } turn (.ptyWrite write) (some preview)
      let some result := writeResult sent.response | return (sent.state, [sent.effect])
      let (next, effects) := resolveNotificationWrite sent.state turn active sent.id write result
      return (next, sent.effect :: effects)

def startPart (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) : State × List Effect :=
  let reservation := frozen.reservation
  let part : MessagePart := ⟨⟨state.scenario.owner.database, reservation.recipient⟩,
    reservation.id, (reservation.written + 1).toNat⟩
  let frame := snapshot state
  let byteFrame := Literal.pin frame (state.scenario.backend == .codex) insertion
  let active : Notification := ⟨reservation,
    { target := .message part, attempt := state.occurrence, literal := byteFrame, deadline := turn.now + 200 },
    frame, insertion, 0, false, none⟩
  advanceNotification { state with notification := some active } turn active true

def freshNotificationPlan (row : Storage.MessageRow) (turn : Turn) (editor : Editor.Inspection) :
    Option NotificationPlan :=
  if turn.planningPending then none
  else planNotification row (fun text => (editor.notificationInsertion text).isSome) editor.projectedInsertion

def startNotification (state : State) (turn : Turn) (editor : Editor.Inspection) :
    State × List Effect := Id.run do
  if !state.owns turn || !state.directorBound || !turn.paneLocked || !requestDrainReady state turn then return (state, [])
  if state.scenario.role == .director && state.scenario.backend == .codex &&
      !editor.frame.bracketedPaste then return (state, [])
  if let some frozen := state.frozen then
    if let some literal := frozen.plan.literal frozen.reservation.written.toNat then
      if let some insertion := editor.notificationInsertion literal then
        return startPart state turn frozen insertion
    return (state, [])
  let some id := Messaging.select state.scenario.recipient state.queued | return (state, [])
  let some row := state.queued.find? (fun row => row.id == id && row.recipient == state.scenario.recipient) |
    return (state, [.diagnostic "selected preview head is absent from its snapshot"])
  let some plan := freshNotificationPlan row turn editor | return (state, [])
  let some insertion := (plan.literal 0).bind editor.notificationInsertion | return (state, [])
  let reservation : Queue.Reservation := ⟨row.recipient, row.id, plan.parts.length, 0, turn.wallStamp⟩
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
        frozen := some frozen }
      if outcome == .committed then
        let next := journal sent.state next turn (.reserve reservation outcome) rowsEffect
        let (next, effects) := startPart next turn frozen insertion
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
  | .ok (.resume next) => return ({ observed with closing := some next }, [])
  | .ok .shortWrite => return ({ observed with closing := none }, [])
  | .ok .writeFailed | .ok .relayFailed =>
    return (journalCrash observed { observed with closing := none, status := .completed 1 } turn, [.exit 1])
  | .error cause =>
    return (journalCrash observed { observed with closing := none, status := .completed 1 } turn,
      [.diagnostic cause, .exit 1])

def serviceClosing (state : State) (turn : Turn) : State × List Effect := Id.run do
  let some closing := state.closing | return (state, [])
  if !state.owns turn then return (state, [])
  if state.awaiting.any (fun entry => match entry.2 with
      | .ptyWrite write => write.stage == .closePaste
      | _ => false) then return (state, [])
  let some write := closing.request turn.now |
    return (journalCrash state { state with closing := none, status := .completed 1 } turn, [.exit 1])
  let sent := request state turn (.ptyWrite write)
  let some result := writeResult sent.response | return (sent.state, [sent.effect])
  let (next, effects) := resolveClosing sent.state turn closing sent.id write result
  return (next, sent.effect :: effects)

private def quietEvidence (state : State) (editor : Editor.Inspection) : Option QuietDraft := do
  let native ← editor.editor
  let frame := editor.frame
  let rows := (List.range (native.bottom - native.top)).map fun offset =>
    let row := native.top + offset
    (Terminal.rowText frame row, Terminal.rowWrapped frame row)
  return ⟨rows, frame.cursor, (frame.rows, frame.cols), frame.alternateScreen,
    (native.top, native.bottom), (native.clipped, native.scrolled),
    (state.outer.humanGeneration, state.outer.pointerGeneration), state.resizeSeq⟩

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
      else some { authority with zeroAttempts := authority.zeroAttempts + 1, quiet := none }
    { observed with enter }
  journal state next turn (.write record) (by dsimp only [next]; split <;> exact .unchanged)

def serviceEnter (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    State × List Effect × Bool := Id.run do
  let some authority := state.enter | return (state, [], false)
  if !due.occupied then return (state, [], false)
  if observedLost state turn || state.occupied.isNone then
    return ({ state with enter := none }, [], false)
  if !state.owns turn || !state.directorBound then
    return ({ state with enter := some { authority with quiet := none } }, [], false)
  let current := state.childOutputWatermark > authority.literalBoundary && resizeOutputCurrent state &&
    editor.verifiedChat &&
    (!authority.bracketed || editor.frame.bracketedPaste) &&
    !OuterInput.manualPending state.outer editor.frame.screenSeq &&
    state.outer.manualOutputBoundary.all (· < editor.frame.screenSeq)
  if !current || turn.resizePending then
    let quiet := if turn.resizePending then authority.quiet else none
    return ({ state with enter := some { authority with quiet } }, [], false)
  match editor.header authority.part.message authority.sender with
  | .indeterminate =>
    return ({ state with enter := some { authority with quiet := none } }, [], false)
  | .different =>
    let some evidence := quietEvidence state editor | return (state, [], false)
    if !(authority.quiet.any fun (prior, since) => prior == evidence && since + 600000 ≤ turn.now) then
      let quiet := if authority.quiet.any (·.1 == evidence) then authority.quiet else some (evidence, turn.now)
      return ({ state with enter := some { authority with quiet } }, [], false)
  | .matching => pure ()
  if !turn.paneLocked || !requestDrainReady state turn || state.awaiting.any (fun entry =>
      match entry.2 with | .ptyWrite _ => true | _ => false) then return (state, [], true)
  let role := if state.scenario.role == .member then Detector.Role.member else .director
  let submit := (Detector.submissionPlan state.scenario.backend role .prompt).submit
  let write : WriteRequest := ⟨.message authority.part, .submit, authority.attempt, 0, submit⟩
  let sent := request state turn (.ptyWrite write)
  let some result := writeResult sent.response | return (sent.state, [sent.effect], true)
  return (resolveEnter sent.state turn sent.id write result, [sent.effect], true)

def lateReply (state : State) (turn : Turn) (reply : Reply)
    (allowLiteralCompletion : Bool) : State × List Effect := Id.run do
  if !state.awaiting.contains (reply.id, reply.request) then return (state, [])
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

def abandonOutstandingStep (turn : Turn) (state : State) (entry : RequestId × Request) : State :=
  let (id, request) := entry
  match request with
  | .ptyWrite write =>
    let logged := recordWrite state id write .possibleIO
    let recorded := logged.1
    let evidence := logged.2
    match write.target with
    | .message _ =>
      let notification := recorded.notification.map fun active =>
        if write.stage == .literal && active.write.target == write.target then
          { active with effective := true }
        else active
      let next := { recorded with notification }
      journal state next turn (.write evidence)
    | _ => recorded
  | _ => state

def abandonOutstanding (state : State) (turn : Turn) : State :=
  state.awaiting.foldl (abandonOutstandingStep turn) { state with awaiting := [] }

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

def shutdown (state : State) (turn : Turn) : State × List Effect :=
  let state := abandonOutstanding state turn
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
  let result := Lifecycle.runnerExitStatus turn.nativeExit (turn.cleanupComplete && errors.isEmpty)
  let (status, errors) := match result with
    | .ok code => (code, errors)
    | .error cause => (1, errors ++ [Effect.diagnostic cause])
  let next := { state with
    queued := snapshot.val
    queueSnapshot := snapshot.property.1
    notification := none
    frozen := none
    closing := none
    enter := none
    pending := none
    attemptEvidence := if errors.isEmpty then none else state.attemptEvidence
    input := InputService.retire state.input
    status := .completed status }
  (journal state next turn .retire snapshot.property.2, errors ++ [Effect.exit status])

def restartCompleted (state : State) (scenario : Scenario) : State :=
  { state with
    scenario
    status := .running
    fenced := false
    transportStopped := false
    notification := none
    pending := none
    frozen := none
    closing := none
    awaiting := []
    occupied := none
    enter := none
    attemptEvidence := none
    drainProof := none
    directorRelay := none
    input := InputService.retire state.input }

def reopen (state : State) (turn : Turn) : State × List Effect := Id.run do
  let some scenario := turn.reopen | return (state, [])
  if scenario.owner == state.scenario.owner then
    if state.status == .running then return ({ state with scenario }, [])
    let state := abandonOutstanding state turn
    if (Messaging.sqlQueue state.scenario.recipient state.queued).any (fun row => 0 < row.previewTotal) then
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
  let retired := Queue.retire state.queued state.scenario.recipient state.attemptEvidence
  match committed : retired, create scenario with
  | .ok (queued, _), .ok fresh =>
    have snapshot := fun key => Queue.retire_preserves_snapshot state.attemptEvidence (state.queueSnapshot key) committed
    have rowEffect : MessageRows (abandonOutstanding state turn).queued .retire queued := by
      rw [abandonOutstanding_queued]
      exact .retired committed
    let state := abandonOutstanding state turn
    let old := { state with
      queued
      queueSnapshot := snapshot
      status := .completed 1
      notification := none
      closing := none
      frozen := none
      pending := none }
    let old := journal state old turn .retire rowEffect
    let next := { old with
      scenario
      terminal := fresh.terminal
      ptySize := fresh.ptySize
      resizeSeq := fresh.resizeSeq
      status := .running
      fenced := false
      occupied := none
      enter := none
      deadlines := {}
      outer := fresh.outer
      childOutputWatermark := 0
      drainState := none
      drainProof := none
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

def deliveryCapability (scenario : Scenario) (turn : Turn) (kind : Input.Kind) : Delivery.Capability :=
  let version := match turn.nativeCapability with
    | some evidence => evidence.nativeVersion
    | none => turn.housekeeping.bind (·.expected.nativeVersion)
  let shipped := Delivery.productionCapability scenario.backend version kind
  if turn.nativeCapability.all (fun evidence => evidence.executableProfiles.contains kind) then shipped
  else { shipped with plan := none, verifiedComposer := false }

theorem unavailable_profile_capability (scenario : Scenario) (turn : Turn) (kind : Input.Kind)
    (observed : turn.nativeCapability = some evidence)
    (unavailable : evidence.executableProfiles.contains kind = false) :
    (deliveryCapability scenario turn kind).plan = none ∧
      (deliveryCapability scenario turn kind).verifiedComposer = false := by
  have excluded : kind ∉ evidence.executableProfiles := by
    intro member
    have present : evidence.executableProfiles.contains kind = true := by simpa using member
    rw [unavailable] at present
    cases present
  simp [deliveryCapability, observed, excluded]

def ordinaryContext (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) : InputService.Context :=
  let frame := snapshot state
  let capability := deliveryCapability state.scenario turn
  let rendered (input : Submission) :=
    Editor.renderLiteral state.scenario.backend state.scenario.role input.kind input.literal
  {
    scenario := { state.scenario with invocation := state.requestChannel }
    snapshot := frame
    occurrence := state.occurrence
    editorEligible := editor.ordinaryEligible
    editorFits := fun input => editor.fitsOrdinary input.kind (rendered input)
    deliveryCapability := capability
    observerReady := state.drainProof.all (fun proof => !proof.health.degraded) &&
      state.drainState.all (fun drain => !drain.parserFenced && drain.observationRemainder.isNone)
    notificationOccupied := notificationOwns
    synchronized := requestDrainReady state turn
    acquiredAt := if requestDrainReady state turn then state.drainProof.map (·.acquiredAt) else none
    drainedChildOutput := requestDrainReady state turn && state.childOutputWatermark > 0 &&
      state.childOutputWatermark == frame.screenSeq
    manualPending := OuterInput.manualPending state.outer frame.screenSeq
    fenced := state.fenced || state.housekeeping.fenced
    comparison := fun input =>
      if editor.occupancy == .suggestion then .suggestion
      else editor.compare input.kind (rendered input)
    verifiedComposer := fun kind => (capability kind).verifiedComposer
    submitBytes := fun kind => ((capability kind).plan.map (·.submit)).getD [13] }

def ordinaryRequestTurn (context : InputService.Context) (turn : Turn) : Turn :=
  { turn with drainedAt := if context.synchronized then some context.snapshot.screenSeq else none }

def serviceOrdinary (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) : State × List Effect :=
  let frame := snapshot state
  let context := ordinaryContext state turn editor notificationOwns
  if state.scenario.role != .member || !turn.service || state.transportStopped then (state, [])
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
        ordinaryBarrier }, effects)

def ordinaryOwns (state : State) : Bool :=
  state.housekeeping.fenced || !state.input.fifo.isEmpty ||
    state.input.entries.any InputService.Entry.active ||
    Housekeeping.dispatchBlocked state.input state.scenario.owner

def serviceHousekeeping (state : State) (turn : Turn) : State × List Effect :=
  if state.scenario.role != .member || !state.owns turn || !turn.service || turn.shutdown then (state, [])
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
  let occupied := state.occupied.map (·.part.message)
  let staged := state.frozen.map (·.reservation.id)
  let affected := (state.attemptEvidence.map (·.reservation.id)).or occupied
  let pasteDisabled := state.scenario.backend == .codex && !editor.frame.bracketedPaste
  let nextFits := match state.frozen with
    | some frozen => (frozen.plan.literal frozen.reservation.written.toNat).any fun literal =>
        (editor.notificationInsertion literal).isSome
    | none =>
      turn.planningPending || (Messaging.sqlHead state.scenario.recipient state.queued).all fun row =>
        (freshNotificationPlan row turn editor).isSome
  { pending := state.pending.map (·.reservation.id)
    fenced := if state.fenced then affected else none
    storageAvailable := state.directorRelay.all (·.status.verified)
    paneBusy := turn.paneBusy
    draining := turn.drain.isSome && !drainedAtDecision && occupied.isNone
    eligibleChat := editor.verifiedChat && !pasteDisabled && (!editor.queued || occupied.isSome)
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
  let input := statusTurn state turn host state (requestDrainReady state turn)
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
  if state.transportStopped then
    let director := beginDirectorStatus state { turn with shutdown := true }
    let stopped := { director.1 with
      status := .completed 1
      transportStopped := false
      input := InputService.retire director.1.input }
    (journalCrash director.1 stopped turn, director.2 ++ [.exit 1])
  else finishDirectorStatus before state turn drainedAtDecision

def prepareTransport (before : State) (turn : Turn) : State × List Effect :=
  let opening := reopen before turn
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
  if state.transportStopped then (state, []) else drainTransport state turn

def beginInboxStatus (state : State) (turn : Turn) : State × List Effect :=
  if state.transportStopped then (state, []) else beginDirectorStatus state turn

@[spec_entry] def ordinaryBarrierCleared (state : State) (editor : Editor.Inspection) : Bool :=
  editor.cleared && state.ordinaryBarrier.any (· < state.childOutputWatermark) &&
    resizeOutputCurrent state

def prepareInbox (state : State) (turn : Turn) : PreparedInbox :=
  let closed := serviceClosing state turn
  let human := if closed.1.status == .running && !closed.1.transportStopped then
    forwardHuman closed.1 turn else (closed.1, [])
  let drainedOutput := drainInbox human.1 turn
  let status := beginInboxStatus drainedOutput.1 turn
  let state := status.1
  let (due, deadlines) := schedule state.deadlines (state.occupied.map (·.part)) turn.now turn.service
  let state := { state with deadlines }
  let beforeInspection := state.occupied
  let editor := inspectEditor state
  let state := inspectOccupied state due editor
  let state := if ordinaryBarrierCleared state editor then
    { state with ordinaryBarrier := none } else state
  ⟨state, closed.2 ++ human.2 ++ drainedOutput.2 ++ status.2, due, editor,
    beforeInspection.isSome && state.occupied.isNone, requestDrainReady state turn⟩

def serviceMandatory (prepared : PreparedInbox) (turn : Turn) (pending : Accounting) :
    State × List Effect :=
  let sent := request prepared.state turn (.account pending 0)
  let accounted := applyAccounting sent.state pending sent.response
  let state := journal sent.state accounted.1 turn (.account pending sent.response)
    (applyAccounting_rowEffect sent.state pending sent.response)
  let ordinary := serviceOrdinary state turn prepared.editor true
  (ordinary.1, sent.effect :: (accounted.2 ++ ordinary.2))

theorem serviceMandatory_request (prepared : PreparedInbox) (turn : Turn) (pending : Accounting) :
    .request prepared.state.nextId (.account pending 0) ∈ (serviceMandatory prepared turn pending).2 := by
  exact List.mem_cons_self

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
  by_cases blocked : (state.scenario.role != .member || !turn.service || state.transportStopped) = true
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
  repeat' first | rfl | (dsimp only) | split
  rename_i closing _ _ _ _ write _ _ result _
  exact closingReply_accounting_free (request state turn (.ptyWrite write)).state turn closing state.nextId write result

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
  if state.transportStopped then return (state, [])
  if state.pending.isSome then
    let (next, accounted) := servicePending state turn { due with regular := false }
    let (next, ordinary) := serviceOrdinary next turn editor true
    return (next, accounted ++ ordinary)
  if state.status != .running || !turn.service || state.closing.isSome || state.fenced then
    return (state, [])
  let (state, entered, consumesTurn) := serviceEnter state turn due editor
  if consumesTurn then return (state, entered)
  let notificationOwns := state.notification.isSome || state.occupied.isSome || state.frozen.isSome
  let (state, ordinary) := serviceOrdinary state turn editor notificationOwns
  let effects := entered ++ ordinary
  if let some active := state.notification then
    let (next, written) := advanceNotification state turn active false
    return (next, effects ++ written)
  if state.occupied.isNone && state.ordinaryBarrier.isNone &&
      (due.regular || released) && (state.frozen.isSome || !ordinaryOwns state) then
    let (next, staged) := startNotification state turn editor
    return (next, effects ++ staged)
  return (state, effects)

def entryDue (state : State) (turn : Turn) : Due :=
  (schedule state.deadlines (state.occupied.map (·.part)) turn.now turn.service).1

def service (before : State) (turn : Turn) : State × List Effect :=
  let transported := prepareTransport before turn
  if turn.shutdown then
    let director := beginDirectorStatus transported.1 turn
    let ended := shutdown director.1 turn
    (ended.1, transported.2 ++ director.2 ++ ended.2)
  else
    let prepared := prepareInbox transported.1 turn
    let worked := match accountingRequest before turn (entryDue before turn) with
      | some (.account pending _) => serviceMandatory prepared turn pending
      | _ => serviceInbox prepared turn
    let published := finishPrepared before worked.1 turn prepared.drainReady
    (published.1, transported.2 ++ prepared.effects ++ worked.2 ++ published.2)

def correlatedResponses (state : State) (effects : List Effect) (turn : Turn) : Bool :=
  turn.replies.all fun reply => state.awaiting.contains (reply.id, reply.request) ||
    effects.contains (.request reply.id reply.request)

def admissible (state : State) (turn : Turn) : Bool :=
  entryAdmissible state turn && correlatedResponses state (service state turn).2 turn

def Admissible (state : State) (turn : Turn) : Prop := admissible state turn = true

def evaluate (state : State) (turn : Turn) : Except String (State × List Effect) :=
  if admissible state turn then .ok (service state turn) else .error "inadmissible runner turn"

def step (state : State) (turn : Turn) (effects : List Effect) (next : State) : Prop :=
  evaluate state turn = .ok (next, effects)

theorem pending_accounting_evaluate (state : State) (turn : Turn) (pending : Accounting)
    (waiting : state.pending = some pending) (regular : (entryDue state turn).regular = true)
    (owner : turn.owner = .verified state.scenario.owner)
    (original : pending.owner = state.scenario.owner) (live : state.fenced = false)
    (active : state.status = .running) (running : turn.shutdown = false) (advanced : step state turn effects next) :
    ∃ id, Effect.request id (.account pending 0) ∈ effects := by
  have required : accountingRequest state turn (entryDue state turn) = some (.account pending 0) := by
    simp [accountingRequest, waiting, regular, owner, original, live, active, running, State.owns]
  let transported := prepareTransport state turn
  let prepared := prepareInbox transported.1 turn
  let worked := serviceMandatory prepared turn pending
  let published := finishPrepared state worked.1 turn prepared.drainReady
  have serviced : service state turn =
      (published.1, transported.2 ++ prepared.effects ++ worked.2 ++ published.2) := by
    simp [service, running, required, transported, prepared, worked, published]
  unfold step evaluate at advanced
  by_cases valid : admissible state turn = true
  · have exactResult : service state turn = (next, effects) := by
      rw [valid] at advanced
      exact Except.ok.inj advanced
    rw [serviced] at exactResult
    have sameEffects : transported.2 ++ prepared.effects ++ worked.2 ++ published.2 = effects :=
      congrArg (fun pair : State × List Effect => pair.2) exactResult
    refine ⟨prepared.state.nextId, ?_⟩
    rw [← sameEffects]
    exact List.mem_append_left _ (List.mem_append_right _ (serviceMandatory_request prepared turn pending))
  · simp [valid] at advanced

theorem pending_accounting_exact (state : State) (turn : Turn) (pending : Accounting)
    (waiting : state.pending = some pending) (regular : (entryDue state turn).regular = true)
    (owner : turn.owner = .verified state.scenario.owner)
    (original : pending.owner = state.scenario.owner) (live : state.fenced = false)
    (active : state.status = .running) (running : turn.shutdown = false) (advanced : step state turn effects next) :
    ∃ id, effects.filter isZeroWaitAccounting = [Effect.request id (.account pending 0)] := by
  have required : accountingRequest state turn (entryDue state turn) = some (.account pending 0) := by
    simp [accountingRequest, waiting, regular, owner, original, live, active, running, State.owns]
  let transported := prepareTransport state turn
  let prepared := prepareInbox transported.1 turn
  let worked := serviceMandatory prepared turn pending
  let published := finishPrepared state worked.1 turn prepared.drainReady
  have serviced : service state turn =
      (published.1, transported.2 ++ prepared.effects ++ worked.2 ++ published.2) := by
    simp [service, running, required, transported, prepared, worked, published]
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
    unfold Trace run at following
    cases advanced : evaluate start turn with
    | error cause =>
      rw [advanced] at following
      cases following
    | ok pair =>
      obtain ⟨next, emitted⟩ := pair
      rw [advanced] at following
      change (do
        let (finish, rest) ← run next turns
        pure (finish, emitted ++ rest)) = .ok (last, effects) at following
      cases remaining : run next turns with
      | error cause =>
        rw [remaining] at following
        cases following
      | ok pair =>
        obtain ⟨finish, rest⟩ := pair
        rw [remaining] at following
        have equal : (finish, emitted ++ rest) = (last, effects) := Except.ok.inj following
        cases equal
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

private def envelopeBody : String := "[cafleet #1 from #3] resume your work if something was running | body: hi"

private def emptyFrame : List UInt8 := frame "\x1b[2mAsk Codex\x1b[0m" 0

private def testRow : Storage.MessageRow :=
  { id := 1, sender := 3, recipient := 2, createdAt := "2026-02-03T01:02:00+00:00",
    status := "queued", statusTimestamp := "2026-02-03T01:02:00+00:00", text := "hi" }

private def reservation : Queue.Reservation :=
  ⟨2, 1, 1, 0, "2026-02-03T01:02:01+00:00"⟩

private def pending : Accounting := ⟨owner, reservation, reservation.reservedAt⟩

private def part : MessagePart := ⟨⟨owner.database, 2⟩, 1, 1⟩

private def literal : WriteRequest :=
  ⟨.message part, .literal, 1, 0, ("\x1b[200~" ++ envelopeBody ++ "\x1b[201~").toUTF8.data.toList⟩

private def manual : WriteRequest := ⟨.human, .forward, 3, 0, [13]⟩

private def turn (now : Nat) : Turn := { now, owner := .verified owner, wallStamp := reservation.reservedAt }

private def reply (occurrence : Nat) (request : Request) (response : Response) : Reply :=
  ⟨⟨1, occurrence⟩, request, response⟩

def pendingAccounting (role : Role) : Example :=
  let start := (created role).val
  let proposedOutput := (Terminal.feed start.terminal ⟨emptyFrame.toArray⟩).1
  let writtenOutput := frame envelopeBody envelopeBody.length
  let submitFrame := (Terminal.feed proposedOutput ⟨writtenOutput.toArray⟩).1
  let submitSeq := (Terminal.snapshot submitFrame).screenSeq
  let accepted : WriteResult := .accepted literal.bytes.length
  let reserve := Request.reserve owner reservation
  let stage := Request.ptyWrite literal
  let writeAccounting := Request.account pending 0
  let enter := Request.ptyWrite manual
  let due := Request.account pending 0
  let initial := { (turn 0) with
    ptyReads := [emptyFrame]
    inserts := [testRow]
    paneLocked := true
    drainedAt := some (Terminal.snapshot proposedOutput).screenSeq
    drainAcquiredAt := some 0
    drain := some (DrainInput.quiescent 0)
    replies := [reply 0 reserve (.storage .committed), reply 1 stage (.write accepted),
      reply 2 writeAccounting (.storage .contention)] }
  let submit := { (turn 50) with
    ptyReads := [writtenOutput]
    outerReads := [[13]]
    replies := [reply 3 enter (.write (.accepted 1))] }
  let clear := { turn 100 with ptyReads := [emptyFrame] }
  let resolve := { turn 250 with replies := [reply 4 due (.storage .committed)] }
  let observed := [Effect.forwardedOutput emptyFrame, .request ⟨1, 0⟩ reserve,
    .request ⟨1, 1⟩ stage, .request ⟨1, 2⟩ writeAccounting,
    .forwardedOutput writtenOutput, .request ⟨1, 3⟩ enter,
    .forwardedOutput emptyFrame, .request ⟨1, 4⟩ due]
  let row := { testRow with status := "sent", statusTimestamp := reservation.reservedAt }
  let occupied : Occupied := { part, submittedAt := some submitSeq, savedClear := true }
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
  freshNotificationPlan
  MessageMicrostep State.messagePhase canReopen accountingRequest accountingRequest_completed applyAccounting
  beginDirectorStatus finishDirectorStatus finishPrepared ordinaryRequestTurn serviceHousekeeping
  deliveryCapability unavailable_profile_capability
  servicePending pending_accounting_due entryDue pending_accounting_evaluate isZeroWaitAccounting
  serviceMandatory_single_request pending_accounting_exact
  evaluate step run Trace Reachable Reachable.extend_trace
  Start step_exists check Accepts Witness.pendingAccounting
  Witness.withoutAccounting Witness.pendingAccounting_start

end Runner
