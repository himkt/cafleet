import Spec.Runner.WriteBoundary.EnterIssue

namespace Runner.WriteBoundary

private def observedIssues (state : State) (effects : List Effect) : List Issue :=
  effects.filterMap fun
    | effect@(.request id (.ptyWrite write)) => do
      guard (notificationEffect effect)
      let (_, _, checkpoint) ← state.notificationCheckpoints.find? fun (candidate, emitted, _) =>
        candidate == id && emitted == write
      let due := { regular := false, occupied := write.stage == .submit }
      return ⟨checkpoint, due, id, write⟩
    | _ => none

def issued (before : State) (turn : Turn) : List Issue :=
  let (state, effects) := service before turn
  observedIssues state effects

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

def checkEvaluated (ledger : Ledger) (turn : Turn) (receipts : List Receipt)
    (state : State) (effects : List Effect) : Except String CheckedTurn := do
  let issues := observedIssues state effects
  unless issues.map Issue.effect == effects.filter notificationEffect do throw "notification issuance checkpoints differ from actual effects"
  let ledger ← checkIssues turn ledger issues receipts
  return ⟨state, effects, ledger⟩

def checkTurn (ledger : Ledger) (before : State) (turn : Turn) (receipts : List Receipt) : Except String CheckedTurn := do
  let (state, effects) ← Runner.evaluate before turn
  checkEvaluated ledger turn receipts state effects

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
    simp only [observed, Bind.bind, Except.bind, checkEvaluated] at accepted
    split at accepted
    · split at accepted
      · contradiction
      · cases accepted
        simp only [issued, Runner.evaluate_service observed]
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

attribute [spec_entry] Registration AttemptKey Ledger Ledger.openFor CheckedTurn issued validateIssue
  ValidatedIssues checkTurn checkTurn_validated checkTurn_step replay replay_trace

end Runner.WriteBoundary

attribute [guide_entry] Runner.WriteBoundary.checkTurn Runner.WriteBoundary.checkTurn_validated
  Runner.WriteBoundary.replay
