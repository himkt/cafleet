import Spec.Runner

namespace Runner.WriteBoundary

inductive Binding where
  | member (placement : Storage.Placement)
  | director (identity : DirectorStatus.Identity)
  deriving DecidableEq, Repr

structure Activity where
  editor : Nat
  keyboard : Nat
  pointer : Nat
  submit : Nat
  resize : Nat
  deriving DecidableEq, Repr

structure Anchor where
  binding : Binding
  activity : Activity
  pasteMode : Bool
  observationGaps : Nat
  deadline : Nat
  deriving DecidableEq, Repr

inductive TransactionMode where
  | deferred | immediate | exclusive
  deriving DecidableEq, Repr

structure Transaction where
  mode : TransactionMode
  busyWaitMs : Nat
  beganAt : Nat
  database : Lifecycle.DatabaseIdentity
  owner : OwnerObservation
  binding : Binding
  queued : List Storage.MessageRow
  manualAccountingFailed : Bool := false
  unresolvedOrdinaryAttempt : Bool := false
  deriving DecidableEq, Repr

structure Readiness where
  instanceId : Nat
  drainTurn : Nat
  outerAt : Nat
  childAt : Nat
  syscallAt : Nat
  outer : Drain.Read
  child : Drain.Read
  deriving DecidableEq, Repr

structure Evidence where
  transaction : Option Transaction
  activity : Activity
  observationGaps : Nat
  readiness : Readiness
  halted : Bool := false
  resizePending : Bool := false
  deriving DecidableEq, Repr

inductive Failure where
  | stopping | ownerMismatch | bindingMismatch | transactionUnavailable | transactionMode
  | writeBlocked | requestMismatch | staleDrain | changedActivity | changedEditor
  | changedReservation | outerNotReady | childNotReady | expired
  deriving DecidableEq, Repr

structure Issue where
  state : State
  due : Due
  id : RequestId
  write : WriteRequest

def Issue.effect (issue : Issue) : Effect := .request issue.id (.ptyWrite issue.write)

def notificationEffect : Effect → Bool
  | .request _ (.ptyWrite write) => match write.target, write.stage with
    | .message _, .literal | .message _, .submit => true
    | _, _ => false
  | _ => false

structure Receipt where
  id : RequestId
  write : WriteRequest
  anchor : Anchor
  evidence : Evidence
  deriving DecidableEq, Repr

private def Binding.matches (binding : Binding) (state : State) : Bool :=
  match binding, state.scenario.role with
  | .member placement, .member => placement.member == state.scenario.recipient && placement.pane.isSome
  | .director identity, .director => state.verifiedDirectorBinding == some identity
  | _, _ => false

def validateLiteral (state : State) (write : WriteRequest) (anchor : Anchor) (transaction : Transaction)
    (syscallAt : Nat) : Except Failure Unit := do
  let some active := state.notification | throw .requestMismatch
  let some frozen := state.frozen | throw .changedReservation
  if state.ordinaryBarrier.isSome then throw .writeBlocked
  if frozen.reservation ≠ active.reservation then throw .changedReservation
  let part : MessagePart := ⟨⟨state.scenario.owner.database, state.scenario.recipient⟩,
    active.reservation.id, (active.reservation.written + 1).toNat⟩
  if active.reservation.recipient ≠ state.scenario.recipient then throw .changedReservation
  let pinned := Literal.pin active.initialFrame (state.scenario.backend == .codex) active.insertion
  if write.target ≠ .message part || active.write.literal ≠ pinned || active.write.deadline ≠ anchor.deadline ||
      active.write.request syscallAt ≠ some write then throw .requestMismatch
  if state.awaiting.any (fun entry => match entry.2 with
    | .ptyWrite pending => pending.target == write.target
    | _ => false) then throw .writeBlocked
  match Queue.validate transaction.queued active.reservation with
  | .error _ => throw .changedReservation
  | .ok () => pure ()
  let initial := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
  let editor := inspectEditor state
  let opened := if active.write.literal.bracketed then pasteOpen.length else 0
  let accepted := min (active.write.offset - opened) active.insertion.utf8ByteSize
  if (initial.continuationPrefix editor active.insertion active.echoed accepted).isNone then throw .changedEditor

