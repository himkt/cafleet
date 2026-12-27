import Spec.Runner

namespace Runner.Planning

structure State where
  runner : Runner.State

def start (state : Runner.State) : State := ⟨state⟩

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

private def propose (planning : State) (turn : Turn) : Proposal := Id.run do
  let before := planning.runner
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
  let candidate := planNotification state.scenario.owner.database row turn.headAssociation
    (fun literal => (prepared.editor.notificationInsertion literal).isSome)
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

@[spec_entry] def evaluate (state : State) (turn : Runner.Turn) : Except String (State × StepView) := do
  let proposal := propose state turn
  let result ← Runner.evaluate state.runner turn
  let decision ← confirm proposal turn result
  return (start result.1, { proposal.view with decision, effects := result.2 })

theorem evaluate_runner {state next : State} {turn : Runner.Turn} {step : StepView}
    (observed : evaluate state turn = .ok (next, step)) :
    Runner.evaluate state.runner turn = .ok (next.runner, step.effects) := by
  simp only [evaluate, Bind.bind, Except.bind, Pure.pure, Except.pure] at observed
  split at observed
  · contradiction
  · rename_i result executed
    split at observed
    · contradiction
    · cases observed
      exact executed

@[spec_entry] def run (state : State) : List Runner.Turn → Except String (State × List Effect × List StepView)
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

def runWithTrace (state : State) :
    List (Runner.Turn × α) → Except String ((State × List Effect × List StepView) × List (Execution × α))
  | [] => .ok ((state, [], []), [])
  | (turn, evidence) :: rest => do
    let (next, step) ← evaluate state turn
    let ((last, effects, steps), trace) ← runWithTrace next rest
    let execution := ⟨state.runner, turn, next.runner, step.effects⟩
    return ((last, step.effects ++ effects, step :: steps), (execution, evidence) :: trace)

theorem runWithTrace_plan (state : State) (turns : List (Runner.Turn × α)) :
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

@[spec_entry] def replayFrom (initial : State) (turns : List Runner.Turn) :
    Except String (Runner.Observation × List StepView) := do
  let (last, effects, steps) ← run initial turns
  return (⟨effects, last.runner.visible, last.runner.status⟩, steps)

@[spec_entry] def replay (initial : Runner.State) (turns : List Runner.Turn) :
    Except String (Runner.Observation × List StepView) :=
  replayFrom (start initial) turns

@[spec_entry] def TraceFrom (initial : State) (turns : List Runner.Turn)
    (actual : Runner.Observation) (steps : List StepView) : Prop :=
  replayFrom initial turns = .ok (actual, steps)

@[spec_entry] def Trace (initial : Runner.State) (turns : List Runner.Turn)
    (actual : Runner.Observation) (steps : List StepView) : Prop :=
  TraceFrom (start initial) turns actual steps

@[spec_entry] def Reachable (state : State) : Prop :=
  ∃ scenario initial history effects steps,
    Runner.create scenario = .ok initial ∧ run (start initial) history = .ok (state, effects, steps)

@[spec_entry] def checkStrict (invocation : Runner.Scenario) (initial : State)
    (turns : List Runner.Turn) (observed : Runner.Observation) : Except String Unit :=
  let opening := turns.head?.bind (·.reopen)
  if initial.runner.scenario ≠ invocation && opening ≠ some invocation then
    .error "runner invocation does not match its inherited state"
  else match replayFrom initial turns with
    | .error cause => .error cause
    | .ok (actual, _) =>
      if observed.effects ≠ actual.effects then .error "runner effects differ from the required requests and effects"
      else if observed.visible ≠ actual.visible then .error "runner visible state differs"
      else if observed.status ≠ actual.status then .error "runner completion differs"
      else .ok ()

@[spec_entry] theorem run_runner {initial final : State} {turns : List Runner.Turn}
    {effects : List Effect} {steps : List StepView}
    (observed : run initial turns = .ok (final, effects, steps)) :
    Runner.Trace initial.runner turns effects final.runner := by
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
        change Runner.run next.runner rest = .ok (final.runner, emitted) at later
        simp only [Runner.Trace, Runner.run, first, later, Bind.bind, Except.bind, Pure.pure, Except.pure]

