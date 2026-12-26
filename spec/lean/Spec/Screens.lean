import Spec.Screens.Coverage
import Spec.Detector
import Spec.Wire

open Lean Detector

namespace Evidence.Screens

structure Corpus where
  backend : Backend
  screens : Fields
  citations : List (String × List String)

@[spec_entry] def decodeCorpus (backend : Backend) (source : String) : Except String Corpus := do
  let root ← Wire.parse source
  closed root ["backend", "screens", "citations"]
  require ((← atField root "backend" Json.getStr?) == backend.name)
    "backend does not match filename stem"
  let screens ← atField root "screens" objectFields
  require (screens.all (fun (id, _) => !id.trimAscii.isEmpty)) "blank screen ID"
  let citations ← atField root "citations" objectFields
  for subject in citationSubjects backend do
    require (citations.any (·.1 == subject)) s!"missing required citation {subject}"
  let ids ← citations.mapM fun (subject, value) => do
    require (admissibleCitation backend subject) s!"unknown citation subject {subject}"
    let array ← value.getArr? |>.mapError (fun reason => s!"{subject}: {reason}")
    require (!array.isEmpty) s!"{subject}: expected nonempty screen ID array"
    let ids ← array.toList.mapM nonblank |>.mapError (fun reason => s!"{subject}: {reason}")
    require (distinct ids) s!"{subject}: repeated screen ID"
    for id in ids do
      require (screens.any (·.1 == id)) s!"{subject}: missing screen {id} in backend file"
    return (subject, ids)
  return ⟨backend, screens, ids⟩

private def capture (backend : Backend) (id : String) (value : Json) : Except String Captured := do
  let recording ← decodeRecording value
  let claims ← decodeClaims value
  let notification ← decodeNotificationClaim value
  let screen ← Screen.decode recording.raw
  let observations := observeScreen backend screen
  compareObservation recording.expected observations
  let editor := inspectEditor backend screen
  let textEditor := rawTextEditor backend screen
  let text := textEditor.bind (extract backend screen)
  return ⟨id, recording, screen, observations, editor, textEditor, text, claims, notification⟩

private def rawMatches (backend : Backend) (capture : Captured) (id : String) : List RuleMatch :=
  (rawMatchRegions backend capture.screen).filter (fun match_ => match_.rule.id == id)

private def unmaskedMatch (backend : Backend) (capture : Captured) (id : String)
    (anchorsOnly : Bool := false) : Bool :=
  (rawMatches backend capture id).any (fun matched =>
    if anchorsOnly then capture.unmasked matched.top (matched.top + 1) &&
      capture.unmasked (matched.bottom - 1) matched.bottom
    else capture.unmasked matched.top matched.bottom)

private def observationRule (capture : Captured) : Except String String := do
  atField (← capture.obs .member) "rule_id" Json.getStr?

private def validateDetection (backend : Backend) (capture : Captured) : Except String Unit := do
  let id ← observationRule capture
  let kind ← capture.kind .member
  let interaction := [Kind.permission.name, Kind.question.name, Kind.continuation.name].contains kind
  require interaction "detection citation must show a matching interaction or continuation"
  let raw := rawMatches backend capture id
  let anchors := kind == Kind.question.name && !(answerPlans backend).any (·.request == id) &&
    raw.all (fun matched => matched.operation.isNone && matched.choices.isEmpty)
  require (unmaskedMatch backend capture id anchors) "missing unmasked interaction region"

private def verifyEditor (backend : Backend) (capture : Captured) (role : Role) : Except String Unit := do
  require ([Kind.empty.name, Kind.text.name, Kind.unknown.name].contains (← capture.kind role))
    "editor citation is blocked by a native interaction"
  require (capture.editor.any (fun editor => capture.unmasked editor.top editor.bottom) ||
    (rawMatchRegions backend capture.screen).any (fun result =>
      [Kind.empty, Kind.text].contains result.rule.kind && capture.unmasked result.top result.bottom))
    "missing unmasked native editor region"

