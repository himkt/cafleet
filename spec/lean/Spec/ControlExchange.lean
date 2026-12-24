import Spec.Runtime.ControlSocket
import Spec.Runner.Checked
import Spec.Permission

namespace ControlExchange

open ControlFrame Runtime.ControlSocket

structure Exchange where
  conversation : Conversation
  client : List ClientSample
  server : List ServerEvent

structure Health where
  atNs : Nat
  runner : Lifecycle.ProcessIdentity
  child : Option Lifecycle.ProcessIdentity
  outputSeq : Nat
  observation : Wire.Value
  delivery : Wire.Value

structure Shutdown where
  atNs : Nat
  owner : Lifecycle.Ownership
  child : Option Lifecycle.ProcessIdentity
  outcome : ShutdownOutcome
  cleanupCommit : Except String Unit

inductive Service where
  | runner (scenario : Runner.Scenario) (registrations : List Runner.WriteBoundary.Registration)
      (prior turns : List Runner.Checked.Turn)
  | permission (association : Permission.Association) (prior turns : List Permission.Action)
  | health (host : Health)
  | shutdown (host : Shutdown)

structure Result where
  receiverDeadline : Nat
  reply : Reply

private def require (condition : Bool) (cause : String) : Except String Unit :=
  unless condition do throw cause

private def verifySocket (exchange : Exchange) : Except String Unit := do
  let wire := exchange.conversation
  let some received ← clientExchange false wire.request wire.originalDeadline exchange.client
    | throw "control reply was not received"
  require (received.frame == wire.reply && received.repliedAt == wire.repliedAt)
    "control reply differs from the socket observation"
  let some attempted := exchange.client.find? (fun sample => match sample.event with
    | .write _ => true | _ => false) | throw "control request was not sent"
  require (wire.sender.all (·.after ≤ attempted.atNs)) "sender clock sampled after the first request write"
  let accepted := exchange.client.filterMap (fun sample => match sample.event with
    | .write (.accepted _) => some sample.atNs | _ => none)
  let some first := accepted.head? | throw "control request wrote no bytes"
  let some last := accepted.getLast? | throw "control request wrote no bytes"
  require (first ≤ wire.firstHeaderAt && last ≤ wire.requestCompleteAt)
    "control request arrived before the corresponding client write"
  let mut state : ServerState := {}
  let mut frames : List AdmittedFrame := []
  let mut replied := false
  for event in exchange.server do
    if let .queueReply frame _ := event then
      require (frames.length == 1 && !replied && frame == wire.reply && state.now ≤ wire.repliedAt)
        "control server replied without one matching request"
      replied := true
    let outcome := serverStep state event
    if let some cause := outcome.diagnostic then throw cause
    if outcome.state.output.size < state.output.size then
      require (outcome.state.now ≤ wire.repliedAt) "control reply arrived before the corresponding server write"
    frames := frames ++ outcome.admitted
    state := outcome.state
  let [admitted] := frames | throw "control server did not admit exactly one request"
  require (replied && state.output.isEmpty && state.pending.isNone && admitted.frame == wire.request &&
      admitted.firstHeaderAt == wire.firstHeaderAt && admitted.completedAt == wire.requestCompleteAt)
    "control conversation differs from the server socket observation"

private def number (value : Nat) : Wire.Value := .num ⟨Int.ofNat value, 0⟩

private def optional (render : α → Wire.Value) (value : Option α) : Wire.Value :=
  value.elim .null render

private def field (value : Wire.Value) (key : String) : Except String Wire.Value := do
  let .obj entries := value | throw "expected a control result object"
  let some selected := entries.lookup key | throw s!"missing control result field {key}"
  return selected

private def equalValue (actual expected : Wire.Value) : Except String Unit := do
  require ((← Wire.canonical actual) == (← Wire.canonical expected)) "control result differs from service"

