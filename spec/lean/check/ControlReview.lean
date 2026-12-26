import Spec.Cli.Control
import Spec.Cli

open Cli

private def expect [DecidableEq α] [Repr α] (label : String) (actual expected : α) : IO Unit := do
  unless actual = expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

private def succeed (label : String) (result : Except String α) : IO α :=
  match result with
  | .ok value => pure value
  | .error cause => throw <| IO.userError s!"{label}: {cause}"

private def utf8 (bytes : ByteArray) : IO String :=
  match String.fromUTF8? bytes with
  | some value => pure value
  | none => throw <| IO.userError "CLI result was not UTF-8"

private def requests (result : Transition) : List (String × List String) :=
  result.effects.filterMap fun
    | .request name args => some (name, args)
    | _ => none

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

private def activeRun : Events.Run := ⟨owner, 2, 1, 1, "codex", some "0.177.3", .running, none, none⟩

private def selectedFile : Storage.FileObservation :=
  .existing ⟨.readable, .ok 1128351299, .ok [⟨.table, "cafleet_database"⟩],
    .ok (some (.text "0.42.1"))⟩

private def baseHost : CommonHost := {
  release := ⟨"0.42.1", ByteArray.empty, .ok [], .ok [], .ok [], []⟩
  wallTime
  canonicalExecutable := "/bin/cafleet"
  stdoutWrites := [.written]
  rows := {
    fleets := [{ id := 1, name := "review", createdAt := wallTime.stamp, director := some 1 }]
    members := [⟨1, 1, "director", "root Director", wallTime.stamp, "active"⟩,
      ⟨2, 1, "worker", "live target", wallTime.stamp, "active"⟩]
    placements := [⟨1, "review", "/a", "tmux", "codex", wallTime.stamp, 0, "left",
      some "@0", some "director", some "%0"⟩, ⟨2, "review", "/a", "tmux", "codex", wallTime.stamp, 1,
      "left", some "@1", some "review", some "%1"⟩]
    runs := [⟨2, generation, "runner", [.text "registered", .text "/cafleet.db", .text "started"]⟩] }
  runtime := [⟨activeRun, [], [], [], []⟩] }

