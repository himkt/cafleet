import Spec.Detector
import Spec.Permission
import Spec.Wire

namespace Permission.Detection

structure Frame where
  screen : Detector.Screen
  association : Option Association
  episode : Detector.EpisodeState
  human : Nat
  pointer : Nat
  gap : Nat
  instanceId : Nat
  turn : Nat
  correlation : String
  blocker : Option String

private structure Region where
  top : Nat
  rows : List String

structure Track where
  private previous : Option Observation := none
  private current : Screen := .absent
  private region : Option Region := none
  private fenced : Bool := false
  private time : Option Nat := none
  private visible : String := "unknown"
  private classification : Option String := none
  choices : List (String × String × Bool) := []

def Track.observation (track : Track) : Option Observation := track.previous

def Track.lastActionAt (track : Track) : Option Nat := track.time

def Track.inspectionDisplay (track : Track) : String × Option String :=
  (track.visible, track.classification)

private def stageOf (stage : Detector.Stage) : Stage :=
  ⟨stage.bytes, stage.gate.map fun
    | .focus choice => .focus choice
    | .continuation rule => .continuation rule⟩

private def keyOf (kind : Detector.Kind) (plan : Detector.AnswerPlan) : Option Key :=
  match kind, plan.choice with
  | .permission, "allow-once" => if plan.persistent then none else some .allow
  | .permission, "deny-once" => if plan.persistent then none else some .deny
  | .question, id => some (.choice id)
  | _, _ => none

private def followsChoice (plan : Detector.AnswerPlan) (index : Nat) : Bool :=
  index > 0 && (plan.stages[index - 1]?).any (·.gate == some (.focus plan.choice))

private def registryGates (backend : Detector.Backend) (plan : Detector.AnswerPlan) : Bool :=
  (plan.stages.zipIdx).all fun (stage, index) =>
    match stage.gate with
    | some (.continuation id) =>
      followsChoice plan index && (Detector.rules backend).any fun rule =>
        rule.id == id && rule.kind == .continuation && rule.continues == some plan.request
    | _ => true

private def convert (backend : Detector.Backend) (rule : Detector.Rule)
    (plan : Detector.AnswerPlan) : Except String Plan := do
  let some key := keyOf rule.kind plan | throw s!"invalid permission answer action {plan.id}"
  unless plan.request == rule.id && Detector.validAnswerPlan plan && registryGates backend plan do
    throw s!"invalid registered permission answer {plan.id}"
  return ⟨plan.id, backend.name, rule.id, key, plan.choice, plan.persistent, plan.stages.map stageOf⟩

private def plans (backend : Detector.Backend) (rule : Detector.Rule) : Except String (List Plan) := do
  let answers ← ((Detector.answerPlans backend).filter (·.request == rule.id)).mapM (convert backend rule)
  unless (answers.map Plan.key).eraseDups.length == answers.length do
    throw s!"ambiguous answer action for {rule.id}"
  return answers

def registeredPlan (backend : Detector.Backend) (rule : String) (key : Key) : Except String Plan := do
  let some request := (Detector.rules backend).find? (·.id == rule)
    | throw s!"unknown permission request rule {rule}"
  let some plan := (← plans backend request).find? (·.key == key)
    | throw s!"no registered permission answer for {rule}"
  return plan

def validatePlan (backend : Detector.Backend) (rule : String) (key : Key)
    (claimed : Plan) : Except String Unit := do
  unless (← registeredPlan backend rule key) == claimed do
    throw "selected permission plan changed"

private def choiceIds (rule : Detector.Rule) : List String :=
  if rule.kind == .permission then ["allow-once", "deny-once"]
  else if rule.id == "claude-auto-startup" then ["not-now", "dont-show-again"]
  else if rule.id == "claude-auto-default-nudge" then ["accept", "decline"]
  else []

private def fingerprint (semantic : List Detector.SemanticPart) : Except String String :=
  Wire.encode (.arr (semantic.map fun entry =>
    .arr [.str entry.kind.name, entry.operation.map Wire.Value.str |>.getD .null,
      .arr (entry.choices.map Wire.Value.str)]))

private def visibleRegion (screen : Detector.Screen) (matched : Detector.RuleMatch) : Region :=
  ⟨matched.top, (screen.lines.extract matched.top matched.bottom).toList⟩

private def Region.inTransit (region : Region) (screen : Detector.Screen) (previous : Screen) : Bool :=
  let rows := (screen.lines.extract region.top (region.top + region.rows.length)).toList
  let moving := match previous with
    | .request request => request.rule == "claude-auto-check-permission"
    | _ => false
  rows.length == region.rows.length && (region.rows.zip rows).all fun (old, new) =>
    old == new || (moving && old.trimAsciiEnd.toString == " ❯ No" && new == old.replace "❯" " ")

private def episodeBound (expected : Association) (episode : Detector.Episode) : Bool :=
  episode.sequence == expected.episode && episode.opening.ruleId == expected.openingRule