private def argument (request : Request) (key : String) (expected : Wire.Value) : Except String Unit := do
  let some actual := request.fields.lookup key | throw s!"missing control request field {key}"
  equalValue actual expected

private def matchResult (reply : Reply) (expected : Except String Wire.Value) : Except String Unit :=
  match reply, expected with
  | .result actual, .ok expected => equalValue actual expected
  | .remoteError actual, .error expected => require (actual == expected) "control error differs from service"
  | _, _ => throw "control reply differs from service"

private def atServiceTime (admitted : Admission) (repliedAt atNs : Nat) : Except String Unit :=
  require (admitted.serviceAfter ≤ atNs && atNs < admitted.receiverDeadline && atNs ≤ repliedAt)
    "control service occurred outside its receiver deadline"

private def operationOwner (owner : Events.Run) (key : Runner.OperationKey) : Bool :=
  key.database == owner.owner.database && key.run == owner.owner.runId

private def dispositionText : Input.Disposition → String
  | .submitted => "submitted"
  | .notSubmitted => "not_submitted"
  | .abandonedUncertain => "abandoned_uncertain"

private def rowText : Input.Row → String
  | .absent => "absent"
  | .ready => "ready"
  | .inProgress => "in_progress"
  | .uncertain => "uncertain"
  | .accepted => "accepted"
  | .settled _ => "settled"

private def bindsReceipt (owner : Events.Run) (admitted : Admission)
    (control : Runner.ReceiptControl) : Except String Unit := do
  let request := admitted.request
  let deadline := admitted.receiverDeadline / 1000000
  require (request.kind == "receipt" && operationOwner owner control.key) "control receipt owner mismatch"
  match control with
  | .query key _ expires =>
    require (expires == deadline) "receipt query differs from the receiver deadline"
    argument request "action" (.str "query")
    argument request "operation_key" (.str key.key)
  | .reconcile _ identity expected disposition evidence expires =>
    require (expires == deadline) "receipt reconciliation differs from the receiver deadline"
    argument request "action" (.str "reconcile")
    argument request "input_id" (number identity.inputId)
    argument request "expected_state" (.str (rowText expected))
    argument request "disposition" (.str (dispositionText disposition))
    argument request "evidence_ref" (.str evidence)
  | .retire _ identity _ expires =>
    require (expires == deadline) "receipt retirement differs from the receiver deadline"
    argument request "action" (.str "retire")
    argument request "input_id" (number identity.inputId)

private def submissionValue (status : String) (inputId : Option Nat) (stage : Events.Stage)
    (seq : Option Nat) (reason : Option String) (delivery : Option Events.Delivery) : Wire.Value :=
  .obj [("status", .str status), ("input_id", optional number inputId), ("stage", .str stage.text),
    ("output_seq", optional number seq), ("reason", optional .str reason),
    ("delivery", optional (fun found => .obj [("status", .str found.status.text),
      ("method", optional (·.text |> Wire.Value.str) found.method), ("reason", optional .str found.reason)]) delivery)]

private def receiptSubmission (receipt : Runner.Receipt) (stage : Events.Stage) (seq : Option Nat)
    (diagnostic : Option String := none) : Except String Wire.Value := do
  let some durable := receipt.eventReceipt | throw "control receipt has no durable row"
  let delivery ← Events.projectDelivery durable
  let (status, reason) := match durable.state with
    | .ready => match durable.deferred with
      | some (_, reason) => ("queued", some reason)
      | none => ("held", some "input requires live proven-zero revalidation")
    | .accepted | .settledSubmitted => ("accepted", none)
    | .inProgress | .uncertain => ("uncertain", durable.stopCause.map Events.StopCause.text)
    | .settledNotSubmitted | .settledAbandoned => ("rejected", some "input operation key is consumed")
  return submissionValue status (some durable.id) stage seq (diagnostic.or reason) (some delivery)

private def inputResult (kind key : String) (value : Wire.Value) : Wire.Value :=
  .obj [("kind", .str kind), (key, value)]

