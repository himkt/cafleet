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
  expectExact label (result.exitCode, result.missingEvidence, result.stdout.data, String.fromUTF8? result.stderr)
    (1, none, #[], some ("Error: " ++ diagnostic ++ "\n"))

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
  let pragma := invoke ["message", "show", "7"] (host { currentDatabase with
    livePragmas := .error "denied" })
  failWithoutOutput "message show: configure the opened connection before querying"
    "failed to apply connection PRAGMAs: denied" pragma
  expectExact "message show: distinguish preflight and live connection settings"
    ((requests pragma).filter (fun entry => entry.1 == "configure database connection"))
    [("configure database connection", [dbPath, "read-only existing", "foreign_keys=ON", "busy_timeout=5000"]),
      ("configure database connection", [dbPath, "read-write existing", "foreign_keys=ON", "busy_timeout=5000"])]

#eval checkLiveOpenFailure

private def checkRawMessageRead : IO Unit := do
  let read (createdAt : Storage.Value) : Cli.DatabaseEvidence := { currentDatabase with
    messageReads := [(7, .ok (some [.integer 7, .integer 2, .integer 3, createdAt,
      .text "queued", .text stamp.stamp, .text "test"]))] }
  for format in [[], ["--json"]] do
    let command := ["message", "show", "7"] ++ format
    let corrupt := invoke command (host (read (.textBytes ⟨#[0x80]⟩)))
    failWithoutOutput "message show: invalid raw UTF-8 fails at the public field"
      "invalid stored value for messages.created_at: not valid UTF-8" corrupt
    expectExact "message show: database opens before the raw row decode"
      ((requests corrupt).map Prod.fst |>.filter (fun name => name == "open database" || name == "read message"))
      ["open database", "read message"]
    let valid := invoke command (host (read (.text stamp.stamp)))
    expectExact "message show: raw public columns ignore preview counters"
      (valid.exitCode, valid.missingEvidence, valid.stderr.data, valid.stdout.isEmpty) (0, none, #[], false)

#eval checkRawMessageRead

private def checkUnmarkedSchema : IO Unit := do
  let cases : List (Storage.SchemaObject × Storage.Classification) := [
    (⟨.table, "sqlitebackup"⟩, .incompatible),
    (⟨.table, "SQLITEbackup"⟩, .incompatible),
    (⟨.table, "sqlite"⟩, .incompatible),
    (⟨.table, "sqlite_sequence"⟩, .empty),
    (⟨.table, "SQLITE_SEQUENCE"⟩, .empty),
    (⟨.view, "cafleet_database"⟩, .empty)]
  for (object, expected) in cases do
    let observation : Storage.FileObservation := .existing ⟨.readable, .ok 0, .ok [object], .ok none⟩
    match Storage.classify releaseInputs.version observation with
    | .ok actual => expectExact s!"unmarked schema with {object.name}" actual expected
    | .error cause => throw <| IO.userError s!"unmarked schema with {object.name}: {repr cause}"

#eval checkUnmarkedSchema

private def checkWalSnapshot : IO Unit := do
  let database := { currentDatabase with snapshot := some {
    walBefore := some "w0", walAfterImmutable := some "w0", sharedIndex := true, sharedRead := .ok none
    copies := [{ mainBefore := "m0", mainAfter := "m0", walBefore := some "w0", walAfter := some "w1" },
      { elapsedMs := 10, mainBefore := "m0", mainAfter := "m0", walBefore := some "w1", walAfter := some "w1"
        schema := some foreignFile }] } }
  let result := invoke ["message", "show", "7"] (host database)
  failWithoutOutput "message show: the committed WAL snapshot determines compatibility"
    "database format is incompatible at '/r3/cafleet.db'; choose an empty database path and run 'cafleet setup'." result
  expectExact "message show: read-only source access and bounded private snapshot retry"
    (requests result)
    [("inspect database", [dbPath]), ("open database for read-only preflight", [dbPath]),
      ("configure database connection", [dbPath, "read-only existing", "foreign_keys=ON", "busy_timeout=5000"]),
      ("lock database main file shared", [dbPath, "5000"]),
      ("read database through read-only WAL index", [dbPath, "readonly_shm=1", "no checkpoint on close"]),
      ("create private database snapshot directory", ["0700"]),
      ("copy private database snapshot", [dbPath, "main", "wal if present"]),
      ("retry private database snapshot", [dbPath, "10"]),
      ("copy private database snapshot", [dbPath, "main", "wal if present"]),
      ("read private database snapshot", [dbPath, "read-only"]),
      ("bound database wait", [dbPath, "4990"]),
      ("restore database busy timeout", [dbPath, "5000"]),
      ("remove private database snapshot directory", [])]
  expectExact "message show: incompatible preflight records no commit" (commits result) []

#eval checkWalSnapshot

private def setupArgs (agent : String) : List String := ["setup", "--coding-agent", agent]

private def setupPhases (result : Cli.Transition) : List String :=
  (requests result).map Prod.fst |>.filter (fun name => ["begin setup transaction", "classify locked setup database",
    "initialize database schema", "insert database version", "commit setup transaction", "roll back setup transaction"].contains name)

private def checkSetupTransaction : IO Unit := do
  let observed := { currentDatabase with preflight := emptyFile, opened := emptyFile }
  let first := invoke (setupArgs "claude") (host { observed with initialization := some { locked := emptyFile } })
  expectExact "setup: first caller creates schema only inside the immediate transaction"
    (first.exitCode, first.missingEvidence, commits first, setupPhases first)
    (0, none, ["setup schema"], ["begin setup transaction", "classify locked setup database", "initialize database schema",
      "insert database version", "commit setup transaction"])
  let some (path, committed) := first.initializedDatabase
    | throw <| IO.userError "setup: successful first commit omitted the durable database"
  expectExact "setup: commit records the selected database path" path dbPath
  match Storage.classify releaseInputs.version committed with
  | .ok status => expectExact "setup: commit records a compatible schema" status .current
  | .error cause => throw <| IO.userError s!"setup: committed schema could not be read: {repr cause}"
  let second := invoke (setupArgs "claude") (host { observed with initialization := some { locked := committed } })
  expectExact "setup: second caller sees the first caller's commit under the lock"
    (second.exitCode, second.missingEvidence, commits second, setupPhases second, second.initializedDatabase.isNone)
    (0, none, [], ["begin setup transaction", "classify locked setup database", "roll back setup transaction"], true)
  expectExact "setup: serialized callers report different outcomes"
    ((String.fromUTF8? first.stdout).any (·.startsWith "Initialized database at /r3/cafleet.db.\n"),
      (String.fromUTF8? second.stdout).any (·.startsWith "Database already initialized at /r3/cafleet.db.\n"))
    (true, true)
  let failures : List (String × Cli.DatabaseInitializationEvidence × List String) := [
      ("version insert", { locked := emptyFile, insertVersion := .error "disk full" },
        ["begin setup transaction", "classify locked setup database", "initialize database schema", "insert database version",
          "roll back setup transaction"]),
      ("commit", { locked := emptyFile, commit := .error "disk full" },
        ["begin setup transaction", "classify locked setup database", "initialize database schema", "insert database version",
          "commit setup transaction", "roll back setup transaction"])]
  for (label, evidence, phases) in failures do
    let failed := invoke (setupArgs "claude") (host { observed with initialization := some evidence })
    failWithoutOutput s!"setup: {label} failure" "database initialization failed: disk full" failed
    expectExact s!"setup: {label} failure rolls back without committing"
      (setupPhases failed, commits failed, failed.initializedDatabase.isNone) (phases, [], true)
    expectExact s!"setup: {label} failure leaves installation untouched"
      (failed.effects.any fun | .setup _ => true | _ => false) false
  let invalid := invoke (setupArgs "claude") (host { observed with initialized := foreignFile })
  failWithoutOutput "setup: invalid installed schema fails before commit"
    "database format is incompatible at '/r3/cafleet.db'; choose an empty database path and run 'cafleet setup'." invalid
  expectExact "setup: incompatible revalidation preserves no durable schema write"
    (setupPhases invalid, commits invalid, invalid.initializedDatabase.isNone)
    (["begin setup transaction", "classify locked setup database", "initialize database schema", "insert database version",
      "roll back setup transaction"], [], true)

#eval checkSetupTransaction

private def setupInvocation (agent : Config.Backend) : Release.SetupInvocation :=
  ⟨environment, some dbUrl, [agent], .ok "/bin/cafleet"⟩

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
    failWithoutOutput s!"CLI setup rejects {label} OpenCode modes with unchanged assets"
      "OpenCode preset modes differ from the launch policy registry" result
    let setupEffects := result.effects.filterMap fun
      | .setup effect => some effect
      | _ => none
    expectExact s!"CLI setup installs no preset from {label} modes" (opencodePresetFiles setupEffects) []

#eval checkOpencodeModes

private def changedTargets (effects : List Release.SetupEffect) (path : String) : List String :=
  effects.filterMap fun
    | .removeTarget name => if name == path then some "remove" else none
    | .replace file => if file.path == path then some "replace" else none
    | _ => none

private def targetFile (targets : List Release.SetupTarget) (path : String) : Option (Array UInt8) := do
  let entry ← targets.find? (·.path == path)
  match entry.kind with
  | .file bytes => some bytes.data
  | _ => none

private def checkSetupSymlink : IO Unit := do
  let embedded ← requireSuccess "embed release assets" (Release.embed releaseInputs)
  let path := "/review-home/.codex/rules/cafleet.rules"
  let referent := "/operator/keep.rules"
  let original := "operator-owned bytes".toUTF8
  let directories := ["/review-home", "/review-home/.codex", "/review-home/.codex/rules", "/operator"]
  let targets : List Release.SetupTarget :=
    directories.map (fun directory => ⟨directory, .directory⟩) ++
      [⟨path, .symlink referent⟩, ⟨referent, .file original⟩]
  let setup := setupInvocation .codex
  let successful := Release.setupPlan releaseInputs embedded setup false none targets
  expectExact "setup: unlink the preset symlink before creating its replacement"
    (successful.error, changedTargets successful.effects path, targetFile successful.targets path,
      targetFile successful.targets referent)
    (none, ["remove", "replace"], some "codex rules".toUTF8.data, some original.data)
  let replacement : Release.SetupEffect := .replace ⟨path, "codex rules".toUTF8⟩
  let some atWrite := (successful.effects.zipIdx.find? (fun pair => pair.1 == replacement)).map Prod.snd
    | throw <| IO.userError "setup: successful install omitted the preset write"
  let interrupted := Release.setupPlan releaseInputs embedded setup false
    (some ⟨atWrite, replacement, "disk full"⟩) targets
  expectExact "setup: completed unlink survives a later failed write"
    (interrupted.error, changedTargets interrupted.effects path,
      interrupted.targets.any (·.path == path), targetFile interrupted.targets referent)
    (some s!"failed to install preset into {path}: disk full", ["remove"], false, some original.data)

#eval checkSetupSymlink

private def checkExecutableResolutionFailure : IO Unit := do
  let record := "/review-home/.config/opencode/plugins/cafleet.executable"
  let plugin := "/review-home/.config/opencode/plugins/cafleet.ts"
  let targets : List Release.SetupTarget := [⟨record, .file "/old/bin/cafleet\n".toUTF8⟩]
  let cause := "Permission denied (os error 13)"
  let setupHost := host currentDatabase
  let result := invoke (setupArgs "opencode") { setupHost with
    common := { setupHost.common with executableResolutionError := some cause }
    setup := { setupHost.setup with initialTargets := targets } }
  expectExact "setup: running-executable resolution failure preserves the operation and OS cause"
    (result.exitCode, result.missingEvidence, String.fromUTF8? result.stderr)
    (1, none, some s!"Error: failed to install extension into {record}: cannot resolve the running cafleet: {cause}\n")
  let effects := result.effects.filterMap fun | .setup effect => some effect | _ => none
  let installed := effects.filterMap fun
    | .replace file => if file.path == plugin then some file.bytes.data else none
    | _ => none
  expectExact "setup: plugin write completes before executable resolution" installed ["extension".toUTF8.data]
  expectExact "setup: resolving the executable fails before removing the existing record"
    (changedTargets effects record) []
  let final ← requireSuccess "replay completed setup effects" (Release.applySetupEffects targets effects)
  expectExact "setup: existing executable record survives resolution failure"
    (targetFile final record) (some "/old/bin/cafleet\n".toUTF8.data)

#eval checkExecutableResolutionFailure