private def requestScreen (backend : Detector.Backend) (matched : Detector.RuleMatch)
    (semantic : List Detector.SemanticPart) (correlation : String) :
    Except String (Request × List (String × String × Bool)) := do
  let ids := choiceIds matched.rule
  unless ids.length == matched.choices.length && ids.all Detector.validChoiceId do
    throw s!"permission choice evidence mismatch for {matched.rule.id}"
  unless matched.focusedChoice.all (ids.contains ·) do
    throw s!"permission focus evidence mismatch for {matched.rule.id}"
  let answers ← plans backend matched.rule
  unless answers.all (fun plan => ids.contains plan.choice) do
    throw s!"permission answer choice missing from {matched.rule.id}"
  unless answers.all (fun plan => plan.stages.all fun stage => match stage.gate with
    | some (.focus choice) => ids.contains choice
    | _ => true) do
    throw s!"permission focus gate missing from {matched.rule.id}"
  let metadata := (ids.zip matched.choices).filterMap fun (id, label) =>
    (answers.find? (·.choice == id)).map fun plan => (id, label, plan.persistent)
  let kind := if matched.rule.kind == .question then Kind.question else .request
  return (⟨kind, matched.rule.id, ← fingerprint semantic, ids, correlation,
    matched.focusedChoice, answers⟩, metadata)

private def continuationScreen (backend : Detector.Backend) (matched : Detector.RuleMatch)
    (semantic : List Detector.SemanticPart) (liveRule : String) :
    Except String Screen := do
  unless matched.rule.continues == some liveRule do return .absent
  let selected := (Detector.answerPlans backend).filter fun plan =>
    plan.request == liveRule && (plan.stages.zipIdx).any fun (stage, index) =>
      stage.gate == some (.continuation matched.rule.id) && followsChoice plan index
  let some plan := Detector.unique? selected
    | throw s!"permission continuation {matched.rule.id} lacks a unique tested choice"
  return .continuation ⟨matched.rule.id, liveRule, plan.choice, ← fingerprint semantic⟩

private def regress (track : Track) (frame : Frame) : Bool :=
  track.previous.any fun previous =>
    previous.instanceId != frame.instanceId || previous.turn > frame.turn ||
    previous.outputSeq > frame.screen.frame.screenSeq || previous.human > frame.human ||
    previous.pointer > frame.pointer || previous.gap > frame.gap

private def reconstruct (screen : Detector.Screen) : Except String Detector.Screen := do
  let raw := screen.frame
  unless 0 < raw.rows && raw.rows ≤ 65535 && 0 < raw.cols && raw.cols ≤ 65535 &&
      raw.grid.size == raw.rows &&
      raw.grid.all (·.cells.size == raw.cols) && 0 < screen.painted && screen.painted ≤ raw.cols do
    throw "invalid permission frame geometry"
  unless raw.cursor.1 < raw.rows && raw.cursor.2 ≤ raw.cols &&
      screen.cursor.all (fun (row, col) =>
      row < raw.rows && col ≤ raw.cols && (row, min col (raw.cols - 1)) ==
        (raw.cursor.1, min raw.cursor.2 (raw.cols - 1))) &&
      screen.alternate.all (· == raw.alternateScreen) do
    throw "permission frame cursor or screen mode mismatch"
  let cursor := screen.cursor.or (some raw.cursor)
  return Detector.Screen.fromSnapshot raw screen.painted cursor (some raw.alternateScreen)

private def project (expected : Association) (track : Track) (frame : Frame)
    (backend : Detector.Backend) :
    Except String (Screen × Option Region × List (String × String × Bool)) := do
  let some episode := frame.episode.active.filter (episodeBound expected)
    | return (.absent, none, [])
  let screen := frame.screen
  if screen.frame.synchronizedOutput then return (.cursorTransit, track.region, [])
  let candidates := Detector.interactionMatches backend screen
  let observed := Detector.selectRaw screen candidates
  if observed.evidence == "complete" && episode.visible &&
      frame.episode.candidate.isNone && frame.episode.clearSince.isNone then
    let matched := candidates.find? (·.rule.id == observed.ruleId)
    if let some matched := matched then
      let semantic := Detector.fingerprint screen candidates
      if matched.rule.kind == .permission || matched.rule.kind == .question then
        if episode.liveRule != matched.rule.id || episode.opening.kind != matched.rule.kind ||
            episode.semantic != semantic || !openingMatches expected.openingRule matched.rule.id then
          return (.absent, none, [])
        let (request, metadata) ← requestScreen backend matched semantic frame.correlation
        return (.request request, some (visibleRegion screen matched), metadata)
      if matched.rule.kind == .continuation && episode.opening.kind == .permission then
        return (← continuationScreen backend matched semantic episode.liveRule, none, [])
  if Detector.nativeMenu backend screen then return (.absent, none, [])
  let outsideInteraction := observed.kind == .unknown && observed.evidence != "conflicting"
  if outsideInteraction && frame.episode.candidate.isNone && frame.episode.clearSince.isNone &&
      track.region.any (·.inTransit screen track.current) then
    let native ← (Detector.observeScreen backend screen).getObjVal? "observe"
    let ordinary ← (← native.getObjVal? "verified_noninteraction").getBool?
    if !ordinary then return (.cursorTransit, track.region, [])
  return (.absent, none, [])

