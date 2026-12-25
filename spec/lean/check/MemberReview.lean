import Spec.Cli

namespace MemberReview

private def expect [DecidableEq α] [Repr α] (label : String) (actual expected : α) : IO Unit :=
  unless actual = expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

private def require (label : String) (condition : Bool) : IO Unit :=
  expect label condition true

private def version := "0.42.1"
private def database := "/cafleet.db"
private def databaseUrl := "sqlite:////cafleet.db"
private def time : Storage.WallTime := ⟨2026, 1, 1, 0, 0, 0, 0⟩
private def nonce := "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

private def current : Storage.FileObservation :=
  .existing ⟨.readable, .ok 1128351299, .ok [⟨.table, "cafleet_database"⟩],
    .ok (some (.text version))⟩

private def director : Storage.MemberRow := ⟨1, 1, "director", "root", time.stamp, "active"⟩
private def worker : Storage.MemberRow := ⟨2, 1, "worker", "observe", time.stamp, "active"⟩

private def directorPlacement : Storage.PlacementRow :=
  ⟨1, "session", "/tmp/tmux.sock", "tmux", "codex", time.stamp, 0, "left",
    some "@1", some "window", some "%1"⟩

private def workerPlacement : Storage.PlacementRow :=
  { directorPlacement with member := 2, side := "right", paneId := some "%2" }

private def emptyFleet : Storage.Rows :=
  { fleets := [⟨1, "fleet", time.stamp, none, some 1, 0⟩], members := [director]
    placements := [directorPlacement], fleetSequence := 1, memberSequence := 1 }

private def recordedFleet : Storage.Rows :=
  { emptyFleet with
    members := [director, worker], placements := [directorPlacement, workerPlacement]
    runs := [⟨2, nonce, "runner", [.text "started"]⟩], memberSequence := 2 }

private def host (rows : Storage.Rows) (member : Cli.Member.Evidence) : Cli.HostEvidence :=
  { common :=
      { release := ⟨version, ByteArray.empty, .ok [], .ok [], .ok [], []⟩
        environment := [("HOME", "/home/test".toUTF8)]
        database := [{ path := database, preflight := current, opened := current, initialized := current }]
        rows, wallTime := time, canonicalExecutable := "/bin/cafleet"
        stdoutWrites := [.written] }
    setup := {}, messages := {}, control := {}, fleet := {}, member
    doctor :=
      { mux := ⟨[], .complete, .ok "", .ok (), .ok none, .ok false, .ok none⟩
        databaseIdentity := .error "no doctor command was supplied" } }

private def run (args : List String) (evidence : Cli.HostEvidence) : Cli.Transition :=
  Cli.runBytes (("--database-url" :: databaseUrl :: "member" :: args).map String.toUTF8) evidence

private def stdout (result : Cli.Transition) : String := String.fromUTF8Lossy result.stdout
private def stderr (result : Cli.Transition) : String := String.fromUTF8Lossy result.stderr
private def contains (text fragment : String) : Bool := (text.splitOn fragment).length > 1

private def requests (result : Cli.Transition) : List (String × List String) :=
  result.effects.filterMap fun
    | .request operation arguments => some (operation, arguments)
    | _ => none

private def commits (result : Cli.Transition) : List String :=
  result.effects.filterMap fun
    | .commit operation => some operation
    | _ => none

private def complete (label : String) (result : Cli.Transition) (status : Nat) : IO Unit := do
  expect s!"{label}: evidence" result.missingEvidence none
  expect s!"{label}: exit status ({stderr result})" result.exitCode status

private def runtime (status : String) : Cli.Member.RuntimeView :=
  { id := 7, mode := "approve-for-me", status, epoch := 2, coverage := "tested"
    ownerKind := "runner", ownerPid := 5, ownerIdentity := "runner"
    runnerPid := some 5, runnerIdentity := some "runner" }

private def databaseIdentity : Lifecycle.DatabaseIdentity :=
  ⟨database, "0123456789abcdef0123456789abcdef", ⟨1, 2⟩⟩

