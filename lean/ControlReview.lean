import Spec.Cli.Control
import Spec.Cli
import ReviewSupport

open Cli ReviewSupport

private def utf8 (bytes : ByteArray) : IO String :=
  match String.fromUTF8? bytes with
  | some value => pure value
  | none => throw <| IO.userError "CLI result was not UTF-8"

private def call (host : CommonHost) (evidence : Control.Evidence) (argv : List String) : IO Transition := do
  let inv ← match Cli.parse argv with
    | .ok inv => pure inv
    | .error cause => throw <| IO.userError s!"CLI argv: {repr cause}"
  return Cli.runExecution host do
    Cli.requireDirector inv
    Cli.Control.execute host evidence inv

private def wallTime : Storage.WallTime := ⟨2026, 2, 3, 1, 2, 0, 0⟩

private def generation : String := String.ofList (List.replicate 64 'a')

private def owner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "0123456789abcdef0123456789abcdef", ⟨1, 2⟩⟩, 7, 2, .runner, ⟨5, "start"⟩,
    ⟨1, 6⟩, ⟨1, 7⟩, generation⟩

private def activeRun : Events.Run := ⟨owner, 2, 1, 1, "codex", some "0.177.3", .running, none, none, none⟩

private def selectedFile : Storage.FileObservation :=
  .existing ⟨.readable, .ok 1128351299, .ok [⟨.table, "cafleet_database"⟩],
    .ok (some (.text "0.44.0"))⟩

private def baseHost : CommonHost := {
  release := ⟨"0.44.0", ByteArray.empty, .ok [], .ok [], .ok [], []⟩
  wallTime
  canonicalExecutable := "/bin/cafleet"
  stdoutWrites := [.written]
  rows := {
    fleets := [{ id := 1, name := "review", createdAt := wallTime.stamp, director := some 1 }]
    members := [⟨1, 1, "director", wallTime.stamp, "active", ""⟩,
      ⟨2, 1, "worker", wallTime.stamp, "active", ""⟩]
    placements := [⟨1, "review", "/a", "tmux", "codex", 0,
      some "@0", some "director", some "%0", "left"⟩, ⟨2, "review", "/a", "tmux", "codex", 1,
      some "@1", some "review", some "%1", "left"⟩]
    runs := [⟨2, generation, "runner", [.text "registered", .text "/cafleet.db", .text "started"]⟩] }
  runtime := [⟨activeRun, [], [], [], []⟩] }

private def callDispatch (host : CommonHost) (literal : String) (evidence : Control.DispatchEvidence)
    (action : String := "prompt") : Transition :=
  let common := { host with
    environment := [("HOME", "/home/test".toUTF8)]
    database := [{
      path := "/cafleet.db"
      preflight := selectedFile
      opened := selectedFile
      initialized := selectedFile }] }
  let context : Cli.HostEvidence := {
    common
    setup := {}
    messages := {}
    control := { dispatch := [(2, evidence)] }
    fleet := {}
    member := {}
    doctor := {
      mux := ⟨[], .complete, .ok "", .ok (), .ok none, .ok false, .ok none⟩
      databaseIdentity := .error "no doctor command was supplied" } }
  Cli.runBytes (["--database-url", "sqlite:////cafleet.db", "member", action, "2", literal,
    "--from-member-id", "1", "--json"].map String.toUTF8) context

private def invokeDispatch (host : CommonHost) (literal : String)
    (response : Except String Control.Submission) (committed : Option Events.InputRow) :
    IO Transition :=
  let evidence : Control.DispatchEvidence := {
    runId := 7
    selectedDatabase := owner.database
    interactionId := none
    observedLiteral := literal
    randomKey := .ok "fixed"
    response
    committed }
  pure (callDispatch host literal evidence)

private def dispatch (reply : Control.Submission) (committed : Option Events.InputRow := none) :
    IO Transition :=
  invokeDispatch baseHost "echo fixture" (.ok reply) committed

private def uncertainDispatch : IO (Events.InputRow × Control.Submission) := do
  let digest ← succeed "prompt payload digest" (Control.inputDigest 7 "prompt" "echo fixture")
  let row : Events.InputRow := ⟨⟨42, 7, .uncertain, none, some .profile, none, some .submitUnconfirmed⟩,
    "prompt:7:fixed", "prompt", digest, wallTime.stamp, wallTime.stamp, none⟩
  let valid : Control.Submission :=
    ⟨.uncertain, .submitted, some "submit_unconfirmed", some 42, some ⟨.uncertain, some .profile, none⟩⟩
  return (row, valid)

private def checkRowlessDispatch : IO Unit := do
  let rowless : Control.Submission := ⟨.rejected, .zeroBytes, some "target_changed", none, none⟩
  let rejected ← dispatch rowless
  let diagnostic ← utf8 rejected.stderr
  expectExact "rowless zero-byte refusal retains its diagnostic and no receipt"
    (rejected.exitCode, rejected.missingEvidence, diagnostic.contains "target_changed",
      rejected.runtime.flatMap (·.inputs)) (1, none, true, [])
  let held : Control.Submission :=
    ⟨.held, .zeroBytes, some "composer_busy", none, some ⟨.held, none, some "composer_busy"⟩⟩
  let heldResult ← dispatch held
  let heldDiagnostic ← utf8 heldResult.stderr
  expectExact "rowless zero-byte hold retains its diagnostic and no receipt"
    (heldResult.exitCode, heldResult.missingEvidence, heldDiagnostic.contains "composer_busy",
      heldResult.runtime.flatMap (·.inputs)) (1, none, true, [])