private def callDispatch (host : CommonHost) (literal : String) (evidence : Control.DispatchEvidence) :
    Transition :=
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
  Cli.runBytes (["--database-url", "sqlite:////cafleet.db", "member", "prompt", "2", literal,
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

private def checkDispatchReply : IO Unit := do
  let (row, valid) ← uncertainDispatch
  let confirmed ← dispatch valid (some row)
  expect "uncertain dispatch commits its real correlated receipt"
    (confirmed.exitCode, confirmed.missingEvidence, confirmed.runtime.flatMap (·.inputs))
    (1, none, [row])
  let diagnostic ← utf8 confirmed.stderr
  expect "matching uncertain dispatch renders the submitted stop cause and input ID"
    (diagnostic.contains "submit_unconfirmed", diagnostic.contains "input_id=42") (true, true)
  let rowless : Control.Submission := ⟨.rejected, .zeroBytes, some "target_changed", none, none⟩
  let rejected ← dispatch rowless
  let diagnostic ← utf8 rejected.stderr
  expect "rowless zero-byte refusal retains its diagnostic and no receipt"
    (rejected.exitCode, rejected.missingEvidence, diagnostic.contains "target_changed",
      rejected.runtime.flatMap (·.inputs)) (1, none, true, [])
  let held : Control.Submission :=
    ⟨.held, .zeroBytes, some "composer_busy", none, some ⟨.held, none, some "composer_busy"⟩⟩
  let heldResult ← dispatch held
  let heldDiagnostic ← utf8 heldResult.stderr
  expect "rowless zero-byte hold retains its diagnostic and no receipt"
    (heldResult.exitCode, heldResult.missingEvidence, heldDiagnostic.contains "composer_busy",
      heldResult.runtime.flatMap (·.inputs)) (1, none, true, [])

private def checkInvalidDispatchReply : IO Unit := do
  let (row, valid) ← uncertainDispatch
  let cases := [
    ("missing durable receipt", valid, none),
    ("mismatched input ID", { valid with inputId := some 43 }, some row),
    ("mismatched stop cause", { valid with reason := some "deadline_expired" }, some row),
    ("mismatched method", { valid with delivery := some ⟨.uncertain, some .fallback, none⟩ }, some row),
    ("submitted stop cause at a partial stage", { valid with stage := .partialWrite }, some row)]
  let mismatches ← cases.mapM fun (label, reply, committed) => do
    let result ← dispatch reply committed
    let diagnostic ← utf8 result.stderr
    pure (label, result.exitCode != 0 || result.missingEvidence.isSome,
      result.stdout.isEmpty && !diagnostic.contains "delivery to member 2 is uncertain")
  expect "dispatch validates every refusal before presenting it"
    mismatches (cases.map fun (label, _, _) => (label, true, true))

private def retainedDispatch : IO (CommonHost × Events.InputRow × Control.Submission) := do
  let (row, reply) ← uncertainDispatch
  let recorded ← dispatch reply (some row)
  expect "retained dispatch fixture commits the original uncertain receipt"
    (recorded.exitCode, recorded.missingEvidence, recorded.runtime.flatMap (·.inputs)) (1, none, [row])
  return ({ baseHost with runtime := recorded.runtime }, row, reply)

private def committedReceipt (result : Transition) : Bool :=
  result.effects.any fun
    | .commit "runner input receipt" => true
    | _ => false

private def submittedToRunner (result : Transition) : Bool :=
  (requests result).any (·.1 == "runner submit input")

private def checkRetainedDispatchIsStable : IO Unit := do
  let (host, original, _) ← retainedDispatch
  let queued : Events.InputRow := { original with receipt :=
    ⟨42, 7, .ready, some (wallTime.stamp, "composer_busy"), none, none, none⟩ }
  let accepted : Events.InputRow := { original with receipt :=
    ⟨42, 7, .accepted, none, some .profile, none, none⟩ }
  let queueReply : Control.Submission :=
    ⟨.queued, .zeroBytes, some "composer_busy", some 42, some ⟨.queued, none, some "composer_busy"⟩⟩
  let acceptReply : Control.Submission :=
    ⟨.accepted, .submitted, none, some 42, some ⟨.submitted, some .profile, none⟩⟩
  let outcomes ← [("queued", queued, queueReply), ("accepted", accepted, acceptReply)].mapM fun (label, row, reply) => do
    let result ← invokeDispatch host "echo fixture" (.ok reply) (some row)
    pure (label, result.missingEvidence.isSome, result.stdout.isEmpty && !committedReceipt result,
      (result.runtime.flatMap (·.inputs)) == [original])
  expect "same-key replies cannot replace an uncertain receipt"
    outcomes [("queued", true, true, true), ("accepted", true, true, true)]

private def checkRetainedDispatchReplay : IO Unit := do
  let (host, original, reply) ← retainedDispatch
  let result ← invokeDispatch host "echo fixture" (.ok reply) none
  let text ← utf8 result.stderr
  expect "genuine same-key replay presents the retained result"
    (result.exitCode, result.missingEvidence, text.contains "submit_unconfirmed",
      text.contains "input_id=42")
    (1, none, true, true)
  expect "genuine replay has no submit or receipt commit"
    (submittedToRunner result, committedReceipt result) (false, false)
  expect "genuine replay leaves the exact receipt in place" (result.runtime.flatMap (·.inputs)) [original]

private def checkRetainedDispatchConflict : IO Unit := do
  let (host, original, _) ← retainedDispatch
  let result ← invokeDispatch host "echo changed" (.error "conflicting input operation key reuse") none
  let text ← utf8 result.stderr
  expect "changed payload on a bound key reports a complete conflict without submitting"
    (result.exitCode, result.missingEvidence, text.contains "conflicting input operation key reuse",
      result.stdout.isEmpty) (1, none, true, true)
  expect "conflict has no submit or receipt commit"
    (submittedToRunner result, committedReceipt result) (false, false)
  expect "conflict identifies the original durable receipt"
    (text.contains "run_id=7", text.contains "input_id=42", text.contains "operation_key=\"prompt:7:fixed\"")
    (true, true, true)
  expect "conflicting payload preserves the exact receipt" (result.runtime.flatMap (·.inputs)) [original]

private def checkReadyDispatchUsesLiveReply : IO Unit := do
  let (original, _) ← uncertainDispatch
  let ready : Events.InputRow := { original with receipt := ⟨42, 7, .ready, none, none, none, none⟩ }
  let host := { baseHost with runtime := [⟨activeRun, [], [], [], [ready]⟩] }
  let reply : Control.Submission :=
    ⟨.held, .zeroBytes, some "zero_bytes_ready", some 42, some ⟨.held, none, some "zero_bytes_ready"⟩⟩
  let result ← invokeDispatch host "echo fixture" (.ok reply) none
  let text ← utf8 result.stderr
  expect "an unwritten ready receipt revalidates the live held response"
    (result.exitCode, result.missingEvidence, text.contains "zero_bytes_ready", submittedToRunner result)
    (1, none, true, true)
  expect "live revalidation preserves the original zero-byte row"
    (committedReceipt result, result.runtime.flatMap (·.inputs)) (false, [ready])

private def checkLiveReconciliationEvidenceLength : IO Unit := do
  let (prior, _) ← uncertainDispatch
  let id := prior.receipt.id
  let stamp := "2026-02-03T01:02:01+00:00"
  let pane : Storage.Pane := ⟨"@1", "review", "%1"⟩
  let placement : Storage.Placement :=
    ⟨2, "review", "/a", "tmux", "codex", wallTime.stamp, 1, .left, some pane⟩
  let lock : Multiplexer.Lock.FileIdentity := ⟨7, 8, true, false⟩
  let observed (time : Nat) (row : Events.InputRow) : Control.ReconciliationSnapshot :=
    ⟨time, owner.database, activeRun, placement, row, 9, lock, lock, owner.lock⟩
  let max := String.ofList (List.replicate 1024 'é')
  let cases := [("interior LF", "two\nlines", 9, false),
    ("2048 UTF-8 bytes", max, 2048, true), ("2049 UTF-8 bytes", max ++ "x", 2049, false)]
  for (label, reference, byteCount, valid) in cases do
    expect label reference.utf8ByteSize byteCount
    let committed := { prior with
      receipt := { prior.receipt with state := .settledNotSubmitted }
      updatedAt := stamp, evidenceRef := some reference }
    let live : Control.ReconciliationEvidence := {
      now := 10, deadline := 5010, paneLocks := [(11, .held 9)], afterLock := .ok (observed 12 prior),
      ownerSync := .ok (13, owner), beforeQuery := .ok (observed 14 prior), query := .ok (15, id),
      afterQuery := .ok (observed 16 prior),
      beforeSettlement := .ok (observed 16 prior), activeWriter := false, attemptLeasedOrAvailable := false,
      commit := .ok (), settledReply := .ok (17, id), afterCommit := .ok (observed 18 committed),
      retire := .ok (19, id), afterRetire := .ok (observed 20 committed) }
    let (result, durable) := (Control.reconcileInput { reconcile := [(id, live)] }
      prior "not-submitted" reference stamp).run.run
      { storage := baseHost.rows, runtime := [⟨activeRun, [], [], [], [prior]⟩] }
    if valid then
      let .ok settled := result | throw <| IO.userError s!"{label}: expected live settlement"
      expect label (settled, durable.runtime.flatMap (·.inputs)) (committed, [committed])
      let operations := durable.effects.filterMap fun
        | .request operation _ => some operation
        | _ => none
      expect s!"{label}: read through the live owner" (operations.contains "query runner receipt") true
    else
      let .error failure := result | throw <| IO.userError s!"{label}: invalid live reference accepted"
      expect s!"{label}: fail before lock and preserve receipt"
        (failure.exitCode, durable.effects.length, durable.runtime.flatMap (·.inputs)) (2, 0, [prior])

private def terminatedRun (host : CommonHost) : CommonHost :=
  { host with runtime := host.runtime.map fun state =>
    { state with run := { state.run with status := .exited, endedAt := some wallTime.stamp, exitCode := some 0 } } }

private def checkTerminalHistoricalDispatch : IO Unit := do
  let (live, original, _) ← retainedDispatch
  let host := terminatedRun live
  let result ← invokeDispatch host "echo fixture" (.error "unexpected runner exchange") none
  let text ← utf8 result.stderr
  expect "a terminal run still reports its historical uncertain outcome"
    (result.exitCode, result.missingEvidence, text.contains "submit_unconfirmed", text.contains "input_id=42")
    (1, none, true, true)
  expect "historical uncertainty leaves the terminal run unchanged"
    (submittedToRunner result, committedReceipt result, result.runtime.flatMap (·.inputs))
    (false, false, [original])

private def checkTerminalAcceptedDispatch : IO Unit := do
  let (original, _) ← uncertainDispatch
  let accepted := { original with
    receipt := { original.receipt with state := .settledSubmitted, stopCause := none }
    evidenceRef := some "submitted" }
  let host := terminatedRun { baseHost with runtime := [⟨activeRun, [], [], [], [accepted]⟩] }
  let result ← invokeDispatch host "echo fixture" (.error "unexpected runner exchange") none
  let text ← utf8 result.stdout
  expect "a terminal run still presents the historical accepted delivery"
    (result.exitCode, result.missingEvidence, text.contains "\"input_id\":42", text.contains "\"status\":\"submitted\"")
    (0, none, true, true)
  expect "historical success sends no runner request or receipt commit"
    (submittedToRunner result, committedReceipt result, result.runtime.flatMap (·.inputs))
    (false, false, [accepted])

private def checkTerminalChangedLiteral : IO Unit := do
  let (live, original, _) ← retainedDispatch
  let result ← invokeDispatch (terminatedRun live) "echo changed" (.error "unexpected runner exchange") none
  let text ← utf8 result.stderr
  expect "a terminal run still checks a bound key's literal before the live guard"
    (result.exitCode, result.missingEvidence, text.contains "conflicting input operation key reuse",
      text.contains "input_id=42")
    (1, none, true, true)
  expect "terminal conflict preserves the receipt and suppresses any write"
    (submittedToRunner result, committedReceipt result, result.runtime.flatMap (·.inputs))
    (false, false, [original])

private def checkTerminalNewKey : IO Unit := do
  let (live, original, _) ← retainedDispatch
  let facts : Control.DispatchEvidence := {
    runId := 7
    selectedDatabase := owner.database
    interactionId := none
    observedLiteral := "echo fixture"
    randomKey := .ok "new"
    response := .error "unexpected runner exchange" }
  let result := callDispatch (terminatedRun live) "echo fixture" facts
  let text ← utf8 result.stderr
  expect "a terminal run refuses new input without sending anything to the runner"
    (result.exitCode, result.missingEvidence, result.stdout.isEmpty, submittedToRunner result)
    (1, none, true, false)
  expect "new input reaches the live run identity refusal" (text.contains "submission run identity changed") true
  expect "the live guard refers to the new key and has no durable input ID"
    (text.contains "run_id=7", text.contains "operation_key=\"prompt:7:new\"", text.contains "input_id=")
    (true, true, false)
  expect "refusing a new key preserves the unrelated historical receipt"
    (committedReceipt result, result.runtime.flatMap (·.inputs)) (false, [original])

private def checkTerminalUnwrittenReady : IO Unit := do
  let (original, _) ← uncertainDispatch
  let ready : Events.InputRow := { original with receipt := ⟨42, 7, .ready, none, none, none, none⟩ }
  let host := terminatedRun { baseHost with runtime := [⟨activeRun, [], [], [], [ready]⟩] }
  let result ← invokeDispatch host "echo fixture" (.error "unexpected runner exchange") none
  let text ← utf8 result.stderr
  expect "a terminal unwritten ready receipt requires a live runner and retains its identity context"
    (result.exitCode, result.missingEvidence, text.contains "submission run identity changed",
      text.contains "input_id=42")
    (1, none, true, true)
  expect "the live guard leaves the unwritten ready row intact"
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
  expect "degraded history survives without a runner exchange"
    (existing.exitCode, submittedToRunner existing, committedReceipt existing, existing.runtime.flatMap (·.inputs))
    (0, false, false, [accepted])
  let newResult ← invokeDispatch fresh "echo fixture" (.ok reply) (some accepted)
  let diagnostic ← utf8 newResult.stderr
  expect "a degraded run cannot submit or commit a fresh receipt"
    (newResult.exitCode, newResult.missingEvidence, submittedToRunner newResult, committedReceipt newResult)
    (1, none, false, false)
  expect "degraded new submission identifies the failed live guard"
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
  expect "matching database, latest run and generation permit historical output"
    (valid.exitCode, valid.missingEvidence, submittedToRunner valid) (0, none, false)
  let outcomes ← cases.mapM fun (label, host, cause) => do
    let result ← invokeDispatch host "echo fixture" (.error "unexpected runner exchange") none
    let text ← utf8 result.stderr
    pure (label, result.exitCode == 1 && result.missingEvidence.isNone && text.contains cause,
      text.contains "run_id=7" && text.contains "operation_key=\"prompt:7:fixed\"" && !text.contains "input_id=",
      result.stdout.isEmpty && !submittedToRunner result && !committedReceipt result &&
        (result.runtime.flatMap (·.inputs)) == [accepted])
  expect "historical dispatch binds its database and registered run before lookup"
    outcomes (cases.map fun (label, _, _) => (label, true, true, true))

private def capture (server : Except String Multiplexer.Server) (lines : String := "1") : IO Transition :=
  call baseHost { capture := [(2, ⟨server, .ok "first\n\x1b[31mlast\x1b[0m\n"⟩)] }
    ["member", "capture", "2", "--lines", lines]

private def checkCaptureServer : IO Unit := do
  let matching ← capture (.ok ⟨.tmux, "/a"⟩)
  let output ← utf8 matching.stdout
  let argv := ["tmux", "-S", "/a", "capture-pane", "-p", "-e", "-t", "%1", "-S", "-1001"]
  expect "capture reads the last clean line from the registered server"
    (matching.exitCode, output, (requests matching).filter (·.1 == "capture pane"))
    (0, "last", [("capture pane", argv)])
  let unavailable ← capture (.error "recorded server unavailable") "0"
  let diagnostic ← utf8 unavailable.stderr
  expect "server resolution failure precedes invalid line count"
    (unavailable.exitCode, diagnostic.contains "recorded server unavailable",
      (requests unavailable).any (·.1 == "capture pane")) (1, true, false)
  let mismatched ← capture (.ok ⟨.tmux, "/b"⟩)
  expect "a resolver cannot redirect capture to another server"
    (mismatched.exitCode != 0 || mismatched.missingEvidence.isSome, mismatched.stdout.isEmpty,
      (requests mismatched).any (·.1 == "capture pane")) (true, true, false)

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
      runs := [⟨Int.ofNat worker, generation, creator.process.started, [.text "registered"]⟩] }
    runtime := [⟨{ activeRun with owner := creator, status := .starting }, [], [], [], []⟩] }
  let evidence : Control.MemberRunEvidence := {
    descriptorOwner := creator, selectedDatabase := owner.database, descriptorPath := paths.descriptor
    actualBytes := 200, byteLimit := 1024, descriptorIsPrivateRegular := true
    pinnedDirectoryAndLock := true, creatorProcess := .live creator.process
    originalLockAcquired := true, runnerProcess := owner.process, platform := .linux
    childArgv := ["/bin/codex"], childCwd := "/", childEnvironment := []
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
  expect "hidden runner exits after committing the running transition" (result.exitCode, result.missingEvidence,
    result.runtime.map (fun state => state.run.status == .running)) (0, none, [true])
  expect "hidden runner persists the child PID and identity" (recordedChild result) [some (6, "child")]
  let startupOperations := ["consume pinned launch descriptor", "send prepared", "spawn native child", "send started"]
  expect "hidden runner consumes the descriptor during Prepare"
    (((requests result).map Prod.fst).filter startupOperations.contains) startupOperations
  let unconsumed ← invoke [(1, .prepare startup (.error "injected Prepare unlink failure"))]
  expect "failed Prepare consumption prevents replies, publication and child spawn"
    (unconsumed.exitCode, unconsumed.missingEvidence,
      ((requests unconsumed).map Prod.fst).filter startupOperations.contains,
      unconsumed.storage.placements.findSome? (·.paneId.filter (· == startup.pane)))
    (1, none, ["consume pinned launch descriptor"], none)
  let gone ← invoke (published ++ [(3, .disconnect endedAt)])
  expect "creator disconnect before Start exits and records the failure time"
    (gone.exitCode, gone.missingEvidence, gone.runtime.map (fun state => (state.run.status == .failed, state.run.endedAt)))
    (1, none, [(true, some endedAt)])
  expect "creator disconnect before Start preserves the placement without spawning"
    (gone.storage.placements.findSome? (·.paneId.filter (· == startup.pane)),
      ((requests gone).map Prod.fst).contains "spawn native child") (some "%1", false)
  expect "creator disconnect before Start persists no child identity" (recordedChild gone) [none]
  for (label, altered) in [
      ("connection", { startup with connection := 18 }), ("pane", { startup with pane := "%9" }),
      ("epoch", { startup with owner := { owner with epoch := 3 } })] do
    let rejected ← invoke (published ++ [(3, .start altered), (4, .disconnect endedAt)])
    expect s!"hidden runner rejects a different Start {label} before spawning"
      (rejected.exitCode, rejected.missingEvidence, rejected.runtime.map (fun state => state.run.status == .failed),
        ((requests rejected).map Prod.fst).filter (fun name => name == "reject runner start" || name == "spawn native child"))
      (1, none, [true], ["reject runner start"])
  let badChild := { child with pid := 10 }
  let rejected ← invoke (published ++ [(3, .start startup), (4, .spawn child), (5, .running child),
    (6, .started startup badChild)])
  expect "hidden runner refuses a Started reply that disagrees with the committed child"
    (rejected.exitCode, rejected.missingEvidence, ((requests rejected).map Prod.fst).contains "send started")
    (1, none, false)
  expect "child mismatch retains the committed child identity" (recordedChild rejected) [some (6, "child")]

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
    "› 1. Yes, proceed (y)\r\n  3. No, and tell Codex what to do differently (esc)\r\n" ++
    "  Press enter to confirm or esc to cancel"
  let terminal := (Terminal.feed initial approval.toUTF8).1
  let snapshot := Terminal.snapshot terminal
  let screen := Detector.Screen.fromSnapshot snapshot 120 (some snapshot.cursor) (some snapshot.alternateScreen)
  let (candidate, _) := Detector.observeFrame .codex .member {} 0 snapshot
  let (episode, _) := Detector.observeFrame .codex .member candidate 100 snapshot
  expect "raw Codex frame opens the permission episode"
    (Detector.measuredInteraction episode) (some (1, "codex-exec-approval"))
  let opening : Events.Evidence := ⟨"codex", some "0.177.3", "codex-exec-approval",
    UInt64.ofNat snapshot.screenSeq, ""⟩
  let preimage ← succeed "permission evidence preimage" (Events.evidencePreimage opening)
  let digest ← succeed "permission evidence digest" (Digest.sha256 preimage.toUTF8)
  let metadata := { opening with digest }
  let context : Events.Context := ⟨owner, owner.database, .live, ⟨1, 1, 1, true, true, true⟩,
    [], .ok "/cafleet.db", ⟨10, 11, 12⟩⟩
  let (state, _, _) ← succeed "persist the real approval event and Director message"
    (Events.persist ⟨activeRun, [], [], [], []⟩ context
      ⟨7, 1, wallTime.stamp, metadata, .opened 1 .permissionRequest⟩)
  let event : Control.EventRead := ⟨state, context, ⟨"attached", "full", none, some 11, [], none, none⟩⟩
  let database ← succeed "permission database identity" (Lifecycle.databaseIdentityPreimage owner.database)
  let association : Permission.Association :=
    ⟨⟨database, 7, owner.nonce, 2, "codex"⟩, 2, 1, 1, 11, 1, 10, 12, "codex-exec-approval"⟩
  let frame : Permission.Detection.Frame := ⟨screen, some association, episode, 0, 0, 0, 1, 2, "approval:1", none⟩
  return ⟨{ baseHost with runtime := [state] }, event, metadata, association, terminal, frame,
    String.ofList (List.replicate 64 'a')⟩

private def permissionDrain (frame : Permission.Detection.Frame) : Permission.Drain :=
  ⟨frame.instanceId, frame.turn, frame.human, frame.pointer, frame.screen.frame.screenSeq, true, true, true⟩

private def permissionArgs (fixture : PermissionFixture) (respond : Bool) (json : Bool) : List String :=
  ["permission", if respond then "respond" else "inspect", "11", "--event-id", "10", "--from-member-id", "1"] ++
  (if respond then ["--expected-run-id", "7", "--expected-owner-epoch", "2", "--request-token", fixture.token,
      "--decision", "allow"] else []) ++ (if json then ["--json"] else [])

private def permissionStages (fixture : PermissionFixture) (firstAt : Nat) : List Permission.Detection.Action :=
  let first := { fixture.frame with turn := 3 }
  let seq := first.screen.frame.screenSeq
  [.service first (permissionDrain first) firstAt,
    .complete ⟨fixture.association, 0, 0, [121], seq⟩ (.positive 1)]

private def permissionWrites (transition : Transition) : List (List String) :=
  (requests transition).filterMap fun (name, argv) =>
    if name == "write permission answer stage" then some argv else none

private def permissionSnapshot (fixture : PermissionFixture) : Control.PermissionSnapshot :=
  let identity : Multiplexer.Lock.FileIdentity := ⟨1, 17, true, false⟩
  let placement : Storage.Placement :=
    ⟨2, "review", "/a", "tmux", "codex", wallTime.stamp, 1, .left, some ⟨"@1", "review", "%1"⟩⟩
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
  ((requests result).map Prod.fst).filter (fun name =>
    name == "acquire permission pane input lock" || name == "release permission pane input lock" ||
      name == "write permission answer stage")

private def checkPermissionVisibility : IO Unit := do
  let fixture ← permissionFixture
  let facts := permissionEvidence fixture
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
    expect "tested inspection projects the visible live request and token"
      (live.exitCode, live.missingEvidence, text.contains fixture.token,
        text.contains (if json then "\"visibility\":\"visible\"" else "visibility=visible"))
      (0, none, true, true)
    let hidden ← permission fixture current false json
    let text ← inspectionText hidden json
    expect "obscured inspection reports no tested token or answers"
      (hidden.exitCode, hidden.missingEvidence, text.contains fixture.token,
        text.contains (if json then "\"visibility\":\"obscured\"" else "visibility=obscured"),
        text.contains (if json then "\"supported_decisions\":[]" else "answers=-"))
      (0, none, false, true, true)
    expect "both inspection outcomes release their verified descriptor"
      (permissionLockTrace live, permissionLockTrace hidden)
      (["acquire permission pane input lock", "release permission pane input lock"],
        ["acquire permission pane input lock", "release permission pane input lock"])
    let rejected ← permission fixture stale false json
    let diagnostic ← utf8 rejected.stderr
    expect "an older valid digest supplies no current inspection output"
      (rejected.exitCode, rejected.stdout.isEmpty, diagnostic.contains "current inspection observation unavailable",
        permissionWrites rejected)
      (1, true, true, [])

private def checkPermissionClock : IO Unit := do
  let fixture ← permissionFixture
  let facts := permissionEvidence fixture
  let normal ← permission fixture { facts with stages := permissionStages fixture 100 } true true
  expect "permission's fresh locked stage writes precisely y"
    (normal.exitCode, normal.missingEvidence, permissionWrites normal) (0, none, [["0", "0", "121"]])
  let regressed ← permission fixture { facts with stages := permissionStages fixture 99 } true true
  let stderr ← utf8 regressed.stderr
  expect "permission service before admission time emits no stage"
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
  expect "valid permission response writes only inside the acquired lock"
    (normal.exitCode, permissionLockTrace normal)
    (0, ["acquire permission pane input lock", "write permission answer stage", "release permission pane input lock"])
  for (label, lock, diagnostic) in cases do
    let blocked ← permission fixture { facts with lock } true true
    let text ← utf8 blocked.stderr
    expect label (blocked.exitCode, blocked.stdout.isEmpty, text.contains diagnostic, permissionLockTrace blocked)
      (1, true, true, ["acquire permission pane input lock", "release permission pane input lock"])

#eval checkDispatchReply
#eval checkInvalidDispatchReply
#eval checkRetainedDispatchIsStable
#eval checkRetainedDispatchReplay
#eval checkRetainedDispatchConflict
#eval checkReadyDispatchUsesLiveReply
#eval checkLiveReconciliationEvidenceLength
#eval checkTerminalHistoricalDispatch
#eval checkTerminalAcceptedDispatch
#eval checkTerminalChangedLiteral
#eval checkTerminalNewKey
#eval checkTerminalUnwrittenReady
#eval checkDegradedDispatch
#eval checkDispatchRunBinding
#eval checkCaptureServer
#eval checkHiddenRunnerHandshake
#eval checkPermissionVisibility
#eval checkPermissionClock
#eval checkPermissionLock
