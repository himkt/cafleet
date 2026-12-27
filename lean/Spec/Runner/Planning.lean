import Spec.Runner

namespace Runner.Planning

inductive Decision where
  | bypass | held | admitted
  deriving DecidableEq, Repr

structure StepView where
  decision : Decision
  candidate : Option NotificationPlan := none
  effects : List Effect := []
  deriving DecidableEq, Repr

private def head (state : Runner.State) : Option Storage.MessageRow := do
  let id ← Messaging.select state.scenario.recipient state.queued
  state.queued.find? fun row => row.id == id && row.recipient == state.scenario.recipient

private structure Proposal where
  view : StepView := { decision := .bypass }
  admission : Option (Runner.State × Editor.Inspection × Storage.MessageRow) := none

private def propose (before : Runner.State) (turn : Turn) : Proposal := Id.run do
  if turn.shutdown || (accountingRequest before turn (entryDue before turn)).isSome then return {}
  let transported := prepareTransport before turn
  if transported.1.processLost then return {}
  let prepared := prepareInbox transported.1 turn
  let state := prepared.state
  if state.transportStopped || state.processLost || state.pending.isSome || state.status != .running ||
      !turn.service || state.closing.isSome || state.fenced || turn.receiptControl.isSome ||
      ordinaryBlocksPreview state then return {}
  let (entered, _, consumesTurn) := serviceEnter state turn prepared.due prepared.editor
  if consumesTurn then return {}
  let notificationOwns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
  let state := (serviceOrdinary entered turn prepared.editor notificationOwns).1
  if state.processLost || ordinaryBlocksPreview state ||
      state.notification.isSome || state.occupied.isSome || state.frozen.isSome ||
      state.ordinaryBarrier.isSome || Runner.ordinaryOwns state || !state.owns turn || !state.directorBound then
    return {}
  if state.scenario.role == .director && state.scenario.backend == .codex &&
      !prepared.editor.frame.bracketedPaste then return {}
  let some row := head state | return {}
  if !prepared.editor.emptyChat || !(prepared.due.regular || prepared.released) then return {}
  let admission := some (state, prepared.editor, row)
  if !requestDrainReady state turn then
    return { view := { decision := .held }, admission }
  let candidate := freshNotificationPlan state.scenario.owner.database row turn prepared.editor
  return { view := { decision := .held, candidate }, admission }

private def confirm (proposal : Proposal) (turn : Turn)
    (result : Runner.State × List Effect) : Except String Decision := do
  let (state, effects) := result
  let some (before, editor, row) := proposal.admission |
    return proposal.view.decision
  let hasReservation := effects.any fun
    | .request _ (.reserve ..) => true
    | _ => false
  let writes := effects.filterMap fun
    | .request id (.ptyWrite write) => match write.target, write.stage with
      | .message _, .literal => some (id, write)
      | _, _ => none
    | _ => none
  let some candidate := proposal.view.candidate | do
    unless !hasReservation && writes.isEmpty do throw "runner admitted a head before its plan was ready"
    return proposal.view.decision
  let some insertion := editor.notificationInsertion candidate.literal |
    throw "validated notification no longer fits the editor"
  let reservation : Queue.Reservation := ⟨row.recipient, row.id, turn.previewReservationStamp⟩
  let expectedReserve := .request before.nextId (.reserve before.scenario.owner reservation)
  unless !hasReservation || effects.contains expectedReserve do
    throw "runner reservation differs from the validated plan"
  let target : MessageTarget := ⟨⟨before.scenario.owner.database, row.recipient⟩, row.id⟩
  let frame := Literal.pin (snapshot before) (before.scenario.backend == .codex) insertion
  let requestId : RequestId := ⟨before.requestChannel, before.occurrence + 1⟩
  let write : WriteRequest := ⟨.message target, .literal, requestId.occurrence, 0, frame.bytes⟩
  unless writes.isEmpty || (hasReservation && writes == [(requestId, write)]) do
    throw "runner literal differs from the validated plan"
  if let some frozen := state.frozen then
    unless frozen.plan == candidate do throw "runner froze a different notification plan"
  return if writes.isEmpty then .held else .admitted

@[spec_entry] def evaluate (state : Runner.State) (turn : Runner.Turn) :
    Except String (Runner.State × StepView) := do
  let proposal := propose state turn
  let result ← Runner.evaluate state turn
  let decision ← confirm proposal turn result
  return (result.1, { proposal.view with decision, effects := result.2 })

theorem evaluate_runner {state next : Runner.State} {turn : Runner.Turn} {step : StepView}
    (observed : evaluate state turn = .ok (next, step)) :
    Runner.evaluate state turn = .ok (next, step.effects) := by
  simp only [evaluate, Bind.bind, Except.bind, Pure.pure, Except.pure] at observed
  split at observed
  · contradiction
  · rename_i result executed
    split at observed
    · contradiction
    · cases observed
      exact executed

@[spec_entry] def run (state : Runner.State) :
    List Runner.Turn → Except String (Runner.State × List Effect × List StepView)
  | [] => .ok (state, [], [])
  | turn :: rest => do
    let (next, step) ← evaluate state turn
    let (last, effects, steps) ← run next rest
    return (last, step.effects ++ effects, step :: steps)

