import Spec.Cli
import ReviewSupport

open ReviewSupport

private def asset (path : List String) (body : String) : Release.Entry :=
  ⟨path.map String.toUTF8, .file body.toUTF8⟩

private def modes : List String := (Backend.choices .opencode).map Prod.fst

private def releaseInputs : Release.Inputs := {
  version := "0.46.0"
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
    .ok (some (.text "0.46.0"))⟩

private def emptyFile : Storage.FileObservation := .existing
  ⟨.readable, .ok 0, .ok [], .ok none⟩

private def foreignFile : Storage.FileObservation := .existing
  ⟨.readable, .ok 1128351299, .ok [⟨.table, "cafleet_database"⟩], .ok (some (.text "0.45.0"))⟩

private def currentDatabase : Cli.DatabaseEvidence := {
  path := dbPath, preflight := currentFile, opened := currentFile, initialized := currentFile
  liveRead := some currentFile }

private def sampleMessage : Storage.MessageRow :=
  ⟨7, 2, 3, stamp.stamp, "queued", stamp.stamp, "test", some stamp.stamp⟩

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

private def checkLiveOpenFailure : IO Unit := do
  let database := { currentDatabase with opened := .failure (.sqlite "busy") }
  let result := invoke ["message", "show", "7"] (host database)
  failWithoutOutput "message show: live open failure retains its phase and path"
    "failed to open database at '/r3/cafleet.db': busy" result
  expectExact "message show: no query after a failed live open"
    ((cliRequests result).any (fun item => item.1 == "read message")) false
  let pragma := invoke ["message", "show", "7"] (host { currentDatabase with
    livePragmas := .error "denied" })
  failWithoutOutput "message show: configure the opened connection before querying"
    "failed to apply connection PRAGMAs: denied" pragma
  expectExact "message show: distinguish preflight and live connection settings"
    ((cliRequests pragma).filter (fun entry => entry.1 == "configure database connection"))
    [("configure database connection", [dbPath, "read-only existing", "foreign_keys=ON", "busy_timeout=5000"]),
      ("configure database connection", [dbPath, "read-write existing", "foreign_keys=ON", "busy_timeout=5000"])]

#eval checkLiveOpenFailure

private def checkOldDatabaseRefusal : IO Unit := do
  let base := host { currentDatabase with preflight := foreignFile, opened := foreignFile }
  let result := invoke ["message", "send", "--from-member-id", "2", "--to-member-id", "3", "ready"] base
  expectExact "v0.46.0 refuses an explicit v0.45.0 database before mutating its history"
    (result.exitCode, result.missingEvidence, cliCommits result, result.storage.messages)
    (1, none, [], base.common.rows.messages)
  expectExact "version refusal leaves the existing database unopened for writes"
    ((cliRequests result).any fun request => request.1 == "open database" ||
      request.1 == "begin SQLite transaction") false

#eval checkOldDatabaseRefusal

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
      ((cliRequests corrupt).map Prod.fst |>.filter (fun name => name == "open database" || name == "read message"))
      ["open database", "read message"]
    let valid := invoke command (host (read (.text stamp.stamp)))
    expectExact "message show: exact public row is readable"
      (valid.exitCode, valid.missingEvidence, valid.stderr.data, valid.stdout.isEmpty) (0, none, #[], false)

#eval checkRawMessageRead

private def checkMessageAssociation : IO Unit := do
  let identity : Lifecycle.DatabaseIdentity := ⟨dbPath, "0123456789abcdef0123456789abcdef", ⟨1, 2⟩⟩
  let nonce := String.ofList (List.replicate 64 'a')
  let owner : Lifecycle.Ownership := ⟨identity, 9, 4, .runner, ⟨5, "runner"⟩, ⟨1, 6⟩, ⟨1, 7⟩, nonce⟩
  let run : Events.Run := ⟨owner, 2, 1, 3, "codex", some "0.177.3", .running, none, none, none⟩
  let context : Events.Context := ⟨owner, identity, .live, ⟨1, 1, 3, true, true, true⟩, [], ⟨27, 1, 7⟩⟩
  let evidence ← succeed "message association lifecycle evidence"
    (Events.lifecycleEvidence run "runner-lifecycle" 0)
  let (durable, event, _) ← succeed "persist an event and its associated message"
    (Events.persist ⟨run, [], [], [], []⟩ context ⟨9, 1, stamp.stamp, evidence, .exited (some 0) none⟩)
  let read (body : String) (selected : Lifecycle.DatabaseIdentity) (runtime : List Events.State) :=
    let base := host { currentDatabase with
      identity := some selected
      messageReads := [(7, .ok (some [.integer 7, .integer 2, .integer 3, .text stamp.stamp,
        .text "queued", .text stamp.stamp, .text body]))] }
    let rows := { base.common.rows with
      fleets := [⟨1, "fleet", stamp.stamp, none, some 3, 0⟩]
      members := [⟨2, 1, "worker", stamp.stamp, "active", ""⟩, ⟨3, 1, "director", stamp.stamp, "active", ""⟩]
      messages := [{ sampleMessage with text := body, previewReservedAt := none }] }
    invoke ["message", "show", "7", "--json"] { base with common := { base.common with runtime, rows } }
  let expected (eventId : String) :=
    "{\"message\":{\"message_id\":7,\"from_member_id\":2,\"to_member_id\":3,\"created_at\":\"" ++
      stamp.stamp ++ "\",\"status_state\":\"queued\",\"status_timestamp\":\"" ++ stamp.stamp ++
      "\",\"text\":" ++ Lean.Json.compress (.str event.payload) ++ ",\"event_id\":" ++ eventId ++ "}}\n"
  for (runtime, eventId) in [([durable], "27"), ([], "null")] do
    let result := read event.payload identity runtime
    expectExact "message show: only the verified durable link supplies the final JSON field"
      (result.exitCode, String.fromUTF8? result.stdout) (0, some (expected eventId))
  for (body, selected) in [(event.payload ++ " ", identity),
      (event.payload, { identity with instanceId := "fedcba9876543210fedcba9876543210" })] do
    let result := read body selected [durable]
    expectExact "message show: altered bytes or a copied database identity emit no record"
      (result.exitCode, result.missingEvidence, result.stdout.isEmpty) (1, none, true)

#eval checkMessageAssociation

private def checkFlatDoctor : IO Unit := do
  let checks : List Cli.Doctor.Check := [⟨"database", .ok, "/cafleet.db"⟩,
    ⟨"codex.skills", .warn, "line one\r\nline two"⟩]
  let text ← succeed "render flat doctor text" (Formatting.render (Cli.Doctor.render checks false))
  expectExact "doctor lists checks in order and escapes line breaks in text"
    (String.fromUTF8? text) (some "ok database: /cafleet.db\nwarn codex.skills: line one\\r\\nline two\n")
  let json ← succeed "render flat doctor JSON" (Formatting.render (Cli.Doctor.render checks true))
  expectExact "doctor JSON is the same ordered list of checks"
    (String.fromUTF8? json)
    (some (r#"[{"name":"database","status":"ok","detail":"/cafleet.db"},{"name":"codex.skills","status":"warn","detail":"line one\r\nline two"}]"# ++ "\n"))
  let base := host { currentDatabase with preflight := foreignFile }
  let run (terminal : Bool) :=
    let common := { base.common with
      environment := environment ++ [("TERM", "xterm-256color".toUTF8)]
      stdoutTerminal := terminal }
    invoke ["doctor"] { base with common }
  let pipe := run false
  let terminal := run true
  expectExact "doctor writes the same bytes and error status to a terminal and a pipe"
    (terminal.stdout.data, terminal.stderr.data, terminal.exitCode, terminal.missingEvidence)
    (pipe.stdout.data, pipe.stderr.data, 1, none)
  let output := String.fromUTF8Lossy terminal.stdout
  expectExact "doctor output starts with the first flat check and contains no ANSI controls"
    (output.startsWith "error multiplexer: ", output.contains '\x1b') (true, false)

#eval checkFlatDoctor

private def checkMessageStatementFailure : IO Unit := do
  let base := host currentDatabase
  let rows : Storage.Rows := { base.common.rows with
    fleets := [⟨1, "fleet", stamp.stamp, none, some 2, 0⟩]
    members := [⟨2, 1, "sender", stamp.stamp, "active", ""⟩, ⟨3, 1, "recipient", stamp.stamp, "active", ""⟩]
    messageSequence := 7 }
  let args := ["message", "send", "--from-member-id", "2", "--to-member-id", "3", "new message"]
  let input := { base with common := { base.common with rows } }
  let cases : List (String × Cli.MessageStatementFailure × String × Bool × Bool) := [
    ("missing table", .active (.storage (.sqlite "no such table: messages")) (.ok ()),
      "database error: no such table: messages", true, false),
    ("active statement failure", .active (.storage (.sqlite "message insert failed")) (.ok ()),
      "database error: message insert failed", true, false),
    ("automatic rollback", .rolledBack (.storage (.sqlite "message insert failed")),
      "database error: message insert failed", false, false),
    ("cleanup failure", .active (.storage (.sqlite "message insert failed"))
        (.error (.storage (.sqlite "Invalid parameter name: rollback fault"))),
      "database error: message insert failed\nfailed to roll back message transaction: database error: Invalid parameter name: rollback fault",
      true, true)]
  for (label, failure, diagnostic, rollbackRequested, unconfirmed) in cases do
    let result := invoke args { input with messages := { beginWrite := some (.ok ()), statement := some (.error failure) } }
    failWithoutOutput label diagnostic result
    let phases := (cliRequests result).map Prod.fst |>.filter fun name =>
      ["begin SQLite transaction", "validate and insert message", "commit SQLite transaction",
        "roll back SQLite transaction"].contains name
    expectExact s!"{label}: ordered requests and no output or commit"
      (phases, result.stdoutAttempts, cliCommits result)
      (["begin SQLite transaction", "validate and insert message"] ++
        (if rollbackRequested then ["roll back SQLite transaction"] else []), 0, [])
    expectExact s!"{label}: rollback certainty" result.messageRollbackUnconfirmed unconfirmed
    if !unconfirmed then
      expectExact s!"{label}: preserved message rows and sequence"
        (result.storage.messages, result.storage.messageSequence) (rows.messages, rows.messageSequence)
  let ready := { input with messages := {
    beginWrite := some (.ok ()), statement := some (.ok ()), commit := some .confirmed } }
  let retry := invoke args ready
  expectExact "message retry: one new committed row after the preserved message"
    (retry.exitCode, retry.missingEvidence, cliCommits retry, retry.storage.messages.map (·.text))
    (0, none, ["message send"], [sampleMessage.text, "new message"])
  expectExact "text send acknowledges the queued row by ID and timestamp"
    (String.fromUTF8? retry.stdout)
    (some s!"Message sent.\n[8 | from:2 | {stamp.stamp}]\n")
  let json := invoke (args ++ ["--json"]) ready
  expectExact "JSON send includes the queued body and metadata"
    (json.exitCode, String.fromUTF8? json.stdout)
    (0, some ("{\"message\":{\"message_id\":8,\"from_member_id\":2,\"to_member_id\":3,\"created_at\":\"" ++
      stamp.stamp ++ "\",\"status_state\":\"queued\",\"status_timestamp\":\"" ++ stamp.stamp ++ "\",\"text\":\"new message\"}}\n"))

#eval checkMessageStatementFailure

private def checkDirectorRegistration : IO Unit := do
  for argv in [["codex"], ["codex", "--model", "M", "--no-daemon"]] do
    expectExact "the same verified Codex executable accepts local launch options"
      (Backend.directorLaunchEligible .codex "local" "local" argv) true
  let launch : Broker.LaunchIdentity := ⟨"launch", dbPath, "native", "main", "/tmux",
    "tmux", "codex", "@1", "%5"⟩
  let session : Storage.DirectorSession := ⟨launch.generation, launch.database, launch.paneId,
    some launch.nativeGeneration, none, none⟩
  let before : Storage.Rows := { sessions := [session] }
  let boot ← succeed "allocate Director fleet"
    ((Broker.allocateFleet before "fleet" stamp.stamp).mapError fun cause => reprStr cause)
  let context := (launch.session, launch.windowId, launch.paneId)
  for label in ["", "main\r\nnext"] do
    let (after, created) ← succeed "bind Director with observed label"
      ((Broker.registerFleet before boot launch label (some context)).mapError fun cause => reprStr cause)
    expectExact s!"Director stores the exact label {repr label} at ordinal zero"
      (created.placement.ordinal, created.placement.pane.map (·.windowName),
        after.placements.map (·.windowName), after.sessions.map (·.fleet))
      (0, some label, [some label], [some boot.id])
  let moved := some (launch.session, "@2", launch.paneId)
  match Broker.registerFleet before boot launch "main" moved with
  | .error cause =>
    expectExact "Director refuses a changed pane context" cause (.paneContext context moved)
  | .ok _ => throw (IO.userError "Director accepted a changed pane context")

#eval checkDirectorRegistration

private def checkDirectorRetirement : IO Unit := do
  let reserved := "2026-02-03T01:02:10+00:00"
  let attempted := "2026-02-03T01:02:15+00:00"
  let placement : Storage.PlacementRow :=
    ⟨2, "main", "/tmux", "tmux", "codex", 0, some "@1", some "main", some "%5", "left"⟩
  let director : Storage.MemberRow := ⟨2, 1, "director", stamp.stamp, "active", ""⟩
  let livePlacement ← succeed "decode Director placement with its registered timestamp"
    ((Storage.decodePlacement director placement).mapError (fun cause => s!"{repr cause}"))
  let session : Storage.DirectorSession := ⟨"launch", dbPath, "%5", some "native", some 1, none⟩
  let head : Storage.MessageRow := { sampleMessage with
    sender := 3, recipient := 2, previewReservedAt := some reserved }
  let successor : Storage.MessageRow := { head with
    id := 8, text := "successor", previewReservedAt := none }
  let rows : Storage.Rows := {
    fleets := [⟨1, "fleet", stamp.stamp, none, some 2, 0⟩]
    members := [director, ⟨3, 1, "worker", stamp.stamp, "active", ""⟩]
    placements := [placement], sessions := [session], messages := [head, successor] }
  let base := host currentDatabase
  let input := { base with common := { base.common with
    rows, environment := environment ++ [("TMUX", "tmux".toUTF8)], stdinTerminal := true, stdoutTerminal := true } }
  let retired (time : String) : Storage.MessageRow := { head with
    status := "uncertain", statusTimestamp := time, previewReservedAt := none }
  let launch : Cli.Fleet.LaunchEvidence := {
    executables := [("/bin/codex", .usable)], prepare := .ok (), rawMode := .ok (), terminalSize := .ok (5, 40)
    spawn := .ok 20, turns := [{ monotonicMs := 1, childExit := some (.exited 0), childEOF := true }],
    wrapperGeneration := some "launch" }
  let attempt : Queue.Attempt := ⟨⟨2, 7, reserved⟩, attempted⟩
  let changedPane := { livePlacement with pane := some ⟨"@1", "main", "%9"⟩ }
  let launchCases : List (String × Cli.Fleet.LaunchEvidence × String) := [
    ("no live attempt", launch, reserved),
    ("matching live attempt", { launch with sessionPreviewAttempt := some (livePlacement, attempt) }, attempted),
    ("changed pane", { launch with sessionPreviewAttempt := some (changedPane, attempt) }, reserved)]
  for (label, evidence, time) in launchCases do
    let result := invoke ["launch", "--", "/bin/codex"] { input with fleet := { launch := some evidence } }
    expectExact s!"launch {label}: report the retired head after commit"
      (result.exitCode, result.missingEvidence, String.fromUTF8? result.stderr)
      (0, none, some "Director message 7: preview delivery uncertain after session removal\n")
    expectExact s!"launch {label}: commit session removal and clear the head"
      (cliCommits result, result.storage.sessions.isEmpty, result.storage.messages)
      (["remove Director session"], true, [retired time, successor])
  let failedLaunch := invoke ["launch", "--", "/bin/codex"] { input with fleet := { launch := some {
    launch with sessionRemoval := .error "injected session removal failure" } } }
  expectExact "launch: failed session removal reports only cleanup failure"
    (failedLaunch.exitCode, failedLaunch.missingEvidence, String.fromUTF8? failedLaunch.stderr)
    (0, none, some "Director session cleanup failed: injected session removal failure\n")
  expectExact "launch: failed session removal preserves the bound session and reserved head"
    (cliCommits failedLaunch, failedLaunch.storage.sessions.map (·.fleet), failedLaunch.storage.messages)
    ([], [some 1], rows.messages)

  let canonical := Except.ok dbPath
  let pane ← succeed "Director pane lock path" (Multiplexer.Lock.path (.pane "tmux" "main" "%5") canonical)
  let layout ← succeed "fleet layout lock path" (Multiplexer.Lock.path (.fleet 1) canonical)
  let delete : Cli.Fleet.DeleteEvidence := {
    canonicalDatabase := canonical, now := 0, signalMask := ⟨0, []⟩, maskSetup := .ok ()
    rounds := [⟨.unchanged, [⟨pane.filename, 0, .held 10, none⟩]⟩]
    layoutLock := [⟨layout.filename, 0, .held 11, none⟩], preflight := .ok ()
    cleanup := [], finalCommit := .ok () }
  let args := ["fleet", "delete", "1", "--json"]
  let failedDelete := invoke args { input with fleet := { delete := some {
    delete with finalCommit := .error "injected fleet finalization failure" } } }
  failWithoutOutput "fleet delete: failed commit emits no retirement warning" "injected fleet finalization failure" failedDelete
  expectExact "fleet delete: failed commit preserves the bound session and reserved head"
    (cliCommits failedDelete, failedDelete.storage.sessions.map (·.fleet), failedDelete.storage.messages)
    ([], [some 1], rows.messages)
  let deleted := invoke args { input with fleet := { delete := some delete } }
  expectExact "fleet delete: committed retirement reports the retired ID"
    (deleted.exitCode, deleted.missingEvidence, String.fromUTF8? deleted.stderr)
    (0, none, some "Director message 7: preview delivery uncertain after fleet deletion\n")
  expectExact "fleet delete: committed retirement detaches the Director and preserves the successor"
    (cliCommits deleted, deleted.storage.sessions.map (·.fleet), deleted.storage.messages)
    (["fleet deregistration"], [none], [retired reserved, successor])
  let noWorkers := invoke args { input with fleet := { delete := some {
    delete with preflight := .error "multiplexer executable missing" } } }
  expectExact "fleet delete: no concrete workers need multiplexer preflight"
    (noWorkers.exitCode, noWorkers.missingEvidence, cliCommits noWorkers,
      (cliRequests noWorkers).any (·.1 == "preflight fleet multiplexer"))
    (0, none, ["fleet deregistration"], false)
  let refreshed := { rows with placements := [{ placement with windowName := some "renamed" }] }
  let staleRetry (atMs : Nat) : Cli.Fleet.DeleteEvidence := { delete with
    rounds := [⟨.fresh refreshed [], [⟨pane.filename, 0, .held 10, none⟩]⟩,
      ⟨.unchanged, [⟨pane.filename, atMs, .held 12, none⟩]⟩]
    layoutLock := [⟨layout.filename, atMs, .held 11, none⟩] }
  let retried := invoke args { input with fleet := { delete := some (staleRetry 50) } }
  expectExact "fleet delete: a stale acquired identity releases its lock before retrying at 50 ms"
    (retried.exitCode, retried.missingEvidence, cliCommits retried,
      (cliRequests retried).filter (fun entry => entry.1 == "wait for fleet placement retry"))
    (0, none, ["fleet deregistration"], [("wait for fleet placement retry", ["50"])])
  let early := invoke args { input with fleet := { delete := some (staleRetry 49) } }
  expectExact "fleet delete: a premature stale retry issues no second flock and commits nothing"
    (early.completeEvidence, (cliRequests early).countP (·.1 == "flock lock descriptor"), cliCommits early)
    (false, 1, [])
  let worker : Storage.PlacementRow :=
    { placement with member := 3, paneId := some "%6" }
  let workerRows := { rows with placements := [placement, worker] }
  let late := invoke args { input with fleet := { delete := some {
    delete with finalRead := .fresh workerRows [] } } }
  failWithoutOutput "fleet delete: late placement before finalization blocks retirement"
    "fleet 1 placement or runtime ownership changed during cleanup; fleet was not deleted." late
  expectExact "fleet delete: preserve the new placement and the untouched reserved head"
    (cliCommits late, late.storage.placements.map (·.paneId), late.storage.messages, late.storage.sessions.map (·.fleet))
    ([], [some "%5", some "%6"], rows.messages, [some 1])
  let workerLock ← succeed "worker pane lock path"
    (Multiplexer.Lock.path (.pane "tmux" "main" "%6") canonical)
  let closeArgv := ["tmux", "-S", "/tmux", "kill-pane", "-t", "%6"]
  let closeContext := ["tmux", "-S", "/tmux", "display-message", "-p", "-t", "%6",
    "#{session_name}|#{window_id}|#{pane_id}"]
  let contextArgv := ["tmux", "-S", "/tmux", "display-message", "-p", "-t", "%5",
    "#{session_name}|#{window_id}|#{pane_id}"]
  let restoreArgv := ["tmux", "-S", "/tmux", "list-panes", "-t", "@1", "-F",
    "#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_height}"]
  let observe argv raw : Multiplexer.HostObservation :=
    ⟨⟨argv, some 5000, true⟩, 0, .aggregate (.succeeded raw)⟩
  let cleanup : Cli.Fleet.MemberCleanup := {
    ownerProcess := .ok .absent, shutdown := .ok .confirmed, recovered := .ok .incomplete
    close := [observe closeContext "main|@1|%6\n".toUTF8, observe closeArgv ByteArray.empty]
    finalize := .ok ()
    restore := [observe contextArgv "main|@1|%5\n".toUTF8,
      observe restoreArgv "%5|0|0|80|24|24\n".toUTF8] }
  let locks : List Cli.Fleet.LockObservation :=
    [⟨pane.filename, 0, .held 10, none⟩, ⟨workerLock.filename, 0, .held 12, none⟩]
  let deleteWithWorker := { delete with
    rounds := [⟨.unchanged, locks.mergeSort (fun a b => a.path ≤ b.path)⟩]
    cleanup := [(3, cleanup)], finalCommit := .error "injected fleet finalization failure" }
  let workerInput := { input with common := { input.common with rows := workerRows } }
  let missing := invoke args { workerInput with fleet := { delete := some {
    deleteWithWorker with preflight := .error "multiplexer executable missing" } } }
  failWithoutOutput "fleet delete: preflight failure stops before worker cleanup"
    "multiplexer executable missing" missing
  expectExact "fleet delete: preflight fails once on the Director server before shutdown, recovery or effects"
    ((cliRequests missing).filter (fun entry => [
      "preflight fleet multiplexer", "revalidate member before cleanup", "request runner shutdown",
      "recover member run", "multiplexer command"
      ].contains entry.1), cliCommits missing, missing.storage.placements, missing.storage.messages)
    ([("preflight fleet multiplexer", ["1", "tmux", "/tmux"])], [], workerRows.placements, rows.messages)
  let additionalRows := { workerRows with
    members := workerRows.members ++ [⟨4, 1, "late", stamp.stamp, "active", ""⟩]
    placements := workerRows.placements ++ [{ worker with member := 4, paneId := some "%7" }] }
  let beforeClose := invoke args { workerInput with fleet := { delete := some {
    deleteWithWorker with cleanup := [(3, { cleanup with
      reads := { beforeClose := .fresh additionalRows [] } })] } } }
  failWithoutOutput "fleet delete: a new concrete placement blocks a pinned worker's close"
    ("fleet 1 was not deleted: member 3: fleet 1 placement or runtime ownership changed during cleanup; " ++
      "fleet was not deleted. Members already deleted: none.") beforeClose
  expectExact "fleet delete: the additional placement leaves every pane and registry entry intact"
    (cliCommits beforeClose, beforeClose.storage.placements.map (·.paneId), beforeClose.storage.members.map (·.status),
      beforeClose.effects.any (fun effect => match effect with | .request "multiplexer command" _ => true | _ => false))
    ([], [some "%5", some "%6", some "%7"], ["active", "active", "active"], false)
  let partiallyDeleted := invoke args { workerInput with fleet := { delete := some deleteWithWorker } }
  failWithoutOutput "fleet delete: failed fleet commit after successful worker cleanup"
    "injected fleet finalization failure" partiallyDeleted
  expectExact "fleet delete: keep committed worker deregistration and roll back Director retirement"
    (cliCommits partiallyDeleted, partiallyDeleted.storage.members.map (·.status),
      partiallyDeleted.storage.placements.map (·.paneId))
    (["member deregistration"], ["active", "deregistered"], [some "%5"])
  expectExact "fleet delete: rollback preserves the Director binding and pending messages"
    (partiallyDeleted.storage.sessions.map (·.fleet), partiallyDeleted.storage.messages) ([some 1], rows.messages)
  expectExact "fleet delete: one preflight pins the Director server for worker close and layout restoration"
    ((cliRequests partiallyDeleted).filter (fun entry =>
      entry.1 == "preflight fleet multiplexer" || entry.1 == "multiplexer command"))
    [("preflight fleet multiplexer", ["1", "tmux", "/tmux"]),
      ("multiplexer command", closeContext), ("multiplexer command", closeArgv), ("multiplexer command", contextArgv),
      ("multiplexer command", restoreArgv)]
  let failedRestore : Multiplexer.HostObservation :=
    ⟨⟨restoreArgv, some 5000, true⟩, 0, .aggregate (.binaryNotFound "restore executable missing")⟩
  let warned := invoke args { workerInput with fleet := { delete := some {
    deleteWithWorker with cleanup := [(3, { cleanup with
      restore := [observe contextArgv "main|@1|%5\n".toUTF8, failedRestore] })] } } }
  expectExact "fleet delete: partial failure emits the restoration warning after restoring the signal mask"
    (warned.exitCode, warned.missingEvidence, cliCommits warned, warned.effects.filterMap fun effect =>
      match effect with
      | .request "restore termination signal mask" _ => some "restore mask"
      | .stderr bytes =>
        let output := String.fromUTF8Lossy bytes
        if output.startsWith "Member 3 was deregistered; optional layout restoration failed:" then some "warning"
        else if output.startsWith "Error: injected fleet finalization failure" then some "finalization error"
        else none
      | _ => none)
    (1, none, ["member deregistration"], ["restore mask", "warning", "finalization error"])
  let [first, second] := locks.mergeSort (fun a b => a.path ≤ b.path)
    | throw <| IO.userError "fleet delete: expected two pane locks"
  let busyLocks : List Cli.Fleet.LockObservation := [first,
    ⟨second.path, 4950, .busy, some 13⟩, ⟨second.path, 5000, .busy, some 14⟩]
  let interrupted := invoke args { workerInput with fleet := { delete := some {
    deleteWithWorker with deferredSignals := [.term], rounds := [⟨.unchanged, busyLocks⟩] } } }
  expectExact "fleet delete: SIGTERM waits while acquiring the second pane lock"
    (interrupted.exitCode, interrupted.missingEvidence, interrupted.stdout.data, cliCommits interrupted)
    (143, none, #[], [])
  let .held firstFd := first.result | throw <| IO.userError "fleet delete: expected a held pane lock"
  expectExact "fleet delete: close failed acquisitions and the first pane lock before restoring SIGTERM"
    ((cliRequests interrupted).filter (fun entry => ["defer termination signals", "flock lock descriptor",
      "wait for pane lock retry", "close lock descriptor", "restore termination signal mask",
      "deliver deferred signal"].contains entry.1))
    [("defer termination signals", ["SIGINT", "SIGTERM", "SIGHUP"]),
      ("flock lock descriptor", [first.path, "exclusive", "nonblocking"]),
      ("flock lock descriptor", [second.path, "exclusive", "nonblocking"]),
      ("close lock descriptor", [second.path, "13"]), ("wait for pane lock retry", ["5000"]),
      ("flock lock descriptor", [second.path, "exclusive", "nonblocking"]),
      ("close lock descriptor", [second.path, "14"]), ("close lock descriptor", [first.path, toString firstFd]),
      ("restore termination signal mask", []), ("deliver deferred signal", ["SIGTERM"])]

#eval checkDirectorRetirement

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
    (cliRequests result)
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
  expectExact "message show: incompatible preflight records no commit" (cliCommits result) []

#eval checkWalSnapshot

private def setupArgs (agent : String) : List String := ["setup", "--coding-agent", agent]

private def setupPhases (result : Cli.Transition) : List String :=
  (cliRequests result).map Prod.fst |>.filter (fun name => ["begin setup transaction", "classify locked setup database",
    "initialize database schema", "insert database version", "validate setup candidate",
    "commit setup transaction", "roll back setup transaction", "revalidate database schema"].contains name)

private def checkSetupTransaction : IO Unit := do
  let observed := { currentDatabase with preflight := emptyFile, opened := emptyFile }
  let first := invoke (setupArgs "claude") (host { observed with initialization := some { locked := emptyFile } })
  expectExact "setup: first caller creates schema only inside the immediate transaction"
    (first.exitCode, first.missingEvidence, cliCommits first, setupPhases first)
    (0, none, ["setup schema"], ["begin setup transaction", "classify locked setup database", "initialize database schema",
      "insert database version", "validate setup candidate", "commit setup transaction", "revalidate database schema"])
  let some (path, committed) := first.initializedDatabase
    | throw <| IO.userError "setup: successful first commit omitted the durable database"
  expectExact "setup: commit records the selected database path" path dbPath
  match Storage.classify releaseInputs.version committed with
  | .ok status => expectExact "setup: commit records a compatible schema" status .current
  | .error cause => throw <| IO.userError s!"setup: committed schema could not be read: {repr cause}"
  let second := invoke (setupArgs "claude") (host { observed with initialization := some { locked := committed } })
  expectExact "setup: second caller sees the first caller's commit under the lock"
    (second.exitCode, second.missingEvidence, cliCommits second, setupPhases second, second.initializedDatabase.isNone)
    (0, none, [], ["begin setup transaction", "classify locked setup database", "roll back setup transaction",
      "revalidate database schema"], true)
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
          "validate setup candidate", "commit setup transaction", "roll back setup transaction"])]
  for (label, evidence, phases) in failures do
    let failed := invoke (setupArgs "claude") (host { observed with initialization := some evidence })
    failWithoutOutput s!"setup: {label} failure" "database initialization failed: disk full" failed
    expectExact s!"setup: {label} failure rolls back without committing"
      (setupPhases failed, cliCommits failed, failed.initializedDatabase.isNone) (phases, [], true)
    expectExact s!"setup: {label} failure leaves installation untouched"
      (failed.effects.any fun | .setup _ => true | _ => false) false
  let invalid := invoke (setupArgs "claude") (host { observed with initialized := foreignFile })
  failWithoutOutput "setup: invalid installed schema fails before commit"
    "database format is incompatible at '/r3/cafleet.db'; choose an empty database path and run 'cafleet setup'." invalid
  expectExact "setup: incompatible revalidation preserves no durable schema write"
    (setupPhases invalid, cliCommits invalid, invalid.initializedDatabase.isNone)
    (["begin setup transaction", "classify locked setup database", "initialize database schema", "insert database version",
      "validate setup candidate", "roll back setup transaction"], [], true)
  let failedRead : Storage.FileObservation := .failure (.sqlite "live setup read failed")
  for (label, database, expectedCommits, durable) in [
    ("after commit", observed, ["setup schema"], some dbPath),
    ("already current", currentDatabase, [], none)] do
    let result := invoke (setupArgs "claude") (host { database with liveRead := some failedRead })
    failWithoutOutput s!"setup: live verification {label}" "database error: live setup read failed" result
    expectExact s!"setup: live verification {label} preserves the durable outcome"
      (cliCommits result, result.initializedDatabase.map Prod.fst, (setupPhases result).getLast?, result.stdoutAttempts)
      (expectedCommits, durable, some "revalidate database schema", 0)
    expectExact s!"setup: live verification {label} stops before asset installation"
      (result.effects.any fun | .setup _ => true | _ => false) false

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
  let embedded ← succeed "embed release assets" (Release.embed releaseInputs)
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

private def setupFaultAt (plan : Release.SetupResult) (fault : Release.SetupFault) : IO Release.SetupFault := do
  let some (_, index) := plan.effects.zipIdx.find? (fun pair => pair.1 == fault.effect)
    | throw <| IO.userError s!"successful setup omitted the effect for {fault.cause}"
  return { fault with index }

private def checkSetupSymlink : IO Unit := do
  let embedded ← succeed "embed release assets" (Release.embed releaseInputs)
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
  let fault ← setupFaultAt successful ⟨0, replacement, "disk full", .none⟩
  let interrupted := Release.setupPlan releaseInputs embedded setup false (some fault) targets
  expectExact "setup: completed unlink survives a later failed write"
    (interrupted.error, changedTargets interrupted.effects path,
      interrupted.targets.any (·.path == path), targetFile interrupted.targets referent)
    (some s!"failed to install preset into {path}: disk full", ["remove"], false, some original.data)

#eval checkSetupSymlink

private def checkPartialExtensionSetup : IO Unit := do
  let embedded ← succeed "embed partial setup fixtures" (Release.embed releaseInputs)
  let directory := "/review-home/.config/opencode/plugins"
  let plugin := directory ++ "/cafleet.ts"
  let removed := plugin ++ "/removed"
  let remaining := plugin ++ "/remaining"
  let outside := directory ++ "/operator-plugin"
  let record := directory ++ "/cafleet.executable"
  let original := "original".toUTF8
  let targets : List Release.SetupTarget := [⟨directory, .directory⟩, ⟨plugin, .directory⟩] ++
    [removed, remaining, outside, record].map (fun path => ⟨path, .file original⟩)
  let setup := setupInvocation .opencode
  let full := Release.setupPlan releaseInputs embedded setup true none targets
  let remove : Release.SetupEffect := .removeTarget plugin
  let replace : Release.SetupEffect := .replace ⟨plugin, "extension".toUTF8⟩
  let cases : List (String × Release.SetupFault × Option (Array UInt8) × Option (Array UInt8)) := [
    ("write", { index := 0, effect := replace, cause := "injected partial effect", residue := .writtenPrefix 4 },
      some "exte".toUTF8.data, none),
    ("remove", { index := 0, effect := remove, cause := "injected partial effect", residue := .removedPaths [removed] },
      none, some original.data)]
  for (label, fault, expectedPlugin, expectedRemaining) in cases do
    let fault ← setupFaultAt full fault
    let failed := Release.setupPlan releaseInputs embedded setup true (some fault) targets
    expectExact s!"partial {label}: exact completed prefix and failure"
      (failed.effects == full.effects.take fault.index, failed.error)
      (true, some s!"failed to install extension into {plugin}: injected partial effect")
    expectExact s!"partial {label}: exact affected paths and preserved neighbors"
      ([plugin, removed, remaining, outside, record].map (targetFile failed.targets))
      [expectedPlugin, none, expectedRemaining, some original.data, some original.data]
    let retry := Release.setupPlan releaseInputs embedded setup false none failed.targets
    expectExact s!"partial {label}: retry installs the final plugin and executable record"
      (retry.error, targetFile retry.targets plugin, targetFile retry.targets record, targetFile retry.targets outside)
      (none, some "extension".toUTF8.data, some "/bin/cafleet\n".toUTF8.data, some original.data)
  let initial : List Release.SetupTarget := [⟨"/review-home", .directory⟩,
    ⟨"/review-home/.config", .symlink "/operator/config"⟩, ⟨"/operator", .directory⟩, ⟨"/operator/config", .directory⟩]
  let install fault targets := Release.setupPlan releaseInputs embedded setup false fault targets
  let complete := install none initial
  let parent := "/operator/config/opencode"
  let mkdir : Release.SetupEffect := .createParents "/review-home/.config/opencode/skills/cafleet/SKILL.md"
  let fault ← setupFaultAt complete ⟨0, mkdir, "ENOSPC", .createdParents [parent]⟩
  let failed := install (some fault) initial
  let added := failed.targets.filter (fun target => !(initial.contains target))
  expectDecision "partial mkdir retains exactly the resolved first new ancestor and the completed effect prefix"
    (failed.faultApplied, failed.effects == complete.effects.take fault.index, added, failed.error)
    (true, true, [Release.SetupTarget.mk parent .directory],
      some "failed to install skills into /review-home/.config/opencode/skills: ENOSPC")
  let retry := install none failed.targets
  expectExact "retry from the partial mkdir produces the full install"
    (retry.error, retry.targets == complete.targets) (none, true)
  for invalid in [[parent ++ "/skills"], [parent, "/unrelated"]] do
    let rejected := install (some { fault with residue := .createdParents invalid }) initial
    expectExact s!"partial mkdir rejects a non-prefix or unrelated path: {invalid}"
      (rejected.faultApplied, rejected.targets.any (·.path == parent), rejected.error.isSome) (false, false, true)

#eval checkPartialExtensionSetup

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
  let final ← succeed "replay completed setup effects" (Release.applySetupEffects targets effects)
  expectExact "setup: existing executable record survives resolution failure"
    (targetFile final record) (some "/old/bin/cafleet\n".toUTF8.data)

#eval checkExecutableResolutionFailure
