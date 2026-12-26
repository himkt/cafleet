import Spec.Detector.Submission
import Spec.Screens.Claims
import Spec.Screens.Replay

open Lean Detector

namespace Evidence.Screens

structure Captured where
  id : String
  recording : Recording
  screen : Screen
  observations : Json
  editor : Option Editor
  textEditor : Option Editor
  text : Option ComposerText
  claims : List ClaimRecord
  notification : Option Notification

def Captured.unmasked (capture : Captured) (top bottom : Nat) : Bool :=
  top < bottom && bottom ≤ capture.recording.rows &&
    !capture.recording.masked.any (fun row => top ≤ row && row < bottom)

def Captured.obs (capture : Captured) (role : Role) : Except String Json :=
  capture.observations.getObjVal? (if role == .member then "observe" else "director")

def Captured.kind (capture : Captured) (role : Role) : Except String String := do
  atField (← capture.obs role) "kind" Json.getStr?

def Captured.version (capture : Captured) : Except String String :=
  atField capture.recording.raw "native_version" Json.getStr?

def Captured.checkMux (capture : Captured) (mux : Mux) : Except String Unit :=
  require (capture.recording.source.isSome || mux == .herdr) "cursor-free evidence requires herdr"

private def verifiedEmpty (capture : Captured) (role : Role) : Except String Bool := do
  let observation ← capture.obs role
  return (← atField observation "kind" Json.getStr?) == "composer_empty" &&
    (← atField observation "verified_noninteraction" Json.getBool?)

private def historicalGeometryEmpty (backend : Backend) (capture : Captured) : Bool :=
  let recording := capture.recording
  let line := fun row => (capture.screen.at row).trimAsciiEnd.toString
  let last := recording.rows - 1
  let source := fun alternate row =>
    recording.source.all (fun actual => actual == (alternate, row, 2))
  (recording.raw.getObjVal? "painted_cols").toOption.isNone &&
    match backend with
    | .claude => false
    | .codex =>
      let row := last - 3
      let border := fun row =>
        let text := line row
        text.isEmpty || text.toList.all (· == '─')
      row > 0 && line row == "› Ask Codex to do anything" && source true row &&
        border (row - 1) && border (row + 1) &&
        (line last).startsWith "  ← for agents" && (line last).endsWith " · f2 to view" &&
        capture.unmasked (row - 1) (row + 2) && capture.unmasked last (last + 1)
    | .opencode =>
      let row := last - 1
      row < last && line row == "┃" && source false row &&
        ((line last).splitOn " · ").length ≥ 2 && capture.unmasked row (last + 1)

def geometryEmpty (backend : Backend) (capture : Captured) : Bool :=
  (rawMatchRegions backend capture.screen).any (fun result =>
    result.rule.kind == Kind.empty && capture.unmasked result.top result.bottom) ||
  capture.editor.any (fun editor => capture.unmasked editor.top editor.bottom &&
    (bareEditor backend capture.screen editor || editorSuggestion backend capture.screen editor)) ||
  historicalGeometryEmpty backend capture

def requiredAt (backend : Backend) (capture : Captured) (text : String) : Except String Nat :=
  orError (requiredRows backend capture.recording.cols text) "missing editor text columns"

def fits (backend : Backend) (capture : Captured) (literal : String) : Bool :=
  let dimensions := geometry backend
  (requiredRows backend capture.recording.cols literal).any
    (· ≤ dimensions.visibleRows capture.recording.rows false)

def checkLiteral (backend : Backend) (capture : Captured) (chunks : List String)
    (visible : Bool) : Except String Unit := do
  let literal := String.join chunks
  let accepts := fun (editor : Editor) (text : ComposerText) =>
    capture.unmasked editor.top editor.bottom &&
      match compareLiteral text chunks visible with
      | .complete => true
      | .«partial» => !visible && (editor.clipped || editor.scrolled || !fits backend capture literal)
      | _ => false
  let inspected := capture.editor.any fun editor =>
    (extract backend capture.screen editor).any (accepts editor)
  let raw := capture.textEditor.any fun editor => capture.text.any (accepts editor)
  require (inspected || raw) "expected literal differs from unmasked retained editor text"

