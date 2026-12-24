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
        database := [⟨database, current, current, current, .ok (), .ok ()⟩]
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

private def showMember (args : List String) (observed : Cli.Member.ShowEvidence) : Cli.Transition :=
  run ("show" :: "2" :: args) (host recordedFleet { showMember := fun _ => some observed })

private def checkShowRecordedRun : IO Unit := do
  let result := showMember ["--json"] {}
  complete "show: recorded run with unavailable probe" result 0
  require s!"show hid the recorded run: {stdout result}"
    (contains (stdout result) "\"runtime\":{\"run_id\":7,")

private def checkShowMalformedHealth : IO Unit := do
  let observation : Cli.Member.Observation :=
    ⟨.obj [("visibility", .str "unknown"), ("eligibility", .str "hold:gap"),
      ("degraded", .bool true), ("diagnostic", .null)], "hold:gap", true, none⟩
  let result := showMember ["--json"]
    { runtime := some (runtime "running"), probe := .ok ⟨some observation, some ⟨"fenced", 41⟩⟩ }
  complete "show: contradictory health" result 0
  let output := stdout result
  require s!"show accepted contradictory health: {output}"
    (contains output "\"observation_probe\":\"failed\",\"observation\":null,")
  require s!"show exposed delivery from contradictory health: {output}"
    (contains output "\"message_delivery\":null")

private def checkShowSuffix : IO Unit := do
  for (status, probe, suffix) in [
      ("running", .error "runner unreachable", "unavailable"),
      ("running", .ok (⟨none, none⟩ : Cli.Member.Health), "pending"),
      ("exited", .error "skipped probe", "-")] do
    let result := showMember [] { runtime := some (runtime status), probe }
    complete s!"show text: {suffix}" result 0
    expect s!"show text: {suffix}" (stdout result)
      s!"2 worker active window=window\nRuntime: run=7 mode=approve-for-me status={status} coverage=tested observation={suffix}\n"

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

private def create (beforeProbeMs : Nat) (options : List String := []) : Cli.Transition :=
  run (["create", "--fleet-id", "1", "--name", "worker", "--description", "observe"] ++
    options ++ ["work"]) (host emptyFleet { create := some (createEvidence beforeProbeMs) })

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

private def delete (retryMs : Nat) : Cli.Transition :=
  let evidence : Cli.Member.DeleteEvidence :=
    { paneLocks := [⟨0, .ok true, false⟩, ⟨retryMs, .ok true, true⟩]
      layoutLock := .ok 0, beforeCleanup := true, runStatus := some "running", liveOwner := true
      shutdown := .ok [], beforeRecovery := true, recovery := .ok true, beforeClose := true
      close := .ok (), afterClose := true, finalize := .ok (), restore := .ok () }
  run ["delete", "2"] (host recordedFleet { delete := fun _ => some evidence })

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

private def checkTmuxRightColumnArgv : IO Unit :=
  expect "tmux: empty right-column spawn argv"
    (Multiplexer.tmuxCreateArgs ⟨.tmux, "/tmp/tmux.sock"⟩
      (.column "@1" .right [] ["%1"]) "/" ["/bin/cafleet", "__member-run"])
    (.ok ["tmux", "-S", "/tmp/tmux.sock", "split-window", "-h", "-f", "-l", "50%", "-d", "-t", "%1",
      "-P", "-F", "#{pane_id}", "/bin/cafleet", "__member-run"])

#eval show IO Unit from do
  let cases := [("show recorded run", checkShowRecordedRun), ("show health validation", checkShowMalformedHealth),
    ("show suffixes", checkShowSuffix), ("creation deadline", checkCreateDeadline),
    ("creation mode intent", checkCreateModeIntent), ("deletion retry", checkDeleteBackoff),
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
