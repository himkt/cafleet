import Spec.Runner.Checked

namespace Runner.Multipart

private def owner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "instance", ⟨1, 2⟩⟩, 3, 4, .runner, ⟨5, "start"⟩,
    ⟨1, 6⟩, ⟨1, 7⟩, "runner"⟩

private def scenario : Scenario := ⟨.member, .codex, owner, 2, 1, 5, 40⟩

private def succeeded (result : Except String α) (valid : result.isOk = true) :
    { value : α // result = .ok value } :=
  match result with
  | .ok value => ⟨value, rfl⟩
  | .error _ => Bool.noConfusion valid

private def created : { value : State // create scenario = .ok value } :=
  succeeded (create scenario) (by decide)

private def stamp := "2026-02-03T01:02:01+00:00"

private def row : Storage.MessageRow :=
  { id := 1, sender := 3, recipient := 2, createdAt := "2026-02-03T01:02:00+00:00",
    status := "queued", statusTimestamp := "2026-02-03T01:02:00+00:00",
    text := "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }

private def later : Storage.MessageRow :=
  { row with id := 2, createdAt := stamp, statusTimestamp := stamp, text := "later" }

private def reserved : Queue.Reservation := ⟨2, 1, 2, 0, stamp⟩
private def continued : Queue.Reservation := ⟨2, 1, 2, 1, stamp⟩
private def firstPending : Accounting := ⟨owner, reserved, stamp⟩
private def secondPending : Accounting := ⟨owner, continued, stamp⟩

private def firstPart : MessagePart := ⟨⟨owner.database, 2⟩, 1, 1⟩
private def secondPart : MessagePart := ⟨⟨owner.database, 2⟩, 1, 2⟩

private def firstWrite : WriteRequest :=
  ⟨.message firstPart, .literal, 1, 0,
    "\x1b[200~[cafleet #1 from #3] resume your work if something was running | part: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa [1/2]\x1b[201~".toUTF8.data.toList⟩

private def secondWrite : WriteRequest :=
  ⟨.message secondPart, .literal, 7, 0,
    "\x1b[200~[cafleet #1 from #3] resume your work if something was running | part: aaaaaaaaaaaaaaaaaaa [2/2]\x1b[201~".toUTF8.data.toList⟩

private def manual : WriteRequest := ⟨.human, .forward, 3, 0, [13]⟩

private def frame (text : String) (caret : Nat) : List UInt8 :=
  let border := String.ofList (List.replicate 40 '─')
  s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[2;1H{border}\r\n\x1b[1m›\x1b[0m {text}\r\n{border}\r\n  GPT-6\x1b[3;{caret + 3}H".toUTF8.data.toList

private def empty := frame "\x1b[2mAsk Codex\x1b[0m" 0
private def shown := frame "[cafleet #1 from #3]" 20

private def turn (now : Nat) : Turn := { now, owner := .verified owner, wallStamp := stamp }

private def reply (index : Nat) (request : Request) (response : Response) : Reply :=
  ⟨⟨1, index⟩, request, response⟩

private def firstAccepted : WriteResult := .accepted firstWrite.bytes.length
private def secondAccepted : WriteResult := .accepted secondWrite.bytes.length

private def accountFirst (index : Nat) (result : AccountingObservation) : Reply :=
  reply index (.account firstPending 0) (.accounting result)

private def busy : AccountingObservation := .failure .commit .busy false (.succeeded true)

private def opened : Turn :=
  { turn 0 with
    ptyReads := [empty]
    inserts := [row, later]
    headAssociation := some (.ordinary owner.database row.id)
    paneLocked := true
    drainedAt := some empty.length
    drainAcquiredAt := some 0
    drain := some (DrainInput.quiescent 0)
    planningClock := some ⟨1, List.replicate 24 0⟩
    replies := [reply 0 (.reserve owner reserved) (.storage .committed),
      reply 1 (.ptyWrite firstWrite) (.write firstAccepted),
      accountFirst 2 busy] }

private def earlyEmpty : Turn := { turn 50 with ptyReads := [empty] }

private def submitted : Turn :=
  { turn 100 with
    ptyReads := [shown]
    outerReads := [[13]]
    replies := [reply 3 (.ptyWrite manual) (.write (.accepted 1))] }

private def clearance : Turn := { turn 150 with ptyReads := [empty] }

private def retry (now index : Nat) (result : AccountingObservation) : Turn :=
  { turn now with replies := [accountFirst index result] }

private def prefixTurns :=
  [opened, earlyEmpty, submitted, clearance, retry 250 4 busy, retry 500 5 busy,
    retry 750 6 (.committed true)]

private def firstRecord : WriteRecord := ⟨⟨1, 1⟩, firstWrite, firstAccepted⟩
private def manualRecord : WriteRecord := ⟨⟨1, 3⟩, manual, .accepted 1⟩
private def secondRecord : WriteRecord := ⟨⟨1, 7⟩, secondWrite, secondAccepted⟩

private def reservedRow : Storage.MessageRow :=
  { row with previewTotal := 2, previewReservedAt := some stamp }

private def advancedRow : Storage.MessageRow := { reservedRow with previewWritten := 1 }
private def sentRow : Storage.MessageRow := { row with status := "sent", statusTimestamp := stamp }

def beforeSubmit : Example :=
  ⟨scenario, created.val, [opened, earlyEmpty],
    ⟨[.forwardedOutput empty, .request ⟨1, 0⟩ (.reserve owner reserved),
      .request ⟨1, 1⟩ (.ptyWrite firstWrite), .request ⟨1, 2⟩ (.account firstPending 0),
      .forwardedOutput empty],
      ⟨[reservedRow, later], some { part := firstPart }, some firstPending, false, [], [], [firstRecord]⟩,
      .running⟩⟩

private def prefixEffects := beforeSubmit.observation.effects ++ [
  Effect.forwardedOutput shown, .request ⟨1, 3⟩ (.ptyWrite manual),
  .forwardedOutput empty, .request ⟨1, 4⟩ (.account firstPending 0),
  .request ⟨1, 5⟩ (.account firstPending 0), .request ⟨1, 6⟩ (.account firstPending 0)]

private def prefixVisible : Visible :=
  ⟨[advancedRow, later],
    some { part := firstPart, submittedAt := some (2 * empty.length + shown.length), savedClear := true },
    none, false, [], [], [firstRecord, manualRecord]⟩

def prefixCase : Example :=
  ⟨scenario, created.val, prefixTurns, ⟨prefixEffects, prefixVisible, .running⟩⟩

def commonStart : Except String { state : State //
    Reachable prefixCase.turns prefixCase.observation.effects state ∧
      state.visible = prefixCase.observation.visible } :=
  match result : run created.val prefixTurns with
  | .error cause => .error cause
  | .ok (state, emitted) =>
    if effects : emitted = prefixEffects then
      if visible : state.visible = prefixVisible then
        have reachable : Reachable prefixTurns emitted state :=
          (Reachable.initial created.property).extend_trace result
        have reached : Reachable prefixTurns prefixEffects state := by
          rw [← effects]
          exact reachable
        .ok ⟨state, ⟨reached, visible⟩⟩
      else .error "multipart prefix visible state differs"
    else .error "multipart prefix effects differ"

private def releaseFrame (admitted : Bool) : List UInt8 :=
  if admitted then empty else frame "draft" 5

private def releaseTurn (admitted : Bool) : Turn :=
  let painted := releaseFrame admitted
  { turn 800 with
    ptyReads := [painted]
    paneLocked := true
    drainedAt := some (3 * empty.length + shown.length + painted.length)
    drainAcquiredAt := some 800
    drain := some (DrainInput.quiescent 800)
    replies := if admitted then [
      reply 7 (.ptyWrite secondWrite) (.write secondAccepted),
      reply 8 (.account secondPending 0) (.accounting (.committed true))] else [] }

private def releaseObservation (admitted : Bool) : Observation :=
  let output := Effect.forwardedOutput (releaseFrame admitted)
  if admitted then
    ⟨[output, .request ⟨1, 7⟩ (.ptyWrite secondWrite), .request ⟨1, 8⟩ (.account secondPending 0)],
      ⟨[sentRow, later], some { part := secondPart }, none, false, [], [],
        [firstRecord, manualRecord, secondRecord]⟩, .running⟩
  else
    ⟨[output], ⟨[advancedRow, later], none, none, false, [], [], [firstRecord, manualRecord]⟩, .running⟩

def scenarioCase (admitted : Bool) : Example :=
  let expected := releaseObservation admitted
  ⟨scenario, created.val, prefixTurns ++ [releaseTurn admitted],
    { expected with effects := prefixEffects ++ expected.effects }⟩

open WriteBoundary in
def submittedIntermediate : Except String (List Registration × List Checked.Turn) := do
  let binding := Binding.member ⟨2, "session", "server", "tmux", "codex", stamp,
    0, .left, some ⟨"@1", "worker", "%2"⟩⟩
  let receipt (before : State) (observed : Turn) (expected : WriteRecord) : Except String Checked.Turn := do
    let [issue] := issued before observed | throw "expected one frozen literal write"
    let some proof := issue.state.drainProof | throw "missing frozen literal drain proof"
    let outer := issue.state.outer
    let activity : Activity := ⟨outer.editorGeneration, proof.humanGeneration, proof.pointerGeneration,
      outer.submitGeneration, proof.resizeSeq⟩
    let now := observed.now
    let anchor : Anchor := ⟨binding, activity, true, 0, now + 200⟩
    let tx : Transaction := ⟨.immediate, 0, now, owner.database, .verified owner, binding, issue.state.queued, false, false⟩
    let ready : Readiness := ⟨proof.instanceId, proof.turn, now, now, now, .wouldBlock, .wouldBlock⟩
    return (observed, [⟨expected.requestId, expected.request, anchor, ⟨some tx, activity, 0, ready, false, false⟩⟩])
  let first ← receipt created.val opened firstRecord
  let middle ← commonStart
  let last ← receipt middle.val (releaseTurn true) secondRecord
  return ([⟨owner, binding⟩], [first] ++ (prefixTurns.drop 1).map (·, []) ++ [last])

private def certify (fixture : Example)
    (start : ∃ turns effects, Reachable turns effects fixture.start) :
    Except String { verified : Example //
      Accepts verified.scenario verified.start verified.turns verified.observation } :=
  match result : check fixture.scenario fixture.start fixture.turns fixture.observation with
  | .error cause => .error cause
  | .ok () => .ok ⟨fixture, ⟨start, result⟩⟩

def verifyBeforeSubmit : Except String { verified : Example //
    Accepts verified.scenario verified.start verified.turns verified.observation } :=
  certify beforeSubmit ⟨[], [], .initial created.property⟩

def verify (admitted : Bool) : Except String { verified : Example //
    Accepts verified.scenario verified.start verified.turns verified.observation } :=
  certify (scenarioCase admitted) ⟨[], [], .initial created.property⟩

def verifyRelease (admitted : Bool) : Except String { verified : Example //
    Accepts verified.scenario verified.start verified.turns verified.observation } := do
  let start ← commonStart
  let fixture : Example :=
    ⟨scenario, start.val, [releaseTurn admitted], releaseObservation admitted⟩
  certify fixture ⟨prefixTurns, prefixEffects, start.property.1⟩

theorem accepted (admitted : Bool)
    (validated : check (scenarioCase admitted).scenario (scenarioCase admitted).start
      (scenarioCase admitted).turns (scenarioCase admitted).observation = .ok ()) :
    Accepts (scenarioCase admitted).scenario (scenarioCase admitted).start
      (scenarioCase admitted).turns (scenarioCase admitted).observation :=
  ⟨⟨[], [], .initial created.property⟩, validated⟩

theorem accepted_successor (fixture : Example) (next : State) (emitted : List Effect)
    (validated : Accepts fixture.scenario fixture.start fixture.turns fixture.observation)
    (transition : Trace fixture.start fixture.turns emitted next) :
    emitted = fixture.observation.effects ∧ next.visible = fixture.observation.visible ∧
      next.status = fixture.observation.status := by
  have matching := validated.2
  unfold check at matching
  unfold Trace at transition
  rw [transition] at matching
  by_cases inherited : (decide (fixture.start.scenario ≠ fixture.scenario) &&
      decide (fixture.turns.head?.bind (·.reopen) ≠ some fixture.scenario)) = true
  · rw [ite_eq_left inherited] at matching
    cases matching
  · rw [ite_eq_right inherited] at matching
    change ((do
      if fixture.observation.effects ≠ emitted then throw "runner effects differ from the required requests and effects"
      if fixture.observation.visible ≠ next.visible then throw "runner visible state differs"
      if fixture.observation.status ≠ next.status then throw "runner completion differs") :
        Except String Unit) = .ok () at matching
    by_cases effects : fixture.observation.effects = emitted
    · rw [ite_eq_right (not_not_intro effects)] at matching
      change ((do
        if fixture.observation.visible ≠ next.visible then throw "runner visible state differs"
        if fixture.observation.status ≠ next.status then throw "runner completion differs") :
          Except String Unit) = .ok () at matching
      by_cases visible : fixture.observation.visible = next.visible
      · rw [ite_eq_right (not_not_intro visible)] at matching
        change (if fixture.observation.status ≠ next.status then Except.error "runner completion differs"
          else Except.ok ()) = Except.ok () at matching
        by_cases status : fixture.observation.status = next.status
        · exact ⟨effects.symm, visible.symm, status.symm⟩
        · rw [ite_eq_left status] at matching
          cases matching
      · rw [ite_eq_left visible] at matching
        cases matching
    · rw [ite_eq_left effects] at matching
      cases matching

theorem successor (admitted : Bool) (next : State) (emitted : List Effect)
    (validated : check (scenarioCase admitted).scenario (scenarioCase admitted).start
      (scenarioCase admitted).turns (scenarioCase admitted).observation = .ok ())
    (transition : Trace (scenarioCase admitted).start (scenarioCase admitted).turns emitted next) :
    emitted = (scenarioCase admitted).observation.effects ∧
      next.visible = (scenarioCase admitted).observation.visible := by
  obtain ⟨effects, visible, _⟩ :=
    accepted_successor (scenarioCase admitted) next emitted (accepted admitted validated) transition
  exact ⟨effects, visible⟩

attribute [spec_entry] beforeSubmit prefixCase commonStart scenarioCase verifyBeforeSubmit verify
  verifyRelease accepted accepted_successor successor

end Runner.Multipart

attribute [guide_entry] Runner.Multipart.accepted_successor Runner.Multipart.verifyBeforeSubmit
  Runner.Multipart.verify Runner.Multipart.verifyRelease