def validate (state : State) (turn : Turn) (due : Due) (id : RequestId) (write : WriteRequest)
    (anchor : Anchor) (evidence : Evidence) : Except Failure Unit := do
  let some proof := state.drainProof | throw .staleDrain
  let some transport := state.drainState | throw .staleDrain
  let some input := turn.drain | throw .staleDrain
  let readiness := evidence.readiness
  if evidence.halted || turn.shutdown || state.transportStopped || state.processLost || state.status != .running then
    throw .stopping
  if !state.owns turn || !state.directorBound then throw .ownerMismatch
  if !turn.paneLocked || turn.paneBusy || turn.receiptControl.isSome || state.pending.isSome || state.closing.isSome then
    throw .writeBlocked
  if id ≠ state.nextId || write.bytes.isEmpty then throw .requestMismatch
  if readiness.syscallAt ≥ anchor.deadline || readiness.syscallAt ≥ input.request.deadline then throw .expired
  let some transaction := evidence.transaction | throw .transactionUnavailable
  if transaction.mode ≠ .immediate || transaction.busyWaitMs ≠ 0 then throw .transactionMode
  if transaction.database ≠ state.scenario.owner.database || transaction.owner ≠ .verified state.scenario.owner then
    throw .ownerMismatch
  if transaction.binding ≠ anchor.binding || !anchor.binding.matches state then throw .bindingMismatch
  if transaction.manualAccountingFailed || transaction.unresolvedOrdinaryAttempt then throw .writeBlocked
  if !requestDrainReady state turn || evidence.resizePending || readiness.instanceId ≠ proof.instanceId ||
      readiness.drainTurn ≠ proof.turn || turn.now > transaction.beganAt || proof.acquiredAt > transaction.beganAt ||
      transaction.beganAt > readiness.outerAt || readiness.outerAt > readiness.childAt ||
      readiness.childAt > readiness.syscallAt then throw .staleDrain
  match Drain.validate input.config { transport with terminal := state.terminal, outer := state.outer }
      proof .verified readiness.syscallAt (min anchor.deadline input.request.deadline) with
  | .error _ => throw .staleDrain
  | .ok () => pure ()
  if evidence.activity ≠ anchor.activity || evidence.observationGaps ≠ anchor.observationGaps ||
      evidence.activity.editor ≠ state.outer.editorGeneration || evidence.activity.submit ≠ state.outer.submitGeneration ||
      evidence.activity.keyboard ≠ proof.humanGeneration || evidence.activity.pointer ≠ proof.pointerGeneration ||
      evidence.activity.resize ≠ proof.resizeSeq then throw .changedActivity
  if OuterInput.manualPending state.outer proof.childOutputSeq then throw .writeBlocked
  if proof.childOutputSeq ≠ proof.outputSeq ||
      !state.outer.manualOutputBoundary.all (· < proof.childOutputSeq) ||
      (snapshot state).bracketedPaste ≠ anchor.pasteMode then throw .changedEditor
  match write.stage with
  | .literal => validateLiteral state write anchor transaction readiness.syscallAt
  | .submit =>
    let (_, effects, _) := serviceEnter state turn due (inspectEditor state)
    if !effects.contains (.request id (.ptyWrite write)) then throw .requestMismatch
  | _ => throw .requestMismatch
  if readiness.outer ≠ .wouldBlock then throw .outerNotReady
  if readiness.child ≠ .wouldBlock then throw .childNotReady

def consume (state : State) (turn : Turn) (due : Due) (id : RequestId) (write : WriteRequest)
    (anchor : Anchor) (evidence : Evidence) : Except Failure State := do
  validate state turn due id write anchor evidence
  return { state with drainProof := none }

theorem consume_clears_drain {state next : State} {turn : Turn} {due : Due} {id : RequestId}
    {write : WriteRequest} {anchor : Anchor} {evidence : Evidence}
    (accepted : consume state turn due id write anchor evidence = .ok next) : next.drainProof = none := by
  unfold consume at accepted
  cases checked : validate state turn due id write anchor evidence <;> rw [checked] at accepted <;> cases accepted
  rfl

theorem consume_once {state next : State} {turn : Turn} {due : Due} {id : RequestId}
    {write : WriteRequest} {anchor : Anchor} {evidence : Evidence}
    (accepted : consume state turn due id write anchor evidence = .ok next) :
    consume next turn due id write anchor evidence = .error .staleDrain := by
  have cleared := consume_clears_drain accepted
  unfold consume validate
  rw [cleared]
  rfl

attribute [spec_entry] Binding Activity Anchor TransactionMode Transaction Readiness Evidence Failure
  Issue Issue.effect notificationEffect Receipt validateLiteral validate consume consume_clears_drain consume_once

end Runner.WriteBoundary

attribute [guide_entry] Runner.WriteBoundary.consume_once