private def receiptValue (result : Runner.ReceiptControlResult) : Except String (Except String Wire.Value) := do
  let render := fun status id submission => inputResult "receipt" "receipt" <|
    .obj [("status", .str status), ("input_id", optional number id), ("submission", submission)]
  match result with
  | .rejected cause => return .error cause
  | .missing => return .ok (render "missing" none .null)
  | .present receipt stage seq =>
    return .ok (render "present" (some receipt.identity.inputId) (← receiptSubmission receipt stage seq))
  | .settled identity _ => return .ok (render "settled" (some identity.inputId) .null)
  | .retired identity => return .ok (render "retired" (some identity.inputId) .null)

private def sameRun (left right : Lifecycle.Ownership) : Bool :=
  left.database == right.database && left.runId == right.runId

private def matchesScenario (owner : Events.Run) (scenario : Runner.Scenario) : Bool :=
  scenario.backend.name == owner.backend && scenario.recipient == Int.ofNat owner.memberId &&
    scenario.role == .member

private def matchesNative (owner : Events.Run) (turnOwner : Lifecycle.Ownership) (turn : Runner.Turn) : Bool :=
  turn.nativeCapability.all (·.nativeVersion == owner.nativeVersion) &&
    turn.housekeeping.all (fun evidence => evidence.expected.owner == turnOwner &&
      evidence.expected.nativeVersion == owner.nativeVersion)

private def checkConflict (before after : Runner.State) (submission : Runner.Submission)
    (key : Runner.OperationKey) (row : Input.Row) (metadata : Runner.ReceiptMetadata)
    (effects : List Runner.Effect) : Except String Unit := do
  let some retained := before.input.entry key | throw "control conflict lacks the prior receipt"
  let digest ← Runner.payloadDigest key.run submission.kind submission.literal
  require ((retained.identity.kind != submission.kind || retained.identity.digest != digest) &&
    row == retained.current.row && row != .absent && metadata == {}) "control conflict differs from the bound receipt"
  require (before.input.receipts == after.input.receipts && before.input.fifo == after.input.fifo &&
    before.input.nextInputId == after.input.nextInputId && before.writes == after.writes &&
    !(effects.any fun
      | .request _ (.receipt _) | .request _ (.ptyWrite _) => true | _ => false))
    "control conflict changed receipt or PTY state"