private def memberIdentity : Cli.Doctor.MemberIdentity :=
  ⟨databaseIdentity, 1, 2, 1, 7, 2, nonce⟩

private def runner : Lifecycle.ProcessIdentity := ⟨5, "runner"⟩
private def child : Lifecycle.ProcessIdentity := ⟨6, "child"⟩

private def runnerOwner : Lifecycle.Ownership :=
  ⟨databaseIdentity, 7, 2, .runner, runner, ⟨1, 3⟩, ⟨1, 4⟩, nonce⟩

private def memberRun (status : Lifecycle.RunStatus) : Events.Run :=
  ⟨runnerOwner, 2, 1, 1, "codex", some "0.177.3", status, none, none⟩

private def input (id runId : Nat) (state : Events.ReceiptState)
    (deferred : Option (String × String) := none) : Events.InputRow :=
  ⟨⟨id, runId, state, deferred, if state == .ready then none else some .profile, none, none⟩,
    s!"prompt:{id}", "prompt", nonce, time.stamp, time.stamp, none⟩

private def runEvents (view : Cli.Member.RuntimeView) : List Events.State :=
  let run := memberRun (if view.status == "exited" then .exited else .running)
  let other := { run with owner := { runnerOwner with runId := 8 }, memberId := 3 }
  [⟨other, [], [], [], [input 1 8 .accepted]⟩,
    ⟨run, [], [], [], [input 9 7 .uncertain, input 3 7 .accepted,
      input 6 7 .ready, input 5 7 .ready (some (time.stamp, "interaction_open")),
      input 4 7 .settledSubmitted]⟩]

private def startedRuntime : Cli.Member.RuntimeView :=
  { runtime "running" with childPid := some 6, childIdentity := some "child" }

private def showMember (args : List String) (view : Cli.Member.RuntimeView)
    (observed : Cli.Member.ShowEvidence) : Cli.Transition :=
  let evidence := host recordedFleet {
    showMember := fun _ => some observed
    readRun := fun _ => .ok ⟨view, memberIdentity⟩ }
  run ("show" :: "2" :: args) { evidence with common := { evidence.common with runtime := runEvents view } }

private def checkShowRecordedRun : IO Unit := do
  let result := showMember ["--json"] (runtime "running") {}
  complete "show: recorded run with unavailable probe" result 0
  require s!"show hid the recorded run: {stdout result}"
    (contains (stdout result) "\"runtime\":{\"run_id\":7,")
  require s!"show did not project ordered unresolved IDs for run 7: {stdout result}"
    (contains (stdout result) "\"unresolved_input_ids\":[3,5,9]")

private def goodHealth : Cli.Member.Health :=
  { identity := memberIdentity, runner, child := some child
    observation := some { visibility := "not_visible", eligibility := "composer_empty", degraded := false }
    delivery := some ⟨"fenced", 41⟩ }

private def checkFailedHealth (label : String) (sample : Cli.Member.Health) : IO Unit := do
  let result := showMember ["--json"] startedRuntime { probe := .ok sample }
  complete label result 0
  let output := stdout result
  require s!"{label} accepted health: {output}"
    (contains output "\"observation_probe\":\"failed\",\"observation\":null,")
  require s!"{label} exposed delivery: {output}"
    (contains output "\"message_delivery\":null")

private def checkShowMalformedHealth : IO Unit := do
  let result := showMember ["--json"] startedRuntime { probe := .ok goodHealth }
  complete "show: identity-bound health control" result 0
  require s!"show did not expose verified health: {stdout result}"
    (contains (stdout result) "\"observation_probe\":\"answered\",\"observation\":{\"visibility\":\"not_visible\",\"eligibility\":\"composer_empty\"" &&
      contains (stdout result) "\"message_delivery\":{\"state\":\"fenced\",\"message_id\":41,\"source\":\"live\"")
  let degraded : Cli.Member.Observation :=
    { visibility := "unknown", eligibility := "hold:gap", degraded := true }
  checkFailedHealth "show: degraded health with a null diagnostic"
    { goodHealth with observation := some degraded }
  checkFailedHealth "show: health from another database instance"
    { goodHealth with identity := { memberIdentity with
        database := { databaseIdentity with instanceId := "fedcba9876543210fedcba9876543210" } } }
  checkFailedHealth "show: health from another runner generation"
    { goodHealth with runner := { runner with started := "restarted" } }

