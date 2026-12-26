import Spec

open System (FilePath)

private def readUtf8 (path : FilePath) : IO String := do
  let bytes ← IO.FS.readBinFile path
  let some source := String.fromUTF8? bytes
    | throw <| IO.userError s!"{path}: invalid UTF-8"
  pure source

private def readScreens (directory : FilePath) : IO (List (String × String)) := do
  let entries ← directory.readDir
  let entries := entries.qsort (fun left right => left.fileName < right.fileName)
  let files ← entries.toList.filterMapM fun entry => do
    if entry.path.extension != some "json" then
      return none
    let some stem := entry.path.fileStem
      | throw <| IO.userError s!"{entry.path}: missing screen filename stem"
    let source ← readUtf8 entry.path
    return some (stem, source)
  pure files

private def requireReplay (vectorPath screenDirectory : FilePath)
    (result : Except String (Nat × Nat)) : IO (Nat × Nat) := do
  match result with
  | .ok counts => pure counts
  | .error reason =>
    for (stage, path) in [("vectors: ", vectorPath), ("screens: ", screenDirectory)] do
      if reason.startsWith stage then
        throw <| IO.userError s!"{path}: {(reason.drop stage.length).toString}"
    throw <| IO.userError s!"Evidence.check returned an unclassified error: {reason}"

private def requireRejection (label : String) (result : Except String Nat) : IO Unit :=
  match result with
  | .error _ => pure ()
  | .ok count => throw <| IO.userError s!"{label}: expected rejection, replayed {count}"

private def checkNegativeControls (vectorPath screenDirectory : FilePath) (vectors : String)
    (screens : List (String × String)) : IO Unit := do
  requireRejection s!"{vectorPath}: trailing invalid JSON control"
    (Evidence.checkVectors (vectors ++ "\n!"))
  let (stem, source) :: remaining := screens
    | throw <| IO.userError s!"{screenDirectory}: expected a screen file for negative controls"
  requireRejection s!"{screenDirectory / (stem ++ ".json")}: trailing invalid JSON control"
    (Evidence.checkScreens ((stem, source ++ "\n!") :: remaining))
  requireRejection s!"{screenDirectory}: omitted {stem}.json control"
    (Evidence.checkScreens remaining)

private def checkMutatedScreen (screens : List (String × String)) (backend : Detector.Backend)
    (id : String) (row : Nat) (original replacement rule : String) (answer : Option String) :
    Except String Unit := do
  let some (_, source) := screens.find? (·.1 == backend.name)
    | throw s!"{backend.name}: recording corpus missing"
  let corpus ← Evidence.Screens.decodeCorpus backend source
  let some (_, raw) := corpus.screens.find? (·.1 == id)
    | throw s!"{id}: recording missing"
  let recording ← Evidence.Screens.decodeRecording raw
  let some originalRow := recording.lines[row]?
    | throw s!"{id}: missing row {row}"
  let changedRow := originalRow.replace original replacement
  if originalRow == changedRow then throw s!"{id}: mutation did not change row {row}"
  let changedRows := recording.lines.set! row changedRow
  let changed := Lean.Json.mkObj ((← Evidence.Screens.objectFields recording.raw).map fun (key, value) =>
    (key, if key == "lines" then Lean.toJson changedRows else value))
  for (label, value, expected) in [("original", recording.raw, true), ("mutated", changed, false)] do
    let screen ← Detector.Screen.decode value
    let observation := Detector.observeScreen backend screen
    let observed ← (← observation.getObjVal? "observe").getObjVal? "rule_id" >>= Lean.Json.getStr?
    if (observed == rule) != expected then throw s!"{id} {label}: unexpected rule {observed}"
    if let some answer := answer then
      let answers ← observation.getObjVal? "answers"
      if (answers.getObjVal? answer).isOk != expected then
        throw s!"{id} {label}: unexpected answer authority for {answer}"

private def checkPairedScreenMutations (screens : List (String × String)) : IO Unit := do
  let result := do
    checkMutatedScreen screens .codex "codex-0.171.0-preview-stalls-goal-staged-tmux-120-1"
      43 "(0s)" "(0x)" "codex-composer-text" none
    checkMutatedScreen screens .opencode "opencode-2.2.7-allow-pre-stage-tmux-120-1"
      23 "█" "X" "opencode-shell-permission" (some "opencode-shell-allow-once")
  match result with
  | .ok () => pure ()
  | .error reason => throw <| IO.userError reason

def main (args : List String) : IO Unit := do
  let [vectorFile, screenDirectory] := args
    | throw <| IO.userError "usage: lean --run check/Replay.lean VECTOR_FILE SCREEN_DIRECTORY"
  let vectors ← readUtf8 vectorFile
  let screens ← readScreens screenDirectory
  let (vectorCount, screenCount) ← requireReplay vectorFile screenDirectory
    (Evidence.check vectors screens)
  checkNegativeControls vectorFile screenDirectory vectors screens
  checkPairedScreenMutations screens
  IO.println s!"Replayed {vectorCount} terminal vectors and {screenCount} native screens"