@[spec_entry] def checkAnswerCitation (backend : Backend) (plan : AnswerPlan)
    (captures : List Captured) : Except String Unit := do
  let mut focused := []
  let mut continued := []
  let mut emptySeen := false
  let requiresEmpty := plan.request == "claude-auto-default-nudge"
  for capture in captures do
    let id ← observationRule capture
    let kind ← capture.kind .member
    let label := s!"{capture.id}: {plan.id}"
    if id == plan.request then
      require (unmaskedMatch backend capture id) s!"{label}: masked or absent request region"
      let answers ← capture.observations.getObjVal? "answers"
      let matched ← answers.getObjVal? plan.id |>.mapError (fun _ => s!"{label}: request does not match answer")
      let focus ← atField matched "focused_choice_id" (nullable Json.getStr?)
      require (plan.stages.any (fun stage => match stage.gate with
        | none => true
        | some (.focus choice) => focus == some choice
        | some (.continuation _) => false)) s!"{label}: focus satisfies no request stage"
      focused := focus :: focused
    else if kind == Kind.continuation.name then
      require (unmaskedMatch backend capture id) s!"{label}: masked or absent continuation region"
      let continuedRule ← atField (← capture.obs .member) "continues_rule_id" (nullable Json.getStr?)
      require (continuedRule == some plan.request &&
        plan.stages.any (fun stage => stage.gate == some (.continuation id)))
        s!"{label}: continuation satisfies no answer stage"
      continued := id :: continued
    else if requiresEmpty && kind == Kind.empty.name then
      checkEmpty backend capture .member
      emptySeen := true
    else
      throw s!"{label}: wrong answer evidence"
  require (!focused.isEmpty) s!"{plan.id}: missing request citation"
  for stage in plan.stages do
    match stage.gate with
    | none => pure ()
    | some (.focus id) => require (focused.contains (some id)) s!"{plan.id}: missing focus {id} citation"
    | some (.continuation id) => require (continued.contains id) s!"{plan.id}: missing continuation {id} citation"
  require (!requiresEmpty || emptySeen) s!"{plan.id}: missing empty editor after answer"

private def checkSubject (backend : Backend) (subject : String) (captures : List Captured) :
    Except String Unit := do
  match subject with
  | "detection" =>
    for capture in captures do
      (validateDetection backend capture).mapError (fun reason => s!"{capture.id}: {reason}")
  | "composer" =>
    for capture in captures do
      (verifyEditor backend capture .member).mapError (fun reason => s!"{capture.id}: {reason}")
  | "director_pty" =>
    for capture in captures do
      (verifyEditor backend capture .director).mapError (fun reason => s!"{capture.id}: {reason}")
    checkPlanCitations backend .director .prompt captures
  | "submission/prompt" =>
    checkPlanCitations backend .member .prompt captures
    checkGeometryMatrix backend captures
  | "submission/exec" => checkPlanCitations backend .member .exec captures
  | "notification/member" => checkNotificationCitations backend .member captures
  | "notification/director" => checkNotificationCitations backend .director captures
  | _ =>
    if let some plan := (answerPlans backend).find? (fun plan => subject == "answer/" ++ plan.id) then
      checkAnswerCitation backend plan captures
    else if let some rule := (rules backend).find? (fun rule => subject == "rule/" ++ rule.id) then
      for capture in captures do
        require (unmaskedMatch backend capture rule.id) s!"{capture.id}: missing unmasked {rule.id} rule"
    else
      throw s!"citation has no replay decision: {subject}"

private def checkCorpus (corpus : Corpus) : Except String (List String) := do
  let director ← orError (corpus.citations.lookup "director_pty") "missing Director citation index"
  let memberInbox ← orError (corpus.citations.lookup "notification/member") "missing member inbox citation index"
  let directorInbox ← orError (corpus.citations.lookup "notification/director") "missing Director inbox citation index"
  let captures ← corpus.screens.mapM fun (id, value) =>
    (do
      let captured ← capture corpus.backend id value
      checkMeasurements corpus.backend captured (director.contains id)
      require (captured.notification.isSome == (memberInbox.contains id || directorInbox.contains id))
        "notification_evidence must be cited for its matching role"
      require (!(memberInbox.contains id && directorInbox.contains id))
        "both notification roles cite the same recording"
      return (id, captured)).mapError (fun reason => s!"{id}: {reason}")
  for (subject, ids) in corpus.citations do
    (do
      let cited ← ids.mapM (fun id => orError (captures.lookup id) s!"missing replay for {id}")
      checkSubject corpus.backend subject cited).mapError (fun reason => s!"{subject}: {reason}")
  return captures.map Prod.fst

end Evidence.Screens

namespace Evidence

open Screens

@[spec_entry] def checkScreenIds (files : List (String × String)) : Except String (List String) := do
  let stems := files.map Prod.fst
  require (distinct stems) "duplicate backend screen file stem"
  for stem in stems do
    require (Backend.all.any (·.name == stem)) s!"{stem}.json: unregistered backend"
  let corpora ← Backend.all.mapM fun backend =>
    (do
      let source ← orError (files.lookup backend.name) "missing registered backend file"
      decodeCorpus backend source).mapError (fun reason => s!"{backend.name}.json: {reason}")
  let mut ids := []
  let mut passed : Array String := #[]
  for corpus in corpora do
    let name := corpus.backend.name ++ ".json"
    for (id, _) in corpus.screens do
      require (!ids.contains id) s!"{name}: duplicate screen ID {id} across backend files"
      ids := id :: ids
    let replayed ← (checkCorpus corpus).mapError (fun reason => s!"{name}: {reason}")
    passed := passed ++ replayed.toArray
  return passed.toList

@[spec_entry] def checkScreens (files : List (String × String)) : Except String Nat :=
  (checkScreenIds files).map List.length

end Evidence

attribute [guide_entry] Evidence.Screens.decodeCorpus Evidence.checkScreens
  Evidence.Screens.checkAnswerCitation