private def checkInvalidDispatchReply : IO Unit := do
  let (row, valid) ← uncertainDispatch
  let cases := [
    ("missing durable receipt", valid, none),
    ("mismatched input ID", { valid with inputId := some 43 }, some row),
    ("mismatched stop cause", { valid with reason := some "deadline_expired" }, some row),
    ("mismatched method", { valid with delivery := some ⟨.uncertain, none, none⟩ }, some row),
    ("submitted stop cause at a partial stage", { valid with stage := .partialWrite }, some row)]
  for (label, reply, committed) in cases do
    let result ← dispatch reply committed
    let diagnostic ← utf8 result.stderr
    expectExact s!"dispatch rejects {label} before presenting it"
      (result.exitCode != 0 || result.missingEvidence.isSome, result.stdout.isEmpty,
        diagnostic.contains "delivery to member 2 is uncertain") (true, true, false)

private def committedReceipt (result : Transition) : Bool :=
  result.effects.any fun
    | .commit "runner input receipt" => true
    | _ => false

private def submittedToRunner (result : Transition) : Bool :=
  (cliRequests result).any (·.1 == "runner submit input")

private def checkRetainedDispatchIsStable (host : CommonHost) (original : Events.InputRow) : IO Unit := do
  let queued : Events.InputRow := { original with receipt :=
    ⟨42, 7, .ready, some (wallTime.stamp, "composer_busy"), none, none, none⟩ }
  let accepted : Events.InputRow := { original with receipt :=
    ⟨42, 7, .accepted, none, some .profile, none, none⟩ }
  let queueReply : Control.Submission :=
    ⟨.queued, .zeroBytes, some "composer_busy", some 42, some ⟨.queued, none, some "composer_busy"⟩⟩
  let acceptReply : Control.Submission :=
    ⟨.accepted, .submitted, none, some 42, some ⟨.submitted, some .profile, none⟩⟩
  for (label, row, reply) in [("queued", queued, queueReply), ("accepted", accepted, acceptReply)] do
    let result ← invokeDispatch host "echo fixture" (.ok reply) (some row)
    expectExact s!"{label} cannot replace an uncertain receipt"
      (result.missingEvidence.isSome, result.stdout.isEmpty, committedReceipt result, result.runtime.flatMap (·.inputs))
      (true, true, false, [original])

private def checkReadyDispatchUsesLiveReply : IO Unit := do
  let (original, _) ← uncertainDispatch
  let ready : Events.InputRow := { original with receipt := ⟨42, 7, .ready, none, none, none, none⟩ }
  let host := { baseHost with runtime := [⟨activeRun, [], [], [], [ready]⟩] }
  let reply : Control.Submission :=
    ⟨.held, .zeroBytes, some "zero_bytes_ready", some 42, some ⟨.held, none, some "zero_bytes_ready"⟩⟩
  let result ← invokeDispatch host "echo fixture" (.ok reply) none
  let text ← utf8 result.stderr
  expectExact "an unwritten ready receipt revalidates the live held response"
    (result.exitCode, result.missingEvidence, text.contains "zero_bytes_ready", submittedToRunner result)
    (1, none, true, true)
  expectExact "live revalidation preserves the original zero-byte row"
    (committedReceipt result, result.runtime.flatMap (·.inputs)) (false, [ready])

