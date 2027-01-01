import Spec.Cli.Core
import Spec.Cli.Presentation
import Spec.ControlFrame
import Spec.Events
import Spec.Multiplexer
import Spec.Permission.Detection
import Spec.Runner.InputService

namespace Cli.Control

open Wire (Value)

private def number (n : Int) : Value := .num ⟨n, 0⟩
private def count (n : Nat) : Value := number n
private def nullable (f : α → Value) (o : Option α) : Value := o.elim .null f
private def display (o : Option String) : String := o.getD "-"

inductive Status where
  | accepted | queued | held | rejected | uncertain
  deriving DecidableEq, Repr

def Status.text : Status → String
  | .accepted => "accepted"
  | .queued => "queued"
  | .held => "held"
  | .rejected => "rejected"
  | .uncertain => "uncertain"

structure Submission where
  status : Status
  stage : Events.Stage
  reason : Option String
  inputId : Option Nat
  delivery : Option Events.Delivery
  deriving Repr

structure DispatchEvidence where
  runId : Nat
  selectedDatabase : Lifecycle.DatabaseIdentity
  interactionId : Option Nat
  observedLiteral : String
  randomKey : Except String String
  response : Except String Submission
  committed : Option Events.InputRow := none
  signalMask : Multiplexer.Lock.SignalMask := ⟨0, []⟩
  deferSignals : Except String Unit := .ok ()
  deferredSignals : List Multiplexer.Lock.Signal := []

private inductive WriteOutcome where
  | notStarted (cause : String)
  | startedFailure (cause : String)
  | acknowledged
  deriving Repr

structure PressEvidence where
  mux : Except String Multiplexer.Server
  canonicalDatabase : Except String String
  now : Nat
  deadline : Nat
  dispatchAt : Nat
  attempts : List (Nat × Multiplexer.Lock.Attempt)
  signalMask : Multiplexer.Lock.SignalMask
  deferSignals : Except String Unit
  deferredSignals : List Multiplexer.Lock.Signal
  afterLock : Except String (Nat × Broker.MemberRecord)
  target : List Multiplexer.HostObservation
  revalidated : Except String Broker.MemberRecord
  descriptorIdentity : Except String Multiplexer.Lock.FileIdentity
  namedIdentity : Except String Multiplexer.Lock.FileIdentity
  release : Except String Unit
  writing : List Multiplexer.HostObservation

structure CaptureEvidence where
  mux : Except String Multiplexer.Server
  captured : Except String String

structure RuntimeSummary where
  mode : String
  lastHealth : Option String
  currentInteraction : Option Nat
  unresolved : List Nat
  runner : Option Lifecycle.ProcessIdentity
  child : Option Lifecycle.ProcessIdentity

structure EventRead where
  state : Events.State
  context : Events.Context
  summary : RuntimeSummary

abbrev InputRow := Events.InputRow

structure ReconciliationSnapshot where
  atMs : Nat
  database : Lifecycle.DatabaseIdentity
  run : Events.Run
  placement : Storage.Placement
  row : InputRow
  descriptor : Nat
  descriptorIdentity : Multiplexer.Lock.FileIdentity
  namedIdentity : Multiplexer.Lock.FileIdentity
  ownerLock : Lifecycle.FileIdentity

structure ReconciliationEvidence where
  now : Nat
  deadline : Nat
  paneLocks : List (Nat × Multiplexer.Lock.Attempt)
  afterLock : Except String ReconciliationSnapshot
  ownerSync : Except String (Nat × Lifecycle.Ownership)
  beforeQuery : Except String ReconciliationSnapshot
  query : Except String (Nat × Nat)
  afterQuery : Except String ReconciliationSnapshot
  beforeSettlement : Except String ReconciliationSnapshot
  activeWriter : Bool
  attemptLeasedOrAvailable : Bool
  commit : Except String Unit
  settledReply : Except String (Nat × Nat)
  afterCommit : Except String ReconciliationSnapshot
  retire : Except String (Nat × Nat)
  afterRetire : Except String ReconciliationSnapshot
  submittedResult : Option (Except String (ReconciliationSnapshot × Events.Context × Events.Transition)) := none

structure PermissionSnapshot where
  atMs : Nat
  event : EventRead
  placement : Storage.Placement
  descriptor : Nat
  descriptorIdentity : Multiplexer.Lock.FileIdentity
  namedIdentity : Multiplexer.Lock.FileIdentity

structure PermissionLockEvidence where
  paneLocks : List (Nat × Multiplexer.Lock.Attempt)
  acquiredIdentity : Multiplexer.Lock.FileIdentity
  afterLock : Except String PermissionSnapshot
  ownerSync : Except String (Nat × Lifecycle.Ownership)
  beforeExchange : Except String PermissionSnapshot
  afterExchange : Except String PermissionSnapshot

structure PermissionEvidence where
  interactionId : Nat
  event : EventRead
  frame : Permission.Detection.Frame
  history : List Permission.Detection.Action
  drain : Permission.Drain
  now : Nat
  deadline : Nat
  lock : PermissionLockEvidence
  randomToken : Option String
  stages : List Permission.Detection.Action
  metadata : Events.Evidence

structure MemberRunEvidence where
  descriptorOwner : Lifecycle.Ownership
  selectedDatabase : Lifecycle.DatabaseIdentity
  descriptorPath : String
  actualBytes : Nat
  byteLimit : Nat
  descriptorIsPrivateRegular : Bool
  pinnedDirectoryAndLock : Bool
  creatorProcess : Lifecycle.ProcessEvidence
  originalLockAcquired : Bool
  runnerProcess : Lifecycle.ProcessIdentity
  platform : Lifecycle.HostPlatform
  childArgv : List String
  childCwd : String
  childEnvironment : List (String × String)
  startTick : Nat
  startup : Lifecycle.StartupBinding
  handshake : List (Nat × Lifecycle.StartupEvidence)
  nativeExit : Option Lifecycle.NativeExit
  cleanupComplete : Bool

structure Evidence where
  dispatch : List (Int × DispatchEvidence) := []
  press : List (Int × PressEvidence) := []
  capture : List (Int × CaptureEvidence) := []
  events : List EventRead := []
  reconcile : List (Nat × ReconciliationEvidence) := []
  permission : List PermissionEvidence := []
  runner : Option MemberRunEvidence := none

private def member (rows : Storage.Rows) (id : Int) : Execution Broker.MemberRecord := do
  let some row := rows.members.find? (fun row => row.id == id && row.status == "active")
    | throw (Failure.app s!"Member {id} not found")
  let some resolved ← brokerResult (Broker.getMember rows id row.fleet)
    | throw (Failure.app s!"Member {id} not found")
  return resolved

private def pane (m : Broker.MemberRecord) (action : String) : Execution Storage.Pane :=
  match m.placement.pane with
  | some pane => pure pane
  | none => throw (Failure.app s!"member {m.member.id} has no pane yet (pending placement) — nothing to {action}.")

private def lookup (entries : List (Int × α)) (id : Int) (operation : String) : Execution α :=
  match entries.find? (fun item => item.1 == id) with
  | some (_, observed) => pure observed
  | none => throw (Failure.missingEvidence s!"{operation} for member {id}")

def deliveryValue (d : Events.Delivery) : Value :=
  .obj [("status", .str d.status.text), ("method", nullable (fun method => .str method.text) d.method),
    ("reason", nullable .str d.reason)]

def inputDigest (runId : Nat) (kind literal : String) : Except String String := do
  let preimage ← Wire.canonical (.obj [("run_id", count runId), ("kind", .str kind), ("literal", .str literal)])
  Digest.sha256 preimage.toUTF8

private def replaceInput (runId : Nat) (row : InputRow) : Execution Unit :=
  modify fun state => {state with runtime := state.runtime.map fun run =>
    if run.run.owner.runId != runId then run else
      let inputs := if run.inputs.any (fun old => old.receipt.id == row.receipt.id) then
          run.inputs.map (fun old => if old.receipt.id == row.receipt.id then row else old)
        else run.inputs ++ [row]
      {run with inputs}}

private def contextLine (runId interaction inputId : Option Nat) (key : Option String := none) : String :=
  Context.line ⟨runId.map Int.ofNat, interaction.map Int.ofNat, inputId.map Int.ofNat, key⟩

def deliveryRefusal (label : String) (id : Int) (submission : Submission) :
    Except String String := do
  if submission.status == .rejected && submission.stage == .zeroBytes then
    let some cause := submission.reason | throw "zero-byte rejection requires a cause"
    return s!"{label} was not dispatched to member {id}: {cause}"
  let reason := submission.reason.elim "" (": " ++ ·)
  let method := (submission.delivery.bind Events.Delivery.method).elim ""
    (fun name => s!" (method={name.text})")
  return s!"{label} delivery to member {id} is {submission.status.text}{reason}{method}"

private def deliveryLines (d : Events.Delivery) (input : Option Nat) (database : Option String) : String :=
  let lines := s!"\nDelivery: status={d.status.text} method={display (d.method.map Events.DeliveryMethod.text)} reason={display d.reason}"
  let inputLine := input.elim "" (fun id => s!"\nInput: {id}")
  let follow := if d.status == .queued then input.elim "" (fun id =>
    let option := Formatting.databaseOption database
    s!"\nThe member's runner will retry it after the blocking work ends; run cafleet input show {id} --json{option} for its result.") else ""
  lines ++ inputLine ++ follow