@[spec_entry] theorem TraceFrom.runner_trace {initial : State} {turns : List Runner.Turn}
    {actual : Runner.Observation} {steps : List StepView} (observed : TraceFrom initial turns actual steps) :
    ∃ final, Runner.Trace initial.runner turns actual.effects final ∧
      final.visible = actual.visible ∧ final.status = actual.status := by
  cases executed : run initial turns with
  | error cause => simp [TraceFrom, replayFrom, executed, Functor.map, Except.map] at observed
  | ok value =>
    obtain ⟨final, effects, trail⟩ := value
    simp only [TraceFrom, replayFrom, executed, Bind.bind, Except.bind, Pure.pure, Except.pure] at observed
    cases observed
    exact ⟨final.runner, run_runner executed, rfl, rfl⟩

@[spec_entry] theorem Trace.runner_trace {initial : Runner.State} {turns : List Runner.Turn}
    {actual : Runner.Observation} {steps : List StepView} (observed : Trace initial turns actual steps) :
    ∃ final, Runner.Trace initial turns actual.effects final ∧
      final.visible = actual.visible ∧ final.status = actual.status :=
  TraceFrom.runner_trace observed

@[spec_entry] theorem Reachable.runner {state : State} (reachable : Reachable state) :
    ∃ history effects, Runner.Reachable history effects state.runner := by
  obtain ⟨_, _, history, effects, _, created, replayed⟩ := reachable
  have trace := run_runner replayed
  exact ⟨[] ++ history, [] ++ effects, (Runner.Reachable.initial created).extend_trace trace⟩

@[spec_entry] theorem checkStrict_traceFrom {invocation : Runner.Scenario} {initial : State}
    {turns : List Runner.Turn} {actual : Runner.Observation}
    (verified : checkStrict invocation initial turns actual = .ok ()) :
    ∃ steps, TraceFrom initial turns actual steps := by
  let opening := turns.head?.bind (·.reopen)
  by_cases wrong : initial.runner.scenario ≠ invocation ∧ opening ≠ some invocation
  · simp [checkStrict, opening, wrong] at verified
  · cases replayed : replayFrom initial turns with
    | error cause => simp [checkStrict, opening, wrong, replayed] at verified
    | ok value =>
      obtain ⟨seen, steps⟩ := value
      have sameEffects : actual.effects = seen.effects := by
        by_cases different : actual.effects ≠ seen.effects
        · simp [checkStrict, opening, wrong, replayed, different] at verified
        · exact Classical.not_not.mp different
      have sameVisible : actual.visible = seen.visible := by
        by_cases different : actual.visible ≠ seen.visible
        · simp [checkStrict, opening, wrong, replayed, sameEffects, different] at verified
        · exact Classical.not_not.mp different
      have sameStatus : actual.status = seen.status := by
        by_cases different : actual.status ≠ seen.status
        · simp [checkStrict, opening, wrong, replayed, sameEffects, sameVisible, different] at verified
        · exact Classical.not_not.mp different
      cases actual
      cases seen
      cases sameEffects
      cases sameVisible
      cases sameStatus
      exact ⟨steps, replayed⟩

@[spec_entry] theorem Trace.runner_check {invocation : Runner.Scenario} {initial : Runner.State}
    {turns : List Runner.Turn} {actual : Runner.Observation} {steps : List StepView}
    (same : initial.scenario = invocation) (observed : Trace initial turns actual steps) :
    Runner.check invocation initial turns actual = .ok () := by
  obtain ⟨final, traced, visible, status⟩ := observed.runner_trace
  simp only [Runner.Trace] at traced
  simp [Runner.check, same, traced, visible, status, Bind.bind, Except.bind, Pure.pure, Except.pure]

end Runner.Planning

attribute [guide_entry] Runner.Planning.run Runner.Planning.run_runner Runner.Planning.Reachable
  Runner.Planning.checkStrict Runner.Planning.evaluate Runner.Planning.Trace