private def runnerReply (owner : Events.Run) (admitted : Admission) (repliedAt : Nat)
    (scenario : Runner.Scenario) (registrations : List Runner.WriteBoundary.Registration)
    (prior turns : List Runner.Checked.Turn) : Except String (Except String Wire.Value) := do
  let request := admitted.request
  let initial ← Runner.create scenario
  let previousScenarios := scenario :: prior.filterMap (·.1.reopen)
  require (previousScenarios.all fun old => !sameRun old.owner owner.owner || matchesScenario owner old)
    "control service runner identity changed"
  for (turn, _) in prior do
    if let .verified previous := turn.owner then
      if sameRun previous owner.owner then
        require (matchesNative owner previous turn) "control service native version changed"
  let (start, _, _) ← Runner.Checked.run (Runner.Checked.start initial registrations) prior
  let state := start.planning.runner
  require (state.scenario.owner == owner.owner && matchesScenario owner state.scenario &&
    state.status == .running && (owner.status == .running || owner.status == .degraded))
    "control service runner identity changed"
  let first :: remaining := turns | throw "missing control service turn"
  for (turn, _) in turns do
    atServiceTime admitted repliedAt (1000000 * turn.now)
    require (turn.owner == .verified owner.owner && turn.reopen.isNone && !turn.shutdown)
      "control service changed the runner owner"
    require (matchesNative owner owner.owner turn) "control service native version changed"
  require (remaining.all fun (turn, _) => turn.receiptControl.isNone && turn.submissions.isEmpty)
    "control service contains another input request"
  if request.kind == "receipt" then
    let some control := first.1.receiptControl | throw "missing admitted receipt operation"
    require (first.1.submissions.isEmpty) "receipt control turn includes a submission"
    bindsReceipt owner admitted control
    let (_, effects, _) ← Runner.Checked.run start turns
    let [observed] := effects.filterMap (fun
      | .receiptControlResult key result => if key == control.key then some result else none
      | _ => none) | throw "missing unique receipt service result"
    return ← receiptValue observed
  let [submission] := first.1.submissions | throw "missing admitted submission"
  let inputKind := Runner.inputKind submission.kind
  require (request.kind == "submit_" ++ inputKind && first.1.receiptControl.isNone &&
    submission.expires == admitted.receiverDeadline / 1000000) "submission differs from the admitted request"
  argument request "input_kind" (.str inputKind)
  argument request "operation_key" (.str submission.operationKey)
  argument request "literal" (.str submission.literal)
  let key : Runner.OperationKey := ⟨owner.owner.database, owner.owner.runId, submission.operationKey⟩
  let (final, effects, _) ← Runner.Checked.run start turns
  let some (row, diagnostic, metadata) := (effects.filterMap fun
    | .inputResult actual row diagnostic metadata =>
      if actual == key then some (row, diagnostic, metadata) else none
    | _ => none).getLast? | throw "missing submission service result"
  if diagnostic == some "conflicting input operation key reuse" then
    checkConflict state final.planning.runner submission key row metadata effects
    return .error "conflicting input operation key reuse"
  if row == .absent then
    return .ok (inputResult "submission" "submission"
      (submissionValue "rejected" none .zeroBytes none diagnostic none))
  let some entry := final.planning.runner.input.entry key | throw "missing durable submission receipt"
  require (entry.current.row == row && entry.metadata == metadata) "submission result differs from the durable receipt"
  let projected ← receiptSubmission entry.receipt entry.observedStage entry.outputSequence diagnostic
  return .ok (inputResult "submission" "submission" projected)

private def actionTime : Permission.Action → Option Nat
  | .inspect _ _ now _ _ | .respond _ _ now _ | .service _ _ now => some now
  | .observe _ | .complete .. => none

private def permissionStatus : Permission.Status → String
  | .accepted => "accepted"
  | .held => "held"
  | .rejected => "rejected"
  | .uncertain => "uncertain"

private def permissionStage : Permission.Progress → String
  | .zeroBytes => "zero_bytes"
  | .partial => "partial"
  | .submitted => "submitted"
  | .unknown => "unknown"

private def answerFields : Permission.Key → Wire.Value × Wire.Value
  | .allow => (.str "allow", .null)
  | .deny => (.str "deny", .null)
  | .choice choice => (.null, .str choice)

private def permissionEffects (reply : Reply) (effects : List Permission.Effect)
    (result : Wire.Value → Permission.Effect → Except String Unit) : Except String Unit := do
  let [effect] := effects.filter (fun
    | .error _ | .inspection _ | .reply .. => true | _ => false)
    | throw "missing unique permission service result"
  match reply, effect with
  | .remoteError actual, .error expected => require (actual == expected) "permission error differs from service"
  | .result value, effect => result value effect
  | _, _ => throw "permission reply differs from service"

