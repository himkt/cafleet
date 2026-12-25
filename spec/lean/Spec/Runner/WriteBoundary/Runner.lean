import Spec.Runner.WriteBoundary.EnterIssue

namespace Runner.WriteBoundary

def literalIssue (state : State) (turn : Turn) (due : Due) (active : Notification)
    (echoChecked : Bool) : List Issue := Id.run do
  let outstanding := state.awaiting.any fun entry => match entry.2 with
    | .ptyWrite prior => prior.target == active.write.target
    | _ => false
  if outstanding || !state.owns turn || !state.directorBound ||
      !turn.paneLocked || !requestDrainReady state turn then return []
  let .ok () := Queue.validate state.queued active.reservation | return []
  let observed := if echoChecked then some active else do
    let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
    let echoed ← original.continuationPrefix (inspectEditor state) active.insertion
      active.echoed (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
    return { active with echoed }
  let some checked := observed | return []
  let some write := checked.write.request turn.now | return []
  let stamped := if checked.attemptedAt.isSome then checked else { checked with attemptedAt := some turn.wallStamp }
  let attemptEvidence := stamped.attemptedAt.map fun time => (⟨stamped.reservation, time⟩ : Queue.Attempt)
  let issuing := { state with notification := some stamped, attemptEvidence }
  return [⟨issuing, due, issuing.nextId, write⟩]

private def partIssue (state : State) (turn : Turn) (due : Due) (frozen : FrozenNotification)
    (insertion : String) : List Issue :=
  let reservation := frozen.reservation
  let part : MessagePart := ⟨⟨state.scenario.owner.database, reservation.recipient⟩,
    reservation.id, (reservation.written + 1).toNat⟩
  let frame := snapshot state
  let literal := Literal.pin frame (state.scenario.backend == .codex) insertion
  let active : Notification := ⟨reservation,
    { target := .message part, attempt := state.occurrence, literal, deadline := turn.now + 200 },
    frame, insertion, 0, false, none⟩
  literalIssue { state with notification := some active } turn due active true

private def startIssue (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) : List Issue := Id.run do
  if !state.owns turn || !state.directorBound || !turn.paneLocked || !requestDrainReady state turn then return []
  if state.scenario.role == .director && state.scenario.backend == .codex && !editor.frame.bracketedPaste then
    return []
  if let some frozen := state.frozen then
    let some literal := frozen.plan.literal frozen.reservation.written.toNat | return []
    let some insertion := editor.notificationInsertion literal | return []
    return partIssue state turn due frozen insertion
  let some id := Messaging.select state.scenario.recipient state.queued | return []
  let some row := state.queued.find? (fun row => row.id == id && row.recipient == state.scenario.recipient) | return []
  let some plan := freshNotificationPlan row turn editor | return []
  let some insertion := (plan.literal 0).bind editor.notificationInsertion | return []
  let reservation : Queue.Reservation := ⟨row.recipient, row.id, plan.parts.length, 0, turn.wallStamp⟩
  match committed : Queue.reserve state.queued reservation with
  | .error _ => return []
  | .ok rows =>
    let sent := request state turn (.reserve state.scenario.owner reservation)
    match sent.response with
    | .storage .committed =>
      have durable : TransactionResult.committed.didCommit = true := rfl
      have rowEffect : MessageRows sent.state.queued (.reserve reservation .committed) rows := by
        change MessageRows state.queued (.reserve reservation .committed) rows
        exact .reserved durable committed
      let frozen : FrozenNotification := ⟨reservation, plan⟩
      let next := { sent.state with
        queued := rows
        frozen := some frozen
        queueSnapshot := fun key => Queue.reserve_preserves_snapshot reservation (state.queueSnapshot key) committed }
      return partIssue (journal sent.state next turn (.reserve reservation .committed) rowEffect) turn due frozen insertion
    | _ => return []

private def inboxIssues (prepared : PreparedInbox) (turn : Turn) : List Issue := Id.run do
  let ⟨state, _, due, editor, released, _⟩ := prepared
  if state.transportStopped || state.processLost || state.pending.isSome || state.status != .running || !turn.service ||
      state.closing.isSome || state.fenced || turn.receiptControl.isSome || ordinaryBlocksPreview state then return []
  let (entered, _, consumesTurn) := serviceEnter state turn due editor
  let submit := enterIssue state turn due editor
  if consumesTurn then return submit
  let notificationOwns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
  let ordinary := (serviceOrdinary entered turn editor notificationOwns).1
  if ordinary.processLost || ordinaryBlocksPreview ordinary then return submit
  if let some active := ordinary.notification then return submit ++ literalIssue ordinary turn due active false
  if ordinary.occupied.isNone && ordinary.ordinaryBarrier.isNone && (due.regular || released) &&
      (ordinary.frozen.isSome || !ordinaryOwns ordinary) then
    return submit ++ startIssue ordinary turn due editor
  return submit

def issued (before : State) (turn : Turn) : List Issue :=
  let transported := (prepareTransport before turn).1
  if transported.processLost || turn.shutdown then []
  else
    let prepared := prepareInbox transported turn
    match if prepared.state.processLost then none else accountingRequest before turn (entryDue before turn) with
    | some (.account ..) => []
    | _ => inboxIssues prepared turn

structure Registration where
  owner : Lifecycle.Ownership
  binding : Binding
  deriving DecidableEq, Repr

structure AttemptKey where
  channel : Nat
  target : WriteTarget
  attempt : Nat
  deriving DecidableEq, Repr

structure Ledger where
  registrations : List Registration
  attempts : List (AttemptKey × Anchor) := []

def Ledger.openFor (state : State) (binding : Binding) : Ledger :=
  { registrations := [⟨state.scenario.owner, binding⟩] }

def validateIssue (turn : Turn) (issue : Issue) (receipt : Receipt) : Except String State := do
  unless receipt.id == issue.id && receipt.write == issue.write do throw "notification write receipt differs from issued request"
  (consume issue.state turn issue.due issue.id issue.write receipt.anchor receipt.evidence).mapError
    fun cause => s!"notification write boundary rejected the issued request: {repr cause}"

private def checkIssue (ledger : Ledger) (turn : Turn) (issue : Issue) (receipt : Receipt) : Except String Ledger := do
  let _ ← validateIssue turn issue receipt
  let owner := issue.state.scenario.owner
  let bindings := (ledger.registrations.filter (fun registered => registered.owner == owner)).map (·.binding)
  unless bindings == [receipt.anchor.binding] do throw "notification write registration is not pinned for this owner"
  let key : AttemptKey := ⟨issue.id.invocation, issue.write.target, issue.write.attempt⟩
  let previous := (ledger.attempts.find? (·.1 == key)).map (·.2)
  let next ← if issue.write.stage != .literal then pure ledger else
    match previous with
    | some anchor => do
      unless receipt.anchor == anchor do throw "notification continuation changed the original write anchor"
      pure ledger
    | none => do
      unless issue.write.offset == 0 do throw "notification suffix lacks its inherited write anchor"
      pure { ledger with attempts := ledger.attempts ++ [(key, receipt.anchor)] }
  return next

private def checkIssues (turn : Turn) (ledger : Ledger) : List Issue → List Receipt → Except String Ledger
  | [], [] => .ok ledger
  | issue :: issues, receipt :: receipts => do
    let next ← checkIssue ledger turn issue receipt
    checkIssues turn next issues receipts
  | _, _ => .error "notification write receipts differ in number from issued requests"

inductive ValidatedIssues (turn : Turn) : List Issue → List Receipt → Prop where
  | nil : ValidatedIssues turn [] []
  | cons {issue receipt issues receipts consumed} (accepted : validateIssue turn issue receipt = .ok consumed)
      (later : ValidatedIssues turn issues receipts) : ValidatedIssues turn (issue :: issues) (receipt :: receipts)

private theorem checkIssues_validated {turn : Turn} {ledger checked : Ledger} {issues : List Issue}
    {receipts : List Receipt} (accepted : checkIssues turn ledger issues receipts = .ok checked) :
    ValidatedIssues turn issues receipts := by
  induction issues generalizing ledger receipts with
  | nil =>
    cases receipts with
    | nil => exact .nil
    | cons receipt receipts => cases accepted
  | cons issue issues later =>
    cases receipts with
    | nil => cases accepted
    | cons receipt receipts =>
      cases result : checkIssue ledger turn issue receipt with
      | error reason => simp [checkIssues, result, Bind.bind, Except.bind] at accepted
      | ok next =>
        have remaining : checkIssues turn next issues receipts = .ok checked := by
          simpa only [checkIssues, result, Bind.bind, Except.bind] using accepted
        cases validated : validateIssue turn issue receipt with
        | error reason => simp [checkIssue, validated, Bind.bind, Except.bind] at result
        | ok consumed => exact .cons validated (later remaining)

structure CheckedTurn where
  state : State
  effects : List Effect
  ledger : Ledger

def checkTurn (ledger : Ledger) (before : State) (turn : Turn) (receipts : List Receipt) : Except String CheckedTurn := do
  let (state, effects) ← Runner.evaluate before turn
  let issues := issued before turn
  unless issues.map Issue.effect == effects.filter notificationEffect do throw "notification issuance checkpoints differ from actual effects"
  let ledger ← checkIssues turn ledger issues receipts
  return ⟨state, effects, ledger⟩

theorem checkTurn_validated {ledger : Ledger} {before : State} {turn : Turn} {receipts : List Receipt} {checked : CheckedTurn}
    (accepted : checkTurn ledger before turn receipts = .ok checked) :
    Runner.step before turn checked.effects checked.state ∧
      (issued before turn).map Issue.effect = checked.effects.filter notificationEffect ∧
      ValidatedIssues turn (issued before turn) receipts := by
  unfold checkTurn at accepted
  cases observed : Runner.evaluate before turn with
  | error cause => simp [observed, Bind.bind, Except.bind] at accepted
  | ok pair =>
    obtain ⟨state, effects⟩ := pair
    simp only [observed, Bind.bind, Except.bind] at accepted
    split at accepted
    · split at accepted
      · contradiction
      · cases accepted
        exact ⟨observed, beq_iff_eq.mp (by assumption), checkIssues_validated (by assumption)⟩
    · contradiction

theorem checkTurn_step {ledger : Ledger} {before : State} {turn : Turn} {receipts : List Receipt} {checked : CheckedTurn}
    (accepted : checkTurn ledger before turn receipts = .ok checked) : Runner.step before turn checked.effects checked.state :=
  (checkTurn_validated accepted).1

def replay (start : State) (ledger : Ledger) : List (Turn × List Receipt) → Except String CheckedTurn
  | [] => .ok ⟨start, [], ledger⟩
  | (turn, receipts) :: rest => do
    let step ← checkTurn ledger start turn receipts
    let tail ← replay step.state step.ledger rest
    return { tail with effects := step.effects ++ tail.effects }

theorem replay_trace {start : State} {ledger : Ledger} {turns : List (Turn × List Receipt)} {checked : CheckedTurn}
    (accepted : replay start ledger turns = .ok checked) :
    Runner.Trace start (turns.map Prod.fst) checked.effects checked.state := by
  induction turns generalizing start ledger checked with
  | nil =>
    simp only [replay] at accepted
    cases accepted
    rfl
  | cons head rest ih =>
    obtain ⟨turn, receipts⟩ := head
    cases observed : checkTurn ledger start turn receipts with
    | error cause => simp [replay, observed, Bind.bind, Except.bind] at accepted
    | ok step =>
      cases continuation : replay step.state step.ledger rest with
      | error cause => simp [replay, observed, continuation, Bind.bind, Except.bind] at accepted
      | ok tail =>
        simp only [replay, observed, continuation, Bind.bind, Except.bind, Pure.pure, Except.pure] at accepted
        cases accepted
        have first := checkTurn_step observed
        have later := ih continuation
        unfold Runner.step at first
        unfold Runner.Trace at later ⊢
        simp only [List.map_cons, Runner.run, first, later, Bind.bind, Except.bind, Pure.pure, Except.pure]

attribute [spec_entry] Registration AttemptKey Ledger Ledger.openFor CheckedTurn literalIssue issued validateIssue
  ValidatedIssues checkTurn checkTurn_validated checkTurn_step replay replay_trace

end Runner.WriteBoundary