private def oldCodexEmpty (capture : Captured) : Except String Bool := do
  let recording := capture.recording
  let some (true, row, 2) := recording.source | return false
  let footer := row + 3
  unless (← capture.version) == "0.167.0" && row > 0 && footer + 1 == recording.rows do
    return false
  let line := fun r => (capture.screen.at r).trimAsciiEnd.toString
  let some warning := (line footer).dropPrefix? "  ← for agents · ? for shortcuts" | return false
  let tail := warning.toString.trimAsciiStart.toString
  let warningPrefix := "⚠ "
  let suffix := " warnings · f2 to view"
  let count := String.ofList ((tail.toList.drop warningPrefix.length).take
    (tail.length - warningPrefix.length - suffix.length))
  return line row == "› Ask Codex to do anything" && line (row - 1) == "" &&
    line (row + 1) == "" && line (row + 2) == "" && recording.masked.contains (row + 2) &&
    capture.unmasked (row - 1) (row + 2) && capture.unmasked footer (footer + 1) &&
    !recording.styles.any (fun run => run.row == row) &&
    tail.startsWith warningPrefix && tail.endsWith suffix && !count.isEmpty && count.toList.all Char.isDigit

def checkEmpty (backend : Backend) (capture : Captured) (role : Role) : Except String Unit := do
  let raw := (rawMatchRegions backend capture.screen).filter (fun result => result.rule.kind == .empty)
  let matching := raw.any (fun result => capture.unmasked result.top result.bottom &&
    capture.editor.all (fun editor => result.top ≤ editor.top && editor.top < result.bottom))
  let eligible ← verifiedEmpty capture role
  if eligible then
    let editor := capture.editor.any (fun editor => capture.unmasked editor.top editor.bottom)
    require (matching || editor) "verified empty editor overlaps masked row"
  else
    require ((← capture.kind role) == "unknown" &&
      (matching || (backend == .codex && (← oldCodexEmpty capture))))
      "post_submit requires unmasked historical idle or suggestion evidence"

def operationClaims (capture : Captured) (operation : Operation) (mux : Mux) : List Claim :=
  (capture.claims.filter (fun record => record.operation == operation && record.mux == mux)).map
    ClaimRecord.claim

def retained (claims : List Claim) : Option String := claims.findSome? fun
  | .unsubmitted literal => some literal
  | _ => none

def measured (claims : List Claim) : Option GeometryClaim := claims.findSome? fun
  | .geometry value => some value
  | _ => none

private def verifyGeometry (backend : Backend) (capture : Captured) (measurement : GeometryClaim)
    (operation : Operation) (written : Option String) : Except String Unit := do
  let rule := geometry backend
  let screen := capture.recording
  let visible := rule.visibleRows screen.rows false
  require (measurement.columns == rule.textColumns screen.cols) "geometry.text_columns differs"
  require (measurement.visible == visible) "geometry.visible_text_rows differs"
  if let some (id, typed) := measurement.unreadable then
    require ((rules backend).any (fun rule => rule.id == id && rule.kind == .text))
      "geometry.rule_id must select a composer_text rule"
    require capture.text.isNone "geometry.typed_literal unexpectedly has extracted text"
    let staged := (submissionPlan backend .member operation).operationPrefix ++ typed
    require ((← requiredAt backend capture staged) > visible && measurement.shown == visible)
      "unreadable geometry must exceed visible row budget"
  else if let some literal := written then
    let some text := capture.text | throw "geometry.text_rows requires extracted text"
    let needed ← requiredAt backend capture literal
    require (measurement.shown == text.textRows) "geometry.text_rows differs from extracted text"
    if needed ≤ visible then
      require (measurement.shown == needed) "geometry.text_rows differs from required rows"
    else if let some editor := capture.textEditor then
      let measuredExtra := backend == .opencode && (← capture.version) == "2.3.2" &&
        (([4, 5].contains screen.rows && screen.cols == 40) ||
         ([3, 4].contains screen.rows && screen.cols == 39))
      if editor.scrolled && !editor.clipped && !measuredExtra then
        require (measurement.shown == visible) "scrolled geometry must fill the visible row budget"
  else
    require (geometryEmpty backend capture) "geometry requires unmasked native empty editor evidence"

def shortestNotification : String := "[cafleet #1 from #1] resume your work if something was running | body: x"