private def uncertainStageMatches (stage : Events.Stage) (cause : Option Events.StopCause) : Bool :=
  if stage == .unknown then true else
    match cause with
    | some .submitUnconfirmed => stage == .submitted
    | some .literalMismatch | some .composerClipped | some .composerUnreadable => stage == .partialWrite
    | _ => stage == .partialWrite || stage == .submitted

private def submissionMatchesReceipt (reply : Submission) (receipt : Events.Receipt) : Bool :=
  match reply.status with
  | .accepted =>
    reply.stage == .submitted && reply.reason.isNone &&
      (receipt.state == .accepted || receipt.state == .settledSubmitted)
  | .queued =>
    reply.stage == .zeroBytes && receipt.deferred.any (fun (_, reason) =>
      reply.reason == some reason && reply.delivery == some ⟨.queued, none, some reason⟩)
  | .uncertain =>
    ((receipt.state == .uncertain && receipt.stopCause.isSome) || receipt.state == .inProgress) &&
      reply.reason == receipt.stopCause.map Events.StopCause.text &&
      uncertainStageMatches reply.stage receipt.stopCause
  | .held | .rejected =>
    reply.stage == .zeroBytes &&
      ([.ready, .settledNotSubmitted, .settledAbandoned] : List Events.ReceiptState).contains receipt.state

private def validateSubmissionReply (reply : Submission) (durable : Option InputRow) :
    Except String Unit := do
  ControlFrame.validateSubmissionCause reply.status.text reply.reason
  unless (reply.status == .queued) == reply.delivery.any (·.status == .queued) do
    throw "queued submission and queued delivery must agree"
  match reply.inputId, durable with
  | some inputId, some row =>
    unless inputId == row.receipt.id do throw "submission reply input identity mismatch"
    let delivery ← Events.projectDelivery row.receipt
    unless submissionMatchesReceipt reply row.receipt &&
        (reply.status == .queued || reply.delivery == some delivery) do
      throw "submission reply contradicts durable state"
  | none, none =>
    let rowless := match reply.status, reply.delivery with
      | .rejected, none => reply.reason.any (fun reason => !reason.trimAscii.isEmpty)
      | .held, some delivery =>
        delivery.status == .held && delivery.method.isNone && delivery.reason == reply.reason
      | _, _ => false
    unless reply.stage == .zeroBytes && rowless do
      throw "submission outcome requires a durable input identity"
  | _, _ => throw "submission reply has no matching durable input"

private def historicalSubmission (receipt : Events.Receipt) : Except String (Option Submission) := do
  let outcome : Option (Status × Events.Stage × Option String) := match receipt.state with
    | .ready => receipt.deferred.map (fun (_, reason) => (.queued, .zeroBytes, some reason))
    | .inProgress | .uncertain =>
      some (.uncertain, .unknown, receipt.stopCause.map Events.StopCause.text)
    | .accepted | .settledSubmitted => some (.accepted, .submitted, none)
    | .settledNotSubmitted | .settledAbandoned =>
      some (.rejected, .zeroBytes, some "input operation key is consumed")
  let some (status, stage, reason) := outcome | return none
  let delivery ← Events.projectDelivery receipt
  return some ⟨status, stage, reason, some receipt.id, some delivery⟩

private def selectDispatchRun (rows : Storage.Rows) (runtime : List Events.State)
    (member : Broker.MemberRecord) (observed : DispatchEvidence) (key : String) : Execution Events.State := do
  let context := contextLine (some observed.runId) none none (some key)
  let changed := Failure.app "submission run identity changed" context
  let memberRuns := runtime.filter (fun state => state.run.memberId == member.member.id.toNat)
  let [selected] := memberRuns.filter (fun state => state.run.owner.runId == observed.runId)
    | throw changed
  if observed.runId == 0 || memberRuns.any (fun state => state.run.owner.runId > observed.runId) then
    throw changed
  let some intent := rows.runs.reverse.find? (·.member == member.member.id) | throw changed
  if selected.run.owner.nonce != intent.generation then throw changed
  let databaseMismatch := Failure.app
    (Events.invalid "member_runs.database_identity_json" "selected database identity mismatch") context
  if selected.run.owner.database != observed.selectedDatabase then throw databaseMismatch
  if let .text "registered" :: fields := intent.payload then
    let .text path :: _ := fields | throw (Failure.missingEvidence "registered member run database")
    if path != observed.selectedDatabase.canonicalPath then throw databaseMismatch
  let some fleet := rows.fleets.find? (·.id == member.member.fleet) | throw changed
  unless Int.ofNat selected.run.fleetId == fleet.id && fleet.director == some (Int.ofNat selected.run.directorId) do
    throw (Failure.app (Events.invalid "member_runs.ownership" "member/fleet/Director mismatch") context)
  return selected

def dispatchMember (host : CommonHost) (evidence : Evidence) (inv : Invocation) (exec : Bool) :
    Execution Nat := do
  let id ← inv.requiredInteger "<MEMBER_ID>"
  let literal ← inv.requiredText (if exec then "<COMMAND>" else "<TEXT>")
  if !validInputLine literal then throw (Failure.usage (if exec then
    "command must be one non-empty line without control characters."
    else "text must be one non-empty line without control characters."))
  let rows := (← get).storage
  let m ← member rows id
  let action := if exec then "exec" else "prompt"
  let label := if exec then "native command" else "prompt"
  if m.kind == .director then throw (Failure.app (if exec then
    "cannot exec in the Director's own pane" else "cannot prompt the Director's own pane"))
  let target ← pane m action
  let observed ← lookup evidence.dispatch id action
  let random ← appResult (observed.randomKey.mapError ("cannot generate input operation key: " ++ ·))
  let key := s!"{action}:{observed.runId}:{random}"
  let run ← selectDispatchRun rows (← get).runtime m observed key
  let previous := run.inputs.find? (fun row => row.operationKey == key)
  let history ← match previous with
    | none => pure none
    | some row => do
      if row.receipt.runId != observed.runId || row.receipt.id == 0 then
        throw (Failure.missingEvidence "retained receipt identity")
      let digest ← appResult (inputDigest observed.runId action literal)
      if row.kind != action || row.payloadDigest != digest then
        throw (Failure.app "conflicting input operation key reuse"
          (contextLine (some observed.runId) none (some row.receipt.id) (some key)))
      if observed.committed.any (· != row) then
        throw (Failure.missingEvidence "stable retained receipt")
      appResult (historicalSubmission row.receipt)
  let reply ← match history with
    | some reply => pure reply
    | none => do
      if run.run.status != .running || run.run.owner.kind != .runner || run.run.owner.epoch == 0 then
        throw (Failure.app "submission run identity changed"
          (contextLine (some observed.runId) none (previous.map (·.receipt.id)) (some key)))
      if observed.observedLiteral != literal then
        throw (Failure.missingEvidence "the exact wrapped input literal")
      if observed.deferredSignals.contains .kill then
        throw (Failure.missingEvidence "resumed wrapped input execution after SIGKILL")
      let (reply, _) ← Cli.withTerminationSpan observed.signalMask observed.deferSignals observed.deferredSignals do
        request "runner submit input" [toString observed.runId, key, action, literal]
        if let (none, some committed) := (previous, observed.committed) then
          let digest ← appResult (inputDigest observed.runId action literal)
          if committed.receipt.runId != observed.runId || committed.receipt.id == 0 ||
              committed.operationKey != key || committed.kind != action || committed.payloadDigest != digest then
            throw (Failure.missingEvidence "durable receipt identity and digest")
          if run.inputs.any (fun row => row.receipt.id == committed.receipt.id) then
            throw (Failure.missingEvidence "unique durable receipt identity")
          let _ ← appResult (Events.projectDelivery committed.receipt)
          replaceInput observed.runId committed
          record (.commit "runner input receipt")
        liftExcept (observed.response.mapError fun cause => Failure.app cause
          (contextLine (some observed.runId) observed.interactionId (previous.map (·.receipt.id)) (some key)))
      pure reply
  let durable := previous.or observed.committed
  liftExcept ((validateSubmissionReply reply durable).mapError fun cause => Failure.app cause
    (contextLine (some observed.runId) observed.interactionId (durable.map (·.receipt.id)) (some key)))
  if reply.status != .accepted && reply.status != .queued then
    let detail ← appResult (deliveryRefusal label id reply)
    throw (Failure.app detail (contextLine (some observed.runId) observed.interactionId
      reply.inputId (some key)))
  let some delivery := reply.delivery | throw (Failure.missingEvidence "runner delivery projection")
  let submitted := reply.status == .accepted
  if inv.flag "--json" then
    let body := [("member_id", number id), ("pane_id", .str target.paneId)] ++
      (if exec then [("coding_agent", .str m.placement.agent), ("command", .str literal),
        ("dispatched", .bool submitted)] else [("text", .str literal)]) ++
      [("input_id", nullable count reply.inputId), ("delivery", deliveryValue delivery)]
    emit host (.json (.obj body))
  else
    let line := match exec, submitted with
      | true, true => s!"Dispatched native command to member {id} ({target.paneId}). Inspect the pane for its result."
      | true, false => s!"Queued native command for member {id} ({target.paneId})."
      | false, true => s!"Sent prompt to member {m.member.name} ({target.paneId})."
      | false, false => s!"Queued prompt for member {id} ({target.paneId})."
    emit host (.text (line ++ deliveryLines delivery reply.inputId inv.databaseUrl))
  return 0

