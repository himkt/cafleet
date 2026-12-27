import Spec.Runner

namespace Runner.Planning

def foldBudget : Nat := 16 * 1024
def fitBudget : Nat := 1024
def scalarLimit : Nat := 512

structure Anchor where
  scenario : Scenario
  message : Int
  sender : Int
  createdAt : String
  editor : Detector.Editor
  painted : Array Terminal.Row
  rows : Nat
  columns : Nat
  cursor : Nat × Nat
  alternate : Bool
  bracketed : Bool
  cursorVisible : Bool
  footer : Option Nat
  editorGeneration : Nat
  keyboard : Nat
  pointer : Nat
  submit : Nat
  resize : Nat
  deriving BEq

structure Progress where
  anchor : Anchor
  text : String
  trailing : String.Pos.Raw
  trailingLocated : Bool := false
  foldedAt : String.Pos.Raw := ⟨0⟩
  folded : String := ""
  foldedScalars : Nat := 0
  checkedBody : Bool := false
  width : Nat := 1
  start : String.Pos.Raw := ⟨0⟩
  candidateEnd : Option String.Pos.Raw := none
  parts : Array String := #[]
  validated : Nat := 0
  ready : Option NotificationPlan := none

structure State where
  runner : Runner.State
  tentative : Option Progress := none

def start (state : Runner.State) : State := ⟨state, none⟩

inductive Decision where
  | bypass | yielded | held | admitted
  deriving DecidableEq, Repr

structure Work where
  trailingBytes : Nat := 0
  foldedBytes : Nat := 0
  checkedBody : Bool := false
  fitChecks : Nat := 0
  fitCutoff : Bool := false
  deriving DecidableEq, Repr

structure StepView where
  decision : Decision
  work : Work := {}
  resumed : Bool := false
  candidate : Option NotificationPlan := none
  effects : List Effect := []
  deriving DecidableEq, Repr

private def whitespace (c : Char) : Bool :=
  let n := c.toNat
  (9 ≤ n && n ≤ 13) || n == 32 || n == 133 || n == 160 || n == 5760 ||
    (8192 ≤ n && n ≤ 8202) || [8232, 8233, 8239, 8287, 12288].contains n

private def locateTrailing (progress : Progress) : Progress × Nat := Id.run do
  if progress.trailingLocated then return (progress, 0)
  let mut boundary := progress.trailing
  let mut examined := 0
  for _ in [0:foldBudget] do
    if boundary.byteIdx == 0 then
      return ({ progress with trailing := boundary, trailingLocated := true }, examined)
    let previous := boundary.prev progress.text
    if !whitespace (previous.get progress.text) then
      return ({ progress with trailing := boundary, trailingLocated := true }, examined)
    examined := examined + (boundary.byteIdx - previous.byteIdx)
    boundary := previous
    if examined ≥ foldBudget then break
  return ({ progress with trailing := boundary }, examined)

private def foldBatch (progress : Progress) : Progress × Nat := Id.run do
  let mut cursor := progress.foldedAt
  let mut folded := progress.folded
  let mut scalars := progress.foldedScalars
  for _ in [0:foldBudget] do
    if cursor.byteIdx == progress.text.utf8ByteSize then break
    let next := cursor.next progress.text
    let after := if cursor.get progress.text == '\r' && next.get? progress.text == some '\n' then
        next.next progress.text else next
    let token := cursor.extract progress.text after
    let rendered := if cursor.byteIdx ≥ progress.trailing.byteIdx then foldNotification token
      else ((foldNotification (token ++ "x")).dropEnd 1).toString
    folded := folded ++ rendered
    scalars := scalars + rendered.length
    cursor := after
    if cursor.byteIdx - progress.foldedAt.byteIdx ≥ foldBudget then break
  return ({ progress with foldedAt := cursor, folded, foldedScalars := scalars },
    cursor.byteIdx - progress.foldedAt.byteIdx)

private def envelope (progress : Progress) : String :=
  notificationEnvelope progress.anchor.message progress.anchor.sender

private def partText (progress : Progress) (index : Nat) (text total : String) : String :=
  s!"{envelope progress} | part: {text} [{index}/{total}]"

private def fit (editor : Editor.Inspection) (first : Bool) (text : String) : Bool :=
  if first then (editor.notificationInsertion text).isSome else editor.projectedInsertion text

private def capEnd (text : String) (start : String.Pos.Raw) (limit : Nat) : String.Pos.Raw := Id.run do
  let mut cursor := start
  for _ in [0:limit] do
    if cursor.byteIdx == text.utf8ByteSize then break
    cursor := cursor.next text
  return cursor