private def inspectionReply (owner : Events.Run) (association : Permission.Association)
    (live : Permission.Observation) (value : Wire.Value) (effect : Permission.Effect) : Except String Unit := do
  let .inspection answer := effect | throw "missing permission inspection result"
  let found ← field value "request"
  let decisions := answer.keys.filterMap fun key => match (answerFields key).1 with
    | .str decision => some (.str decision)
    | _ => none
  let choices := answer.keys.filterMap fun key => match (answerFields key).2 with
    | .str choice => some (.str choice)
    | _ => none
  let .arr observedChoices ← field found "supported_choices" | throw "invalid permission choices"
  for (key, expected) in [("message_id", number association.message),
      ("episode_seq", number association.episode), ("backend", .str owner.backend),
      ("native_version", optional .str owner.nativeVersion), ("output_seq", number live.outputSeq),
      ("request_token", optional .str answer.token), ("answer_rule_id", optional .str answer.rule),
      ("capability_reason", optional .str answer.reason), ("supported_decisions", .arr decisions)] do
    equalValue (← field found key) expected
  equalValue (.arr (← observedChoices.mapM (fun choice => field choice "choice_id"))) (.arr choices)
  let evidence ← Events.decodeEvidence owner.backend (← field found "evidence")
  let liveRule := match live.screen with
    | .request request => some request.rule
    | .continuation continuation => some continuation.rule
    | _ => none
  require (liveRule.all (· == evidence.ruleId) && evidence.screenSeq.toNat ≤ live.outputSeq)
    "control permission evidence differs from the service observation"
  if let .request request := live.screen then
    equalValue (← field found "classification")
      (.str (if request.kind == .question then "question" else "permission_request"))
    for choice in observedChoices do
      let .str id ← field choice "choice_id" | throw "invalid permission choice identity"
      let .str scope ← field choice "scope" | throw "invalid permission choice scope"
      require (request.plans.any fun plan => plan.key == .choice id &&
        scope == (if plan.persistent then "persistent" else "single_request"))
        "control permission choice scope differs from the service plan"

private def responseReply (value : Wire.Value) (effect : Permission.Effect) : Except String Unit := do
  let .reply status stage seq reason := effect | throw "missing permission response result"
  let found ← field value "response"
  for (key, expected) in [("status", .str (permissionStatus status)), ("stage", .str (permissionStage stage)),
      ("output_seq", optional number seq), ("reason", optional .str reason)] do
    equalValue (← field found key) expected

private def permissionReply (owner : Events.Run) (admitted : Admission) (repliedAt : Nat)
    (association : Permission.Association) (prior turns : List Permission.Action)
    (reply : Reply) : Except String Unit := do
  let request := admitted.request
  let expectedOwner : Permission.Owner := ⟨request.identity.database, owner.owner.runId,
    owner.owner.nonce, owner.owner.epoch, owner.backend⟩
  require (association.owner == expectedOwner && association.member == owner.memberId &&
      association.fleet == owner.fleetId && association.director == owner.directorId)
    "permission service owner mismatch"
  argument request "interaction_id" (number association.interaction)
  argument request "event_id" (number association.event)
  argument request "director_member_id" (number association.director)
  let mut last := 0
  for action in prior do
    if let some now := actionTime action then
      require (last ≤ now && 1000000 * now ≤ admitted.serviceAfter) "permission history clock mismatch"
      last := now
  for action in turns do
    if let some now := actionTime action then
      require (last ≤ now) "permission service clock moved backwards"
      atServiceTime admitted repliedAt (1000000 * now)
      last := now
  let start := (Permission.replay (Permission.initial association) prior).1
  let deadline := admitted.receiverDeadline / 1000000
  match turns with
  | [.inspect live _ _ expires _] =>
    require (request.kind == "permission_inspect" && expires == deadline)
      "permission inspection differs from the admitted request"
    permissionEffects reply (Permission.replay start turns).2.flatten (inspectionReply owner association live)
  | .respond response _ _ expires :: remaining =>
    require (request.kind == "permission_respond" && expires == deadline && response.owner == expectedOwner &&
      response.interaction == association.interaction && response.event == association.event &&
      response.director == association.director && remaining.all (fun
        | .observe _ | .service .. | .complete .. => true | _ => false))
      "permission response differs from the admitted request"
    argument request "request_token" (.str response.token)
    let (decision, choice) := answerFields response.key
    if let .str _ := decision then argument request "decision" decision
    else argument request "choice" choice
    permissionEffects reply (Permission.replay start turns).2.flatten responseReply
  | _ => throw "missing admitted permission operation"