def derive (expected : Association) (track : Track) (frame : Frame) :
    Except String (Track × Observation) := do
  let backend ← Detector.Backend.parse expected.owner.backend
  let frame := { frame with screen := ← reconstruct frame.screen }
  let fenced := track.fenced || regress track frame
  let bound := frame.association == some expected && !fenced
  let (screen, region, choices) ← if bound then project expected track frame backend
    else pure (.absent, none, [])
  let current := if screen == .cursorTransit then track.current else screen
  let previousGeneration := track.previous.map (·.generation) |>.getD 0
  let generation := previousGeneration + (if current == track.current then 0 else 1)
  let association := if bound then frame.association else none
  let observed : Observation :=
    ⟨association, screen, frame.blocker, generation, frame.human, frame.pointer, frame.gap,
      frame.instanceId, frame.turn, frame.screen.frame.screenSeq⟩
  let region := if current == track.current then track.region else region
  let raw := Detector.selectRaw frame.screen (Detector.interactionMatches backend frame.screen)
  let classification := if bound then
    match raw.kind with
    | .permission => some "permission_request"
    | .question => some "question"
    | .unknownInteraction => some "unknown_interaction"
    | _ => none
    else none
  let visible := if !bound then "unknown"
    else if classification.isSome || (match screen with | .continuation _ => true | _ => false) then "visible"
    else if frame.episode.active.isSome then "obscured" else "not_visible"
  return ({ track with previous := some observed, current, region, fenced, choices, visible, classification }, observed)

def validateObservation (expected : Association) (track : Track) (frame : Frame)
    (claimed : Observation) : Except String Track := do
  let (next, actual) ← derive expected track frame
  unless actual == claimed do throw "permission observation does not match the detected frame"
  return next

inductive Action where
  | observe (frame : Frame)
  | inspect (frame : Frame) (drain : Drain) (now deadline : Nat) (entropy : Option String)
  | respond (request : Response) (frame : Frame) (now deadline : Nat)
  | service (frame : Frame) (drain : Drain) (now : Nat)
  | complete (request : WriteRequest) (outcome : Result)

private def validateCachedRequest (backend : Detector.Backend) (request : Request) :
    Except String Unit := do
  let some rule := (Detector.rules backend).find? (·.id == request.rule)
    | throw "cached permission request rule is unregistered"
  unless request.plans == (← plans backend rule) do
    throw "cached permission request plan set changed"

private def validateCached (state : State) : Except String Unit := do
  let backend ← Detector.Backend.parse state.association.owner.backend
  if let some issued := state.issued then
    validateCachedRequest backend issued.request
    unless issued.bound.association == some state.association &&
        issued.bound.screen == .request issued.request do
      throw "cached permission token binding changed"
  if let some attempt := state.attempt then
    validateCachedRequest backend attempt.issued.request
    validatePlan backend attempt.issued.request.rule attempt.plan.key attempt.plan
    unless attempt.issued.bound.association == some state.association &&
        attempt.binding.association == some state.association do
      throw "cached permission attempt association changed"
    if let some pending := attempt.pending then
      let some stage := attempt.plan.stages[attempt.index]?
        | throw "cached permission stage target changed"
      unless pending.association == state.association && pending.index == attempt.index &&
          pending.bytes == stage.bytes && pending.outputSeq == attempt.binding.outputSeq &&
          pending.occurrence < state.nextOccurrence do
        throw "cached permission write binding changed"

def step (state : State) (track : Track) (action : Action) :
    Except String (State × Track × List Effect) := do
  validateCached state
  let time := match action with
    | .inspect _ _ now _ _ | .respond _ _ now _ | .service _ _ now => some now
    | .observe _ | .complete _ _ => none
  if time.any (fun now => track.time.any (· > now)) then
    throw "permission action time regressed"
  let (track, action) ← match action with
    | .observe frame => do
      let (track, live) ← derive state.association track frame
      pure (track, Permission.Action.observe live)
    | .inspect frame drain now deadline entropy => do
      let (track, live) ← derive state.association track frame
      pure (track, .inspect live drain now deadline entropy)
    | .respond request frame now deadline => do
      let (track, live) ← derive state.association track frame
      pure (track, .respond request live now deadline)
    | .service frame drain now => do
      let (track, live) ← derive state.association track frame
      pure (track, .service live drain now)
    | .complete request outcome => pure (track, .complete request outcome)
  let (state, effects) := Permission.step state action
  return (state, { track with time := time.or track.time }, effects)

def replay (expected : Association) (actions : List Action) :
    Except String (State × Track × List (List Effect)) := do
  let mut state := Permission.initial expected
  let mut track : Track := {}
  let mut reversed := []
  for action in actions do
    let (next, observed, effects) ← step state track action
    state := next
    track := observed
    reversed := effects :: reversed
  return (state, track, reversed.reverse)

attribute [spec_entry] registeredPlan validatePlan derive validateObservation step replay

end Permission.Detection