private def canonicalKey : Multiplexer.Key → String
  | .literal c => String.singleton c
  | .named "BSpace" _ => "Backspace"
  | .named name _ => name
  | .fn n => s!"F{n}"
  | .ctrl c => s!"Ctrl+{c}"
  | .shiftTab => "Shift+Tab"

def pressDiagnostic (id : Int) (started : Bool) : String :=
  if started then
    s!"key delivery to member {id} is uncertain; any prefix may have been handled. Inspect the pane before an explicit retry.\n"
  else s!"keys were not dispatched to member {id}.\n"

private def acquirePress (scope : Multiplexer.Lock.Scope) (path : Multiplexer.Lock.Path)
    (id : Int) (due bound : Nat) : List (Nat × Multiplexer.Lock.Attempt) → Execution Nat
  | [] => throw (Failure.missingEvidence "pane input lock attempt")
  | (now, attempt) :: rest => do
    if now != due || now >= bound then
      throw (Failure.app s!"member {id}'s pane input remained busy")
    request "acquire pane input lock" [path.filename, "0600", "exclusive", "nonblocking"]
    let result ← appResult ((Multiplexer.Lock.checkAttempt scope path attempt).mapError
      (Multiplexer.Lock.memberError id))
    if let some descriptor := result then
      if !rest.isEmpty then throw (Failure.missingEvidence "pane lock observations after acquisition")
      return descriptor
    match Multiplexer.Lock.onBusy .explicitKey now bound with
    | .retryAt retry =>
      if retry >= bound then throw (Failure.app s!"member {id}'s pane input remained busy")
      request "wait for pane input lock" [toString retry]
      acquirePress scope path id retry bound rest
    | _ => throw (Failure.app s!"member {id}'s pane input remained busy")

private def pressCommand (operation : String) (now : Nat)
    (observations : List Multiplexer.HostObservation) (action : Multiplexer.Operation Unit) :
    Execution (Except Multiplexer.Error Unit × Nat) := do
  let (result, trace) ← liftExcept
    ((Multiplexer.runOperation now observations action).mapError Failure.missingEvidence)
  for call in trace.requests do request operation call.argv
  for diagnostic in trace.diagnostics do emitStderr (diagnostic ++ "\n").toUTF8
  return (result, trace.now)

private def verifyFleetServer (db : Storage.Rows) (fleet : Storage.Fleet)
    (server : Multiplexer.Server) : Execution Unit := do
  let director ← brokerResult (Broker.directorPlacement db fleet)
  let kind ← appResult (Multiplexer.recorded director.backend)
  unless server == ⟨kind, director.server⟩ do
    throw (Failure.missingEvidence "multiplexer for the registered Director server")

private def pressMemberAt (host : CommonHost) (evidence : Evidence) (inv : Invocation)
    (id : Int) (keys : List Multiplexer.Key) : Execution Nat := do
  let (pressedPane, writing) : Storage.Pane × WriteOutcome ← try
    let db := (← get).storage
    let m ← member db id
    let observed ← lookup evidence.press id "press"
    if observed.deadline > observed.now + 5000 then
      throw (Failure.missingEvidence "original press deadline")
    if observed.now >= observed.deadline then
      throw (Failure.app "operation exceeded its deadline")
    request "resolve fleet multiplexer" [toString m.member.fleet]
    let server ← appResult observed.mux
    let fleet ← brokerResult (Broker.requireLiveFleet db m.member.fleet)
    verifyFleetServer db fleet server
    if m.kind == .director then throw (Failure.app "cannot press keys in the Director's own pane")
    let target ← pane m "press"
    if observed.deferredSignals.contains .kill then
      throw (Failure.missingEvidence "resumed press execution after SIGKILL")
    let (writing, _) ← Cli.withTerminationSpan observed.signalMask observed.deferSignals observed.deferredSignals do
      let scope := Multiplexer.Lock.Scope.pane m.placement.backend m.placement.session target.paneId
      let path ← appResult (Multiplexer.Lock.path scope observed.canonicalDatabase)
      let bound := Multiplexer.Lock.waitBound .explicitKey observed.now observed.deadline
      let descriptor ← acquirePress scope path id observed.now bound observed.attempts
      let writing : Except Failure WriteOutcome ← try
        let some (acquiredAt, _) := observed.attempts.getLast? |
          throw (Failure.missingEvidence "pane input lock acquisition time")
        request "revalidate press member after pane lock" [toString id]
        let (checkedAt, locked) ← appResult observed.afterLock
        if checkedAt < acquiredAt then
          throw (Failure.missingEvidence "press placement reread precedes pane lock acquisition")
        if checkedAt >= observed.deadline then
          throw (Failure.app "operation exceeded its deadline")
        let lockedStatus ← storageResult (Storage.memberStatus locked.member.status)
        unless locked.member.id == id && locked.member.fleet == m.member.fleet &&
            lockedStatus == .active && locked.placement == m.placement do
          throw (Failure.app s!"member {id} placement changed while acquiring pane input")
        let expected : Multiplexer.Context := ⟨m.placement.session, target.windowId, target.paneId⟩
        let quoteExtra := fun character =>
          (Formatting.quoteText (String.singleton character)).startsWith "\"\\u{"
        let (verified, verifiedAt) ← pressCommand "verify key target" checkedAt observed.target
          (Multiplexer.verifyPressTarget server expected observed.deadline quoteExtra)
        appResult (verified.mapError (·.render))
        request "revalidate active press member" [toString id]
        let current ← appResult observed.revalidated
        let currentStatus ← storageResult (Storage.memberStatus current.member.status)
        if current.member.id != id || current.member.fleet != m.member.fleet || current.kind != m.kind ||
            currentStatus != .active || current.placement != m.placement then
          throw (Failure.app s!"member {id} placement changed before key dispatch")
        appResult (Multiplexer.Lock.checkBinding path path observed.descriptorIdentity observed.namedIdentity)
        if observed.dispatchAt < verifiedAt then
          throw (Failure.missingEvidence "press dispatch time precedes target verification")
        if observed.dispatchAt >= observed.deadline then
          throw (Failure.app "operation exceeded its deadline")
        let (written, _) ← pressCommand "send pane keys" observed.dispatchAt observed.writing
          (Multiplexer.writePressKeys server target.paneId observed.deadline keys)
        pure (.ok (match written with
          | .ok () => .acknowledged
          | .error cause => if cause.started then .startedFailure cause.render
              else .notStarted cause.render))
      catch failure =>
        if Cli.terminated failure then throw failure
        pure (.error failure)
      request "release pane input lock" [path.filename, toString descriptor]
      let release := observed.release.mapError (Multiplexer.Lock.releaseFailure path)
      match writing, release with
      | .error failure, .error cleanup =>
        throw {failure with diagnostics := failure.diagnostics ++ cleanup ++ "\n"}
      | .error failure, .ok () => throw failure
      | .ok outcome, .ok () => pure outcome
      | .ok (.notStarted cause), .error cleanup => pure (.notStarted (cause ++ "\n" ++ cleanup))
      | .ok (.startedFailure cause), .error cleanup => pure (.startedFailure (cause ++ "\n" ++ cleanup))
      | .ok .acknowledged, .error cleanup => pure (.startedFailure cleanup)
    pure (target, writing)
  catch failure =>
    if Cli.terminated failure then throw failure
    throw {failure with diagnostics := failure.diagnostics ++ pressDiagnostic id false}
  match writing with
  | .notStarted cause => throw (Failure.app cause (pressDiagnostic id false))
  | .startedFailure cause => throw (Failure.app cause (pressDiagnostic id true))
  | .acknowledged => pure ()
  if inv.flag "--json" then
    emit host (.json (.obj [("member_id", number id), ("pane_id", .str pressedPane.paneId),
      ("keys", .arr (keys.map (fun key => .str (canonicalKey key)))), ("status", .str "acknowledged")]))
  else
    emit host (.text s!"Acknowledged keys for member {id} ({pressedPane.paneId}).")
  return 0

def pressMemberPrepared (host : CommonHost) (evidence : Evidence) (inv : Invocation)
    (keys : List Multiplexer.Key) : Execution Nat := do
  pressMemberAt host evidence inv (← inv.requiredInteger "<MEMBER_ID>") keys

