import Spec.Detector.Submission

namespace Detector

open Lean

structure Observation where
  kind : Kind := .unknown
  ruleId : String := "unmatched-screen"
  evidence : String := "absent"
  operation : Option String := none
  choices : Option (List String) := none
  verified : Bool := false
  continues : Option String := none
  deriving Repr

private def Observation.toJson (seen : Observation) : Json :=
  Json.mkObj [("kind", Lean.toJson seen.kind.name), ("rule_id", Lean.toJson seen.ruleId),
    ("match_evidence", Lean.toJson seen.evidence), ("operation", Lean.toJson seen.operation),
    ("choices", Lean.toJson seen.choices), ("verified_noninteraction", Lean.toJson seen.verified),
    ("continues_rule_id", Lean.toJson seen.continues)]

private def composer (rule : Rule) : Bool := rule.kind == .empty || rule.kind == .text

def selectRaw (screen : Screen) (candidates : List RuleMatch) : Observation := Id.run do
  let lowest := (candidates.filter (composer ·.rule)).foldl (fun low entry => max low entry.bottom) 0
  let eligible := if screen.cursor.isNone then
    candidates.filter (fun entry => !composer entry.rule || entry.bottom == lowest) else candidates
  let strongest := eligible.foldl (fun priority entry => max priority entry.rule.priority) 0
  let entries := (eligible.filter (·.rule.priority == strongest)).mergeSort (fun a b => a.rule.id ≤ b.rule.id)
  let best :: rest := entries | return {}
  if rest.any (fun entry => entry.rule.kind != best.rule.kind || entry.operation != best.operation ||
      entry.choices != best.choices) then
    let interacted := entries.any fun entry =>
      [Kind.permission, .question, .unknownInteraction].contains entry.rule.kind
    let kind := if interacted then Kind.unknownInteraction else .unknown
    return ⟨kind, best.rule.id, "conflicting", none, none, false, none⟩
  return ⟨best.rule.kind, best.rule.id, "complete", best.operation, some best.choices,
    composer best.rule, best.rule.continues⟩

private def editorObservation (backend : Backend) (screen : Screen) (role : Role)
    (interactions : List RuleMatch) : Observation := Id.run do
  let seen := selectRaw screen interactions
  if seen.kind != .unknown || seen.evidence == "conflicting" || nativeMenu backend screen then return seen
  let some editor := inspectEditor backend screen | return seen
  if editor.modePrefix.isSome then return seen
  let complete := !editor.clipped && !editor.scrolled
  let atPrompt := screen.cursor.all (· == (editor.top, 2))
  let bare := bareEditor backend screen editor
  let distinct := distinctTrailingSpaces backend screen editor
  let raw := (rawEmptyMatches backend screen).filter (fun entry => entry.top ≤ editor.top && editor.top < entry.bottom)
  let idle := selectRaw screen raw
  let empty := complete && atPrompt && bare && !distinct && (if backend == .codex then
    role == .member && idle.kind == .empty else bareCertified backend screen editor)
  let suggestion := complete && atPrompt && !distinct && editorSuggestion backend screen editor
  let ruleId := backend.name ++ "-composer-text"
  if empty || suggestion then
    if backend == .codex && codexQueued screen editor then return seen
    if idle.kind == .empty then return idle
    return { kind := .empty, ruleId, evidence := "complete", verified := true }
  if !bare || !atPrompt || distinct then
    return { kind := .text, ruleId, evidence := if complete then "complete" else "absent", verified := complete }
  return seen

def answerMatches (backend : Backend) (seen : Observation) (requests : List RuleMatch) : Json := Id.run do
  if seen.evidence != "complete" then return Json.mkObj []
  let some request := requests.find? (·.rule.id == seen.ruleId) | return Json.mkObj []
  return Json.mkObj <| ((answerPlans backend).filter (·.request == seen.ruleId)).map fun plan =>
    (plan.id, Json.mkObj [("focused_choice_id", toJson request.focusedChoice)])

def stageGateMatches (plan : AnswerPlan) (index : Nat) (live : RuleMatch) : Bool :=
  if !validAnswerPlan plan then false else
  match plan.stages[index]? with
  | none => false
  | some stage => match stage.gate with
    | none => live.rule.id == plan.request
    | some (.focus choice) => live.rule.id == plan.request && live.focusedChoice == some choice
    | some (.continuation rule) => live.rule.id == rule && live.rule.kind == .continuation &&
        live.rule.continues == some plan.request && index > 0 &&
        (plan.stages[index - 1]?).any (·.gate == some (.focus plan.choice))

def observeScreen (backend : Backend) (screen : Screen) : Json :=
  let requests := interactionMatches backend screen
  let runner := editorObservation backend screen .member requests
  let director := editorObservation backend screen .director requests
  let text := rawTextEditor backend screen >>= extract backend screen
  Json.mkObj [("observe", runner.toJson), ("director", director.toJson),
    ("composer_text", (text.map ComposerText.toJson).getD .null),
    ("answers", answerMatches backend runner requests)]

def observe (backend : String) (screen : Json) : Except String Json := do
  let backend ← Backend.parse backend
  let screen ← Screen.decode screen
  return observeScreen backend screen

structure SemanticPart where
  kind : Kind
  operation : Option String
  choices : List String
  deriving BEq, Repr