@[spec_entry] def checkMeasurements (backend : Backend) (capture : Captured) (directorCited : Bool) :
    Except String Unit := do
  if (← verifiedEmpty capture .member) || (← verifiedEmpty capture .director) then
    require capture.editor.isSome "verified empty snapshot must select one native editor"
  for record in capture.claims do
    let context := s!"{operationName record.operation}/{record.mux.name}/{record.claim.kind}"
    (do
      capture.checkMux record.mux
      let plan := submissionPlan backend .member record.operation
      match record.claim with
      | .framing actual => require (actual == plan.framing) "literal_framing differs from operation plan"
      | .plainLimit actual => require (actual == plan.limit) "plain_literal_limit differs from operation plan"
      | .postSubmit =>
        if capture.recording.source.isSome then checkEmpty backend capture .member
        if capture.recording.source.isNone || (directorCited && record.operation == Operation.prompt) then
          checkEmpty backend capture .director
      | .unsubmitted read =>
        let body ← orError (read.dropPrefix? plan.operationPrefix) "expected_literal lacks operation prefix"
        for role in [Role.member, Role.director] do
          if (role == Role.member && capture.recording.source.isSome) ||
              (role == Role.director && (capture.recording.source.isNone ||
                (directorCited && record.operation == Operation.prompt))) then
            let kind ← capture.kind role
            require ([Kind.text.name, Kind.unknown.name].contains kind)
              "retained literal requires an editor without a blocking interaction"
        checkLiteral backend capture [plan.operationPrefix, body.toString] false
      | .geometry claim =>
        verifyGeometry backend capture claim record.operation
          (retained (operationClaims capture record.operation record.mux))
      | .hold "composer_empty" =>
        let role := if capture.recording.source.isSome then Role.member else Role.director
        require ((← verifiedEmpty capture role) &&
          !fits backend capture shortestNotification) "geometry_hold requires an empty non-fitting editor"
        let recipient := submissionPlan backend role .prompt
        match selectStages (some recipient) .prompt shortestNotification true
            (notificationFitFor backend capture.screen role shortestNotification) true with
        | .error .composerTooSmall => pure ()
        | _ => throw "geometry_hold requires composer_too_small from staged message selection"
      | .hold _ =>
        let rule := geometry backend
        require ((capture.recording.rows < rule.minRows || capture.recording.cols < rule.minCols) &&
          !fits backend capture shortestNotification)
          "geometry_hold requires a non-fitting below-minimum editor")
      |>.mapError (fun reason => s!"{context}: {reason}")

structure Sample where
  claim : Claim
  rows : Option Nat

private def sampleComplete (plan : Plan) (samples : List Sample) : Bool :=
  let literals := samples.filterMap fun sample => match sample.claim, sample.rows with
    | .unsubmitted text, some rows => some (text, rows)
    | _, _ => none
  let maximum := fun (text, _) => match plan.limit with
    | some limit => withinLimit text (some limit) && !withinLimit (text ++ "a") (some limit)
    | none => text.length == 4000
  literals.any (fun (_, rows) => rows == 1) && literals.any (fun (_, rows) => rows > 1) &&
    literals.any maximum

private def bracketedSample (plan : Plan) (operation : Operation) (text : String) : Bool :=
  match text.dropPrefix? plan.operationPrefix with
  | none => false
  | some body =>
    match selectStages (some plan) operation body.toString false none false,
        selectStages (some plan) operation body.toString true none false with
    | .error .plainLimitExceeded, .ok staged =>
      staged.framing == .bracketedPaste &&
        staged.literal.data == (plan.operationPrefix.toUTF8 ++ pasteOpen ++ body.toString.toUTF8 ++ pasteClose).data
    | _, _ => false

private def samples (captures : List Captured) (operation : Operation) (mux : Mux) : List Sample :=
  captures.flatMap (fun capture => (operationClaims capture operation mux).map
    (fun claim => ⟨claim, capture.text.map ComposerText.textRows⟩))

@[spec_entry] def checkPlanCitations (backend : Backend) (role : Role) (operation : Operation)
    (captures : List Captured) : Except String Unit := do
  let plan := submissionPlan backend role operation
  let multiplexers := [Mux.tmux, Mux.herdr]
  let memberSamples := multiplexers.flatMap (samples captures operation)
  if role == .member then
    require (sampleComplete plan memberSamples) "one-row, wrapped and maximum literals are required"
    if plan.framing == .bracketedPaste then
      require (memberSamples.any (fun sample => match sample.claim with
        | .unsubmitted text => bracketedSample plan operation text
        | _ => false)) "bracketed paste requires an above-limit retained literal"
    for capture in captures do
      require (capture.claims.any (fun record => record.operation == operation))
        s!"{capture.id}: citation has no record for operation"
  for mux in multiplexers do
    let group := samples captures operation mux
    let has := fun kind => group.any (fun sample => sample.claim.kind == kind)
    let label := s!"{mux.name} {operationName operation} measurement"
    if role == .member then
      require (["framing", "plain_limit", "post_submit", "unsubmitted_literal"].all has) label
    else
      require (sampleComplete plan group) s!"{label}: missing Director retained samples"
      for sample in group do
        if let .framing frame := sample.claim then
          require (frame == plan.framing) s!"{label}: Director framing differs"
      if plan.framing == .bracketedPaste then
        require (has "framing" && has "post_submit") s!"{label}: missing Director framing or post-submit"

end Evidence.Screens

attribute [guide_entry] Evidence.Screens.checkMeasurements Evidence.Screens.checkPlanCitations