private inductive Result where
  | pending (progress : Progress)
  | held
  | ready (progress : Progress) (candidate : NotificationPlan)

private def savePlan (progress : Progress) : Result :=
  let plan : NotificationPlan := ⟨envelope progress, progress.parts.toList⟩
  .ready { progress with ready := some plan } plan

private def fitBatch (editor : Editor.Inspection) (initial : Progress)
    (initialWork : Work) (clock : Option PlanningClock) : Result × Work := Id.run do
  let mut progress := initial
  let mut work := initialWork
  let samples := clock.map fun clock => (clock.deadline, clock.fitSamples.toArray)
  if !progress.checkedBody then
    progress := { progress with checkedBody := true }
    if progress.foldedScalars ≤ scalarLimit then
      work := { work with checkedBody := true }
      if fit editor true (envelope progress ++ " | body: " ++ progress.folded) then
        return (savePlan { progress with parts := #[progress.folded] }, work)
  for _ in [0:fitBudget] do
    if let some (deadline, times) := samples then
      if !(times[work.fitChecks]?.any (· < deadline)) then
        return (.pending progress, { work with fitCutoff := true })
    work := { work with fitChecks := work.fitChecks + 1 }
    if progress.start.byteIdx == progress.folded.utf8ByteSize then
      if progress.parts.size < 2 then return (.held, work)
      if progress.validated == progress.parts.size then return (savePlan progress, work)
      let some part := progress.parts[progress.validated]? | return (.held, work)
      if !fit editor (progress.validated == 0)
          (partText progress (progress.validated + 1) part (toString progress.parts.size)) then
        return (.held, work)
      progress := { progress with validated := progress.validated + 1 }
    else
      let index := progress.parts.size + 1
      let digits := (toString index).length
      if digits > progress.width then
        progress := { progress with
          width := progress.width + 1
          start := ⟨0⟩
          parts := #[]
          candidateEnd := none
          validated := 0 }
      else
        let overhead := (envelope progress).length + " | part: ".length + 4 + digits + progress.width
        let last := match progress.candidateEnd with
          | some cached => cached
          | none => capEnd progress.folded progress.start (scalarLimit - overhead)
        if last.byteIdx == progress.start.byteIdx then return (.held, work)
        let part := progress.start.extract progress.folded last
        let denominator := String.ofList (List.replicate progress.width '9')
        if fit editor (index == 1) (partText progress index part denominator) then
          progress := { progress with
            parts := progress.parts.push part
            start := last
            candidateEnd := none }
        else
          progress := { progress with candidateEnd := some (last.prev progress.folded) }
  return (.pending progress, work)

private def advance (editor : Editor.Inspection) (progress : Progress)
    (clock : Option PlanningClock) : Result × Work :=
  match progress.ready with
  | some plan => (.ready progress plan, {})
  | none =>
    let (located, trailingBytes) := locateTrailing progress
    if !located.trailingLocated then (.pending located, { trailingBytes })
    else
      let (folded, foldedBytes) := foldBatch located
      let work : Work := { trailingBytes, foldedBytes }
      if folded.foldedAt.byteIdx != folded.text.utf8ByteSize then (.pending folded, work)
      else fitBatch editor folded work clock

private def head (state : Runner.State) : Option Storage.MessageRow := do
  let id ← Messaging.select state.scenario.recipient state.queued
  state.queued.find? fun row => row.id == id && row.recipient == state.scenario.recipient

private def capture (state : Runner.State) (row : Storage.MessageRow)
    (inspection : Editor.Inspection) : Option Anchor := do
  let editor ← inspection.editor
  let _ ← inspection.notificationInsertion "x"
  let frame := inspection.frame
  let footer := if inspection.backend == .claude && inspection.role == .member then
      (List.range frame.rows).reverse.find? fun index =>
        index > editor.bottom && !(inspection.screen.at index).trimAscii.toString.isEmpty
    else none
  return {
    scenario := state.scenario
    message := row.id
    sender := row.sender
    createdAt := row.createdAt
    editor
    painted := frame.grid.extract editor.top editor.bottom
    rows := frame.rows
    columns := frame.cols
    cursor := frame.cursor
    alternate := frame.alternateScreen
    bracketed := frame.bracketedPaste
    cursorVisible := frame.cursorVisible
    footer
    editorGeneration := state.outer.editorGeneration
    keyboard := state.outer.humanGeneration
    pointer := state.outer.pointerGeneration
    submit := state.outer.submitGeneration
    resize := state.resizeSeq }

private structure Proposal where
  tentative : Option Progress := none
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
  let some anchor := capture state row prepared.editor | return {}
  let admission := some (state, prepared.editor, row)
  let some body := notificationBody state.scenario.owner.database row turn.headAssociation
    | return { view := { decision := .held }, admission }
  let retained := match body with
    | .ordinary text => planning.tentative.filter (fun progress => progress.anchor == anchor && progress.text == text)
    | .eventReference _ => none
  if !(prepared.due.regular || prepared.released) then return { tentative := retained }
  if !requestDrainReady state turn then
    return { tentative := retained, view := { decision := .held }, admission }
  match body with
  | .eventReference text =>
    let candidate := singleNotificationPlan (notificationEnvelope row.id row.sender) text
      (fit prepared.editor true)
    return { view := { decision := .held, candidate, work := { checkedBody := true } }, admission }
  | .ordinary text =>
    let progress := retained.getD { anchor, text, trailing := ⟨text.utf8ByteSize⟩ }
    let (outcome, work) := advance prepared.editor progress turn.planningClock
    let resumed := retained.isSome
    match outcome with
    | .pending progress => return ⟨some progress, { decision := .yielded, work, resumed }, admission⟩
    | .held => return ⟨none, { decision := .held, work, resumed }, admission⟩
    | .ready progress candidate =>
      return ⟨some progress, { decision := .held, work, resumed, candidate := some candidate }, admission⟩

private def confirm (proposal : Proposal) (turn : Turn)
    (result : Runner.State × List Effect) : Except String (Option Progress × Decision) := do
  let (state, effects) := result
  let some (before, editor, row) := proposal.admission |
    return (proposal.tentative, proposal.view.decision)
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
    return (proposal.tentative, proposal.view.decision)
  let some insertion := (candidate.literal 0).bind editor.notificationInsertion |
    throw "validated plan lost its first-part fit"
  let reservation : Queue.Reservation := ⟨row.recipient, row.id, candidate.parts.length, 0, turn.previewReservationStamp⟩
  let expectedReserve := .request before.nextId (.reserve before.scenario.owner reservation)
  unless !hasReservation || effects.contains expectedReserve do
    throw "runner reservation differs from the validated plan"
  let target : MessagePart := ⟨⟨before.scenario.owner.database, row.recipient⟩, row.id, 1⟩
  let frame := Literal.pin (snapshot before) (before.scenario.backend == .codex) insertion
  let requestId : RequestId := ⟨before.requestChannel, before.occurrence + 1⟩
  let write : WriteRequest := ⟨.message target, .literal, requestId.occurrence, 0, frame.bytes⟩
  unless writes.isEmpty || (hasReservation && writes == [(requestId, write)]) do
    throw "runner literal differs from the validated plan"
  if let some frozen := state.frozen then
    unless frozen.plan == candidate do throw "runner froze a different notification plan"
  let retained := if state.frozen.isSome || !writes.isEmpty || state.fenced || state.status != .running then none
    else proposal.tentative
  return (retained, if writes.isEmpty then .held else .admitted)

private def orderedClockSamples (previous : Nat) : List Nat → Bool
  | [] => true
  | next :: rest => previous ≤ next && orderedClockSamples next rest

private def validClock (turn : Turn) (work : Work) : Bool :=
  let samples := work.fitChecks + (if work.fitCutoff then 1 else 0)
  match turn.planningClock with
  | none => samples == 0
  | some clock => clock.fitSamples.length == samples && orderedClockSamples turn.now clock.fitSamples

@[spec_entry] def evaluate (state : State) (turn : Runner.Turn) : Except String (State × StepView) := do
  let proposal := propose state turn
  let clockValid := validClock turn proposal.view.work
  unless clockValid && turn.planningPending == (proposal.view.decision == .yielded) do
    throw (if clockValid then "planning yield differs from the bounded planner"
      else "planning clock samples differ from the observed fit iterations")
  let result ← Runner.evaluate state.runner turn
  let (progress, decision) ← confirm proposal turn result
  return (⟨result.1, progress⟩, { proposal.view with decision, effects := result.2 })

theorem evaluate_runner {state next : State} {turn : Runner.Turn} {step : StepView}
    (observed : evaluate state turn = .ok (next, step)) :
    Runner.evaluate state.runner turn = .ok (next.runner, step.effects) := by
  simp only [evaluate, Bind.bind, Except.bind, Pure.pure, Except.pure] at observed
  split at observed
  · split at observed
    · contradiction
    · rename_i result executed
      split at observed
      · contradiction
      · rename_i value confirmed
        cases value
        cases observed
        exact executed
  · contradiction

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
