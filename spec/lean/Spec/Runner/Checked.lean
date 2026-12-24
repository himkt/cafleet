import Spec.Runner.Planning
import Spec.Runner.WriteBoundary.Runner

namespace Runner.Checked

abbrev Turn := Runner.Turn × List WriteBoundary.Receipt

structure State where
  planning : Planning.State
  ledger : WriteBoundary.Ledger

def start (state : Runner.State) (registrations : List WriteBoundary.Registration) : State :=
  ⟨Planning.start state, { registrations }⟩

def run (initial : State) (turns : List Turn) :
    Except String (State × List Effect × List Planning.StepView) := do
  let (planned, effects, steps) ← Planning.run initial.planning (turns.map Prod.fst)
  let writes ← WriteBoundary.replay initial.planning.runner initial.ledger turns
  return (⟨planned, writes.ledger⟩, effects, steps)

theorem run_checked {initial final : State} {turns : List Turn}
    {effects : List Effect} {steps : List Planning.StepView}
    (checked : run initial turns = .ok (final, effects, steps)) :
    Planning.run initial.planning (turns.map Prod.fst) = .ok (final.planning, effects, steps) ∧
    WriteBoundary.replay initial.planning.runner initial.ledger turns =
      .ok ⟨final.planning.runner, effects, final.ledger⟩ := by
  cases planned : Planning.run initial.planning (turns.map Prod.fst) with
  | error cause => simp [run, planned, Bind.bind, Except.bind] at checked
  | ok result =>
    obtain ⟨endPlan, emitted, views⟩ := result
    cases written : WriteBoundary.replay initial.planning.runner initial.ledger turns with
    | error cause => simp [run, planned, written, Bind.bind, Except.bind] at checked
    | ok receipt =>
      obtain ⟨endState, requests, ledger⟩ := receipt
      simp only [run, planned, written, Bind.bind, Except.bind, Pure.pure, Except.pure] at checked
      cases checked
      have left := Planning.run_runner planned
      have right := WriteBoundary.replay_trace written
      unfold Runner.Trace at left right
      cases Except.ok.inj (left.symm.trans right)
      exact ⟨rfl, rfl⟩

inductive Reachable : State → Prop where
  | initial (created : Runner.create scenario = .ok state) (registrations : List WriteBoundary.Registration) :
      Reachable (start state registrations)
  | extend (before : Reachable initial)
      (evaluated : run initial turns = .ok (final, effects, steps)) : Reachable final

theorem Reachable.runner {state : State} (reached : Reachable state) :
    ∃ turns effects, Runner.Reachable turns effects state.planning.runner := by
  induction reached with
  | initial created registrations => exact ⟨[], [], .initial created⟩
  | extend _ evaluated ih =>
    obtain ⟨_, _, previous⟩ := ih
    exact ⟨_, _, previous.extend_trace (Planning.run_runner (run_checked evaluated).1)⟩

def replay (invocation : Runner.Scenario) (initial : State) (turns : List Turn) :
    Except String (Observation × List Planning.StepView) := do
  if initial.planning.runner.scenario ≠ invocation && turns.head?.bind (·.1.reopen) ≠ some invocation then
    throw "runner invocation does not match its inherited state"
  let (final, effects, steps) ← run initial turns
  return (⟨effects, final.planning.runner.visible, final.planning.runner.status⟩, steps)

def check (invocation : Runner.Scenario) (initial : State) (turns : List Turn)
    (observed : Observation) : Except String Unit :=
  match replay invocation initial turns with
  | .error cause => .error cause
  | .ok (actual, _) =>
    if actual = observed then .ok () else .error "runner observation differs from checked execution"

def Accepts (invocation : Runner.Scenario) (initial : State) (turns : List Turn)
    (observed : Observation) : Prop :=
  Reachable initial ∧ check invocation initial turns observed = .ok ()

theorem Accepts.history {invocation : Runner.Scenario} {initial : State} {turns : List Turn}
    {observed : Observation} (accepted : Accepts invocation initial turns observed) :
    ∃ final steps, Reachable final ∧ run initial turns = .ok (final, observed.effects, steps) ∧
      observed.visible = final.planning.runner.visible ∧ observed.status = final.planning.runner.status := by
  obtain ⟨prior, checked⟩ := accepted
  simp only [check, replay, Bind.bind, Except.bind, Pure.pure, Except.pure] at checked
  split at checked
  · cases checked
  rename_i actual steps outcome
  have same : actual = observed := by
    split at checked
    · assumption
    · cases checked
  subst observed
  split at outcome
  · cases outcome
  cases result : run initial turns with
  | error cause => simp [result] at outcome
  | ok value =>
    obtain ⟨final, effects, views⟩ := value
    simp only [result] at outcome
    cases outcome
    exact ⟨final, _, prior.extend result, rfl, rfl, rfl⟩

attribute [spec_entry] Turn State start run run_checked Reachable Reachable.runner replay check Accepts Accepts.history

end Runner.Checked