private def processValue (identity : Lifecycle.ProcessIdentity) : Wire.Value :=
  .obj [("pid", number identity.pid), ("start_identity", .str identity.started)]

private def healthReply (owner : Events.Run) (admitted : Admission) (repliedAt : Nat)
    (host : Health) (reply : Reply) : Except String Unit := do
  require (admitted.request.kind == "health" && host.runner == owner.owner.process)
    "control health owner mismatch"
  atServiceTime admitted repliedAt host.atNs
  let .result value := reply | throw "control health requires a health result"
  equalValue (← field value "runner") (processValue host.runner)
  equalValue (← field value "child") (optional processValue host.child)
  equalValue (← field value "output_seq") (number host.outputSeq)
  equalValue (← field value "observation") host.observation
  equalValue (← field value "message_delivery") host.delivery

private def shutdownReply (owner : Events.Run) (admitted : Admission) (repliedAt : Nat)
    (host : Shutdown) (reply : Reply) : Except String ShutdownOutcome := do
  require (admitted.request.kind == "shutdown" && host.owner == owner.owner)
    "control shutdown owner mismatch"
  atServiceTime admitted repliedAt host.atNs
  let value ← match reply with
    | .result value => pure value
    | .remoteError cause => throw cause
  let observed ← decodeShutdownOutcome value
  require (observed == host.outcome) "control shutdown result differs from lifecycle evidence"
  require (host.child.all (fun child => child.pid > 0 && !child.started.trimAscii.isEmpty))
    "control shutdown lacks a valid child generation"
  require (host.child.isSome || observed.nativeExit.isNone) "control shutdown exit has no pinned child"
  let complete := observed.cleanupState == .complete
  if complete then
    require (host.child.isSome || owner.status == .starting || owner.status == .prepared)
      "control shutdown lacks a pinned started child"
    require (host.child.isNone || observed.nativeExit.isSome) "control shutdown requires actual native status"
    host.cleanupCommit.mapError ("cleanup evidence pending: " ++ ·)
  if observed.nativeExit.isSome then
    let _ ← Lifecycle.runnerExitStatus observed.nativeExit complete
    pure ()
  return observed

private def ownerIdentity (owner : Events.Run) : Except String Identity := do
  let database ← Lifecycle.databaseIdentityPreimage owner.owner.database
  return ⟨database, owner.fleetId, owner.memberId, owner.directorId, owner.owner.runId,
    owner.owner.epoch, owner.owner.nonce⟩

@[spec_entry] def run (owner : Events.Run) (service : Service) (exchange : Exchange) : Except String Result := do
  require (owner.owner.kind == .runner && !owner.status.terminal) "control endpoint has no live runner owner"
  verifySocket exchange
  let wire := exchange.conversation
  let admitted ← admitConversation (← ownerIdentity owner) wire
  let reply ← decodeReply admitted.request wire.reply
  match service with
  | .runner scenario registrations prior turns =>
    matchResult reply (← runnerReply owner admitted wire.repliedAt scenario registrations prior turns)
  | .permission association prior turns => permissionReply owner admitted wire.repliedAt association prior turns reply
  | .health host => healthReply owner admitted wire.repliedAt host reply
  | .shutdown host =>
    let _ ← shutdownReply owner admitted wire.repliedAt host reply
    pure ()
  return ⟨admitted.receiverDeadline, reply⟩

@[spec_entry] def checkShutdown (owner : Events.Run) (host : Shutdown) (exchange : Exchange) :
    Except String ShutdownOutcome := do
  let result ← run owner (.shutdown host) exchange
  let .result value := result.reply | throw "control shutdown requires a shutdown result"
  decodeShutdownOutcome value

attribute [spec_entry] Exchange Health Shutdown Service Result

end ControlExchange