private def checkReconciliation : IO Unit := do
  let (row, _) ← uncertainDispatch
  let id := row.receipt.id
  let reconcile (host : CommonHost) (input : Events.InputRow) (facts : Control.Evidence) :=
    call { host with runtime := [⟨activeRun, [], [], [], [input]⟩] } facts
      ["--database-url", "sqlite:////cafleet.db", "input", "reconcile", toString id,
        "--from-member-id", "1", "--disposition", "submitted",
        "--evidence-ref", "operator-confirmed"]
  let settled := { row with
    receipt := { row.receipt with state := .settledSubmitted }
    evidenceRef := some "operator-confirmed" }
  let historical := { baseHost with rows := { baseHost.rows with
    members := baseHost.rows.members.map fun m => if m.id == 2 then { m with status := "deregistered" } else m
    placements := [], runs := [] } }
  let earlier := { settled with evidenceRef := some "earlier-confirmation" }
  let unavailable := "Error: receipt reconciliation requires the member's live runner; the input stays uncertain\n"
  for (input, code, diagnostic) in [(row, 1, unavailable), (earlier, 0, "")] do
    let result ← reconcile historical input {}
    expectExact "historical reconciliation checks Director authority without a live request"
      ((cliRequests result).map Prod.fst) ["resolve Director-only subject", "check root Director"]
    expectExact "historical reconciliation reports the retained disposition"
      (result.exitCode, result.missingEvidence, result.stderr.data) (code, none, diagnostic.toUTF8.data)
    if code != 0 then expectExact "unavailable runner has no output" result.stdout.isEmpty true
    expectExact "historical reconciliation preserves the receipt and its evidence"
      (result.runtime.flatMap (·.inputs), result.effects.any fun | .commit _ => true | _ => false) ([input], false)

  let placement : Storage.Placement :=
    ⟨2, "review", "/a", "tmux", "codex", wallTime.stamp, 1, some ⟨"@1", "review", "%1"⟩, "left"⟩
  let lock : Multiplexer.Lock.FileIdentity := ⟨7, 8, true, false⟩
  let observed (time : Nat) (input : Events.InputRow) : Control.ReconciliationSnapshot :=
    ⟨time, owner.database, activeRun, placement, input, 9, lock, lock, owner.lock⟩
  let live : Control.ReconciliationEvidence := {
    now := 10, deadline := 5010, paneLocks := [(11, .held 9)], afterLock := .ok (observed 12 row),
    ownerSync := .ok (13, owner), beforeQuery := .ok (observed 14 row), query := .ok (15, id),
    afterQuery := .ok (observed 16 row), beforeSettlement := .ok (observed 16 row),
    activeWriter := false, attemptLeasedOrAvailable := false, commit := .ok (),
    settledReply := .ok (17, id), afterCommit := .ok (observed 18 settled),
    retire := .ok (19, id), afterRetire := .ok (observed 20 settled) }
  let positive ← reconcile baseHost row { reconcile := [(id, live)] }
  expectExact "input reconcile: pinned live placement settles the receipt"
    (positive.exitCode, positive.missingEvidence, positive.runtime.flatMap (·.inputs)) (0, none, [settled])
  let changed := { row with payloadDigest := String.ofList (List.replicate 64 'b') }
  for (snapshot, diagnostic) in [(observed 16 changed, "receipt immutable input identity changed"),
      (observed live.deadline row, "operation exceeded its deadline")] do
    let evidence := { live with beforeSettlement := .ok snapshot }
    let result ← reconcile baseHost row { reconcile := [(id, evidence)] }
    expectExact "input reconcile: rejected before settlement"
      (result.exitCode, result.missingEvidence, result.stdout.data, result.stderr.data)
      (1, none, #[], s!"Error: {diagnostic}\n".toUTF8.data)
    expectExact "input reconcile: rejected observation preserves the receipt"
      (result.runtime.flatMap (·.inputs)) [row]
    expectExact "input reconcile: rejected observation releases the same lock without committing"
      (result.effects.filterMap fun
        | .commit name => some name
        | .request "release receipt pane input lock" [_path, descriptor] => some descriptor
        | _ => none) ["9"]

private def terminatedRun (host : CommonHost) : CommonHost :=
  { host with runtime := host.runtime.map fun state =>
    { state with run := { state.run with status := .exited, endedAt := some wallTime.stamp, exitCode := some 0 } } }

private def checkRetainedDispatch : IO Unit := do
  let (row, reply) ← uncertainDispatch
  let recorded ← dispatch reply (some row)
  let diagnostic ← utf8 recorded.stderr
  expectExact "uncertain dispatch reports the correlated receipt and stop cause"
    (recorded.exitCode, recorded.missingEvidence, recorded.runtime.flatMap (·.inputs),
      diagnostic.contains "submit_unconfirmed", diagnostic.contains "input_id=42")
    (1, none, [row], true, true)
  let live := { baseHost with runtime := recorded.runtime }
  checkRetainedDispatchIsStable live row
  let conflict := "conflicting input operation key reuse"
  let terminal := terminatedRun live
  let unavailable : Except String Control.Submission := .error "unexpected runner exchange"
  for (label, host, literal, exchange, expected) in [
      ("live replay", live, "echo fixture", (Except.ok reply : Except String Control.Submission), "submit_unconfirmed"),
      ("live conflict", live, "echo changed", .error conflict, conflict),
      ("terminal replay", terminal, "echo fixture", unavailable, "submit_unconfirmed"),
      ("terminal conflict", terminal, "echo changed", unavailable, conflict)] do
    let result ← invokeDispatch host literal exchange none
    let message ← utf8 result.stderr
    expectExact s!"{label} identifies the retained outcome"
      (result.exitCode, result.missingEvidence, message.contains expected, message.contains "input_id=42")
      (1, none, true, true)
    expectExact s!"{label} preserves the receipt without submitting"
      (submittedToRunner result, committedReceipt result, result.runtime.flatMap (·.inputs))
      (false, false, [row])
    if expected == conflict then
      expectExact s!"{label} identifies the original key"
        (result.stdout.isEmpty, message.contains "run_id=7", message.contains "operation_key=\"prompt:7:fixed\"")
        (true, true, true)

private def checkTerminalAcceptedDispatch : IO Unit := do
  let (original, _) ← uncertainDispatch
  let accepted := { original with
    receipt := { original.receipt with state := .settledSubmitted, stopCause := none }
    evidenceRef := some "submitted" }
  let host := terminatedRun { baseHost with runtime := [⟨activeRun, [], [], [], [accepted]⟩] }
  let result ← invokeDispatch host "echo fixture" (.error "unexpected runner exchange") none
  let text ← utf8 result.stdout
  expectExact "a terminal run still presents the historical accepted delivery"
    (result.exitCode, result.missingEvidence, text)
    (0, none, "{\"member_id\":2,\"pane_id\":\"%1\",\"text\":\"echo fixture\",\"input_id\":42,\"delivery\":{\"status\":\"submitted\",\"method\":\"profile\",\"reason\":null}}\n")
  expectExact "historical success sends no runner request or receipt commit"
    (submittedToRunner result, committedReceipt result, result.runtime.flatMap (·.inputs))
    (false, false, [accepted])

private def checkTerminalNewKey : IO Unit := do
  let (original, _) ← uncertainDispatch
  let live := { baseHost with runtime := [⟨activeRun, [], [], [], [original]⟩] }
  let facts : Control.DispatchEvidence := {
    runId := 7
    selectedDatabase := owner.database
    interactionId := none
    observedLiteral := "echo fixture"
    randomKey := .ok "new"
    response := .error "unexpected runner exchange" }
  let result := callDispatch (terminatedRun live) "echo fixture" facts
  let text ← utf8 result.stderr
  expectExact "a terminal run refuses new input without sending anything to the runner"
    (result.exitCode, result.missingEvidence, result.stdout.isEmpty, submittedToRunner result)
    (1, none, true, false)
  expectExact "new input reaches the live run identity refusal" (text.contains "submission run identity changed") true
  expectExact "the live guard refers to the new key and has no durable input ID"
    (text.contains "run_id=7", text.contains "operation_key=\"prompt:7:new\"", text.contains "input_id=")
    (true, true, false)
  expectExact "refusing a new key preserves the unrelated historical receipt"
    (committedReceipt result, result.runtime.flatMap (·.inputs)) (false, [original])

private def checkTerminalUnwrittenReady : IO Unit := do
  let (original, _) ← uncertainDispatch
  let ready : Events.InputRow := { original with receipt := ⟨42, 7, .ready, none, none, none, none⟩ }
  let host := terminatedRun { baseHost with runtime := [⟨activeRun, [], [], [], [ready]⟩] }
  let result ← invokeDispatch host "echo fixture" (.error "unexpected runner exchange") none
  let text ← utf8 result.stderr
  expectExact "a terminal unwritten ready receipt requires a live runner and retains its identity context"
    (result.exitCode, result.missingEvidence, text.contains "submission run identity changed",
      text.contains "input_id=42")
    (1, none, true, true)
  expectExact "the live guard leaves the unwritten ready row intact"
    (submittedToRunner result, committedReceipt result, result.runtime.flatMap (·.inputs))
    (false, false, [ready])

private def checkDegradedDispatch : IO Unit := do
  let (original, _) ← uncertainDispatch
  let run := { activeRun with status := .degraded }
  let fresh := { baseHost with runtime := [⟨run, [], [], [], []⟩] }
  let accepted := { original with receipt := { original.receipt with state := .accepted, stopCause := none } }
  let reply : Control.Submission :=
    ⟨.accepted, .submitted, none, some 42, some ⟨.submitted, some .profile, none⟩⟩
  let cached := { baseHost with runtime := [⟨run, [], [], [], [accepted]⟩] }
  let existing ← invokeDispatch cached "echo fixture" (.error "unexpected runner exchange") none
  expectExact "degraded history survives without a runner exchange"
    (existing.exitCode, submittedToRunner existing, committedReceipt existing, existing.runtime.flatMap (·.inputs))
    (0, false, false, [accepted])
  let newResult ← invokeDispatch fresh "echo fixture" (.ok reply) (some accepted)
  let diagnostic ← utf8 newResult.stderr
  expectExact "a degraded run cannot submit or commit a fresh receipt"
    (newResult.exitCode, newResult.missingEvidence, submittedToRunner newResult, committedReceipt newResult)
    (1, none, false, false)
  expectExact "degraded new submission identifies the failed live guard"
    (diagnostic.contains "submission run identity changed", diagnostic.contains "run_id=7",
      diagnostic.contains "operation_key=\"prompt:7:fixed\"", newResult.runtime.flatMap (·.inputs))
    (true, true, true, [])

private def checkDispatchRunBinding : IO Unit := do
  let (original, _) ← uncertainDispatch
  let accepted := { original with
    receipt := { original.receipt with state := .settledSubmitted, stopCause := none }
    evidenceRef := some "submitted" }
  let state : Events.State := ⟨activeRun, [], [], [], [accepted]⟩
  let good := { baseHost with runtime := [state] }
  let withOwner := fun (changed : Lifecycle.Ownership) =>
    { good with runtime := [{ state with run := { activeRun with owner := changed } }] }
  let otherGeneration := String.ofList (List.replicate 64 'b')
  let changedRegistration := { good with rows := { good.rows with runs :=
    [⟨2, otherGeneration, "runner", [.text "registered", .text "/cafleet.db", .text "started"]⟩] } }
  let otherPath := { good with rows := { good.rows with runs :=
    [⟨2, generation, "runner", [.text "registered", .text "/elsewhere.db", .text "started"]⟩] } }
  let newer := { state with run := { activeRun with owner := { owner with runId := 8 } }, inputs := [] }
  let wrongDirector := { good with runtime := [{ state with run := { activeRun with directorId := 3 } }] }
  let databaseError := "invalid stored value for member_runs.database_identity_json: selected database identity mismatch"
  let ownershipError := "invalid stored value for member_runs.ownership: member/fleet/Director mismatch"
  let cases := [
    ("foreign path", withOwner { owner with database := { owner.database with canonicalPath := "/elsewhere.db" } }, databaseError),
    ("foreign database instance", withOwner { owner with database := { owner.database with
      instanceId := "fedcba9876543210fedcba9876543210" } }, databaseError),
    ("registry database path", otherPath, databaseError),
    ("foreign launch nonce", withOwner { owner with nonce := otherGeneration }, "submission run identity changed"),
    ("stale registered generation", changedRegistration, "submission run identity changed"),
    ("stale selected run", { good with runtime := [state, newer] }, "submission run identity changed"),
    ("foreign historical Director", wrongDirector, ownershipError)]
  let valid ← invokeDispatch good "echo fixture" (.error "unexpected runner exchange") none
  expectExact "matching database, latest run and generation permit historical output"
    (valid.exitCode, valid.missingEvidence, submittedToRunner valid) (0, none, false)
  let outcomes ← cases.mapM fun (label, host, cause) => do
    let result ← invokeDispatch host "echo fixture" (.error "unexpected runner exchange") none
    let text ← utf8 result.stderr
    pure (label, result.exitCode == 1 && result.missingEvidence.isNone && text.contains cause,
      text.contains "run_id=7" && text.contains "operation_key=\"prompt:7:fixed\"" && !text.contains "input_id=",
      result.stdout.isEmpty && !submittedToRunner result && !committedReceipt result &&
        (result.runtime.flatMap (·.inputs)) == [accepted])
  expectExact "historical dispatch binds its database and registered run before lookup"
    outcomes (cases.map fun (label, _, _) => (label, true, true, true))

private def capture (server : Except String Multiplexer.Server) (lines : String := "1")
    (options : List String := []) : IO Transition :=
  call baseHost { capture := [(2, ⟨server, .ok "first\n\x1b[31mlast\x1b[0m\n"⟩)] }
    (["member", "capture", "2", "--lines", lines] ++ options)

private def checkCaptureServer : IO Unit := do
  let matching ← capture (.ok ⟨.tmux, "/a"⟩)
  let output ← utf8 matching.stdout
  let argv := ["tmux", "-S", "/a", "capture-pane", "-p", "-e", "-t", "%1", "-S", "-1001"]
  expectExact "capture reads the last clean line from the registered server"
    (matching.exitCode, output, (cliRequests matching).filter (·.1 == "capture pane"))
    (0, "last", [("capture pane", argv)])
  let json ← capture (.ok ⟨.tmux, "/a"⟩) "1" ["--json"]
  expectExact "capture JSON keeps the ordered fields and clean bytes"
    (json.exitCode, String.fromUTF8? json.stdout)
    (0, some ("{\"member_id\":2,\"pane_id\":\"%1\",\"lines\":1,\"content\":\"last\",\"captured_at\":\"" ++
      wallTime.stamp ++ "\",\"content_sha256\":\"3547cb112ac4489af2310c0626cdba6f3097a2ad5a3b42ddd3b59c76c7a079a3\"}\n"))
  let unavailable ← capture (.error "recorded server unavailable") "0"
  let diagnostic ← utf8 unavailable.stderr
  expectExact "server resolution failure precedes invalid line count"
    (unavailable.exitCode, diagnostic.contains "recorded server unavailable",
      (cliRequests unavailable).any (·.1 == "capture pane")) (1, true, false)
  let mismatched ← capture (.ok ⟨.tmux, "/b"⟩)
  expectExact "a resolver cannot redirect capture to another server"
    (mismatched.exitCode != 0 || mismatched.missingEvidence.isSome, mismatched.stdout.isEmpty,
      (cliRequests mismatched).any (·.1 == "capture pane")) (true, true, false)

private def checkExecDelivery : IO Unit := do
  let literal := "echo fixture"
  let digest ← succeed "exec payload digest" (Control.inputDigest 7 "exec" literal)
  let accepted : Events.Receipt := ⟨42, 7, .accepted, none, some .profile, none, none⟩
  let queued : Events.Receipt :=
    ⟨42, 7, .ready, some (wallTime.stamp, "composer_busy"), none, none, none⟩
  let submittedReply : Control.Submission :=
    ⟨.accepted, .submitted, none, some 42, some ⟨.submitted, some .profile, none⟩⟩
  let queuedReply : Control.Submission :=
    ⟨.queued, .zeroBytes, some "composer_busy", some 42, some ⟨.queued, none, some "composer_busy"⟩⟩
  let receiptHeader := "{\"member_id\":2,\"pane_id\":\"%1\",\"coding_agent\":\"codex\",\"command\":\"echo fixture\",\"dispatched\":"
  for (receipt, reply, delivery) in [
      (accepted, submittedReply, "{\"status\":\"submitted\",\"method\":\"profile\",\"reason\":null}"),
      (queued, queuedReply, "{\"status\":\"queued\",\"method\":null,\"reason\":\"composer_busy\"}")] do
    let row : Events.InputRow := ⟨receipt, "exec:7:fixed", "exec", digest, wallTime.stamp, wallTime.stamp, none⟩
    let evidence : Control.DispatchEvidence := {
      runId := 7, selectedDatabase := owner.database, interactionId := none,
      observedLiteral := literal, randomKey := .ok "fixed", response := .ok reply, committed := some row }
    let result := callDispatch baseHost literal evidence "exec"
    expectExact s!"exec {delivery} projects the durable receipt in order"
      (result.exitCode, result.missingEvidence, String.fromUTF8? result.stdout)
      (0, none, some (receiptHeader ++ toString (reply.status == .accepted) ++ ",\"input_id\":42,\"delivery\":" ++ delivery ++ "}\n"))

private def checkHiddenRunnerHandshake : IO Unit := do
  let creator : Lifecycle.Ownership :=
    { owner with epoch := 1, kind := .creator, process := ⟨4, "creator"⟩ }
  let paths ← succeed "allocated runner paths" (Lifecycle.runtimePaths owner.database owner.runId)
  let startup : Lifecycle.StartupBinding := ⟨owner, 17, "%1"⟩
  let child : Lifecycle.ProcessIdentity := ⟨6, "child"⟩
  let endedAt := "2026-02-03T01:02:01+00:00"
  let worker := activeRun.memberId
  let database : DatabaseEvidence := {
    path := "/cafleet.db", preflight := selectedFile, opened := selectedFile, initialized := selectedFile }
  let host := { baseHost with
    database := [database]
    rows := { baseHost.rows with
      placements := baseHost.rows.placements.map fun placement =>
        if placement.member == Int.ofNat worker then
          { placement with windowId := none, windowName := none, paneId := none }
        else placement
      runs := [⟨Int.ofNat worker, generation, creator.process.started,
        [.text "registered", .text "/cafleet.db", .text "approve-for-me", .text "0.177.3", .null]⟩] }
    runtime := [⟨{ activeRun with owner := creator, status := .starting }, [], [], [], []⟩] }
  let evidence : Control.MemberRunEvidence := {
    descriptorOwner := creator, selectedDatabase := owner.database, descriptorPath := paths.descriptor
    actualBytes := 200, byteLimit := 1024, descriptorIsPrivateRegular := true
    pinnedDirectoryAndLock := true, creatorProcess := .live creator.process
    originalLockAcquired := true, runnerProcess := owner.process, platform := .linux
    childArgv := ["/bin/codex", "--no-daemon", "--approve-for-me", "private prompt"]
    childCwd := "/", childEnvironment := []
    startTick := 0, startup, handshake := [], nativeExit := some (.code 0), cleanupComplete := true }
  let invoke handshake := call host { runner := some { evidence with handshake } }
    ["--database-url", "sqlite:////cafleet.db", "__member-run", "--descriptor", paths.descriptor]
  let prepare : Nat × Lifecycle.StartupEvidence := (1, .prepare startup (.ok ()))
  let publish : Nat × Lifecycle.StartupEvidence := (2, .publish "@1" "review" startup.pane 1)
  let published := [prepare, publish]
  let recordedChild (result : Transition) :=
    result.storage.runs.map fun run => match run.payload.reverse with
      | .text identity :: .integer pid :: .text "started" :: _ => some (pid, identity)
      | _ => none
  let result ← invoke (published ++ [(3, .start startup), (4, .disconnect endedAt),
    (5, .spawn child), (6, .running child), (7, .started startup child)])
  expectExact "hidden runner exits after committing the running transition" (result.exitCode, result.missingEvidence,
    result.runtime.map (fun state => state.run.status == .running)) (0, none, [true])
  expectExact "hidden runner persists the child PID and identity" (recordedChild result) [some (6, "child")]
  let startupOperations := ["consume pinned launch descriptor", "send prepared", "spawn native child", "send started"]
  expectExact "hidden runner consumes the descriptor during Prepare"
    (((cliRequests result).map Prod.fst).filter startupOperations.contains) startupOperations
  expectExact "hidden runner records only the emitted permission segment before sending Prepared"
    ((cliRequests result).filter fun request => ["record permission argv", "send prepared"].contains request.1)
    [("record permission argv", ["--approve-for-me"]),
      ("send prepared", [toString owner.runId, toString owner.epoch, owner.nonce])]
  let unconsumed ← invoke [(1, .prepare startup (.error "injected Prepare unlink failure"))]
  expectExact "failed Prepare consumption prevents replies, publication and child spawn"
    (unconsumed.exitCode, unconsumed.missingEvidence,
      ((cliRequests unconsumed).map Prod.fst).filter startupOperations.contains,
      unconsumed.storage.placements.findSome? (·.paneId.filter (· == startup.pane)))
    (1, none, ["consume pinned launch descriptor"], none)
  let gone ← invoke (published ++ [(3, .disconnect endedAt)])
  expectExact "creator disconnect before Start exits and records the failure time"
    (gone.exitCode, gone.missingEvidence, gone.runtime.map (fun state => (state.run.status == .failed, state.run.endedAt)))
    (1, none, [(true, some endedAt)])
  expectExact "creator disconnect before Start preserves the placement without spawning"
    (gone.storage.placements.findSome? (·.paneId.filter (· == startup.pane)),
      ((cliRequests gone).map Prod.fst).contains "spawn native child") (some "%1", false)
  expectExact "creator disconnect before Start persists no child identity" (recordedChild gone) [none]
  for (label, altered) in [
      ("connection", { startup with connection := 18 }), ("pane", { startup with pane := "%9" }),
      ("epoch", { startup with owner := { owner with epoch := 3 } })] do
    let rejected ← invoke (published ++ [(3, .start altered), (4, .disconnect endedAt)])
    expectExact s!"hidden runner rejects a different Start {label} before spawning"
      (rejected.exitCode, rejected.missingEvidence, rejected.runtime.map (fun state => state.run.status == .failed),
        ((cliRequests rejected).map Prod.fst).filter (fun name => name == "reject runner start" || name == "spawn native child"))
      (1, none, [true], ["reject runner start"])
  let badChild := { child with pid := 10 }
  let rejected ← invoke (published ++ [(3, .start startup), (4, .spawn child), (5, .running child),
    (6, .started startup badChild)])
  expectExact "hidden runner refuses a Started reply that disagrees with the committed child"
    (rejected.exitCode, rejected.missingEvidence, ((cliRequests rejected).map Prod.fst).contains "send started")
    (1, none, false)
  expectExact "child mismatch retains the committed child identity" (recordedChild rejected) [some (6, "child")]

private structure PermissionFixture where
  host : CommonHost
  event : Control.EventRead
  metadata : Events.Evidence
  association : Permission.Association
  terminal : Terminal.State
  frame : Permission.Detection.Frame
  token : String

private def permissionFixture : IO PermissionFixture := do
  let initial ← succeed "initialize Codex permission viewport" (Terminal.initial 12 120)
  let approval := "\x1b[?1049h\x1b[2J\x1b[1;1H  Would you like to run the following command?\r\n" ++
    "  Environment: local\r\n  Reason: Confirm the native permission form\r\n  $ true\r\n\r\n\r\n" ++
    "\x1b[1;7m› 1. Yes, proceed (y)\x1b[0m\r\n  3. No, and tell Codex what to do differently (esc)\r\n" ++
    "  Press enter to confirm or esc to cancel"
  let terminal := (Terminal.feed initial approval.toUTF8).1
  let snapshot := Terminal.snapshot terminal
  let screen := Detector.Screen.fromSnapshot snapshot 120 (some snapshot.cursor) (some snapshot.alternateScreen)
  let (candidate, _) := Detector.observeFrame .codex .member {} 0 snapshot
  let (episode, _) := Detector.observeFrame .codex .member candidate 100 snapshot
  expectExact "raw Codex frame opens the permission episode"
    (Detector.measuredInteraction episode) (some (1, "codex-exec-approval"))
  let opening : Events.Evidence := ⟨"codex", some "0.177.3", "codex-exec-approval",
    UInt64.ofNat snapshot.screenSeq, ""⟩
  let preimage ← succeed "permission evidence preimage" (Events.evidencePreimage opening)
  let digest ← succeed "permission evidence digest" (Digest.sha256 preimage.toUTF8)
  let metadata := { opening with digest }
  let context : Events.Context := ⟨owner, owner.database, .live, ⟨1, 1, 1, true, true, true⟩,
    [], ⟨10, 11, 12⟩⟩
  let (state, _, _) ← succeed "persist the real approval event and Director message"
    (Events.persist ⟨activeRun, [], [], [], []⟩ context
      ⟨7, 1, wallTime.stamp, metadata, .opened 1 .permissionRequest⟩)
  let event : Control.EventRead := ⟨state, context, ⟨"attached", none, some 11, [], none, none⟩⟩
  let database ← succeed "permission database identity" (Lifecycle.databaseIdentityPreimage owner.database)
  let association : Permission.Association :=
    ⟨⟨database, 7, owner.nonce, 2, "codex"⟩, 2, 1, 1, 11, 1, 10, 12, "codex-exec-approval"⟩
  let frame : Permission.Detection.Frame := ⟨screen, some association, episode, 0, 0, 0, 1, 2, "approval:1", none⟩
  let opened : DatabaseEvidence := {
    path := "/cafleet.db", preflight := selectedFile, opened := selectedFile, initialized := selectedFile
    identity := some owner.database }
  return ⟨{ baseHost with runtime := [state], database := [opened] }, event, metadata, association, terminal, frame,
    String.ofList (List.replicate 64 'a')⟩

private def permissionDrain (frame : Permission.Detection.Frame) : Permission.Drain :=
  ⟨frame.instanceId, frame.turn, frame.human, frame.pointer, frame.screen.frame.screenSeq, true, true, true⟩

private def permissionArgs (fixture : PermissionFixture) (respond : Bool) (json : Bool) : List String :=
  ["--database-url", "sqlite:////cafleet.db", "permission", if respond then "respond" else "inspect",
    "11", "--event-id", "10", "--from-member-id", "1"] ++
  (if respond then ["--expected-run-id", "7", "--expected-owner-epoch", "2", "--request-token", fixture.token,
      "--decision", "allow"] else []) ++ (if json then ["--json"] else [])

private def permissionStages (fixture : PermissionFixture) (firstAt : Nat) : List Permission.Detection.Action :=
  let first := { fixture.frame with turn := 3 }
  let seq := first.screen.frame.screenSeq
  [.service first (permissionDrain first) firstAt,
    .complete ⟨fixture.association, 0, 0, [121], seq⟩ (.positive 1)]

private def permissionWrites (transition : Transition) : List (List String) :=
  (cliRequests transition).filterMap fun (name, argv) =>
    if name == "write permission answer stage" then some argv else none

private def permissionSnapshot (fixture : PermissionFixture) : Control.PermissionSnapshot :=
  let identity : Multiplexer.Lock.FileIdentity := ⟨1, 17, true, false⟩
  let placement : Storage.Placement :=
    ⟨2, "review", "/a", "tmux", "codex", wallTime.stamp, 1, some ⟨"@1", "review", "%1"⟩, "left"⟩
  { atMs := 100
    event := fixture.event
    placement
    descriptor := 7
    descriptorIdentity := identity
    namedIdentity := identity }

private def permissionEvidence (fixture : PermissionFixture) : Control.PermissionEvidence :=
  let issued := { fixture.frame with turn := 1 }
  let snapshot := permissionSnapshot fixture
  { interactionId := 11
    event := fixture.event
    frame := fixture.frame
    drain := permissionDrain fixture.frame
    history := [.inspect issued (permissionDrain issued) 100 5100 (some fixture.token)]
    now := 100
    deadline := 5100
    lock := {
      paneLocks := [(100, .held 7)]
      acquiredIdentity := snapshot.descriptorIdentity
      afterLock := .ok snapshot
      ownerSync := .ok (100, owner)
      beforeExchange := .ok snapshot
      afterExchange := .ok { snapshot with atMs := 101 } }
    randomToken := some fixture.token
    stages := []
    metadata := fixture.metadata }

private def permission (fixture : PermissionFixture) (evidence : Control.PermissionEvidence) (respond json : Bool) :
    IO Transition :=
  call fixture.host { permission := [evidence] } (permissionArgs fixture respond json)

private def inspectionText (result : Transition) (json : Bool) : IO String := do
  let text ← utf8 result.stdout
  if json then return (← succeed "permission inspection JSON" (Lean.Json.parse text)).compress
  return text

private def permissionLockTrace (result : Transition) : List String :=
  ((cliRequests result).map Prod.fst).filter (fun name =>
    name == "acquire permission pane input lock" || name == "release permission pane input lock" ||
      name == "write permission answer stage")

private def checkPermissionVisibility : IO Unit := do
  let fixture ← permissionFixture
  let facts := permissionEvidence fixture
  let stored := fixture.event.state
  let [opening] := stored.events
    | throw <| IO.userError "permission fixture requires one durable opening event"
  let badDigest := String.ofList (List.replicate 64 '0')
  let damaged := { stored with interactions := stored.interactions.map fun interaction =>
    { interaction with openingEvidence := { interaction.openingEvidence with digest := badDigest } } }
  expectExact "authoritative event read validates the digest carried by stored interaction evidence"
    (Events.validateRead damaged fixture.event.context opening).isOk false
  let invalidOpening := { opening.original with evidence := { fixture.metadata with digest := badDigest } }
  expectExact "interaction persistence validates the digest against canonical evidence"
    (Events.persist ⟨stored.run, [], [], [], []⟩ fixture.event.context invalidOpening).isOk false
  let repainted := (Terminal.feed fixture.terminal "\x1b[2J\x1b[Hopaque redraw".toUTF8).1
  let snapshot := Terminal.snapshot repainted
  let obscured := { fixture.frame with
    screen := Detector.Screen.fromSnapshot snapshot 120 (some snapshot.cursor) (some snapshot.alternateScreen)
    episode := (Detector.observeFrame .codex .member fixture.frame.episode 100 snapshot).1
    turn := 3 }
  let stale := { facts with frame := obscured, drain := permissionDrain obscured }
  let atRepaint := { facts.metadata with screenSeq := UInt64.ofNat snapshot.screenSeq }
  let preimage ← succeed "repainted permission evidence preimage" (Events.evidencePreimage atRepaint)
  let digest ← succeed "repainted permission evidence digest" (Digest.sha256 preimage.toUTF8)
  let current := { stale with metadata := { atRepaint with digest } }
  for json in [false, true] do
    let live ← permission fixture facts false json
    let text ← inspectionText live json
    expectExact "tested inspection projects the visible styled request, decisions and token"
      (live.exitCode, live.missingEvidence, text.contains fixture.token,
        text.contains (if json then "\"visibility\":\"visible\"" else "visibility=visible"),
        text.contains (if json then "\"supported_decisions\":[\"allow\",\"deny\"]" else "answers=allow,deny"))
      (0, none, true, true, true)
    let hidden ← permission fixture current false json
    let text ← inspectionText hidden json
    expectExact "obscured inspection reports no tested token or answers"
      (hidden.exitCode, hidden.missingEvidence, text.contains fixture.token,
        text.contains (if json then "\"visibility\":\"obscured\"" else "visibility=obscured"),
        text.contains (if json then "\"supported_decisions\":[]" else "answers=-"))
      (0, none, false, true, true)
    expectExact "both inspection outcomes release their verified descriptor"
      (permissionLockTrace live, permissionLockTrace hidden)
      (["acquire permission pane input lock", "release permission pane input lock"],
        ["acquire permission pane input lock", "release permission pane input lock"])
    let rejected ← permission fixture stale false json
    let diagnostic ← utf8 rejected.stderr
    expectExact "an older valid digest supplies no current inspection output"
      (rejected.exitCode, rejected.stdout.isEmpty, diagnostic.contains "current inspection observation unavailable",
        permissionWrites rejected)
      (1, true, true, [])

private def checkPermissionClock : IO Unit := do
  let fixture ← permissionFixture
  let facts := permissionEvidence fixture
  let normal ← permission fixture { facts with stages := permissionStages fixture 100 } true true
  expectExact "permission's fresh locked stage writes precisely y"
    (normal.exitCode, normal.missingEvidence, permissionWrites normal) (0, none, [["0", "0", "121"]])
  let regressed ← permission fixture { facts with stages := permissionStages fixture 99 } true true
  let stderr ← utf8 regressed.stderr
  expectExact "permission service before admission time emits no stage"
    (regressed.exitCode, permissionWrites regressed, stderr.contains "permission action time regressed",
      permissionLockTrace regressed)
    (1, [], true, ["acquire permission pane input lock", "release permission pane input lock"])

private def checkPermissionLock : IO Unit := do
  let fixture ← permissionFixture
  let snapshot := permissionSnapshot fixture
  let facts := { permissionEvidence fixture with stages := permissionStages fixture 100 }
  let replaced := { snapshot with namedIdentity := { snapshot.namedIdentity with inode := 18 } }
  let redirected := { snapshot with placement := { snapshot.placement with server := "/b" } }
  let cases := [
    ("locked inode replacement", { facts.lock with afterLock := .ok replaced }, "held pane lock"),
    ("placement changes during owner probe", { facts.lock with beforeExchange := .ok redirected },
      "permission member placement changed")]
  let normal ← permission fixture facts true true
  expectExact "valid permission response writes only inside the acquired lock"
    (normal.exitCode, permissionLockTrace normal)
    (0, ["acquire permission pane input lock", "write permission answer stage", "release permission pane input lock"])
  for (label, lock, diagnostic) in cases do
    let blocked ← permission fixture { facts with lock } true true
    let text ← utf8 blocked.stderr
    expectExact label (blocked.exitCode, blocked.stdout.isEmpty, text.contains diagnostic, permissionLockTrace blocked)
      (1, true, true, ["acquire permission pane input lock", "release permission pane input lock"])

private def checkPermissionOpenedDatabase : IO Unit := do
  let fixture ← permissionFixture
  let facts := { permissionEvidence fixture with stages := permissionStages fixture 100 }
  let [opened] := fixture.host.database
    | throw <| IO.userError "permission fixture requires one opened database"
  let copy := { owner.database with instanceId := "fedcba9876543210fedcba9876543210" }
  let copiedHost := { fixture.host with database := [{ opened with identity := some copy }] }
  for respond in [false, true] do
    let operation := if respond then "respond" else "inspect"
    let result ← permission { fixture with host := copiedHost } facts respond true
    let diagnostic ← utf8 result.stderr
    let exchanges := (cliRequests result).map Prod.fst |>.filter fun name =>
      ["synchronize permission owner", "inspect permission request", "respond to permission request"].contains name
    expectExact s!"permission {operation}: refuse the copied database without emitting a result"
      (result.exitCode, result.missingEvidence, result.stdout.isEmpty, diagnostic.contains "database")
      (1, none, true, true)
    expectExact s!"permission {operation}: a copied database cannot authorize live I/O"
      (permissionLockTrace result, exchanges) ([], [])

#eval checkRowlessDispatch
#eval checkInvalidDispatchReply
#eval checkRetainedDispatch
#eval checkReadyDispatchUsesLiveReply
#eval checkReconciliation
#eval checkTerminalAcceptedDispatch
#eval checkTerminalNewKey
#eval checkTerminalUnwrittenReady
#eval checkDegradedDispatch
#eval checkDispatchRunBinding
#eval checkCaptureServer
#eval checkExecDelivery
#eval checkHiddenRunnerHandshake
#eval checkPermissionVisibility
#eval checkPermissionClock
#eval checkPermissionLock
#eval checkPermissionOpenedDatabase
