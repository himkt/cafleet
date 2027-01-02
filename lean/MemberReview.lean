import Spec.Cli
import ReviewSupport

namespace MemberReview

open ReviewSupport

private def version := "0.45.0"
private def database := "/cafleet.db"
private def databaseUrl := "sqlite:////cafleet.db"
private def time : Storage.WallTime := ⟨2026, 1, 1, 0, 0, 0, 0⟩
private def nonce := "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

private def current : Storage.FileObservation :=
  .existing ⟨.readable, .ok 1128351299, .ok [⟨.table, "cafleet_database"⟩],
    .ok (some (.text version))⟩

private def director : Storage.MemberRow := ⟨1, 1, "director", time.stamp, "active", ""⟩
private def worker : Storage.MemberRow := ⟨2, 1, "worker", time.stamp, "active", ""⟩

private def directorPlacement : Storage.PlacementRow :=
  ⟨1, "session", "/tmp/tmux.sock", "tmux", "codex", 0,
    some "@1", some "window", some "%1", "left"⟩

private def workerPlacement : Storage.PlacementRow :=
  { directorPlacement with member := 2, paneId := some "%2" }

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

private def complete (label : String) (result : Cli.Transition) (status : Nat) : IO Unit := do
  expectExact s!"{label}: evidence" result.missingEvidence none
  expectExact s!"{label}: exit status ({stderr result})" result.exitCode status

