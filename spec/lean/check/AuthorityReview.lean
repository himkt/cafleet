import Spec.Conformance
import Spec.Evidence.Delivery

private def expect [BEq α] [Repr α] (label : String) (actual expected : α) : IO Unit :=
  unless actual == expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

private def succeed (label : String) (value : Except String α) : IO α :=
  match value with
  | .ok result => pure result
  | .error cause => throw <| IO.userError s!"{label}: {cause}"

private def responseCommands (changes : List Agent.Transition) : List (List String) :=
  changes.flatMap fun change => change.effects.filterMap fun
    | .responseCommand _ argv => some argv
    | _ => none

private def checkInheritedAuthority : IO Unit := do
  let database : Agent.Database := ⟨"database", none⟩
  let key : Agent.MessageKey := ⟨database, 42, 8⟩
  let director : Agent.Director := ⟨11, 3, database⟩
  let token := String.ofList (List.replicate 64 'a')
  let inspect := ["cafleet", "permission", "inspect", "3", "--event-id", "27", "--from-member-id", "11", "--json"]
  let reference := r#"{"event_id":27,"run_id":9,"member_id":8,"fleet_id":3,"director_member_id":11,"kind":"interaction_opened"}"#
  let event := r#"{"event_id":27,"run_id":9,"kind":"interaction_opened","member_id":8,"fleet_id":3,"director_member_id":11,"interaction_id":3,"classification":"permission_request","director_action":{"kind":"review_permission_request","inspect_argv":["cafleet","permission","inspect","3","--event-id","27","--from-member-id","11","--json"]}}"#
  let eventShow := "{\"event\":" ++ event ++
    r#","message_id":42,"notification_state":"inbox","run":{"run_id":9,"owner_epoch":4,"current_interaction_id":3,"status":"running"},"interaction":{"interaction_id":3,"run_id":9,"classification":"permission_request","closed_at":null}}"#
  let inspection :=
    r#"{"request":{"message_id":42,"member_id":8,"fleet_id":3,"director_member_id":11,"episode_seq":1,"visibility":"visible","answer_capability":"tested","capability_reason":null,"supported_decisions":["allow","deny"],"supported_choices":[],"classification":"permission_request","event_id":27,"run_id":9,"interaction_id":3,"owner_epoch":4,"request_token":"TOKEN","output_seq":55}}"#.replace "TOKEN" token
  let binding : Agent.RequestBinding := ⟨"database", 27, 9, 3, 4, token, ["allow", "deny"]⟩
  let facts : Agent.OperationEvidence :=
    ⟨"cargo test", ["cargo", "test"], "/project", [], ["workspace"], "current_user", "off", "single_request"⟩
  let approval : Agent.Progress := .decide binding "allow" (.director "local approval mode") facts
  let expectedShow := Agent.Request.eventShow key 27
    ["cafleet", "event", "show", "27", "--json"]
  let host : Agent.HostEvidence := {
    reply := fun request => if request == expectedShow then .process 0 eventShow "" else .unavailable "unexpected event show"
    approvalMode := .auto "local approval mode"
    inspection := some inspection
    operationObservations := [⟨binding, 8, .authorizedCapture "capture-1" 55, facts⟩] }
  let preview := "[cafleet #42 from #8] resume your work if something was running | body: " ++ reference
  let turn := Conformance.Turn.agent 102 (.advance key approval) host
  let some [_, verified] := Conformance.agentTrace {}
    [.agent 100 (.preview (some director) database preview 100) host, .agent 101 (.verify key) host]
    | throw <| IO.userError "the correlated receive and event show must reach a verified start"
  let [pending] := verified.successor.pending
    | throw <| IO.userError "the successful event show must verify exactly one pending action"
  let some actual := pending.verified
    | throw <| IO.userError "the event show did not verify the proposed event"
  expect "verified event has the exact inspection command" actual.inspectArgv inspect
  let some [authorized] := Conformance.agentTrace verified.successor [turn]
    | throw <| IO.userError "the checked inherited start must authorize a correlated decision"
  let response := ["cafleet", "permission", "respond", "3", "--event-id", "27", "--from-member-id", "11",
    "--expected-run-id", "9", "--expected-owner-epoch", "4", "--request-token", token,
    "--decision", "allow", "--json"]
  expect "the event-show-backed decision produces its exact response command" (responseCommands [authorized]) [response]
  let moved := eventShow.replace "\"message_id\":42" "\"message_id\":43"
  let movedHost := { host with
    reply := fun request => if request == expectedShow then .process 0 moved ""
      else .unavailable "unexpected event show" }
  let rechecked := Agent.receive verified.successor (.advance key approval) movedHost
  expect "inherited authority rechecks the compact receipt association before responding"
    (responseCommands [rechecked]) []
  let forgedEvent : Agent.VerifiedEvent := {
    proposal := actual.proposal, kind := "permission_requested", run := 9, ownerEpoch := 4
    interaction := some 3, stage := some .permission, inspectArgv := inspect }
  let forged : Agent.State := { pending := [{
    proposal := actual.proposal, verified := some forgedEvent, stage := .verified }] }
  let unchecked := Conformance.agentTrace forged [turn]
  let direct := Agent.receive forged (.advance key approval) host
  expect "an impossible inherited verified event cannot start a trace or emit a response command"
    (unchecked.isNone, responseCommands (unchecked.getD []), responseCommands [direct],
      direct.successor.pending.any (fun pending => pending.stage == .decision))
    (true, [], [], false)