private def checkShowSuffix : IO Unit := do
  for (status, probe, suffix) in [
      ("running", .error "runner unreachable", "unavailable"),
      ("running", .ok ({ identity := memberIdentity, runner } : Cli.Member.Health), "pending"),
      ("exited", .error "skipped probe", "-")] do
    let result := showMember [] (runtime status) { probe }
    complete s!"show text: {suffix}" result 0
    expect s!"show text: {suffix}" (stdout result)
      s!"2 worker active window=window\nRuntime: run=7 mode=approve-for-me status={status} coverage=tested observation={suffix}\n"

private def checkDirectorDelivery : IO Unit := do
  let identity : Cli.Doctor.DirectorIdentity :=
    ⟨databaseIdentity, "director-session", 1, 1, runner, child⟩
  let binding : Cli.Doctor.DirectorBinding :=
    ⟨identity, "codex", "tmux", "/tmp/tmux.sock", "session", "@1", "%1", none, none, none, none⟩
  let probe : Cli.Doctor.DirectorProbe :=
    ⟨.ok true, .ok true, ⟨0, 1000000, .ok (identity, ⟨"unavailable", "fenced", some 41⟩)⟩, 0⟩
  let observed : Cli.Member.ShowEvidence :=
    { directorBinding := .ok (some binding), directorProbe := some probe, databaseIdentity := some databaseIdentity
      canonicalDefault := some ⟨"/home/test/.local/share/cafleet/cafleet_0.42.1.db", .ok "/default.db"⟩ }
  let showDirector := fun sample =>
    run ["show", "1", "--json"] (host recordedFleet { showMember := fun _ => some sample })
  let good := showDirector observed
  complete "show Director: verified binding" good 0
  require s!"show Director omitted bound live delivery: {stdout good}"
    (contains (stdout good) "\"message_delivery\":{\"state\":\"fenced\",\"message_id\":41,\"source\":\"live\"")
  require s!"show Director omitted original database in recovery: {stdout good}"
    (contains (stdout good) "cafleet message show 41 --json --database-url sqlite:////cafleet.db")
  let bad := showDirector { observed with
    directorBinding := .ok (some { binding with pane := "%99" }) }
  complete "show Director: unbound pane" bad 0
  require s!"show Director exposed delivery from an unbound pane: {stdout bad}"
    (contains (stdout bad) "\"message_delivery\":null")

private def tmux (arguments : List String) (output : String) : Multiplexer.HostObservation :=
  ⟨⟨["tmux", "-S", "/tmp/tmux.sock"] ++ arguments, some 10000, true⟩, 5,
    .aggregate (.succeeded output.toUTF8)⟩

private def createEvidence (beforeProbeMs : Nat) : Cli.Member.CreateEvidence :=
  { tentativeDatabase := database, lockWaitMs := 0, layoutLock := .ok true
    deferTermination := .ok (), muxExecutable := .ok "/bin/tmux"
    path := ["/bin"], executableStat := fun _ => some ⟨true, 493⟩
    preset := fun _ => .ok ByteArray.empty, readHeight := fun _ _ => .ok 1
    beforeProbeMs, versionProbe := .exited 0 "0" ("codex 0.177.3\n".toUTF8) ByteArray.empty
    canonicalDatabase := .ok database
    defaultDatabase := ⟨"/home/test/.local/share/cafleet/cafleet_0.42.1.db", .ok database⟩
    artifactsCheck := .ok (), size := .ok (24, 80), nonce := .ok nonce, creator := .ok "creator"
    registered := .ok (), descriptor := .ok "/descriptor", spawnStartsMs := 1
    spawn := [
      tmux ["new-window", "-d", "-t", "session:", "-n", "cafleet-1-1", "-c", "/", "-P", "-F",
        "#{window_id}|#{pane_id}", "/bin/cafleet", "--database-url", databaseUrl, "__member-run",
        "--descriptor", "/descriptor"] "@2|%2\n",
      tmux ["select-pane", "-t", "%2", "-T", "2 - worker"] "",
      tmux ["list-panes", "-t", "@2", "-F", "#{pane_id}|#{pane_left}"] "%2|0\n"]
    prepared := .ok "runner", published := .ok (), started := .ok (1, "runner")
    runtime := .ok (runtime "running"), shutdown := fun _ => .ok (), close := fun _ => .ok ()
    restore := fun _ => .ok (), remove := fun _ => .ok (), rollback := .ok () }

