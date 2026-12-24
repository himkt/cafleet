import Spec.Cli

private def expectExact [DecidableEq α] [Repr α] (label : String) (actual expected : α) : IO Unit := do
  unless actual = expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

private def requireSuccess (label : String) (result : Except String α) : IO α :=
  match result with
  | .ok value => pure value
  | .error cause => throw <| IO.userError s!"{label}: {cause}"

private def asset (path : List String) (body : String) : Release.Entry :=
  ⟨path.map String.toUTF8, .file body.toUTF8⟩

private def modes : List String := (Backend.choices .opencode).map Prod.fst

private def releaseInputs : Release.Inputs := {
  version := "0.42.1"
  schema := "CREATE TABLE cafleet_database(singleton_id INTEGER, cafleet_version TEXT);".toUTF8
  skills := .ok [asset ["cafleet", "SKILL.md"] "skill"]
  presets := .ok ([asset ["codex", "cafleet.rules"] "codex rules"] ++
    modes.map (fun mode => asset ["opencode", mode ++ ".md"] ("preset " ++ mode)))
  extensions := .ok [asset ["opencode", "cafleet.ts"] "extension"]
  opencodeModes := modes }

private def stamp : Storage.WallTime := ⟨2026, 2, 3, 1, 2, 0, 0⟩
private def dbPath := "/r3/cafleet.db"
private def dbUrl := "sqlite:///" ++ dbPath
private def environment : Config.Environment := [("HOME", "/review-home".toUTF8)]

private def currentFile : Storage.FileObservation := .existing
  ⟨.readable, .ok 1128351299, .ok [⟨.table, "cafleet_database"⟩, ⟨.table, "messages"⟩],
    .ok (some (.text "0.42.1"))⟩

private def emptyFile : Storage.FileObservation := .existing
  ⟨.readable, .ok 0, .ok [], .ok none⟩

private def foreignFile : Storage.FileObservation := .existing
  ⟨.readable, .ok 1128351299, .ok [⟨.table, "cafleet_database"⟩], .ok (some (.text "foreign"))⟩

private def currentDatabase : Cli.DatabaseEvidence := {
  path := dbPath, preflight := currentFile, opened := currentFile, initialized := currentFile }

private def sampleMessage : Storage.MessageRow :=
  ⟨7, 2, 3, stamp.stamp, "queued", stamp.stamp, "test", 1, 1, some stamp.stamp⟩

private def host (database : Cli.DatabaseEvidence) (inputs : Release.Inputs := releaseInputs) :
    Cli.HostEvidence := {
  common := {
    release := inputs, environment, database := [database], wallTime := stamp
    canonicalExecutable := "/bin/cafleet", rows := { messages := [sampleMessage] }
    stdoutWrites := List.replicate 16 .written }
  setup := {}, messages := {}, control := {}, fleet := {}, member := {}
  doctor := {
    mux := ⟨[], .complete, .ok "", .ok (), .ok none, .ok false, .ok none⟩
    databaseIdentity := .error "no doctor command was supplied" } }

private def invoke (args : List String) (input : Cli.HostEvidence) : Cli.Transition :=
  Cli.runBytes ((["--database-url", dbUrl] ++ args).map String.toUTF8) input

private def failWithoutOutput (label diagnostic : String) (result : Cli.Transition) : IO Unit :=
  expectExact label (result.exitCode, result.missingEvidence, result.stdout.data, result.stderr.data)
    (1, none, #[], ("Error: " ++ diagnostic ++ "\n").toUTF8.data)

private def requests (result : Cli.Transition) : List (String × List String) :=
  result.effects.filterMap fun
    | .request operation arguments => some (operation, arguments)
    | _ => none

private def commits (result : Cli.Transition) : List String :=
  result.effects.filterMap fun
    | .commit operation => some operation
    | _ => none

private def checkLiveOpenFailure : IO Unit := do
  let database := { currentDatabase with opened := .failure (.sqlite "busy") }
  let result := invoke ["message", "show", "7"] (host database)
  failWithoutOutput "message show: live open failure retains its phase and path"
    "failed to open database at '/r3/cafleet.db': busy" result
  expectExact "message show: no query after a failed live open"
    ((requests result).any (fun item => item.1 == "read message")) false

#eval checkLiveOpenFailure

private def setupArgs (agent : String) : List String := ["setup", "--coding-agent", agent]

private def setupInvocation (agent : Config.Backend) : Release.SetupInvocation :=
  ⟨environment, some dbUrl, [agent], "/bin/cafleet"⟩

private def opencodePresetFiles (effects : List Release.SetupEffect) : List (String × String) :=
  effects.filterMap fun
    | .replace file => if file.path.startsWith "/review-home/.config/opencode/agents/" then
        some (file.path, String.fromUTF8Lossy file.bytes) else none
    | _ => none

private def expectedPresets : List (String × String) :=
  modes.map (fun mode => ("/review-home/.config/opencode/agents/" ++ mode ++ ".md", "preset " ++ mode))

private def checkOpencodeModes : IO Unit := do
  let embedded ← requireSuccess "embed release assets" (Release.embed releaseInputs)
  let good := Release.setupPlan releaseInputs embedded (setupInvocation .opencode) false
  expectExact "setup: complete registry installs presets in order"
    (good.error, opencodePresetFiles good.effects) (none, expectedPresets)
  for (label, selection) in [("omitted", []), ("reversed", modes.reverse)] do
    let inputs := { releaseInputs with opencodeModes := selection }
    let result := invoke (setupArgs "opencode") (host currentDatabase inputs)
    expectExact s!"CLI setup rejects {label} OpenCode modes with unchanged assets"
      (result.exitCode, result.missingEvidence) (1, none)
    let setupEffects := result.effects.filterMap fun
      | .setup effect => some effect
      | _ => none
    expectExact s!"CLI setup installs no preset from {label} modes" (opencodePresetFiles setupEffects) []

#eval checkOpencodeModes