structure Execution where
  before : Runner.State
  turn : Runner.Turn
  after : Runner.State
  effects : List Effect

def runWithTrace (state : Runner.State) :
    List (Runner.Turn × α) → Except String ((Runner.State × List Effect × List StepView) × List (Execution × α))
  | [] => .ok ((state, [], []), [])
  | (turn, evidence) :: rest => do
    let (next, step) ← evaluate state turn
    let ((last, effects, steps), trace) ← runWithTrace next rest
    let execution := ⟨state, turn, next, step.effects⟩
    return ((last, step.effects ++ effects, step :: steps), (execution, evidence) :: trace)

theorem runWithTrace_plan (state : Runner.State) (turns : List (Runner.Turn × α)) :
    (runWithTrace state turns).map Prod.fst = run state (turns.map Prod.fst) := by
  induction turns generalizing state with
  | nil => rfl
  | cons head tail ih =>
    obtain ⟨turn, evidence⟩ := head
    cases evaluated : evaluate state turn with
    | error cause => simp [runWithTrace, run, evaluated, Bind.bind, Except.bind, Except.map]
    | ok step =>
      obtain ⟨after, view⟩ := step
      simp only [runWithTrace, run, List.map_cons, evaluated, Bind.bind, Except.bind]
      rw [← ih after]
      cases runWithTrace after tail with
      | error cause => rfl
      | ok more =>
        obtain ⟨⟨final, effects, steps⟩, trace⟩ := more
        rfl

@[spec_entry] def replay (initial : Runner.State) (turns : List Runner.Turn) :
    Except String (Runner.Observation × List StepView) := do
  let (last, effects, steps) ← run initial turns
  return (⟨effects, last.visible, last.status⟩, steps)

@[spec_entry] def Trace (initial : Runner.State) (turns : List Runner.Turn)
    (actual : Runner.Observation) (steps : List StepView) : Prop :=
  replay initial turns = .ok (actual, steps)

@[spec_entry] def Reachable (state : Runner.State) : Prop :=
  ∃ scenario initial history effects steps,
    Runner.create scenario = .ok initial ∧ run initial history = .ok (state, effects, steps)

@[spec_entry] theorem run_runner {initial final : Runner.State} {turns : List Runner.Turn}
    {effects : List Effect} {steps : List StepView}
    (observed : run initial turns = .ok (final, effects, steps)) :
    Runner.Trace initial turns effects final := by
  induction turns generalizing initial final effects steps with
  | nil =>
    simp only [run] at observed
    cases observed
    rfl
  | cons turn rest ih =>
    cases executed : evaluate initial turn with
    | error cause => simp [run, executed, Bind.bind, Except.bind] at observed
    | ok pair =>
      obtain ⟨next, step⟩ := pair
      cases remaining : run next rest with
      | error cause => simp [run, executed, remaining, Bind.bind, Except.bind] at observed
      | ok value =>
        obtain ⟨last, emitted, trail⟩ := value
        simp only [run, executed, remaining, Bind.bind, Except.bind, Pure.pure, Except.pure] at observed
        cases observed
        have first := evaluate_runner executed
        have later := ih remaining
        change Runner.run next rest = .ok (final, emitted) at later
        simp only [Runner.Trace, Runner.run, first, later, Bind.bind, Except.bind, Pure.pure, Except.pure]

@[spec_entry] theorem Trace.runner_trace {initial : Runner.State} {turns : List Runner.Turn}
    {actual : Runner.Observation} {steps : List StepView} (observed : Trace initial turns actual steps) :
    ∃ final, Runner.Trace initial turns actual.effects final ∧
      final.visible = actual.visible ∧ final.status = actual.status := by
  cases executed : run initial turns with
  | error cause => simp [Trace, replay, executed, Functor.map, Except.map] at observed
  | ok value =>
    obtain ⟨final, effects, trail⟩ := value
    simp only [Trace, replay, executed, Bind.bind, Except.bind, Pure.pure, Except.pure] at observed
    cases observed
    exact ⟨final, run_runner executed, rfl, rfl⟩

@[spec_entry] theorem Reachable.runner {state : Runner.State} (reachable : Reachable state) :
    ∃ history effects, Runner.Reachable history effects state := by
  obtain ⟨_, _, history, effects, _, created, replayed⟩ := reachable
  have trace := run_runner replayed
  exact ⟨[] ++ history, [] ++ effects, (Runner.Reachable.initial created).extend_trace trace⟩

@[spec_entry] theorem Trace.runner_check {invocation : Runner.Scenario} {initial : Runner.State}
    {turns : List Runner.Turn} {actual : Runner.Observation} {steps : List StepView}
    (same : initial.scenario = invocation) (observed : Trace initial turns actual steps) :
    Runner.check invocation initial turns actual = .ok () := by
  obtain ⟨final, traced, visible, status⟩ := observed.runner_trace
  simp only [Runner.Trace] at traced
  simp [Runner.check, same, traced, visible, status, Bind.bind, Except.bind, Pure.pure, Except.pure]

end Runner.Planning

attribute [guide_entry] Runner.Planning.run Runner.Planning.run_runner Runner.Planning.Reachable
  Runner.Planning.evaluate Runner.Planning.Trace