private def compareChoices : List String → List String → Ordering
  | [], [] => .eq
  | [], _ :: _ => .lt
  | _ :: _, [] => .gt
  | a :: rest, b :: next => (compare a b).then (compareChoices rest next)

def fingerprint (screen : Screen) (candidates : List RuleMatch) : List SemanticPart :=
  let selected := selectRaw screen candidates
  if ![Kind.permission, .question, .unknownInteraction, .continuation].contains selected.kind then [] else
  let priority := candidates.foldl (fun value candidate => max value candidate.rule.priority) 0
  let parts := (candidates.filter (·.rule.priority == priority)).map fun candidate =>
    SemanticPart.mk candidate.rule.kind candidate.operation candidate.choices
  (parts.mergeSort fun a b =>
    ((compare a.kind.name b.kind.name).then (compare a.operation b.operation) |>.then
      (compareChoices a.choices b.choices)) != .gt).eraseDups

structure Episode where
  sequence : Nat
  opening : Observation
  liveRule : String
  semantic : List SemanticPart
  visible : Bool

structure Candidate where
  since : Nat
  semantic : List SemanticPart

structure EpisodeState where
  nextSequence : Nat := 1
  active : Option Episode := none
  candidate : Option Candidate := none
  clearSince : Option Nat := none

inductive EpisodeEvent where
  | opened (episode : Episode)
  | closed (episode : Episode) (reason : String)

private def candidateSettleMs : Nat := 100
private def boundarySettleMs : Nat := 250

def observeEpisode (state : EpisodeState) (now : Nat) (observation : Observation)
    (semantic : List SemanticPart) : EpisodeState × List EpisodeEvent := Id.run do
  if [Kind.permission, .question, .unknownInteraction].contains observation.kind && !semantic.isEmpty then
    if let some active := state.active then
      if active.semantic == semantic then
        let visible := { active with visible := true, liveRule := observation.ruleId }
        return (⟨state.nextSequence, some visible, none, none⟩, [])
    let first := if let some candidate := state.candidate then
      if candidate.semantic == semantic then candidate.since else now else now
    if first + candidateSettleMs ≤ now then
      let episode := ⟨state.nextSequence, observation, observation.ruleId, semantic, true⟩
      let events := state.active.toList.map (fun active => EpisodeEvent.closed active "superseded")
      return (⟨state.nextSequence + 1, some episode, none, none⟩, events ++ [.opened episode])
    let obscured := state.active.map fun active => { active with visible := false }
    return (⟨state.nextSequence, obscured, some ⟨first, semantic⟩, none⟩, [])
  if let some active := state.active then
    if observation.kind == .continuation && observation.evidence == "complete" &&
        observation.continues == some active.liveRule && active.opening.kind == .permission then
      return (⟨state.nextSequence, some { active with visible := true }, none, none⟩, [])
    if observation.verified then
      let since := state.clearSince.getD now
      if since + boundarySettleMs ≤ now then
        return ({ state with active := none, candidate := none, clearSince := none }, [.closed active "not_visible"])
      return (⟨state.nextSequence, some { active with visible := false }, none, some since⟩, [])
  let obscured := state.active.map fun active => { active with visible := false }
  return (⟨state.nextSequence, obscured, none, none⟩, [])

def inspectFrame (backend : Backend) (role : Role) (frame : Terminal.Snapshot) :
    Observation × List SemanticPart :=
  let screen := Screen.fromSnapshot frame frame.cols (some frame.cursor) (some frame.alternateScreen)
  let candidates := interactionMatches backend screen
  (editorObservation backend screen role candidates, fingerprint screen candidates)

def observeFrame (backend : Backend) (role : Role) (episodes : EpisodeState) (now : Nat)
    (frame : Terminal.Snapshot) : EpisodeState × List EpisodeEvent :=
  let (observed, semantic) := inspectFrame backend role frame
  observeEpisode episodes now observed semantic

def recheckDue (episodes : EpisodeState) (now : Nat) : Bool :=
  episodes.candidate.any (fun candidate => candidate.since + candidateSettleMs ≤ now) ||
    episodes.clearSince.any (fun since => since + boundarySettleMs ≤ now)

def measuredInteraction (episodes : EpisodeState) : Option (Nat × String) := do
  guard episodes.candidate.isNone
  let active ← episodes.active
  guard active.visible
  return (active.sequence, active.liveRule)

def closeEpisode (state : EpisodeState) (processExited verifiedOwnerLoss : Bool) :
    EpisodeState × List EpisodeEvent :=
  if processExited || verifiedOwnerLoss then
    let reason := if processExited then "process_exited" else "monitor_lost"
    ({ state with active := none, candidate := none, clearSince := none },
      state.active.toList.map (fun active => .closed active reason))
  else (state, [])

attribute [spec_entry] selectRaw answerMatches stageGateMatches observeScreen observe fingerprint observeEpisode closeEpisode
attribute [spec_entry] inspectFrame observeFrame recheckDue measuredInteraction

end Detector

attribute [guide_entry] Detector.inspectFrame Detector.observeFrame Detector.recheckDue
  Detector.measuredInteraction Detector.selectRaw Detector.observe Detector.observeScreen
  Detector.answerMatches Detector.observeEpisode Detector.closeEpisode
