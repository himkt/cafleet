import Spec.Conformance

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
  let preview := "[cafleet #42 from #8] resume your work if something was running | body: " ++ event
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
  let forgedEvent : Agent.VerifiedEvent := {
    proposal := actual.proposal, kind := "permission_requested", run := 9, ownerEpoch := 4
    interaction := some 3, stage := some .permission, inspectArgv := inspect }
  let forged : Agent.State := { pending := [{
    proposal := actual.proposal, verified := some forgedEvent, stage := .verified }] }
  let unchecked := Conformance.agentTrace forged [turn]
  let direct := Agent.receive forged (.advance key approval) host
  expect "an impossible inherited verified event cannot emit a response command"
    (responseCommands (unchecked.getD []), responseCommands [direct]) ([], [])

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