private def createWith (evidence : Cli.Member.CreateEvidence) (options : List String := []) :
    Cli.Transition :=
  run (["create", "--fleet-id", "1", "--name", "worker", "--description", "observe"] ++
    options ++ ["work"]) (host emptyFleet { create := some evidence })

private def create (beforeProbeMs : Nat) (options : List String := []) : Cli.Transition :=
  createWith (createEvidence beforeProbeMs) options

private def checkCreateDeadline : IO Unit := do
  let started := create 0
  complete "create: timely control" started 0
  require "create: timely control did not start" ((commits started).contains "mark member started")
  let expired := create 10001
  complete "create: deadline before probe" expired 1
  expect "create: no registration after expiry" (commits expired) []
  expect "create: no stdout after expiry" (stdout expired) ""
  require "create: no version probe launches after expiry"
    (!(requests expired).any (fun request => request.1 == "probe native version"))
  let late := createWith { createEvidence 0 with times := { startMs := some 9999 } }
  complete "create: started reply at deadline" late 1
  expect "create: late reply rolls back the published run" (commits late)
    ["register pending member and run", "publish placement", "rollback member registration"]
  let cleanup := (requests late).filter fun request =>
    ["shutdown owned runner", "close failed launch pane", "restore spawned window",
      "remove launch descriptor", "rollback member registration"].contains request.1
  expect "create: compensate the verified owner, pane and descriptor" cleanup [
    ("shutdown owned runner", ["runner"]), ("close failed launch pane", ["@2", "%2"]),
    ("restore spawned window", ["@2"]), ("remove launch descriptor", ["/descriptor"]),
    ("rollback member registration", ["2"])]
  expect "create: late reply has no stdout" (stdout late) ""

private def modeIntent (label : String) (result : Cli.Transition) : IO (List (Option String)) := do
  complete label result 0
  let some run := result.storage.runs.find? (·.member == 2)
    | throw <| IO.userError s!"{label}: no persisted run"
  (run.payload.drop 2 |>.take 5).mapM fun
    | .text text => pure (some text)
    | .null => pure none
    | _ => throw <| IO.userError s!"{label}: non-text mode intent"

private def checkCreateModeIntent : IO Unit := do
  let omitted ← modeIntent "create: implicit permission mode" (create 0)
  let explicit ← modeIntent "create: explicit permission mode" (create 0 ["--permission-mode", "approve-for-me"])
  expect "create: implicit mode intent" omitted
    [some "approve-for-me", some "0.177.3", none, some "default", some "[\"--approve-for-me\"]"]
  expect "create: explicit mode intent" explicit
    [some "approve-for-me", some "0.177.3", some "approve-for-me", some "explicit",
      some "[\"--approve-for-me\"]"]

private def shutdownFrame (cleanupState : String) : Wire.Value :=
  .obj [("protocol_version", .num ⟨1, 0⟩), ("result", .obj [
    ("native_exit", .null), ("cleanup_state", .str cleanupState), ("diagnostics", .arr [])])]