private def runtime (status : String) : Cli.Member.RuntimeView :=
  { id := 7, mode := "approve-for-me", status, epoch := 2,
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
  ⟨runnerOwner, 2, 1, 1, "codex", some "0.177.3", status, none, none, none⟩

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

private def checkRoster : IO Unit := do
  let rows := { recordedFleet with
    placements := [directorPlacement,
      { workerPlacement with windowId := none, windowName := none, paneId := none }] }
  let text := run ["list", "1"] (host rows {})
  complete "roster text" text 0
  expectExact "roster text aligns activity columns for active and pending placements" (stdout text)
    ("2 members:\n  member_id  name           kind      backend   window         pane_id  idle\n" ++
      "  1          director       director  codex     window         %1       -\n" ++
      "  2          worker         member    codex     (pending)      (pending)  -\n")
  let json := run ["list", "1", "--json"] (host rows {})
  complete "roster JSON" json 0
  let payload ← succeed "roster JSON" (Lean.Json.parse (stdout json))
  let members ← succeed "roster rows" payload.getArr?
  let identities ← members.toList.mapM fun row => do
    let fields ← succeed "roster member fields" row.getObj?
    expectExact "roster exposes identity, placement and activity"
      (fields.toList.map Prod.fst) ["idle", "kind", "last_recv", "last_sent", "member_id", "name", "placement"]
    return (← succeed "roster member ID" (row.getObjVal? "member_id" >>= Lean.Json.getNat?),
      ← succeed "roster kind" (row.getObjVal? "kind" >>= Lean.Json.getStr?))
  expectExact "roster preserves member kind and ID order" identities [(1, "director"), (2, "member")]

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
  checkFailedHealth "show: a running child cannot disappear from health"
    { goodHealth with child := none, observation := none, delivery := none }

private def checkShowDiagnostics : IO Unit := do
  let row (id : Int) (message : String) (second : Nat) : Wire.Value :=
    let last := { time with second := second }
    .obj [("diagnostic_id", .num ⟨id, 0⟩), ("source", .str "observation"), ("message", .str message),
      ("first_at", .str time.stamp), ("last_at", .str last.stamp), ("count", .num ⟨1, 0⟩)]
  let rows := [row 4 "tie later ID" 5, row 2 "oldest" 1, row 6 "fourth timestamp" 3,
    row 5 "third timestamp" 4, row 1 "tie earlier ID" 5, row 3 "newest" 6]
  let result := showMember ["--json"] startedRuntime { diagnostics := .ok rows }
  complete "show: newest five diagnostics" result 0
  let output := stdout result
  let recorded := ((output.splitOn "\"message\":\"").drop 1).filterMap fun tail =>
    (tail.splitOn "\"").head?
  expectExact "show: diagnostic order" recorded
    ["newest", "tie later ID", "tie earlier ID", "third timestamp", "fourth timestamp"]
  expectExact "show: diagnostic identity is internal" (contains output "\"diagnostic_id\"") false
  let bad := showMember ["--json"] startedRuntime { diagnostics := .ok [.obj [("source", .str "observation")]] }
  complete "show: malformed diagnostic" bad 1
  expectExact "show: malformed diagnostic has empty stdout" (stdout bad) ""
  let phantom := showMember ["--json"] { startedRuntime with interaction := some 42 } {}
  complete "show: phantom interaction" phantom 1
  expectExact "show: phantom interaction has empty stdout" (stdout phantom) ""

private def checkShowSuffix : IO Unit := do
  for (status, probe, suffix) in [
      ("running", .error "runner unreachable", "unavailable"),
      ("running", .ok ({ identity := memberIdentity, runner } : Cli.Member.Health), "pending"),
      ("exited", .error "skipped probe", "-")] do
    let result := showMember [] (runtime status) { probe }
    complete s!"show text: {suffix}" result 0
    expectExact s!"show text: {suffix}" (stdout result)
      s!"2 worker window=window\nRuntime: run=7 mode=approve-for-me status={status} observation={suffix}\n"

private def checkDirectorDelivery : IO Unit := do
  let identity : Cli.Doctor.DirectorIdentity :=
    ⟨databaseIdentity, "director-session", 1, 1, runner, child⟩
  let binding : Cli.Doctor.DirectorBinding :=
    ⟨identity, "codex", "tmux", "/tmp/tmux.sock", "session", "@1", "%1", none, none, none, none⟩
  let probe : Cli.Doctor.DirectorProbe :=
    ⟨.ok true, .ok true, ⟨0, 1000000, .ok (identity, ⟨"unavailable", "fenced", some 41⟩)⟩, 0⟩
  let observed : Cli.Member.ShowEvidence :=
    { directorBinding := .ok (some binding), directorProbe := some probe, databaseIdentity := some databaseIdentity
      canonicalDefault := some ⟨s!"/home/test/.local/share/cafleet/cafleet_{version}.db", .ok "/default.db"⟩ }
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

private def tmuxAt (deadline : Option Nat) (finishedAt : Nat) (arguments : List String)
    (result : Multiplexer.HostResult) : Multiplexer.HostObservation :=
  ⟨⟨["tmux", "-S", "/tmp/tmux.sock"] ++ arguments, deadline, true⟩, finishedAt, .aggregate result⟩

private def tmux (arguments : List String) (output : String) : Multiplexer.HostObservation :=
  tmuxAt (some 10000) 5 arguments (.succeeded output.toUTF8)

private def contextArgs (pane : String) : List String :=
  ["display-message", "-p", "-t", pane, "#{session_name}|#{window_id}|#{pane_id}"]

private def layoutArgs (window : String) : List String :=
  ["list-panes", "-t", window, "-F",
    "#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_height}"]

private def startup : Lifecycle.StartupBinding := ⟨runnerOwner, 17, "%2"⟩

private def creatorOwner : Lifecycle.Ownership :=
  { runnerOwner with epoch := 1, kind := .creator, process := ⟨4, "creator"⟩ }

private def createEvidence (beforeProbeMs : Nat) : Cli.Member.CreateEvidence :=
  { tentativeDatabase := database, lockWaitMs := 0, layoutLock := .ok true
    deferTermination := .ok (), muxExecutable := .ok "/bin/tmux"
    path := ["/bin"], executableStat := fun _ => some ⟨true, 493⟩
    preset := fun _ => .ok ByteArray.empty
    readLayout := fun _ _ => .ok ⟨⟨0, 0, 80, 10⟩, [⟨"%1", ⟨0, 0, 80, 10⟩⟩], false⟩
    readContext := fun _ => .ok (some ⟨"session", "@1", "%1"⟩)
    beforeProbeMs, versionProbe := .exited 0 "0" ("codex 0.177.3\n".toUTF8) ByteArray.empty
    canonicalDatabase := .ok database
    defaultDatabase := ⟨s!"/home/test/.local/share/cafleet/cafleet_{version}.db", .ok database⟩
    artifactsCheck := .ok (), size := .ok (24, 80), nonce := .ok nonce, creator := .ok "creator"
    registered := .ok creatorOwner, descriptor := .ok "/descriptor", spawnStartsMs := 1
    spawn := [
      tmux ["new-window", "-d", "-t", "session:", "-n", "cafleet-1-1", "-c", "/", "-P", "-F",
        "#{window_id}|#{pane_id}", "/bin/cafleet", "--database-url", databaseUrl, "__member-run",
        "--descriptor", "/descriptor"] "@2|%2\n",
      tmux (contextArgs "%2") "session|@2|%2\n",
      tmux ["select-pane", "-t", "%2", "-T", "2 - worker"] ""]
    prepared := .ok startup, published := .ok (), started := .ok (1, startup, child, child)
    runtime := .ok (runtime "running"), shutdown := fun _ => .ok ()
    close := fun pane => [
      tmuxAt none 5 (contextArgs pane.paneId) (.succeeded "session|@2|%2\n".toUTF8),
      tmuxAt none 5 ["kill-pane", "-t", pane.paneId] (.succeeded ByteArray.empty)]
    restore := fun pane => [tmuxAt none 5 (layoutArgs pane.windowId)
      (.failed "can't find window: @2\n".toUTF8 [])]
    remove := fun _ => .ok (), rollbackRemove := fun _ => .ok ()
    rollback := .ok () }

private def createWith (evidence : Cli.Member.CreateEvidence) (options : List String := []) :
    Cli.Transition :=
  run (["create", "--fleet-id", "1", "--name", "worker"] ++
    options ++ ["work"]) (host emptyFleet { create := some evidence })

private def create (beforeProbeMs : Nat) (options : List String := []) : Cli.Transition :=
  createWith (createEvidence beforeProbeMs) options

private def checkCreateDeadline : IO Unit := do
  let expired := create 10001
  complete "create: deadline before probe" expired 1
  expectExact "create: no registration after expiry" (cliCommits expired) []
  expectExact "create: no stdout after expiry" (stdout expired) ""
  require "create: no version probe launches after expiry"
    (!(cliRequests expired).any (fun request => request.1 == "probe native version"))
  let registered := createWith { createEvidence 0 with times := { registeredMs := some 10000 } }
  complete "create: registration result at deadline" registered 1
  expectExact "create: registration at deadline rolls back before descriptor preparation"
    (cliCommits registered, (cliRequests registered).any (·.1 == "prepare launch descriptor"), stdout registered)
    (["register pending member and run", "rollback member registration"], false, "")
  let late := createWith { createEvidence 0 with times := { startMs := some 9999 } }
  complete "create: started reply at deadline" late 1
  expectExact "create: late reply rolls back the published run" (cliCommits late)
    ["register pending member and run", "transfer creator ownership to runner",
      "publish placement", "rollback member registration"]
  let cleanup := (cliRequests late).filter fun request =>
    ["shutdown owned runner", "close failed launch pane", "restore spawned window",
      "remove launch descriptor", "rollback member registration"].contains request.1
  expectExact "create: compensate the verified owner, pane and descriptor" cleanup [
    ("shutdown owned runner", ["runner"]), ("close failed launch pane", ["@2", "%2"]),
    ("restore spawned window", ["@2"]), ("remove launch descriptor", ["/descriptor"]),
    ("rollback member registration", ["2"])]
  expectExact "create: late reply has no stdout" (stdout late) ""

private def checkCreateHandshake : IO Unit := do
  let fixture := createEvidence 0
  let started := createWith fixture
  complete "create startup handshake" started 0
  let registration := ["register pending member and run", "transfer creator ownership to runner",
    "publish placement"]
  expectExact "create transfers ownership before publishing the pane" (cliCommits started)
    (registration ++ ["mark member started"])
  let wrongOwner := { startup with owner := { runnerOwner with runId := 8 } }
  let rejected := createWith { fixture with prepared := .ok wrongOwner }
  complete "create rejects Prepare for a different allocated run" rejected 1
  expectExact "create rejects the wrong run before transfer and publication"
    (cliCommits rejected, stdout rejected) (["register pending member and run", "rollback member registration"], "")
  for (label, invalid) in [
      ("connection", { startup with connection := 18 }),
      ("pane", { startup with pane := "%9" }),
      ("run", { startup with owner := { runnerOwner with runId := 8 } })] do
    let result := createWith { fixture with started := .ok (1, invalid, child, child) }
    complete s!"create rejects a different Start {label}" result 1
    expectExact s!"create compensates invalid Start {label} without reporting success"
      (cliCommits result, stdout result) (registration ++ ["rollback member registration"], "")
  let result := createWith { fixture with started := .error "startup connection closed" }
  complete "create handles disconnect after publication" result 1
  expectExact "create compensates a disconnected startup without marking the child started"
    (cliCommits result, stdout result) (registration ++ ["rollback member registration"], "")
  for rollback in [true, false] do
    let result := createWith { fixture with
      remove := fun _ => .error "injected final unlink failure"
      rollback := if rollback then .ok () else .error "injected registration rollback failure" }
    complete s!"create handles final unlink failure with rollback={rollback}" result 1
    require "create preserves final unlink as the primary error"
      ((stderr result).startsWith (Formatting.applicationError "injected final unlink failure"))
    expectExact "create reports a failed registration rollback alongside the primary error"
      (contains (stderr result) "injected registration rollback failure") (!rollback)
    let cleanup := ["remove launch descriptor", "shutdown owned runner", "close failed launch pane",
      "restore spawned window", "remove launch descriptor", "rollback member registration"]
    expectExact "create attempts compensation after final unlink fails"
      (((cliRequests result).map Prod.fst).filter cleanup.contains) cleanup
    expectExact "create commits deregistration and the failed-run update together"
      (cliCommits result, result.storage.placements.any (·.member == 2),
        result.storage.runs.any (fun run => run.member == 2 &&
          run.payload.any (fun cell => match cell with | .text "failed" => true | _ => false)),
        stdout result)
      (registration ++ ["mark member started"] ++ (if rollback then ["rollback member registration"] else []),
        !rollback, rollback, "")

private def modeIntent (label : String) (result : Cli.Transition) : IO (List (Option String)) := do
  complete label result 0
  let some run := result.storage.runs.find? (·.member == 2)
    | throw <| IO.userError s!"{label}: no persisted run"
  (run.payload.drop 2 |>.take 3).mapM fun
    | .text text => pure (some text)
    | .null => pure none
    | _ => throw <| IO.userError s!"{label}: non-text mode intent"

private def checkCreateModeIntent : IO Unit := do
  let omitted ← modeIntent "create: implicit permission mode" (create 0)
  let explicit ← modeIntent "create: explicit permission mode" (create 0 ["--permission-mode", "approve-for-me"])
  expectExact "create: implicit mode intent" omitted
    [some "approve-for-me", some "0.177.3", none]
  expectExact "create: explicit mode intent" explicit
    [some "approve-for-me", some "0.177.3", some "approve-for-me"]

private def checkLiteralStartupPrompt : IO Unit := do
  let body := "  Draft {\"state\":\"ready\"}.\n日本語\r\n"
  let header := "FLEET ID: 31\nDIRECTOR MEMBER ID: 203\nYOUR MEMBER ID: 207\nCODING AGENT: codex\n"
  let ready := "READY COMMAND: cafleet message send --from-member-id 207 --to-member-id 203 \"ready\""
  expectSuccess "member startup uses allocated identities and preserves the exact prompt bytes"
    (Cli.Member.renderSpawnPrompt body 31 203 207 "codex" none)
    (header ++ "DATABASE URL: default\n" ++ ready ++ "\n\n" ++ body)
  let url := "sqlite:////tmp/team's workspace/cafleet.db"
  let quoted := "'sqlite:////tmp/team'\\''s workspace/cafleet.db'"
  expectSuccess "member startup quotes the canonical URL as one ready argument"
    (Cli.Member.renderSpawnPrompt body 31 203 207 "codex" (some url))
    (header ++ "DATABASE URL: " ++ url ++ "\n" ++ ready ++ " --database-url " ++ quoted ++ "\n\n" ++ body)
  for suffix in ["\rhidden", "\nhidden"] do
    expectExact "member startup rejects a multiline database URL"
      (Cli.Member.renderSpawnPrompt body 31 203 207 "codex" (some (url ++ suffix))).isOk false

private def checkEmittedPermissionArgv : IO Unit := do
  let emitted := ["/bin/codex", "--no-daemon", "--ask-for-approval", "never",
    "--sandbox", "workspace-write", "--model", "review", "private prompt"]
  expectSuccess "launch validation extracts only the permission arguments from the child argv"
    (Backend.emittedPermissionArgv .codex (some "never") "never" emitted)
    ["--ask-for-approval", "never", "--sandbox", "workspace-write"]
  let changed := emitted.map fun arg => if arg == "workspace-write" then "read-only" else arg
  for (resolved, argv) in [("never", changed), ("on-request", emitted)] do
    expectExact "launch validation rejects permission arguments inconsistent with the launch policy"
      (Backend.emittedPermissionArgv .codex (some "never") resolved argv).isOk false

private def shutdownFrame (cleanupState : String) : Wire.Value :=
  .obj [("protocol_version", .num ⟨3, 0⟩), ("result", .obj [
    ("native_exit", .null), ("cleanup_state", .str cleanupState), ("diagnostics", .arr [])])]

private def shutdownEvidence (cleanup : ControlFrame.CleanupState) (startedMs deadlineMs : Nat) :
    Except String (ControlExchange.Shutdown × ControlExchange.Exchange) := do
  let identity ← Wire.parseOrdered
    (r#"{"database_identity_json":{"canonical_path":"/cafleet.db","instance_id":"0123456789abcdef0123456789abcdef","device":1,"inode":2},"fleet_id":1,"member_id":2,"director_member_id":1,"run_id":7,"owner_epoch":2,"launch_nonce":"TOKEN"}"#.replace "TOKEN" nonce)
  let request ← ControlFrame.encodeFrame (.obj [
    ("protocol_version", .num ⟨3, 0⟩), ("kind", .str "shutdown"), ("identity", identity)])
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

private def deleteRuntime (status : Lifecycle.RunStatus) : List Events.State :=
  let selected := { memberRun status with endedAt := if status.terminal then some time.stamp else none }
  let unrelated := { selected with owner := { runnerOwner with runId := 8 }, memberId := 3 }
  [⟨unrelated, [], [], [], []⟩, ⟨selected, [], [], [], []⟩]

private def runDelete (observed : Cli.Member.DeleteEvidence)
    (runtime : List Events.State := deleteRuntime .prepared)
    (termination : Cli.Member.DeleteTermination := {}) : Cli.Transition :=
  let selected := host recordedFleet {
    delete := fun _ => some observed
    deleteTermination := fun _ => termination }
  run ["delete", "2"] { selected with
    common := { selected.common with runtime } }

private def deleteEvidence (retryMs : Nat) (pending : Bool := false) (layoutWait : Nat := 0)
    (times : Cli.Member.DeleteTimes := {}) : Cli.Member.DeleteEvidence :=
  let pendingPlacement : Storage.PlacementRow :=
    { workerPlacement with windowId := none, windowName := none, paneId := none }
  let pendingRows :=
    { recordedFleet with placements := [directorPlacement, pendingPlacement] }
  let retries : List Cli.Member.LockAttempt := [⟨0, .ok false⟩, ⟨retryMs, .ok true⟩]
  let pendingRead : Cli.Member.TeardownRead := .fresh pendingRows (deleteRuntime .prepared)
  let deadline := some (5000 + layoutWait)
  let closedAt := max (retryMs + layoutWait) (times.recoveryStartsMs.getD 0)
  { paneLocks := if pending then retries ++ [⟨retryMs + 50, .ok true⟩] else retries
    rechecks := if pending then [(1, pendingRead), (2, .unchanged)] else [(1, .unchanged)]
    times, layoutLock := .ok layoutWait, ownerProcess := .ok (.live runner)
    shutdown := shutdownEvidence .complete (retryMs + layoutWait) (5000 + layoutWait)
    recovery := .ok (.recovered (.fresh recordedFleet (deleteRuntime .exited)))
    close := [
      tmuxAt deadline closedAt (contextArgs "%2") (.succeeded "session|@1|%2\n".toUTF8),
      tmuxAt deadline closedAt ["kill-pane", "-t", "%2"] (.succeeded ByteArray.empty)]
    finalize := .ok ()
    restore := [
      tmuxAt deadline closedAt (contextArgs "%1") (.succeeded "session|@1|%1\n".toUTF8),
      tmuxAt deadline closedAt (layoutArgs "@1") (.succeeded "%1|0|0|80|24|24\n".toUTF8)] }

private def delete (retryMs : Nat) (pending : Bool := false) (layoutWait : Nat := 0)
    (times : Cli.Member.DeleteTimes := {}) : Cli.Transition :=
  runDelete (deleteEvidence retryMs pending layoutWait times)

private def checkDeleteBackoff : IO Unit := do
  let timely := delete 50
  complete "delete: 50 ms retry control" timely 0
  expectExact "delete: retry control deregisters" (cliCommits timely) ["deregister member"]
  let early := delete 0
  require "delete: an early retry was accepted" (!early.completeEvidence || early.exitCode != 0)
  expectExact "delete: early retry does not deregister" (cliCommits early) []
  expectExact "delete: early retry does not issue a second pane lock"
    ((cliRequests early).countP (·.1 == "try pane input lock")) 1
  require "delete: early retry does not enter cleanup"
    (!(cliRequests early).any (fun request => request.1 == "shutdown member runtime"))
  let pending := delete 50 true
  complete "delete: fresh snapshot shows a pending placement" pending 0
  expectExact "delete: pending placement deregisters" (cliCommits pending) ["deregister member"]
  expectExact "delete: pending placement needs no third pane lock"
    ((cliRequests pending).countP (·.1 == "try pane input lock")) 2
  require "delete: pending placement does not close the stale pane"
    (!(cliRequests pending).any (fun request => request.1 == "close member pane"))
  require "delete: pending output names the absent pane"
    (contains (stdout pending) "(pending — no pane)")
  let inBudget := delete 50 false 200 { recoveryStartsMs := some 5199 }
  complete "delete: recovery at one millisecond before the extended deadline" inBudget 0
  require "delete: recovery receives the remaining budget"
    ((cliRequests inBudget).contains ("recover member runtime", ["2", "1"]))
  let expired := delete 50 false 200 { recoveryStartsMs := some 5200 }
  complete "delete: recovery at the extended deadline" expired 1
  require "delete: elapsed work never starts recovery at the extended deadline"
    (!(cliRequests expired).any (fun request => request.1 == "recover member runtime"))
  expectExact "delete: expired recovery does not deregister" (cliCommits expired) []

private def checkDeleteRejected (label : String) (result : Cli.Transition)
    (shutdownRequested : Bool) : IO Unit := do
  let operations := (cliRequests result).map Prod.fst
  expectExact s!"{label}: no pane close ({repr operations})" (operations.contains "close member pane") false
  expectExact s!"{label}: no cleanup recovery" (operations.contains "recover member runtime") false
  expectExact s!"{label}: no deregistration" (cliCommits result) []
  expectExact s!"{label}: shutdown request" (operations.contains "shutdown member runtime") shutdownRequested
  expectExact s!"{label}: stdout" (stdout result) ""
  complete label result 1

private def checkDeleteRunIdentity : IO Unit := do
  checkDeleteRejected "delete: registered run is absent"
    (runDelete (deleteEvidence 50) []) false
  let terminal := runDelete { deleteEvidence 50 with recovery := .ok (.recovered .unchanged) }
    (deleteRuntime .exited)
  complete "delete: terminal run is already ready for recovery" terminal 0
  require "delete: terminal owner must not receive shutdown"
    (!(cliRequests terminal).any (·.1 == "shutdown member runtime"))
  let replacement := (deleteRuntime .exited).map fun state =>
    if state.run.memberId == 2 then
      { state with run := { state.run with owner := { runnerOwner with runId := 9 } } }
    else state
  let fresh : Cli.Member.TeardownRead := .fresh recordedFleet replacement
  let base := deleteEvidence 50
  let missing := tmuxAt (some 5000) 50 (contextArgs "%2") (.failed "can't find pane: %2\n".toUTF8 [])
  let retired := runDelete { base with close := [missing] }
  complete "delete: a manually closed pane is still deregistered" retired 0
  expectExact "delete: an absent pane requires no kill request"
    (cliCommits retired, (cliRequests retired).any fun item => item.2.contains "kill-pane")
    (["deregister member"], false)
  for (label, reads, closes) in [
      ("before close", { beforeClose := fresh : Cli.Member.TeardownReads }, 0),
      ("after close", { afterClose := fresh : Cli.Member.TeardownReads }, 1)] do
    let result := runDelete { base with reads }
    complete s!"delete: replacement {label}" result 1
    let operations := (cliRequests result).map Prod.fst
    expectExact s!"delete: replacement {label} bounds irreversible pane closes"
      (operations.countP (· == "close member pane")) closes
    expectExact s!"delete: replacement {label} skips deregistration and layout restoration"
      (cliCommits result, operations.contains "restore recorded window", stdout result) ([], false, "")
    expectExact s!"delete: replacement {label} preserves the placements"
      (result.storage.placements.map (fun placement => (placement.member, placement.paneId)))
      [(1, some "%1"), (2, some "%2")]
    expectExact s!"delete: replacement {label} preserves the registry"
      (result.storage.members.map (fun member => (member.id, member.status))) [(1, "active"), (2, "active")]
    expectExact s!"delete: replacement {label} remains the selected durable run"
      (result.runtime.findSome? (fun state => if state.run.memberId == 2 then some state.run.owner.runId else none))
      (some 9)
  let staleRetry (atMs : Nat) : Cli.Member.DeleteEvidence := { base with
    paneLocks := [⟨0, .ok true⟩, ⟨atMs, .ok true⟩], rechecks := [(0, fresh), (1, .unchanged)]
    recovery := .ok (.recovered .unchanged) }
  let retried := runDelete (staleRetry 50)
  complete "delete: reload a replacement after acquiring the original pane lock" retried 0
  let operations := (cliRequests retried).map Prod.fst
  expectExact "delete: close the replacement pane after a 50 ms retry"
    ((cliRequests retried).filter (fun request => request.1 == "try pane input lock"),
      operations.countP (· == "close member pane"))
    ([("try pane input lock", ["%2", "0", "5000"]),
      ("try pane input lock", ["%2", "50", "5000"])], 1)
  expectExact "delete: terminal replacement deregisters without shutdown"
    (operations.contains "shutdown member runtime", cliCommits retried) (false, ["deregister member"])
  let early := runDelete (staleRetry 49)
  require "delete: stale acquired identity rejects a retry at 49 ms" (!early.completeEvidence)
  expectExact "delete: premature stale retry takes no second lock and commits nothing"
    ((cliRequests early).countP (·.1 == "try pane input lock"), cliCommits early) (1, [])
  let terminated := runDelete (staleRetry 50) (deleteRuntime .prepared) { deferredSignals := [.term] }
  complete "delete: SIGTERM waits for the single stale-retry span" terminated 143
  expectExact "delete: release the stale lock, wait, then release the layout and replacement locks before SIGTERM"
    ((cliRequests terminated).map Prod.fst |>.filter (fun name => [
      "defer termination signals", "try pane input lock", "release pane input lock",
      "wait for member deletion retry", "release fleet layout lock", "restore termination signal mask",
      "deliver deferred signal"].contains name))
    ["defer termination signals", "try pane input lock", "release pane input lock",
      "wait for member deletion retry", "try pane input lock", "release fleet layout lock",
      "release pane input lock", "restore termination signal mask", "deliver deferred signal"]
  expectExact "delete: SIGTERM is delivered after durable deregistration and before success output"
    (cliCommits terminated, stdout terminated, (cliRequests terminated).filter (·.1 == "deliver deferred signal"))
    (["deregister member"], "", [("deliver deferred signal", ["SIGTERM"])])

private def checkDeleteIncompleteShutdown : IO Unit := do
  let result := runDelete (deleteEvidence 50)
  complete "delete: explicit complete shutdown with no native exit" result 0
  expectExact "delete: complete shutdown deregisters" (cliCommits result) ["deregister member"]
  let incomplete := runDelete { deleteEvidence 50 with shutdown := shutdownEvidence .incomplete 50 5000 }
  checkDeleteRejected "delete: explicit incomplete shutdown with empty diagnostics" incomplete true
  require s!"delete: decoded shutdown result must report incomplete cleanup: {stderr incomplete}"
    (contains (stderr incomplete) "member 2 child cleanup remains unconfirmed:")

private def checkTmuxRightColumnArgv : IO Unit :=
  expectSuccess "tmux: empty right-column spawn argv"
    (Multiplexer.tmuxCreateArgs ⟨.tmux, "/tmp/tmux.sock"⟩
      (.column "@1" "%1" true) "/" ["/bin/cafleet", "__member-run"])
    ["tmux", "-S", "/tmp/tmux.sock", "split-window", "-h", "-f", "-l", "50%", "-d", "-t", "%1",
      "-P", "-F", "#{pane_id}", "/bin/cafleet", "__member-run"]

private def checkLivePlacement : IO Unit := do
  let server : Multiplexer.Server := ⟨.tmux, "/tmp/tmux.sock"⟩
  let director : Multiplexer.Context := ⟨"session", "@1", "%1"⟩
  let resident (id : Int) (pane : String) : Multiplexer.Resident :=
    ⟨id, 1, ⟨"session", "@2", pane⟩, "overflow"⟩
  let residents := [resident 2 "%2", resident 3 "%3", resident 4 "%4"]
  let contexts := director :: residents.map (·.context)
  let readContext (pane : String) : Except String (Option Multiplexer.Context) :=
    .ok (contexts.find? (·.pane == pane))
  let shared := "%1|0|0|39|50|50\n%9|40|0|40|50|50\n"
  let overflow := "%4|0|25|39|25|50\n%3|40|0|40|50|50\n%2|0|0|39|24|50\n"
  let readLayout (window : String) (_ : List String) :=
    Multiplexer.tmuxLayout (if window == "@1" then shared else overflow) (fun _ => false)
  let choose context :=
    Multiplexer.choosePlacement 1 server director "director" 1 residents readLayout context
  let slot ← succeed "plan placement using native tmux rectangles" (choose readContext)
  expectDecision "skip the verified shared window and append to the shorter stack's live pane"
    slot.target (.column "@2" "%3" false)
  for invalid in [none, some ⟨"session", "@9", "%4"⟩] do
    let result := choose fun pane => if pane == "%4" then .ok invalid else readContext pane
    expectExact "a missing or moved registered pane prevents placement" result.isOk false
  let contextArgs := ["display-message", "-p", "-t", "%2", "#{session_name}|#{window_id}|#{pane_id}"]
  let (spawn, trace) ← succeed "recheck the selected window before native split"
    (Multiplexer.runOperation 0 [tmux contextArgs "session|@9|%2\n"]
      (Multiplexer.spawnPane server 10000 slot "/" ["/bin/cafleet"] 5 "worker" (fun _ => false)))
  expectExact "a changed anchor at split time emits only the context check"
    (spawn.isOk, trace.requests.map (·.argv)) (false, [server.argv contextArgs])

private def checkTmuxCreatedContext : IO Unit := do
  let server : Multiplexer.Server := ⟨.tmux, "/tmp/tmux.sock"⟩
  let slot : Multiplexer.SlotPlacement := ⟨1, "overflow", .newWindow "session" "overflow", some 0, none, .left⟩
  let launch := ["new-window", "-d", "-t", "session:", "-n", "overflow", "-c", "/",
    "-P", "-F", "#{window_id}|#{pane_id}", "/bin/cafleet"]
  let context := contextArgs "%2"
  for (label, observation) in [
      ("moved pane", Multiplexer.HostResult.succeeded "session|@9|%2\n".toUTF8),
      ("foreign session", .succeeded "other|@2|%2\n".toUTF8),
      ("missing pane", .failed "can't find pane: %2\n".toUTF8 [])] do
    let (spawn, trace) ← succeed label
      (Multiplexer.runOperation 0 [tmux launch "@2|%2\n", tmuxAt (some 10000) 5 context observation]
        (Multiplexer.spawnPane server 10000 slot "/" ["/bin/cafleet"] 5 "worker" (fun _ => false)))
    let .error failure := spawn
      | throw <| IO.userError s!"tmux accepted a {label} after creating a window"
    expectDecision s!"{label}: ambiguous creation is reported after verifying the returned pane"
      (failure.started, failure.cleanup) (true, some .unknown)
    expectExact s!"{label}: creation and lookup are the only native commands"
      (trace.requests.map (·.argv)) ([launch, context].map server.argv)

private def checkHerdrResidualRestore : IO Unit := do
  let server : Multiplexer.Server := ⟨.herdr, "test"⟩
  let window : Multiplexer.ManagedWindow := ⟨"work", "tab", "overflow", 1, ["pane"], none, "Restore the layout"⟩
  let currentArgs := ["pane", "current", "--pane", "pane"]
  let layoutArgs := ["pane", "layout", "--pane", "pane"]
  let resizeArgs := ["pane", "resize", "--pane", "pane", "--direction", "right", "--amount", "0.5"]
  let observe args (body : String) : Multiplexer.HostObservation :=
    ⟨⟨server.argv args, some 10000, true⟩, 5, .aggregate (.succeeded body.toUTF8)⟩
  let current := observe currentArgs r#"{"result":{"pane":{"workspace_id":"work","tab_id":"tab","pane_id":"pane"}}}"#
  let layout (width splits : String) := observe layoutArgs
    (r#"{"result":{"layout":{"workspace_id":"work","tab_id":"tab","area":{"x":0,"y":0,"width":80,"height":50},"panes":[{"pane_id":"pane","rect":{"x":0,"y":0,"width":WIDTH,"height":50}}],"splits":SPLITS}}}"#
      |>.replace "WIDTH" width |>.replace "SPLITS" splits)
  let residual := layout "40" r#"[{"direction":"right","ratio":0.5,"rect":{"x":0,"y":0,"width":80,"height":50}}]"#
  let initial := [current, residual, observe resizeArgs r#"{"result":{}}"#, current]
  for (recheck, success) in [(layout "80" "[]", true), (residual, false)] do
    let (result, trace) ← succeed "run herdr survivor restoration"
      (Multiplexer.runOperation 0 (initial ++ [recheck])
        (Multiplexer.restoreWindow server (some 10000) window (fun _ => false)))
    expectExact "herdr restores a residual split and checks the same full-width survivor"
      (result.isOk, trace.requests.map (·.argv))
      (success, [currentArgs, layoutArgs, resizeArgs, currentArgs, layoutArgs].map server.argv)

#eval show IO Unit from do
  let cases := [("roster", checkRoster),
    ("show recorded run", checkShowRecordedRun), ("show health validation", checkShowMalformedHealth),
    ("show diagnostics", checkShowDiagnostics), ("show suffixes", checkShowSuffix),
    ("show Director delivery", checkDirectorDelivery),
    ("creation deadline", checkCreateDeadline), ("creation handshake", checkCreateHandshake),
    ("creation mode intent", checkCreateModeIntent), ("literal startup prompt", checkLiteralStartupPrompt),
    ("emitted permission arguments", checkEmittedPermissionArgv), ("deletion retry", checkDeleteBackoff),
    ("deletion run identity", checkDeleteRunIdentity),
    ("deletion incomplete shutdown", checkDeleteIncompleteShutdown),
    ("tmux right-column argv", checkTmuxRightColumnArgv), ("live placement", checkLivePlacement),
    ("tmux created context", checkTmuxCreatedContext),
    ("herdr residual split", checkHerdrResidualRestore)]
  let mut errors := []
  for (name, check) in cases do
    try
      check
      IO.println s!"PASS: {name}"
    catch error =>
      errors := errors ++ [s!"{name}: {error}"]
  unless errors.isEmpty do throw <| IO.userError (String.intercalate "\n" errors)

end MemberReview