#eval checkInheritedAuthority

private def frameBytes (body : ByteArray) : ByteArray :=
  let n := body.size
  ByteArray.mk #[(n / 16777216).toUInt8, (n / 65536).toUInt8, (n / 256).toUInt8, n.toUInt8] ++ body

private def socketFrame : ByteArray := frameBytes "1".toUTF8

private def checkControlSocketClient : IO Unit := do
  let connected : Runtime.ControlSocket.ClientSample := ⟨1, .connect .connected⟩
  let written : Runtime.ControlSocket.ClientSample := ⟨2, .write (.accepted socketFrame.size)⟩
  for (label, expected, samples) in [
      ("zero-length control write", "control endpoint disconnected during write",
        [connected, ⟨2, .write (.accepted 0)⟩]),
      ("EOF while waiting for a reply", "control endpoint disconnected before reply",
        [connected, written, ⟨3, .read .eof⟩]),
      ("EOF midway through a control header", "truncated control frame",
        [connected, written, ⟨3, .read (.bytes (ByteArray.mk #[0, 0]))⟩, ⟨4, .read .eof⟩])] do
    match Runtime.ControlSocket.clientExchange false socketFrame 10 samples with
    | .error cause => expect label cause expected
    | .ok _ => throw <| IO.userError s!"{label}: control client accepted the incomplete exchange"
  let reply ← succeed "complete control reply" (Runtime.ControlSocket.clientExchange false socketFrame 10
    [connected, written, ⟨3, .read (.bytes socketFrame)⟩])
  let some reply := reply | throw <| IO.userError "a complete control reply must be returned"
  expect "client returns the exact full frame and completion time" (reply.frame.data, reply.repliedAt) (socketFrame.data, 3)

private def checkControlSocketServer : IO Unit := do
  let requests (count : Nat) := (List.replicate count socketFrame).foldl (· ++ ·) ByteArray.empty
  let atLimit := Runtime.ControlSocket.serverStep {} (.poll 1 (.bytes (requests 16)) .wouldBlock)
  expect "exactly 16 requests are admitted in one tick" (atLimit.admitted.map (·.frame.data), atLimit.diagnostic)
    (List.replicate 16 socketFrame.data, none)
  let over := Runtime.ControlSocket.serverStep {} (.poll 1 (.bytes (requests 17)) .wouldBlock)
  expect "the 17th request causes the tick to fail before admitting requests"
    (over.admitted.length, over.diagnostic) (0, some "too many control requests per tick")
  let maximum := frameBytes (ByteArray.mk (Array.replicate 65536 32))
  let buffered := Runtime.ControlSocket.serverStep {} (.queueReply maximum .wouldBlock)
  expect "a full-sized framed reply fits the empty buffer"
    (buffered.state.output.size, buffered.diagnostic) (65540, none)
  let overflow := Runtime.ControlSocket.serverStep buffered.state (.queueReply socketFrame .wouldBlock)
  expect "another reply cannot append to a full control buffer"
    (overflow.state.output.size, overflow.diagnostic) (65540, some "control reply buffer is full")

#eval checkControlSocketClient
#eval checkControlSocketServer

example (samples : List Runtime.ControlSocket.ClientSample) :
    Conformance.Accepts (.controlClient false 10) (.controlClient socketFrame)
      (samples.map Conformance.Turn.controlClient)
      (.controlClient (Runtime.ControlSocket.clientExchange false socketFrame 10 samples)) :=
  ⟨samples, rfl, rfl⟩

example (before : Runtime.ControlSocket.ServerState) (event : Runtime.ControlSocket.ServerEvent) :
    Conformance.Accepts .controlServer (.controlServer before) [.controlServer event]
      (.controlServer (Runtime.ControlSocket.serverStep before event)) :=
  rfl

private def commitBusyEvidence : Evidence.CommitBusy := {
    database := ⟨"/cafleet.db", "0123456789abcdef0123456789abcdef", ⟨1, 2⟩⟩
    fileBacked := true, rollbackJournal := true, writer := 1, reader := 2
    reservedAt := 1, readerAt := 2, frameAt := 3, updateAt := 4
    commitAt := 5, rollbackAt := 6, readerReleasedAt := 7, updatedRows := 1
    commit := .failure .commit .busy false (.succeeded true) }

private def checkCommitBusyEvidence : IO Unit := do
  let evidence := commitBusyEvidence
  succeed "second reader blocks a commit after one successful update" (Evidence.checkCommitBusy evidence)
  for (label, changed) in [
      ("same connection cannot be the blocking reader", { evidence with reader := 1 }),
      ("non-file database cannot demonstrate rollback-journal contention", { evidence with fileBacked := false }),
      ("WAL does not demonstrate rollback-journal contention", { evidence with rollbackJournal := false }),
      ("reader must hold its transaction through the failed commit", { evidence with readerReleasedAt := 4 }),
      ("the failed commit must follow one updated row", { evidence with updatedRows := 0 }),
      ("busy begin does not demonstrate busy commit", { evidence with commit := .failure .begin .busy false (.succeeded true) }),
      ("busy commit must leave the transaction active", { evidence with commit := .failure .commit .busy true (.succeeded true) }),
      ("rollback must restore autocommit", { evidence with commit := .failure .commit .busy false (.succeeded false) })] do
    if (Evidence.checkCommitBusy changed).isOk then
      throw <| IO.userError s!"{label}: invalid evidence was accepted"

private def checkExactDiagnosticEvidence : IO Unit := do
  let host : Cli.HostEvidence := {
    common := {
      release := ⟨"0.43.0", ByteArray.empty, .ok [], .ok [], .ok [], []⟩
      wallTime := ⟨2026, 2, 3, 1, 2, 0, 0⟩
      canonicalExecutable := "/bin/cafleet" }
    setup := {}, messages := {}, control := {}, fleet := {}, member := {}
    doctor := {
      mux := ⟨[], .complete, .ok "", .ok (), .ok none, .ok false, .ok none⟩
      databaseIdentity := .error "doctor is not used by this invocation" } }
  let raw := ByteArray.mk #[255]
  let argv := [raw]
  let diagnostic := "error: unrecognized subcommand '�'\n\nUsage: cafleet [OPTIONS] <COMMAND>\n"
  let actual : Evidence.CliBytes := ⟨2, ByteArray.empty, diagnostic.toUTF8⟩
  succeed "invalid subcommand renders the original subject lossily" (Evidence.checkCliBytes argv host actual)
  succeed "invalid subcommand precedes version"
    (Evidence.checkCliBytes (argv ++ ["--version".toUTF8]) host actual)
  let host := { host with common.stdoutWrites := [.written] }
  let version : Evidence.CliBytes := ⟨0, "cafleet 0.43.0\n".toUTF8, ByteArray.empty⟩
  succeed "version precedes an unused invalid argument"
    (Evidence.checkCliBytes ["--version".toUTF8, raw] host version)
  for (label, changed) in [
      ("different status", { actual with exitCode := 1 }),
      ("unexpected stdout", { actual with stdout := "unexpected".toUTF8 }),
      ("missing final newline", { actual with stderr := (diagnostic.dropEnd 1).toString.toUTF8 })] do
    if (Evidence.checkCliBytes argv host changed).isOk then
      throw <| IO.userError s!"{label}: inexact diagnostic evidence was accepted"

#eval checkCommitBusyEvidence
#eval checkExactDiagnosticEvidence

private def controlNonce : String := String.ofList (List.replicate 64 'a')

private def controlOwner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "0123456789abcdef0123456789abcdef", ⟨1, 2⟩⟩,
    9, 4, .runner, ⟨5, "runner-start"⟩, ⟨1, 6⟩, ⟨1, 7⟩, controlNonce⟩

private def controlRun : Events.Run :=
  ⟨controlOwner, 2, 1, 1, "codex", some "0.177.3", .running, none, none⟩

private def checkRuntimeEvidence : IO Unit := do
  let scenario : Runner.Scenario := ⟨.member, .codex, controlOwner, 2, 1, 8, 80⟩
  let start ← succeed "initialize the evidence comparison runner" (Runner.create scenario)
  let replay : Evidence.RuntimeComparison := ⟨scenario, [], [], ⟨[], start.visible, start.status⟩, []⟩
  succeed "no accepted child bytes agrees with the checked empty runtime" (Evidence.checkRuntime replay)
  match Evidence.checkRuntime { replay with childBytes := [65] } with
  | .error cause =>
    expect "unobserved accepted child bytes reject the comparison" cause "accepted child bytes differ from the checked writes"
  | .ok () => throw <| IO.userError "the comparison accepted fabricated child bytes"
  let missingRuntime : Evidence.BusyReconciliation :=
    ⟨replay, commitBusyEvidence, ⟨1, 0⟩, .untouchedDraft, 0, 0⟩
  if (Evidence.checkBusyReconciliation missingRuntime).isOk then
    throw <| IO.userError "transaction evidence cannot stand in for the missing runtime retry observations"
  succeed "submitted intermediate replays the frozen continuation after settlement"
    Evidence.checkSubmittedIntermediate

#eval checkRuntimeEvidence

private def controlIdentity : String :=
  r#"{"database_identity_json":{"canonical_path":"/cafleet.db","instance_id":"0123456789abcdef0123456789abcdef","device":1,"inode":2},"fleet_id":1,"member_id":2,"director_member_id":1,"run_id":9,"owner_epoch":4,"launch_nonce":"TOKEN"}"#.replace "TOKEN" controlNonce

private def framedExchange (wire : ControlFrame.Conversation) : ControlExchange.Exchange := {
  conversation := wire
  client := [⟨0, .connect .connected⟩, ⟨wire.requestCompleteAt, .write (.accepted wire.request.size)⟩,
    ⟨wire.repliedAt, .read (.bytes wire.reply)⟩]
  server := [.poll wire.requestCompleteAt (.bytes wire.request) .wouldBlock,
    .queueReply wire.reply (.accepted wire.reply.size)] }

private def timedInputWire (request reply : String) : ControlFrame.Conversation :=
  ⟨frameBytes request.toUTF8, frameBytes reply.toUTF8, 6000000000, 1000000, 1000000, 2000000,
    some ⟨0, 0, 0⟩, some ⟨1000000, 1000000, 1000000⟩⟩

private def rejectExchange (label : String) (run : Events.Run) (service : ControlExchange.Service)
    (wire : ControlFrame.Conversation) : IO Unit := do
  if (ControlExchange.run run service (framedExchange wire)).isOk then
    throw <| IO.userError s!"{label}: invalid raw exchange was accepted"

example (run : Events.Run) (service : ControlExchange.Service) (exchange : ControlExchange.Exchange)
    (cause : String) (result : ControlExchange.Result)
    (rejected : ControlExchange.run run service exchange = .error cause) :
    ¬Conformance.Accepts .control (.control run service) [.control exchange] (.control (.ok result)) := by
  intro accepted
  change ControlExchange.run run service exchange = .ok result at accepted
  rw [rejected] at accepted
  cases accepted

private def checkRawHealthExchange : IO Unit := do
  let header := "{\"protocol_version\":1,\"kind\":\"health\",\"identity\":" ++ controlIdentity ++ "}"
  let result := "{\"identity\":" ++ controlIdentity ++
    r#","runner":{"pid":5,"start_identity":"runner-start"},"child":null,"output_seq":0,"observation":null,"message_delivery":null}"#
  let reply := "{\"protocol_version\":1,\"result\":" ++ result ++ "}"
  let wire : ControlFrame.Conversation :=
    ⟨frameBytes header.toUTF8, frameBytes reply.toUTF8, 10, 1, 1, 4, none, none⟩
  let health : ControlExchange.Service := .health ⟨4, controlOwner.process, none, 0, .null, .null⟩
  let accepted ← succeed "raw health request and reply agree with the live observation"
    (ControlExchange.run controlRun health (framedExchange wire))
  let .result observed := accepted.reply | throw <| IO.userError "health must return its result object"
  let canonical ← succeed "canonical accepted health result" (Wire.canonical observed)
  let expected ← succeed "canonical expected health result" (Wire.parseOrdered result >>= Wire.canonical)
  expect "raw health returns the exact observed value" canonical expected
  let duplicate := reply.replace "\"pid\":5" "\"pid\":5,\"pid\":5"
  rejectExchange "duplicate nested health member" controlRun health
    { wire with reply := frameBytes duplicate.toUTF8 }
  let foreign := header.replace "\"owner_epoch\":4" "\"owner_epoch\":5"
  rejectExchange "request owner epoch differs from the running owner" controlRun health
    { wire with request := frameBytes foreign.toUTF8 }
  let wrong := reply.replace "\"output_seq\":0" "\"output_seq\":1"
  rejectExchange "well-formed health reply differs from native observation" controlRun health
    { wire with reply := frameBytes wrong.toUTF8 }
  let delayed := { wire with repliedAt := 6 }
  let client (firstRead : Nat) : List Runtime.ControlSocket.ClientSample :=
    [⟨0, .connect .connected⟩, ⟨1, .write (.accepted wire.request.size)⟩,
      ⟨firstRead, .read (.bytes (wire.reply.extract 0 3))⟩,
      ⟨6, .read (.bytes (wire.reply.extract 3 wire.reply.size))⟩]
  let split : ControlExchange.Exchange := {
    conversation := delayed, client := client 4
    server := [.poll 1 (.bytes wire.request) .wouldBlock,
      .queueReply wire.reply (.accepted 3), .poll 5 .wouldBlock (.accepted (wire.reply.size - 3))] }
  let _ ← succeed "split health reply first reaches the client at the service observation"
    (ControlExchange.run controlRun health split)
  if (ControlExchange.run controlRun health { split with client := client 3 }).isOk then
    throw <| IO.userError "health reply prefix reached the client before the service observation"

private def checkRawReceiptExchange : IO Unit := do
  let request := "{\"protocol_version\":1,\"kind\":\"receipt\",\"identity\":" ++ controlIdentity ++
    r#","expires_at_mono_ns":6000000000,"action":"query","operation_key":"never-inserted"}"#
  let reply := r#"{"protocol_version":1,"result":{"kind":"receipt","receipt":{"status":"missing","input_id":null,"submission":null}}}"#
  let wire := timedInputWire request reply
  let scenario : Runner.Scenario := ⟨.member, .codex, controlOwner, 2, 1, 8, 80⟩
  let key : Runner.OperationKey := ⟨controlOwner.database, 9, "never-inserted"⟩
  let identity : Input.Identity := ⟨9, key.key, 1, .prompt, "missing", 0, 2, 4⟩
  let read := Runner.Request.receipt (.read identity 5000)
  let turn : Runner.Turn := {
    now := 1, owner := .verified controlOwner, wallStamp := "2026-02-03T01:02:00+00:00", paneLocked := true
    drainedAt := some 0, drainAcquiredAt := some 1, drain := some (Runner.DrainInput.quiescent 1)
    receiptControl := some (.query key identity 5001)
    replies := [⟨⟨1, 0⟩, read, .receipt none⟩] }
  let service : ControlExchange.Service := .runner scenario [] [] [(turn, [])]
  let accepted ← succeed "raw receipt query replays the matching missing result"
    (ControlExchange.run controlRun service (framedExchange wire))
  let _ ← succeed "degraded runner can replay the same receipt query"
    (ControlExchange.run { controlRun with status := .degraded } service (framedExchange wire))
  expect "receiver deadline caps the exact runtime query budget" accepted.receiverDeadline 5001000000
  let duplicate := reply.replace "\"input_id\":null" "\"input_id\":null,\"input_id\":null"
  rejectExchange "duplicate nested receipt field" controlRun service { wire with reply := frameBytes duplicate.toUTF8 }
  rejectExchange "receiver at exact monotonic expiration" controlRun service
    { wire with receiver := some ⟨1000000, 6000000000, 1000000⟩ }
  let unrelated := request.replace "never-inserted" "another-operation"
  rejectExchange "receipt service is for a different operation" controlRun service
    { wire with request := frameBytes unrelated.toUTF8 }
  let received := r#"{"protocol_version":1,"result":{"kind":"receipt","receipt":{"status":"present","input_id":1,"submission":{"status":"queued","input_id":1,"stage":"zero_bytes","output_seq":null,"reason":null,"delivery":{"status":"queued","method":null,"reason":null}}}}}"#
  rejectExchange "well-formed present receipt differs from a missing durable result" controlRun service
    { wire with reply := frameBytes received.toUTF8 }

#eval checkRawHealthExchange
#eval checkRawReceiptExchange

private def rawQueuedSubmission : IO (Runner.Scenario × Runner.Turn × String × ControlFrame.Conversation) := do
  let request := "{\"protocol_version\":1,\"kind\":\"submit_prompt\",\"identity\":" ++ controlIdentity ++
    r#","expires_at_mono_ns":6000000000,"operation_key":"prompt:queued","input_kind":"prompt","literal":"hello"}"#
  let reply := r#"{"protocol_version":1,"result":{"kind":"submission","submission":{"status":"queued","input_id":1,"stage":"zero_bytes","output_seq":null,"reason":"composer_geometry_unavailable","delivery":{"status":"queued","method":null,"reason":"composer_geometry_unavailable"}}}}"#
  let wire := timedInputWire request reply
  let scenario : Runner.Scenario := ⟨.member, .codex, controlOwner, 2, 1, 8, 80⟩
  let payload : Runner.Submission := ⟨"prompt:queued", .prompt, "hello", 5001⟩
  let digest ← succeed "exact raw submission digest" (Runner.payloadDigest 9 .prompt "hello")
  let identity : Input.Identity := ⟨9, payload.operationKey, 1, .prompt, digest, 1, 2, 4⟩
  let stamp := "2026-02-03T01:02:00+00:00"
  let metadata : Runner.ReceiptMetadata := { deferred := some (stamp, "composer_geometry_unavailable") }
  let insert := Runner.Request.receipt (.insert identity .deferred metadata)
  let turn : Runner.Turn := {
    now := 1, owner := .verified controlOwner, wallStamp := stamp, paneLocked := true
    drainedAt := some 0, drainAcquiredAt := some 1, drain := some (Runner.DrainInput.quiescent 1)
    submissions := [payload], replies := [⟨⟨1, 0⟩, insert, .storage .committed⟩] }
  return (scenario, turn, request, wire)

private def checkRawSubmissionExchange : IO Unit := do
  let (scenario, turn, request, wire) ← rawQueuedSubmission
  let [payload] := turn.submissions | throw <| IO.userError "expected one queued submission"
  let service : ControlExchange.Service := .runner scenario [] [] [(turn, [])]
  let _ ← succeed "raw submission is queued with the admitted literal and deadline"
    (ControlExchange.run controlRun service (framedExchange wire))
  let otherLiteral := request.replace "\"hello\"" "\"changed\""
  rejectExchange "well-formed raw submission substitutes a different literal" controlRun service
    { wire with request := frameBytes otherLiteral.toUTF8 }
  let longerBudget := { turn with submissions := [{ payload with expires := 5002 }] }
  rejectExchange "submission cannot extend its admitted receiver deadline" controlRun
    (.runner scenario [] [] [(longerBudget, [])]) wire

private def checkConflictingSubmission : IO Unit := do
  let (scenario, queued, request, original) ← rawQueuedSubmission
  let [payload] := queued.submissions | throw <| IO.userError "expected one queued submission"
  let changed := { payload with literal := "changed", expires := 5002 }
  let turn := { queued with
    now := 2, drainAcquiredAt := some 2, drain := some (Runner.DrainInput.quiescent 2)
    submissions := [changed], replies := [] }
  let start ← succeed "create conflict fixture runner" (Runner.create scenario)
  let (prior, _, _) ← succeed "replay the original durable queue insertion"
    (Runner.Checked.run (Runner.Checked.start start []) [(queued, [])])
  let (next, effects, _) ← succeed "replay the conflicting operation"
    (Runner.Checked.run prior [(turn, [])])
  let before := prior.planning.runner
  let after := next.planning.runner
  expect "conflict preserves the original ready receipt and FIFO"
    (after.input.receipts, after.input.fifo) (before.input.receipts, before.input.fifo)
  expect "conflict emits no new receipt or PTY request"
    (effects.any fun | .request .. => true | _ => false) false
  expect "conflict records no PTY writes" after.writes before.writes
  let wire := { original with
    request := frameBytes (request.replace "\"hello\"" "\"changed\"").toUTF8
    reply := frameBytes r#"{"protocol_version":1,"error":"conflicting input operation key reuse"}"#.toUTF8
    firstHeaderAt := 2000000, requestCompleteAt := 2000000, repliedAt := 3000000
    receiver := some ⟨2000000, 2000000, 2000000⟩ }
  let service : ControlExchange.Service := .runner scenario [] [(queued, [])] [(turn, [])]
  let result ← succeed "conflicting key returns its exact remote error"
    (ControlExchange.run controlRun service (framedExchange wire))
  let .remoteError cause := result.reply | throw <| IO.userError "conflicting key must return a remote error"
  expect "remote conflict text" cause "conflicting input operation key reuse"
  rejectExchange "conflict cannot substitute a different remote error" controlRun service
    { wire with reply := frameBytes r#"{"protocol_version":1,"error":"different error"}"#.toUTF8 }

private def checkSenderAfterReceiver : IO Unit := do
  let (scenario, turn, _, wire) ← rawQueuedSubmission
  rejectExchange "sender sampled after the receiver and its reply" controlRun (.runner scenario [] [] [(turn, [])])
    { wire with sender := some ⟨3000000, 3000000, 3000000⟩ }

private def checkSenderAfterFirstWrite : IO Unit := do
  let (scenario, turn, _, wire) ← rawQueuedSubmission
  let exchange := framedExchange { wire with sender := some ⟨750000, 750000, 750000⟩ }
  let exchange := { exchange with client :=
    [⟨0, .connect .connected⟩, ⟨500000, .write (.accepted 1)⟩,
      ⟨1000000, .write (.accepted (wire.request.size - 1))⟩, ⟨2000000, .read (.bytes wire.reply)⟩] }
  if (ControlExchange.run controlRun (.runner scenario [] [] [(turn, [])]) exchange).isOk then
    throw <| IO.userError "sender sampled after the first request byte but before frame completion"

private def checkSharedMonotonicOrder : IO Unit := do
  let (scenario, turn, request, wire) ← rawQueuedSubmission
  let encoded := request.replace "6000000000" "6001500000"
  rejectExchange "receiver monotonic reading regresses behind the earlier sender sample" controlRun
    (.runner scenario [] [] [(turn, [])])
    { wire with sender := some ⟨0, 1500000, 0⟩, request := frameBytes encoded.toUTF8 }

private def checkServerBeforeClientWrite (split : Bool) : IO Unit := do
  let (scenario, turn, _, wire) ← rawQueuedSubmission
  let chunks : List Runtime.ControlSocket.ClientSample :=
    if split then [⟨500000, .write (.accepted 1)⟩,
      ⟨1500000, .write (.accepted (wire.request.size - 1))⟩]
    else [⟨1500000, .write (.accepted wire.request.size)⟩]
  let exchange := { framedExchange wire with
    client := [⟨0, .connect .connected⟩] ++ chunks ++ [⟨2000000, .read (.bytes wire.reply)⟩] }
  if (ControlExchange.run controlRun (.runner scenario [] [] [(turn, [])]) exchange).isOk then
    throw <| IO.userError (if split then "server completed the frame before the last client write"
      else "server received the frame header before the first client write")

private def checkRawRunnerBackend : IO Unit := do
  let (scenario, turn, request, wire) ← rawQueuedSubmission
  let service : ControlExchange.Service := .runner scenario [] [] [(turn, [])]
  let foreign := request.replace "\"member_id\":2" "\"member_id\":3"
  rejectExchange "recorded member differs from the service recipient"
    { controlRun with memberId := 3 } service { wire with request := frameBytes foreign.toUTF8 }
  rejectExchange "recorded Claude backend cannot authorize a Codex service"
    { controlRun with backend := "claude" } service wire

private def checkDegradedSubmission : IO Unit := do
  let (scenario, queued, _, wire) ← rawQueuedSubmission
  let degraded := { controlRun with status := .degraded }
  let [payload] := queued.submissions | throw <| IO.userError "expected one queued submission"
  let duplicate := { queued with
    now := 2, drainAcquiredAt := some 2, drain := some (Runner.DrainInput.quiescent 2)
    submissions := [{ payload with expires := 5002 }], replies := [] }
  let later := { wire with
    firstHeaderAt := 2000000, requestCompleteAt := 2000000, repliedAt := 3000000
    receiver := some ⟨2000000, 2000000, 2000000⟩ }
  let _ ← succeed "the exact duplicate returns the previously queued receipt while degraded"
    (ControlExchange.run degraded (.runner scenario [] [(queued, [])] [(duplicate, [])]) (framedExchange later))
  rejectExchange "degraded runner cannot admit a new durable queued receipt" degraded
    (.runner scenario [] [] [(queued, [])]) wire

private def checkSplitControlOrdering (requestEarly : Bool) : IO Unit := do
  let (scenario, queued, _, wire) ← rawQueuedSubmission
  let [reply] := queued.replies | throw <| IO.userError "expected the original queue insertion reply"
  let .receipt (.insert identity .deferred metadata) := reply.request
    | throw <| IO.userError "expected the original deferred insertion"
  let turn := { queued with
    now := 2, drainAcquiredAt := some 2, drain := some (Runner.DrainInput.quiescent 2)
    replies := [{ reply with request := .receipt (.insert { identity with createdAt := 2 } .deferred metadata) }] }
  let wire := { wire with
    requestCompleteAt := 1300000, repliedAt := 4000000
    receiver := some ⟨1300000, 1300000, 1300000⟩ }
  let client (firstWriteCount prefixReadAt : Nat) : List Runtime.ControlSocket.ClientSample :=
    [⟨0, .connect .connected⟩, ⟨900000, .write (.accepted firstWriteCount)⟩,
      ⟨1200000, .write (.accepted (wire.request.size - firstWriteCount))⟩,
      ⟨prefixReadAt, .read (.bytes (wire.reply.extract 0 3))⟩,
      ⟨4000000, .read (.bytes (wire.reply.extract 3 wire.reply.size))⟩]
  let exchange : ControlExchange.Exchange := {
    conversation := wire, client := client 3 2400000
    server := [.poll 1000000 (.bytes (wire.request.extract 0 3)) .wouldBlock,
      .poll 1300000 (.bytes (wire.request.extract 3 wire.request.size)) .wouldBlock,
      .queueReply wire.reply .wouldBlock, .poll 2100000 .wouldBlock (.accepted 1),
      .poll 2300000 .wouldBlock (.accepted 2), .poll 3000000 .wouldBlock (.accepted (wire.reply.size - 3))] }
  let service : ControlExchange.Service := .runner scenario [] [] [(turn, [])]
  let _ ← succeed "split request and reply follow cumulative accepted socket writes"
    (ControlExchange.run controlRun service exchange)
  let (label, samples) := if requestEarly then
    ("server read three request bytes before the client wrote them", client 1 2400000)
  else
    ("client read three reply bytes before the intermediate server flush", client 3 2200000)
  if (ControlExchange.run controlRun service { exchange with client := samples }).isOk then
    throw <| IO.userError label

private def checkRawShutdownExchange : IO Unit := do
  let prepared := { controlRun with status := .prepared }
  let request := "{\"protocol_version\":1,\"kind\":\"shutdown\",\"identity\":" ++ controlIdentity ++ "}"
  let reply := r#"{"protocol_version":1,"result":{"native_exit":null,"cleanup_state":"complete","diagnostics":[]}}"#
  let wire : ControlFrame.Conversation :=
    ⟨frameBytes request.toUTF8, frameBytes reply.toUTF8, 10, 1, 1, 4, none, none⟩
  let evidence : ControlExchange.Shutdown :=
    ⟨3, controlOwner, none, ⟨none, .complete, []⟩, .ok ()⟩
  let completed ← succeed "prepared owner with no child confirms complete shutdown"
    (ControlExchange.checkShutdown prepared evidence (framedExchange wire))
  let .complete := completed.cleanupState
    | throw <| IO.userError "confirmed cleanup must decode as complete"
  expect "no-child cleanup reports null native status and no diagnostics"
    (completed.nativeExit.isNone, completed.diagnostics) (true, [])
  let incomplete : ControlExchange.Shutdown :=
    { evidence with outcome := ⟨none, .incomplete, []⟩ }
  let unfinished := { wire with reply := frameBytes (reply.replace "\"complete\"" "\"incomplete\"").toUTF8 }
  let received ← succeed "an incomplete reply with no diagnostics is a valid observation"
    (ControlExchange.checkShutdown prepared incomplete (framedExchange unfinished))
  let .incomplete := received.cleanupState
    | throw <| IO.userError "empty diagnostics cannot establish complete cleanup"
  expect "incomplete observation has no diagnostics and no native exit"
    (received.diagnostics, received.nativeExit.isNone) ([], true)
  rejectExchange "complete reply cannot substitute for an incomplete cleanup" prepared (.shutdown incomplete) wire
  rejectExchange "complete cleanup claim requires a committed cleanup" prepared
    (.shutdown { evidence with cleanupCommit := .error "cleanup unconfirmed" }) wire
  rejectExchange "a started child cannot complete shutdown with a null native exit" controlRun
    (.shutdown { evidence with child := some ⟨6, "child-start"⟩ }) wire

private def checkRawPermissionExchange : IO Unit := do
  let request := ("{\"protocol_version\":1,\"kind\":\"permission_respond\",\"identity\":" ++ controlIdentity ++
    r#","expires_at_mono_ns":6000000000,"interaction_id":3,"event_id":27,"director_member_id":1,"expected_run_id":9,"expected_owner_epoch":4,"request_token":"TOKEN","decision":"allow"}"#).replace "TOKEN" controlNonce
  let reply := r#"{"protocol_version":1,"result":{"kind":"permission_response","response":{"status":"accepted","member_id":2,"run_id":9,"owner_epoch":4,"interaction_id":3,"event_id":27,"decision":"allow","choice":null,"stage":"submitted","output_seq":1,"reason":null}}}"#
  let wire := timedInputWire request reply
  let database ← succeed "canonical permission owner database"
    (Lifecycle.databaseIdentityPreimage controlOwner.database)
  let owner : Permission.Owner := ⟨database, 9, controlNonce, 4, "codex"⟩
  let association : Permission.Association := ⟨owner, 2, 1, 1, 3, 1, 27, 42, "shell"⟩
  let plan : Permission.Plan := ⟨"tested-allow", "codex", "shell", .allow, "once", false, [⟨[13], none⟩]⟩
  let prompt : Permission.Request := ⟨.request, "shell", "shell command", ["once"], "request", some "once", [plan]⟩
  let live : Permission.Observation := ⟨some association, .request prompt, none, 1, 0, 0, 0, 1, 1, 1⟩
  let drain : Permission.Drain := ⟨1, 1, 0, 0, 1, true, true, true⟩
  let prior : List Permission.Action := [.inspect live drain 0 5001 (some controlNonce)]
  let response : Permission.Response := ⟨owner, 1, 3, 27, controlNonce, .allow⟩
  let write : Permission.WriteRequest := ⟨association, 0, 0, [13], 1⟩
  let turns : List Permission.Action := [.respond response live 1 5001, .service live drain 2,
    .complete write (.positive 1)]
  let service : ControlExchange.Service := .permission association prior turns
  let _ ← succeed "raw permission response follows the inspected token and accepted native byte"
    (ControlExchange.run controlRun service (framedExchange wire))
  let oldToken := "\"request_token\":\"" ++ controlNonce ++ "\""
  let otherToken := "\"request_token\":\"" ++ String.ofList (List.replicate 64 'b') ++ "\""
  rejectExchange "raw permission token cannot replace the inspected token" controlRun service
    { wire with request := frameBytes (request.replace oldToken otherToken).toUTF8 }
  rejectExchange "permission response cannot inherit a token without a prior inspection" controlRun
    (.permission association [] turns) wire

#eval checkRawSubmissionExchange
#eval checkRawPermissionExchange
#eval checkConflictingSubmission
#eval checkSenderAfterReceiver
#eval checkSenderAfterFirstWrite
#eval checkSharedMonotonicOrder
#eval checkServerBeforeClientWrite false
#eval checkServerBeforeClientWrite true
#eval checkRawRunnerBackend
#eval checkRawShutdownExchange
#eval checkDegradedSubmission
#eval checkSplitControlOrdering true
#eval checkSplitControlOrdering false