def pressMember (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  let id ← inv.requiredInteger "<MEMBER_ID>"
  let keys ← liftExcept ((Multiplexer.parseKeys (inv.texts "<KEY>")).mapError Failure.usage)
  pressMemberAt host evidence inv id keys

def captureMember (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  let id ← inv.requiredInteger "<MEMBER_ID>"
  let db := (← get).storage
  let m ← member db id
  let target ← pane m "capture"
  let observed ← lookup evidence.capture id "capture"
  request "resolve fleet multiplexer" [toString m.member.fleet]
  let server ← appResult observed.mux
  let fleet ← brokerResult (Broker.requireFleet db m.member.fleet)
  verifyFleetServer db fleet server
  let lines := (inv.integer "--lines").getD 20
  let argv ← appResult ((Multiplexer.captureArgs server target.paneId lines).mapError ("capture failed: " ++ ·))
  request "capture pane" argv
  let raw ← appResult (observed.captured.mapError ("capture failed: " ++ ·))
  let window := Multiplexer.captureWindow raw lines.toNat
  let content := if inv.flag "--ansi" then window else Formatting.stripAnsi window
  if inv.flag "--json" then
    let digest ← appResult (Digest.sha256 content.toUTF8)
    emit host (.json (.obj [("member_id", number id), ("pane_id", .str target.paneId),
      ("lines", number lines), ("content", .str content), ("captured_at", .str host.wallTime.stamp),
      ("content_sha256", .str digest)]))
  else emit host (.capture content)
  return 0

def inputStatus (state : Events.ReceiptState) : String × Option String :=
  match state with
  | .ready => ("ready", none)
  | .inProgress => ("in_progress", none)
  | .accepted => ("accepted", none)
  | .uncertain => ("uncertain", none)
  | .settledSubmitted => ("settled", some "submitted")
  | .settledNotSubmitted => ("settled", some "not_submitted")
  | .settledAbandoned => ("settled", some "abandoned_uncertain")

private def settlementRow : Events.ReceiptState → Input.Row
  | .ready => .ready
  | .inProgress => .inProgress
  | .accepted => .accepted
  | .uncertain => .uncertain
  | .settledSubmitted => .settled .submitted
  | .settledNotSubmitted => .settled .notSubmitted
  | .settledAbandoned => .settled .abandonedUncertain

private def settledState : Input.Disposition → Events.ReceiptState
  | .submitted => .settledSubmitted
  | .notSubmitted => .settledNotSubmitted
  | .abandonedUncertain => .settledAbandoned

def inputPresentation (row : InputRow) (json : Bool) : Except String Formatting.Result := do
  let r := row.receipt
  let d ← Events.projectDelivery r
  let (state, disposition) := inputStatus r.state
  if !json then
    return .text s!"Input: {r.id} run={r.runId} kind={row.kind} state={state} disposition={display disposition}"
  return .json (.obj [("input", .obj [("input_id", count r.id), ("run_id", count r.runId),
    ("operation_key", .str row.operationKey), ("kind", .str row.kind), ("payload_digest", .str row.payloadDigest),
    ("state", .str state), ("created_at", .str row.createdAt), ("updated_at", .str row.updatedAt),
    ("disposition", nullable .str disposition), ("evidence_ref", nullable .str row.evidenceRef),
    ("delivery", deliveryValue d), ("deferred_at", nullable .str (r.deferred.map Prod.fst)),
    ("defer_reason", nullable .str (r.deferred.map Prod.snd)),
    ("stop_cause", nullable (fun c => .str c.text) r.stopCause)])])

private def noLiveReceiptRunner : Failure :=
  Failure.app "receipt reconciliation requires the member's live runner; the input stays uncertain"

private def liveControlTarget (db : Storage.Rows) (run : Events.Run) (unavailable : Failure) :
    Execution (Storage.Placement × Storage.Pane) := do
  let some fleet := db.fleets.find? (·.id == Int.ofNat run.fleetId) |
    throw unavailable
  if fleet.deletedAt.isSome || run.owner.kind != .runner ||
      (run.status != .running && run.status != .degraded) then
    throw unavailable
  let member ← brokerResult (Broker.getMember db run.memberId run.fleetId)
  let some member := member | throw unavailable
  let some pane := member.placement.pane | throw unavailable
  if member.kind != .member || fleet.director != some (Int.ofNat run.directorId) ||
      run.backend != member.placement.agent then
    throw unavailable
  return (member.placement, pane)

private def sameReceiptIdentity (left right : InputRow) : Bool :=
  left.receipt.id == right.receipt.id && left.receipt.runId == right.receipt.runId &&
    left.operationKey == right.operationKey && left.kind == right.kind &&
    left.payloadDigest == right.payloadDigest && left.createdAt == right.createdAt

private def sameControlRun (left right : Events.Run) : Bool :=
  left.owner == right.owner && left.memberId == right.memberId && left.fleetId == right.fleetId &&
    left.directorId == right.directorId && left.backend == right.backend &&
    left.nativeVersion == right.nativeVersion

private def receiptTime (previous atMs deadline : Nat) : Execution Unit := do
  if atMs < previous then throw (Failure.missingEvidence "receipt reconciliation monotonic observations")
  if atMs ≥ deadline then throw (Failure.app "operation exceeded its deadline")

private def closeControlLock (label : String) (path : Multiplexer.Lock.Path) (descriptor : Nat) : Execution Unit :=
  request s!"release {label} pane input lock" [path.filename, toString descriptor]

private def acquireControlLock (label : String) (busy : Failure) (failure : String → Failure)
    (checkTime : Nat → Nat → Nat → Execution Unit)
    (scope : Multiplexer.Lock.Scope) (path : Multiplexer.Lock.Path)
    (now deadline : Nat) (attempts : List (Nat × Multiplexer.Lock.Attempt)) :
    Execution (Nat × Nat) := do
  let mut next := now
  for ((atMs, attempt), index) in attempts.zipIdx do
    checkTime next atMs deadline
    request s!"acquire {label} pane input lock" [path.filename, "0600", "exclusive", "nonblocking",
      toString deadline]
    if let some descriptor ← liftExcept ((Multiplexer.Lock.checkAttempt scope path attempt).mapError failure) then
      unless index + 1 == attempts.length do
        closeControlLock label path descriptor
        throw (Failure.missingEvidence s!"{label} pane lock observations after acquisition")
      return (atMs, descriptor)
    match Multiplexer.Lock.onBusy .wrappedClient atMs deadline with
    | .retryAt retry =>
      if retry ≥ deadline then throw busy
      request s!"wait for {label} pane input lock" [toString retry]
      next := retry
    | _ => throw busy
  throw (Failure.missingEvidence s!"{label} pane input lock attempt")

private structure ReceiptTarget where
  run : Events.Run
  placement : Storage.Placement
  row : InputRow

private structure HeldControlLock where
  path : Multiplexer.Lock.Path
  descriptor : Nat
  identity : Multiplexer.Lock.FileIdentity
  deadline : Nat

private def validateReceiptSnapshot (target : ReceiptTarget) (held : HeldControlLock)
    (previous : Nat) (snapshot : ReconciliationSnapshot) : Execution Unit := do
  receiptTime previous snapshot.atMs held.deadline
  if snapshot.database != target.run.owner.database then
    throw (Failure.app "receipt connection and configured database differ")
  if !sameControlRun snapshot.run target.run || snapshot.ownerLock != target.run.owner.lock ||
      (snapshot.run.status != .running && snapshot.run.status != .degraded) then
    throw (Failure.app "receipt run identity changed")
  if snapshot.placement != target.placement then
    throw (Failure.app "receipt member placement changed")
  if snapshot.descriptor != held.descriptor || snapshot.descriptorIdentity != held.identity then
    throw (Failure.app "held pane lock binding mismatch")
  appResult (Multiplexer.Lock.checkBinding held.path held.path
    (.ok snapshot.descriptorIdentity) (.ok snapshot.namedIdentity))
  if !sameReceiptIdentity snapshot.row target.row then
    throw (Failure.app "receipt immutable input identity changed")

private def verifyReceiptState (target : ReceiptTarget) (held : HeldControlLock)
    (previous : Nat) (snapshot : ReconciliationSnapshot) : Execution Unit := do
  validateReceiptSnapshot target held previous snapshot
  if snapshot.row.receipt.state != target.row.receipt.state then
    throw (Failure.app "settlement CAS failed")

private def awaitSubmittedResult (target : ReceiptTarget) (held : HeldControlLock)
    (prior : ReconciliationSnapshot) (observed : ReconciliationEvidence) : Execution Nat := do
  let receipt := prior.row.receipt
  let runtime := (← get).runtime
  let some state := runtime.find? (fun run => run.run.owner.runId == receipt.runId)
    | throw (Failure.app "receipt run identity changed")
  if Events.submittedResultCommitted receipt state.events then return prior.atMs
  let missing := Failure.app "the first submitted delivery result must be committed before reconciliation"
  let some result := observed.submittedResult | throw missing
  let (snapshot, context, transition) ← appResult result
  validateReceiptSnapshot target held prior.atMs snapshot
  unless snapshot.row == prior.row do
    throw (Failure.app "accepted input changed while waiting for its first result")
  unless transition.body == .result receipt.id .submitted none do throw missing
  let context := {context with receipts := state.inputs.map Events.InputRow.receipt}
  let (updated, _, fresh) ← appResult (Events.persist state context transition)
  unless Events.submittedResultCommitted receipt updated.events do throw missing
  modify fun current => {current with runtime := current.runtime.map fun run =>
    if run.run.owner.runId == receipt.runId then updated else run}
  if fresh then record (.commit "publish first submitted result")
  return snapshot.atMs

private def reconcileLocked (target : ReceiptTarget) (held : HeldControlLock)
    (observed : ReconciliationEvidence) (first : ReconciliationSnapshot) (acquiredAt : Nat)
    (selected : Input.Disposition) (disposition reference stamp : String) : Execution InputRow := do
  let row := target.row
  let r := row.receipt
  let id := r.id
  let runId := toString r.runId
  verifyReceiptState target held acquiredAt first
  request "synchronize input owner" [runId, toString id, toString held.deadline]
  let (synchronizedAt, owner) ← appResult observed.ownerSync
  receiptTime first.atMs synchronizedAt held.deadline
  unless owner == target.run.owner do throw (Failure.app "receipt run identity changed")
  let beforeQuery ← appResult observed.beforeQuery
  verifyReceiptState target held synchronizedAt beforeQuery
  request "query runner receipt" [runId, row.operationKey, toString held.deadline]
  let (queriedAt, queriedId) ← appResult observed.query
  receiptTime beforeQuery.atMs queriedAt held.deadline
  unless queriedId == id do throw (Failure.app "receipt query has no matching durable input identity")
  let afterQuery ← appResult observed.afterQuery
  verifyReceiptState target held queriedAt afterQuery
  request "reconcile runner receipt" [runId, toString id, (inputStatus r.state).1, disposition,
    reference, toString held.deadline]
  let beforeSettlement ← appResult observed.beforeSettlement
  validateReceiptSnapshot target held afterQuery.atMs beforeSettlement
  let receipt := beforeSettlement.row.receipt
  let actual := settlementRow receipt.state
  if let .settled _ := actual then replaceInput r.runId beforeSettlement.row
  let replay ← appResult (Runner.InputService.settlementCheck actual (settlementRow r.state)
    selected observed.activeWriter observed.attemptLeasedOrAvailable)
  let (settlementAt, updated) ← if replay then pure (beforeSettlement.atMs, beforeSettlement.row) else do
    let atTime ← if Runner.InputService.needsSubmittedResult actual receipt.deferred.isSome selected then
      awaitSubmittedResult target held beforeSettlement observed else pure beforeSettlement.atMs
    appResult observed.commit
    let updated := { beforeSettlement.row with
      receipt := {receipt with state := settledState selected}
      evidenceRef := some reference, updatedAt := stamp }
    replaceInput r.runId updated
    record (.commit "settle input")
    pure (atTime, updated)
  let (acknowledgedAt, settledId) ← appResult observed.settledReply
  receiptTime settlementAt acknowledgedAt held.deadline
  if settledId != id then
    throw (Failure.app "receipt settlement acknowledgment has no matching durable settlement")
  let afterCommit ← appResult observed.afterCommit
  validateReceiptSnapshot target held acknowledgedAt afterCommit
  if afterCommit.row != updated || afterCommit.row.evidenceRef != some reference then
    throw (Failure.app "receipt settlement acknowledgment has no matching durable settlement")
  request "retire runner receipt" [runId, toString id, toString held.deadline]
  let (retiredAt, retiredId) ← appResult observed.retire
  receiptTime afterCommit.atMs retiredAt held.deadline
  if retiredId != id then
    throw (Failure.app "receipt retirement acknowledgment has no matching durable input identity")
  let afterRetire ← appResult observed.afterRetire
  validateReceiptSnapshot target held retiredAt afterRetire
  if afterRetire.row != updated then throw (Failure.app "receipt changed after retirement")
  return updated

def reconcileInput (rows : Evidence) (row : InputRow) (disposition reference stamp : String) :
    Execution InputRow := do
  let id := row.receipt.id
  let r := row.receipt
  let selected : Input.Disposition ← match disposition with
    | "submitted" => pure .submitted
    | "not-submitted" => pure .notSubmitted
    | "abandoned-uncertain" => pure .abandonedUncertain
    | _ => throw (Failure.usage "unknown input disposition")
  if blank reference then throw (Failure.usage "nonempty reconciliation evidence required")
  let state ← get
  let some run := state.runtime.find? (fun candidate => candidate.run.owner.runId == r.runId) |
    throw noLiveReceiptRunner
  if (inputStatus r.state).2.isSome then
    unless run.inputs.contains row do throw (Failure.app "receipt immutable input identity changed")
    let current := settlementRow r.state
    let _ ← liftExcept ((Runner.InputService.settlementCheck current current selected false false).mapError fun cause =>
      Failure.app cause (contextLine (some r.runId) none (some id) (some row.operationKey)))
    return row
  liftExcept ((ControlFrame.validateEvidenceReference reference).mapError Failure.usage)
  let (placement, pane) ← liveControlTarget state.storage run.run noLiveReceiptRunner
  let some (_, observed) := rows.reconcile.find? (fun pair => pair.1 == id)
    | throw (Failure.missingEvidence s!"input {id} owner synchronization")
  if observed.deadline > observed.now + 5000 then
    throw (Failure.missingEvidence "original receipt reconciliation deadline")
  receiptTime observed.now observed.now observed.deadline
  let scope := Multiplexer.Lock.Scope.pane placement.backend placement.session pane.paneId
  let path ← appResult (Multiplexer.Lock.path scope (.ok run.run.owner.database.canonicalPath))
  let (acquiredAt, descriptor) ← acquireControlLock "receipt" (Failure.app "receipt pane input remained busy")
    Failure.app receiptTime scope path observed.now observed.deadline observed.paneLocks
  let updated ← try
    let first ← appResult observed.afterLock
    let held : HeldControlLock := ⟨path, descriptor, first.descriptorIdentity, observed.deadline⟩
    reconcileLocked ⟨run.run, placement, row⟩ held observed first acquiredAt selected disposition reference stamp
  catch failure =>
    if Cli.terminated failure then throw failure
    closeControlLock "receipt" path descriptor
    let committed := (← get).runtime.any fun current =>
      current.run.owner.runId == r.runId && current.inputs.any fun input =>
        sameReceiptIdentity input row && (inputStatus input.receipt.state).2.isSome
    if committed && failure.exitCode == 1 then
      let context := contextLine (some r.runId) none (some id) (some row.operationKey)
      throw {failure with diagnostics := failure.diagnostics ++ context}
    throw failure
  closeControlLock "receipt" path descriptor
  return updated

private def runStatus : Lifecycle.RunStatus → String
  | .starting => "starting" | .prepared => "prepared" | .running => "running" | .degraded => "degraded"
  | .recovering => "recovering" | .exited => "exited" | .failed => "failed" | .lost => "lost"

private def ownerKind : Lifecycle.OwnerKind → String
  | .creator => "creator" | .runner => "runner" | .reconciler => "reconciler"

def runtimeValue (run : Events.Run) (summary : RuntimeSummary) : Value :=
  let owner := run.owner
  .obj [("run_id", count owner.runId), ("resolved_mode", .str summary.mode),
    ("status", .str (runStatus run.status)), ("owner_epoch", count owner.epoch),
    ("last_health_at", nullable .str summary.lastHealth),
    ("current_interaction_id", nullable count summary.currentInteraction),
    ("unresolved_input_ids", .arr (summary.unresolved.map count)),
    ("owner_kind", .str (ownerKind owner.kind)), ("owner_pid", count owner.process.pid),
    ("owner_start_identity", .str owner.process.started),
    ("runner_pid", nullable count (summary.runner.map Lifecycle.ProcessIdentity.pid)),
    ("runner_start_identity", nullable .str (summary.runner.map Lifecycle.ProcessIdentity.started)),
    ("child_pid", nullable count (summary.child.map Lifecycle.ProcessIdentity.pid)),
    ("child_start_identity", nullable .str (summary.child.map Lifecycle.ProcessIdentity.started))]

private def archiveText : Events.ArchiveReason → String
  | .memberInactive => "member_inactive"
  | .fleetDeleted => "fleet_deleted"
  | .directorInactive => "director_inactive"
  | .headNotReady => "head_not_ready"
  | .duplicateDelivery => "duplicate_delivery"

private def evidenceValue (e : Events.Evidence) : Value :=
  .obj [("backend", .str e.backend), ("native_version", nullable .str e.nativeVersion),
    ("rule_id", .str e.ruleId), ("screen_seq", count e.screenSeq.toNat), ("evidence_digest", .str e.digest)]

private def interactionValue (i : Events.Interaction) : Value :=
  .obj [("interaction_id", count i.id), ("run_id", count i.runId), ("episode_seq", count i.episode),
    ("classification", .str i.classification.text), ("evidence_digest", .str i.openingEvidence.digest),
    ("opened_at", .str i.openedAt), ("evidence_json", evidenceValue i.openingEvidence),
    ("closed_at", nullable .str (i.closed.map Prod.fst)),
    ("close_reason", nullable (fun r => .str r.text) (i.closed.map Prod.snd))]

private def projectEvent (read : EventRead) (row : Events.Row) (json : Bool) :
    Except String Formatting.Result := do
  let t := row.original
  let run := read.state.run
  let current ← match read.state.openInteractionIds with
    | [] => pure none
    | [id] => pure (some id)
    | _ => throw "multiple open interactions for the selected member run"
  let summary := {read.summary with
    currentInteraction := current, unresolved := read.state.unresolvedInputIds}
  let i := read.state.interactions.find? (fun item => some item.id == row.interactionId)
  let (state, messageId, reason) := match row.notification with
    | .inbox message => ("inbox", some message, none)
    | .archived reason => ("archived", none, some (archiveText reason))
  if json then
    let payload ← Wire.parseOrdered row.payload
    return .json (.obj [("event", payload), ("notification_state", .str state),
      ("message_id", nullable count messageId), ("archive_reason", nullable .str reason),
      ("run", runtimeValue run summary), ("interaction", nullable interactionValue i)])
  let first := s!"Event: {row.id} run={t.runId} seq={t.eventSeq} kind={t.body.kind.text} notification={state} message={display (messageId.map toString)}"
  let second := s!"Runtime: run={t.runId} mode={summary.mode} status={runStatus run.status}"
  let third := i.elim "" (fun item =>
    s!"\nInteraction: {item.id} classification={item.classification.text} closed_at={display (item.closed.map Prod.fst)} close_reason={display (item.closed.map (fun entry => entry.2.text))}")
  return .text (first ++ "\n" ++ second ++ third)

def eventPresentation (read : EventRead) (candidate : Events.Row) (json : Bool) :
    Except String Formatting.Result := do
  let row ← Events.validateRead read.state read.context candidate
  projectEvent read row json

private def permissionKey (key : Permission.Key) : Option String × Option String :=
  match key with
  | .allow => (some "allow", none) | .deny => (some "deny", none) | .choice id => (none, some id)

private def statusOfPermission : Permission.Status → Status
  | .accepted => .accepted | .held => .held | .rejected => .rejected | .uncertain => .uncertain

private def permissionStage : Permission.Progress → Events.Stage
  | .zeroBytes => .zeroBytes | .«partial» => .partialWrite | .submitted => .submitted | .unknown => .unknown

def permissionResponsePresentation (a : Permission.Association) (key : Permission.Key)
    (status : Status) (stage : Events.Stage) (seq : Option Nat) (reason : Option String)
    (json : Bool) : Formatting.Result :=
  let (decision, choice) := permissionKey key
  if json then .json (.obj [("response", .obj [("status", .str status.text), ("member_id", count a.member),
    ("run_id", count a.owner.run), ("owner_epoch", count a.owner.epoch), ("interaction_id", count a.interaction),
    ("event_id", count a.event), ("decision", nullable .str decision), ("choice", nullable .str choice),
    ("stage", .str stage.text), ("output_seq", nullable count seq), ("reason", nullable .str reason)])])
  else .text (s!"Permission response: interaction={a.interaction} run={a.owner.run} decision={display decision} choice={display choice} status={status.text} stage={stage.text} output_seq={display (seq.map toString)}" ++
    reason.elim "" (fun text => "\nReason: " ++ text))

def permissionInspectionPresentation (observed : PermissionEvidence) (a : Permission.Association)
    (live : Permission.Observation) (track : Permission.Detection.Track)
    (inspection : Permission.Inspection) (json : Bool) : Except String Formatting.Result := do
  let some opening := observed.event.state.interactions.find? (fun interaction => interaction.id == a.interaction)
    | throw "missing durable permission interaction"
  let (visibility, classification) := track.inspectionDisplay
  let decisions := inspection.keys.filterMap (fun key => (permissionKey key).1)
  let ids := inspection.keys.filterMap (fun key => (permissionKey key).2)
  let choices ← ids.mapM fun id => do
    let some (_, label, persistent) := track.choices.find? (fun item => item.1 == id)
      | throw "missing choice label and scope"
    pure (Value.obj [("choice_id", .str id), ("label", .str label),
      ("scope", .str (if persistent then "persistent" else "single_request"))])
  let tested := inspection.token.isSome
  if tested then
    let permission := classification == some "permission_request" && !decisions.isEmpty && choices.isEmpty
    let question := classification == some "question" && decisions.isEmpty && !choices.isEmpty
    unless visibility == "visible" && classification == some opening.classification.text &&
        (permission || question) &&
        inspection.token.all Permission.tokenValid && inspection.reason.isNone do
      throw "invalid tested control inspection"
  else
    unless inspection.keys.isEmpty && inspection.reason.any (fun text => !blank text) do
      throw "invalid unknown control inspection"
  unless inspection.rule.all (fun rule => !blank rule && rule.utf8ByteSize ≤ 256) do
    throw "invalid control answer rule ID"
  Events.validateEvidence a.owner.backend observed.metadata
  let ruleMatches := match live.screen with
    | .request r => observed.metadata.ruleId == r.rule
    | .continuation c => observed.metadata.ruleId == c.rule
    | _ => true
  if !ruleMatches || observed.metadata.nativeVersion != observed.event.state.run.nativeVersion ||
      observed.metadata.screenSeq.toNat != live.outputSeq then
    throw "current inspection observation unavailable"
  let missing := if opening.classification == .question then [] else
    ["operation", "arguments", "cwd", "environment", "targets", "effects", "choice_scope"]
  if json then
    return .json (.obj [("request", .obj [("event_id", count a.event), ("message_id", count a.message),
      ("member_id", count a.member), ("fleet_id", count a.fleet), ("director_member_id", count a.director),
      ("run_id", count a.owner.run), ("owner_epoch", count a.owner.epoch), ("interaction_id", count a.interaction),
      ("episode_seq", count a.episode), ("classification", nullable .str classification), ("visibility", .str visibility),
      ("backend", .str a.owner.backend), ("native_version", nullable .str observed.metadata.nativeVersion),
      ("answer_rule_id", nullable .str inspection.rule),
      ("answer_capability", .str (if tested then "tested" else "unknown")),
      ("capability_reason", nullable .str inspection.reason), ("supported_decisions", .arr (decisions.map Value.str)),
      ("supported_choices", .arr choices), ("request_token", nullable .str inspection.token),
      ("output_seq", count live.outputSeq), ("evidence", evidenceValue observed.metadata),
      ("missing_evidence", .arr (missing.map Value.str))])])
  let answers := decisions ++ ids
  let rendered := if answers.isEmpty then "-" else String.intercalate "," answers
  let text := s!"Permission: interaction={a.interaction} event={a.event} member={a.member} run={a.owner.run} epoch={a.owner.epoch} visibility={visibility} answers={rendered}\nRequest: token={display inspection.token} output_seq={live.outputSeq} rule={display inspection.rule}"
  let capability := inspection.reason.elim "" ("\nCapability: " ++ ·)
  let absent := if missing.isEmpty then "" else "\nMissing evidence: " ++ String.intercalate "," missing
  return .text (text ++ capability ++ absent)

private def verifyPermissionAssociation (read : EventRead) (id event director : Nat) (allowClosed : Bool := false) :
    Except String Permission.Association := do
  let run := read.state.run
  let some interaction := read.state.interactions.find? (fun i => i.id == id)
    | throw s!"Interaction {id} not found"
  let some row := read.state.events.find? (fun i => i.id == event)
    | throw s!"Event {event} not found"
  let row ← Events.validateRead read.state read.context row
  let .inbox message := row.notification | throw "permission event has no Director inbox message"
  let .opened episode classification := row.original.body | throw "permission event is not an interaction opening"
  let database ← Lifecycle.databaseIdentityPreimage run.owner.database
  if (← Events.historicalArchive run read.context.history).isSome then
    throw "permission Director is inactive"
  if run.owner.kind != .runner || (run.status != .running && run.status != .degraded) then
    throw "permission member placement unavailable"
  if row.interactionId != some id || (!allowClosed && interaction.closed.isSome) ||
      (classification != .permissionRequest && classification != .question) || episode != interaction.episode ||
      interaction.runId != run.owner.runId || director != run.directorId ||
      run.owner.database != read.context.selectedDatabase || run.owner != read.context.requestedOwner then
    throw "permission inspection association changed"
  let owner : Permission.Owner := ⟨database, run.owner.runId, run.owner.nonce, run.owner.epoch, run.backend⟩
  return ⟨owner, run.memberId, run.fleetId, director, id, episode, event, message, interaction.openingEvidence.ruleId⟩

private def cliKey (inv : Invocation) : Execution Permission.Key :=
  match (inv.texts "--decision").head?, (inv.texts "--choice").head? with
  | some "allow", none => pure .allow
  | some "deny", none => pure .deny
  | none, some choice => pure (.choice choice)
  | _, _ => throw (Failure.usage "exactly one permission decision or choice is required")

private def replyEffect : Permission.Effect → Option (Status × Events.Stage × Option Nat × Option String)
  | .reply status stage seq reason => some (statusOfPermission status, permissionStage stage, seq, reason)
  | _ => none

private structure PermissionTarget where
  run : Events.Run
  placement : Storage.Placement
  association : Permission.Association

private def permissionTime (failure : String → Failure) (previous atMs deadline : Nat) : Execution Unit := do
  if atMs < previous then throw (failure "permission action time regressed")
  if atMs ≥ deadline then throw (failure "operation exceeded its deadline")

private def validatePermissionSnapshot (target : PermissionTarget) (held : HeldControlLock)
    (failure : String → Failure) (previous : Nat) (snapshot : PermissionSnapshot)
    (allowClosed : Bool := false) : Execution Unit := do
  permissionTime failure previous snapshot.atMs held.deadline
  if snapshot.descriptor != held.descriptor || snapshot.descriptorIdentity != held.identity ||
      !held.identity.regular || held.identity.symlink then
    throw (failure "held pane lock binding mismatch")
  liftExcept ((Multiplexer.Lock.checkBinding held.path held.path
    (.ok snapshot.descriptorIdentity) (.ok snapshot.namedIdentity)).mapError failure)
  if snapshot.placement != target.placement then
    throw (failure "permission member placement changed")
  if !sameControlRun snapshot.event.state.run target.run then
    throw (failure "permission owner changed")
  let a := target.association
  let current ← liftExcept ((verifyPermissionAssociation snapshot.event a.interaction a.event a.director allowClosed).mapError failure)
  unless current == a do throw (failure "permission inspection association changed")

private def permissionExchange (observed : PermissionEvidence) (target : PermissionTarget)
    (held : HeldControlLock) (acquiredAt : Nat) (inv : Invocation) (respond : Bool)
    (failure : String → Failure) : Execution (Formatting.Result × Option Failure) := do
  let a := target.association
  let id := a.interaction
  let event := a.event
  let director := a.director
  let first ← liftExcept (observed.lock.afterLock.mapError failure)
  validatePermissionSnapshot target held failure acquiredAt first
  request "synchronize permission owner" [toString a.owner.run, toString held.deadline]
  let (synchronizedAt, owner) ← liftExcept (observed.lock.ownerSync.mapError failure)
  permissionTime failure first.atMs synchronizedAt held.deadline
  unless owner == target.run.owner do throw (failure "permission owner changed")
  let ready ← liftExcept (observed.lock.beforeExchange.mapError failure)
  validatePermissionSnapshot target held failure synchronizedAt ready
  let (initial, track, _) ← liftExcept ((Permission.Detection.replay a observed.history).mapError failure)
  let json := inv.flag "--json"
  if !respond then
    request "inspect permission request" [toString a.owner.run, toString id, toString event, toString director]
    let (_, current, effects) ← liftExcept ((Permission.Detection.step initial track
      (.inspect observed.frame observed.drain ready.atMs held.deadline observed.randomToken)).mapError failure)
    match effects with
    | [.inspection inspection] =>
      let last ← liftExcept (observed.lock.afterExchange.mapError failure)
      validatePermissionSnapshot target held failure ready.atMs last
      let some live := current.observation | throw (Failure.missingEvidence "permission inspection observation")
      let result ← liftExcept ((permissionInspectionPresentation observed a live current inspection json).mapError failure)
      return (result, none)
    | [.error cause] => throw (failure ("runner control: " ++ cause))
    | _ => throw (Failure.missingEvidence "permission inspection terminal result")
  let expectedRun := (← inv.requiredInteger "--expected-run-id").toNat
  let expectedEpoch := (← inv.requiredInteger "--expected-owner-epoch").toNat
  let token ← inv.requiredText "--request-token"
  let key ← cliKey inv
  let selectedKey := match key with
    | .allow => "allow"
    | .deny => "deny"
    | .choice choice => choice
  request "respond to permission request"
    [toString id, toString event, toString director, toString expectedRun, toString expectedEpoch,
      token, selectedKey]
  let (admitted, current, first) ← liftExcept ((Permission.Detection.step initial track
    (.respond ⟨a.owner, director, id, event, token, key⟩ observed.frame ready.atMs held.deadline)).mapError failure)
  if !observed.stages.all (fun step => match step with
      | .observe _ | .service .. | .complete .. => true
      | _ => false) then
    throw (Failure.missingEvidence "permission response stage observations")
  let mut permissionState := admitted
  let mut detectorTrack := current
  let mut effects := first
  for action in observed.stages do
    if effects.any (fun effect => (replyEffect effect).isSome ||
        (match effect with | .error _ => true | _ => false)) then
      throw (Failure.missingEvidence "permission response has observations after terminal completion")
    let (next, advanced, emitted) ← liftExcept
      ((Permission.Detection.step permissionState detectorTrack action).mapError failure)
    permissionState := next
    detectorTrack := advanced
    effects := effects ++ emitted
    for effect in emitted do
      if let .write write := effect then
        request "write permission answer stage" [toString write.occurrence, toString write.index,
          String.intercalate "," (write.bytes.map (fun byte => toString byte.toNat))]
  for effect in effects do
    if let .error cause := effect then throw (failure ("runner control: " ++ cause))
  let [reply] := effects.filterMap replyEffect
    | throw (Failure.missingEvidence "one terminal permission response")
  let (status, stage, seq, reason) := reply
  let last ← liftExcept (observed.lock.afterExchange.mapError failure)
  validatePermissionSnapshot target held failure (detectorTrack.lastActionAt.getD ready.atMs) last true
  let result := permissionResponsePresentation a key status stage seq reason json
  if status == .accepted then return (result, none)
  let some reason := reason | throw (Failure.missingEvidence "permission response reason")
  return (result, some (Failure.app s!"permission response {status.text} for interaction {id}: {reason}"))

def permissionCommand (host : CommonHost) (evidence : Evidence) (inv : Invocation)
    (respond : Bool) : Execution Nat := do
  let id := (← inv.requiredInteger "<INTERACTION_ID>").toNat
  let event := (← inv.requiredInteger "--event-id").toNat
  let director := (← inv.requiredInteger "--from-member-id").toNat
  let runId := if respond then (inv.integer "--expected-run-id").map Int.toNat else none
  let failure := fun cause => Failure.app cause (contextLine runId (some id) none)
  let db ← get
  if let some run := runId then
    unless db.runtime.any (fun data => data.run.owner.runId == run) do
      throw (failure s!"Run {run} not found")
  let some state := db.runtime.find? (fun item => item.interactions.any (fun i => i.id == id))
    | throw (failure s!"Interaction {id} not found")
  let selected ← appResult (Config.selectDatabase host.environment host.release.version inv.databaseUrl)
  let database ← openedDatabaseIdentity host selected
  unless state.run.owner.database == database do
    throw (failure (Events.invalid "member_runs.database_identity_json" "selected database identity mismatch"))
  let some observed := evidence.permission.find? (·.interactionId == id)
    | throw (Failure.missingEvidence s!"live permission interaction {id}")
  let observed := {observed with event := {observed.event with
    state := state, context := {observed.event.context with receipts := state.inputs.map Events.InputRow.receipt}}}
  let a ← liftExcept ((verifyPermissionAssociation observed.event id event director).mapError failure)
  if let some expectedRun := runId then
    unless expectedRun == a.owner.run do
      throw (failure "permission run/event/interaction/Director association mismatch")
    let expectedEpoch := (← inv.requiredInteger "--expected-owner-epoch").toNat
    unless expectedEpoch == a.owner.epoch do
      throw (failure "permission owner epoch changed")
  let (placement, pane) ← liveControlTarget db.storage state.run (failure "permission member placement unavailable")
  let scope := Multiplexer.Lock.Scope.pane placement.backend placement.session pane.paneId
  let path ← liftExcept ((Multiplexer.Lock.path scope (.ok state.run.owner.database.canonicalPath)).mapError failure)
  let deadline := min observed.deadline (observed.now + 5000)
  permissionTime failure observed.now observed.now deadline
  let (acquiredAt, descriptor) ← acquireControlLock "permission" (failure "permission pane input lock is busy")
    failure (permissionTime failure) scope path observed.now deadline observed.lock.paneLocks
  let held : HeldControlLock := ⟨path, descriptor, observed.lock.acquiredIdentity, deadline⟩
  let (output, refusal) ← try
    permissionExchange observed ⟨state.run, placement, a⟩ held acquiredAt inv respond failure
  catch cause =>
    closeControlLock "permission" path descriptor
    throw cause
  closeControlLock "permission" path descriptor
  emit host output
  if let some cause := refusal then throw cause
  return 0

def runMemberSelected (host : CommonHost) (evidence : Evidence) (inv : Invocation)
    (selected : Config.Settings) : Execution Nat := do
  let selectedPath ← appResult (Config.databasePath selected.databaseURL)
  let absolute := host.resolvePath selectedPath
  request "open database" [host.resolvePath (Config.sqliteFilename selectedPath)]
  let some database := host.database.find? (fun observation => observation.path == absolute)
    | throw (Failure.missingEvidence s!"database {absolute}")
  let live ← appResult (← classifyLiveDatabase selectedPath host.release.version .create false database)
  appResult (requireCurrentDatabase selectedPath live)
  let some (_, .path bytes) := inv.arguments.find? (fun arg => arg.1 == "--descriptor")
    | throw (Failure.missingEvidence "parsed runner descriptor path")
  unless bytes.head? == some 47 do
    throw (Failure.app "absolute runner descriptor path required")
  let path ← appResult (Wire.decodeUtf8 (ByteArray.mk bytes.toArray))
  request "load private launch descriptor" [path]
  let some observed := evidence.runner | throw (Failure.missingEvidence "allocated runner descriptor")
  let runtime := (← get).runtime
  let some state := runtime.find? (fun s => s.run.owner.runId == observed.descriptorOwner.runId)
    | throw (Failure.app "launch descriptor names no allocated run")
  let original := state.run.owner
  if original.database != observed.selectedDatabase then
    throw (Failure.app "runtime database identity changed")
  let paths ← appResult (Lifecycle.runtimePaths original.database original.runId)
  if path != paths.descriptor || observed.descriptorPath != path then
    throw (Failure.app "descriptor pathname changed")
  appResult (Lifecycle.validateSocketPath observed.platform paths.controlSocket)
  appResult (Lifecycle.validateDescriptorEpoch .launch observed.descriptorOwner original
    observed.pinnedDirectoryAndLock observed.descriptorIsPrivateRegular observed.actualBytes
      (min observed.byteLimit (1024 * 1024)))
  appResult (Lifecycle.validateChildInvocation observed.childArgv observed.childCwd observed.childEnvironment)
  if !Lifecycle.maySignal original.process observed.creatorProcess true then
    throw (Failure.app "launch creator process identity changed")
  request "acquire runner ownership lock" [paths.ownerLock]
  let owner ← appResult (Lifecycle.transferCreator observed.descriptorOwner original
    observed.runnerProcess observed.originalLockAcquired)
  appResult (Lifecycle.checkPrepared original observed.startup.pane observed.startup)
  unless observed.startup.owner == owner do throw (Failure.app "runner control identity changed")
  if state.run.status != .starting || state.run.endedAt.isSome then
    throw (Failure.app "live startup requires fresh run")
  if !state.events.isEmpty || !state.interactions.isEmpty then
    throw (Failure.app "live startup refuses durable history")
  let id := Int.ofNat state.run.memberId
  let rows := (← get).storage
  let some intent := rows.latestRunIntent id | throw (Failure.app "launch descriptor names no allocated run")
  unless intent.generation == original.nonce && intent.owner == original.process.started do
    throw (Failure.app "descriptor runtime ownership changed")
  let [.text "registered", .text database, .text resolvedMode, _, requestedMode] := intent.payload
    | throw (Failure.app "invalid registered member run intent")
  unless database == original.database.canonicalPath do
    throw (Failure.app "runtime database identity changed")
  let requestedMode ← match requestedMode with
    | .null => pure none
    | .text mode => pure (some mode)
    | _ => throw (Failure.app "invalid registered permission mode")
  let backend ← appResult (Backend.stored state.run.backend)
  let updateRun (update : Events.Run → Events.Run) : Execution Unit :=
    modify fun current => {current with runtime := current.runtime.map (fun s =>
      if s.run.owner.runId == owner.runId then {s with run := update s.run} else s)}
  updateRun ({· with owner})
  let runs := rows.runs.map fun run => if run.member == id && run.generation == owner.nonce then
    {run with owner := owner.process.started} else run
  modify fun current => {current with storage := {current.storage with runs}}
  record (.commit "transfer creator ownership to runner")
  request "prepare attached PTY and runner control socket" [paths.controlSocket]
  let deadline := Lifecycle.creationDeadline observed.startTick
  let mut phase := Lifecycle.CreationPhase.paneCreated
  let mut lastTick := observed.startTick
  let mut spawned := none
  let mut committed := none
  for (now, fact) in observed.handshake do
    if now < lastTick then throw (Failure.missingEvidence "monotonic runner handshake time")
    lastTick := now
    if let .disconnect endedAt := fact then
      if phase == .paneCreated || phase == .prepared || phase == .published then
        unless Events.validTimestamp endedAt do throw (Failure.app "invalid startup failure timestamp")
        updateRun ({· with status := .failed, endedAt := some endedAt})
        record (.commit "mark native startup failed")
        request "release runner ownership lock" [paths.ownerLock]
        return 1
      continue
    let step : Lifecycle.CreationEvidence := match fact with
      | .prepare binding _ => .preparedReply binding.owner.epoch
      | .publish _ _ _ rows => .publication rows
      | .start _ => .startFrame
      | .spawn _ => .childSpawn
      | .running _ => .runningCommit
      | .started _ _ => .startedReply
      | .disconnect _ => .descriptorRemoved
    let next ← appResult (Lifecycle.advanceCreation phase step now deadline original.epoch)
    match fact with
    | .prepare binding consumed =>
      appResult (Lifecycle.checkStartupBinding observed.startup binding)
      request "consume pinned launch descriptor" [path]
      appResult consumed
      let permission ← appResult (Backend.emittedPermissionArgv backend requestedMode resolvedMode observed.childArgv)
      request "record permission argv" permission
      request "send prepared" [toString owner.runId, toString owner.epoch, owner.nonce]
    | .publish window windowName pane _ =>
      unless pane == observed.startup.pane do
        throw (Failure.app "start pane differs from published placement")
      let rows ← brokerResult (Broker.publishPlacement (← get).storage id ⟨window, windowName, pane⟩)
      modify fun current => {current with storage := rows}
      updateRun ({· with status := .prepared})
      record (.commit "publish placement")
    | .start binding =>
      let rows := (← get).storage
      let verified := do
        Lifecycle.checkStartupBinding observed.startup binding
        unless rows.placements.any (fun placement =>
            placement.member == id && placement.paneId == some binding.pane) do
          throw "start pane differs from published placement"
      if let .error cause := verified then
        request "reject runner start" [cause]
        continue
      let overrides := observed.childEnvironment.map (fun (name, value) => name ++ "=" ++ value)
      request "spawn native child" ([toString owner.runId, observed.childCwd, toString overrides.length] ++
        overrides ++ observed.childArgv)
    | .spawn child => spawned := some child
    | .running child =>
      unless spawned == some child do throw (Failure.app "running child differs from spawned child")
      appResult (Lifecycle.checkStarted observed.startup observed.startup child child)
      updateRun ({· with status := .running})
      modify fun current =>
        let runs := current.storage.runs.map fun run =>
          if run.member == id && run.generation == owner.nonce then
            {run with payload := run.payload ++ [.text "started", .integer (Int.ofNat child.pid),
              .text child.started]} else run
        {current with storage := {current.storage with runs}}
      record (.commit "mark native child running")
      committed := some child
    | .started binding child =>
      let some durable := committed | throw (Failure.missingEvidence "durable started child")
      appResult (Lifecycle.checkStarted observed.startup binding child durable)
      request "send started" [toString owner.runId]
    | .disconnect _ => pure ()
    phase := next
  if phase != .started && phase != .finished then
    throw (Failure.missingEvidence "runner terminal completion after start")
  let status ← appResult (Lifecycle.runnerExitStatus observed.nativeExit observed.cleanupComplete)
  return status.toNat

def runMember (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  let selected ← appResult (Config.selectDatabase host.environment host.release.version inv.databaseUrl)
  runMemberSelected host evidence inv selected

def execute (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  match inv.command with
  | .memberRun => runMember host evidence inv
  | .memberPrompt => dispatchMember host evidence inv false
  | .memberExec => dispatchMember host evidence inv true
  | .memberPress => pressMember host evidence inv
  | .memberCapture => captureMember host evidence inv
  | .permissionInspect => permissionCommand host evidence inv false
  | .permissionRespond => permissionCommand host evidence inv true
  | .inputShow | .inputReconcile =>
    let id := (← inv.requiredInteger "<INPUT_ID>").toNat
    let runtime := (← get).runtime
    let some (run, raw) := runtime.findSome? (fun state =>
        (state.inputs.find? (fun row => row.receipt.id == id)).map (state.run, ·))
      | throw (Failure.app s!"Input {id} not found"
          (if inv.command == .inputReconcile then contextLine none none (some id) else ""))
    let row ← if inv.command == .inputReconcile then do
      let selected ← appResult (Config.selectDatabase host.environment host.release.version inv.databaseUrl)
      let path ← appResult (Config.databasePath selected.databaseURL)
      let caller ← inv.requiredInteger "--from-member-id"
      unless run.owner.database.canonicalPath == host.resolvePath (Config.sqliteFilename path) &&
          raw.receipt.runId == run.owner.runId && caller == Int.ofNat run.directorId do
        throw (Failure.app "receipt database or owner identity changed"
          (contextLine (some raw.receipt.runId) none (some id) (some raw.operationKey)))
      let disposition ← inv.requiredText "--disposition"
      let reference ← inv.requiredText "--evidence-ref"
      reconcileInput evidence raw disposition reference host.wallTime.stamp
    else pure raw
    emit host (← appResult (inputPresentation row (inv.flag "--json")))
    return 0
  | .eventShow =>
    let id := (← inv.requiredInteger "<EVENT_ID>").toNat
    let runtime := (← get).runtime
    let (state, row) ← match runtime.flatMap (fun state =>
        (state.events.filter (·.id == id)).map (state, ·)) with
      | [] => throw (Failure.app s!"Event {id} not found")
      | [entry] => pure entry
      | _ => throw (Failure.app (Events.invalid "event_id" "event identity is ambiguous"))
    let some read := evidence.events.find? (fun source => source.state.run.owner.runId == state.run.owner.runId)
      | throw (Failure.missingEvidence s!"runtime summary for event {id}")
    let selected ← appResult (Config.selectDatabase host.environment host.release.version inv.databaseUrl)
    let rows := (← get).storage
    let context ← eventReadContext host selected rows state
    let read := {
      read with
      state := state
      context := {
        read.context with
        selectedDatabase := context.selectedDatabase
        history := context.history
        receipts := context.receipts
      }
    }
    let json := inv.flag "--json"
    let projection ← match row.notification with
      | .archived _ => appResult (eventPresentation read row json)
      | .inbox messageId => do
        unless (eventLinks runtime messageId).map Prod.snd == [row] do
          throw (Failure.app (Events.invalid "message_id" "event/message association is ambiguous"))
        let message ← readPublicMessageSelected host selected rows (Int.ofNat messageId)
        let original ← appResult (eventMessage message)
        let verified ← appResult (Events.validateMessageRead state context row original)
        appResult (projectEvent read verified json)
    emit host projection
    return 0
  | _ => throw (Failure.missingEvidence "runtime control command")

attribute [spec_entry] execute dispatchMember deliveryRefusal pressMember pressDiagnostic captureMember
  reconcileInput inputPresentation eventPresentation runtimeValue permissionCommand
  permissionInspectionPresentation permissionResponsePresentation inputDigest
  PermissionSnapshot PermissionLockEvidence
  runMember

end Cli.Control
