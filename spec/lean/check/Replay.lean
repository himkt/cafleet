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

private def requireReplay (path : FilePath) (result : Except String Nat) : IO Nat :=
  match result with
  | .ok count => pure count
  | .error reason => throw <| IO.userError s!"{path}: {reason}"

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

def main (args : List String) : IO Unit := do
  let [vectorFile, screenDirectory] := args
    | throw <| IO.userError "usage: lean --run check/Replay.lean VECTOR_FILE SCREEN_DIRECTORY"
  let vectors ← readUtf8 vectorFile
  let vectorCount ← requireReplay vectorFile (Evidence.checkVectors vectors)
  let screens ← readScreens screenDirectory
  let screenCount ← requireReplay screenDirectory (Evidence.checkScreens screens)
  checkNegativeControls vectorFile screenDirectory vectors screens
  IO.println s!"Replayed {vectorCount} terminal vectors and {screenCount} native screens"