private def shutdownEvidence (cleanup : ControlFrame.CleanupState) (startedMs deadlineMs : Nat) :
    Except String (ControlExchange.Shutdown × ControlExchange.Exchange) := do
  let identity ← Wire.parseOrdered
    (r#"{"database_identity_json":{"canonical_path":"/cafleet.db","instance_id":"0123456789abcdef0123456789abcdef","device":1,"inode":2},"fleet_id":1,"member_id":2,"director_member_id":1,"run_id":7,"owner_epoch":2,"launch_nonce":"TOKEN"}"#.replace "TOKEN" nonce)
  let request ← ControlFrame.encodeFrame (.obj [
    ("protocol_version", .num ⟨1, 0⟩), ("kind", .str "shutdown"), ("identity", identity)])
  let label := match cleanup with | .complete => "complete" | .incomplete => "incomplete"
  let reply ← ControlFrame.encodeFrame (shutdownFrame label)
  let startedAt := startedMs * 1000000
  let repliedAt := startedAt + 1
  let wire : ControlFrame.Conversation :=
    ⟨request, reply, deadlineMs * 1000000, startedAt, startedAt, repliedAt, none, none⟩
  let outcome : ControlFrame.ShutdownOutcome := ⟨none, cleanup, []⟩
  let shutdown : ControlExchange.Shutdown :=
    { atNs := startedAt, owner := runnerOwner, child := none, outcome, cleanupCommit := .ok () }
  let exchange : ControlExchange.Exchange :=
    { conversation := wire
      client := [⟨startedAt, .connect .connected⟩, ⟨startedAt, .write (.accepted request.size)⟩,
        ⟨repliedAt, .read (.bytes reply)⟩]
      server := [.poll startedAt (.bytes request) .wouldBlock, .queueReply reply (.accepted reply.size)] }
  return (shutdown, exchange)

private def runDelete (observed : Cli.Member.DeleteEvidence)
    (status : Lifecycle.RunStatus := .prepared) : Cli.Transition :=
  let selected := host recordedFleet { delete := fun _ => some observed }
  let selectedRun := memberRun status
  let unrelated := { selectedRun with owner := { runnerOwner with runId := 8 }, memberId := 3 }
  run ["delete", "2"] { selected with
    common := { selected.common with runtime := [⟨unrelated, [], [], [], []⟩, ⟨selectedRun, [], [], [], []⟩] } }

private def deleteEvidence (retryMs : Nat) (pending : Bool := false) (layoutWait : Nat := 0)
    (times : Cli.Member.DeleteTimes := {}) : Cli.Member.DeleteEvidence :=
  let pendingPlacement : Storage.PlacementRow :=
    { workerPlacement with windowId := none, windowName := none, paneId := none }
  let pendingRows :=
    { recordedFleet with placements := [directorPlacement, pendingPlacement] }
  let rows := if pending then [(0, pendingRows), (1, pendingRows)] else [(1, recordedFleet)]
  { paneLocks := [⟨0, .ok true, false⟩, ⟨retryMs, .ok true, true⟩]
    recheckedRows := rows, times
    layoutLock := .ok layoutWait, beforeCleanup := true, runStatus := some .prepared, liveOwner := true
    shutdown := shutdownEvidence .complete (retryMs + layoutWait) (5000 + layoutWait)
    beforeRecovery := true, recovery := .ok true, beforeClose := true
    close := .ok (), afterClose := true, finalize := .ok (), restore := .ok () }

private def delete (retryMs : Nat) (pending : Bool := false) (layoutWait : Nat := 0)
    (times : Cli.Member.DeleteTimes := {}) : Cli.Transition :=
  runDelete (deleteEvidence retryMs pending layoutWait times)

private def checkDeleteBackoff : IO Unit := do
  let timely := delete 50
  complete "delete: 50 ms retry control" timely 0
  expect "delete: retry control deregisters" (commits timely) ["deregister member"]
  let early := delete 0
  require "delete: an early retry was accepted" (!early.completeEvidence || early.exitCode != 0)
  expect "delete: early retry does not deregister" (commits early) []
  expect "delete: early retry does not issue a second pane lock"
    ((requests early).countP (·.1 == "try pane input lock")) 1
  require "delete: early retry does not enter cleanup"
    (!(requests early).any (fun request => request.1 == "shutdown member runtime"))
  let pending := delete 50 true
  complete "delete: fresh snapshot shows a pending placement" pending 0
  expect "delete: pending placement deregisters" (commits pending) ["deregister member"]
  expect "delete: pending placement holds no second pane lock"
    ((requests pending).countP (·.1 == "try pane input lock")) 1
  require "delete: pending placement does not close the stale pane"
    (!(requests pending).any (fun request => request.1 == "close member pane"))
  require "delete: pending output names the absent pane"
    (contains (stdout pending) "(pending — no pane)")
  let inBudget := delete 50 false 200 { recoveryStartsMs := some 5199 }
  complete "delete: recovery at one millisecond before the extended deadline" inBudget 0
  require "delete: recovery receives the remaining budget"
    ((requests inBudget).contains ("recover member runtime", ["2", "1"]))
  let expired := delete 50 false 200 { recoveryStartsMs := some 5200 }
  complete "delete: recovery at the extended deadline" expired 1
  require "delete: elapsed work never starts recovery at the extended deadline"
    (!(requests expired).any (fun request => request.1 == "recover member runtime"))
  expect "delete: expired recovery does not deregister" (commits expired) []

private def checkDeleteRejected (label : String) (result : Cli.Transition)
    (shutdownRequested : Bool) : IO Unit := do
  let operations := (requests result).map Prod.fst
  expect s!"{label}: no pane close ({repr operations})" (operations.contains "close member pane") false
  expect s!"{label}: no cleanup recovery" (operations.contains "recover member runtime") false
  expect s!"{label}: no deregistration" (commits result) []
  expect s!"{label}: shutdown request" (operations.contains "shutdown member runtime") shutdownRequested
  expect s!"{label}: stdout" (stdout result) ""
  complete label result 1

private def checkDeleteMissingStatus : IO Unit :=
  checkDeleteRejected "delete: status absent for recorded running member"
    (runDelete { deleteEvidence 50 with runStatus := none, recovery := .ok false } .running) false

private def checkDeleteContradictoryStatus : IO Unit :=
  checkDeleteRejected "delete: terminal status contradicts selected running member"
    (runDelete { deleteEvidence 50 with runStatus := some .exited } .running) false

private def checkDeleteIncompleteShutdown : IO Unit := do
  let result := runDelete (deleteEvidence 50)
  complete "delete: explicit complete shutdown with no native exit" result 0
  expect "delete: complete shutdown deregisters" (commits result) ["deregister member"]
  let incomplete := runDelete { deleteEvidence 50 with shutdown := shutdownEvidence .incomplete 50 5000 }
  checkDeleteRejected "delete: explicit incomplete shutdown with empty diagnostics" incomplete true
  require s!"delete: decoded shutdown result must report incomplete cleanup: {stderr incomplete}"
    (contains (stderr incomplete) "member 2 child cleanup remains unconfirmed:")

private def checkTmuxRightColumnArgv : IO Unit :=
  expect "tmux: empty right-column spawn argv"
    (Multiplexer.tmuxCreateArgs ⟨.tmux, "/tmp/tmux.sock"⟩
      (.column "@1" .right [] ["%1"]) "/" ["/bin/cafleet", "__member-run"])
    (.ok ["tmux", "-S", "/tmp/tmux.sock", "split-window", "-h", "-f", "-l", "50%", "-d", "-t", "%1",
      "-P", "-F", "#{pane_id}", "/bin/cafleet", "__member-run"])

#eval show IO Unit from do
  let cases := [("show recorded run", checkShowRecordedRun), ("show health validation", checkShowMalformedHealth),
    ("show suffixes", checkShowSuffix), ("show Director delivery", checkDirectorDelivery),
    ("creation deadline", checkCreateDeadline),
    ("creation mode intent", checkCreateModeIntent), ("deletion retry", checkDeleteBackoff),
    ("deletion missing run status", checkDeleteMissingStatus),
    ("deletion contradictory run status", checkDeleteContradictoryStatus),
    ("deletion incomplete shutdown", checkDeleteIncompleteShutdown),
    ("tmux right-column argv", checkTmuxRightColumnArgv)]
  let mut errors := []
  for (name, check) in cases do
    try
      check
      IO.println s!"PASS: {name}"
    catch error =>
      errors := errors ++ [s!"{name}: {error}"]
  unless errors.isEmpty do throw <| IO.userError (String.intercalate "\n" errors)

end MemberReview
