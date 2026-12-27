import Spec.Backend
import Spec.Lifecycle
import Spec.Wire
import Spec.Digest
import Spec.Timestamp

namespace Events

def invalid (field description : String) : String :=
  "invalid stored value for " ++ field ++ ": " ++ description

def require (condition : Bool) (field description : String) : Except String Unit :=
  if condition then .ok () else .error (invalid field description)

inductive Kind where
  | opened | closed | exited | lost | degraded | result | stalled
  deriving DecidableEq, Repr

def Kind.text : Kind → String
  | .opened => "interaction_opened"
  | .closed => "interaction_closed"
  | .exited => "runner_exited"
  | .lost => "runner_lost"
  | .degraded => "runner_degraded"
  | .result => "input_delivery_result"
  | .stalled => "input_delivery_stalled"

inductive Classification where
  | permissionRequest | question | unknownInteraction
  deriving DecidableEq, Repr

def Classification.text : Classification → String
  | .permissionRequest => "permission_request"
  | .question => "question"
  | .unknownInteraction => "unknown_interaction"

inductive CloseReason where
  | notVisible | superseded | processExited | monitorLost
  deriving DecidableEq, Repr

def CloseReason.text : CloseReason → String
  | .notVisible => "not_visible"
  | .superseded => "superseded"
  | .processExited => "process_exited"
  | .monitorLost => "monitor_lost"

inductive Stage where
  | zeroBytes | partialWrite | submitted | unknown
  deriving DecidableEq, Repr

def Stage.text : Stage → String
  | .zeroBytes => "zero_bytes"
  | .partialWrite => "partial"
  | .submitted => "submitted"
  | .unknown => "unknown"

inductive StopCause where
  | interactionOpen | interactionCandidate | literalMismatch | composerClipped | composerUnreadable
  | submitUnconfirmed | deadlineExpired | shortWrite | writeFailed | runnerStopped
  deriving DecidableEq, Repr

def StopCause.text : StopCause → String
  | .interactionOpen => "interaction_open"
  | .interactionCandidate => "interaction_candidate"
  | .literalMismatch => "literal_mismatch"
  | .composerClipped => "composer_clipped"
  | .composerUnreadable => "composer_unreadable"
  | .submitUnconfirmed => "submit_unconfirmed"
  | .deadlineExpired => "deadline_expired"
  | .shortWrite => "short_write"
  | .writeFailed => "write_failed"
  | .runnerStopped => "runner_stopped"

def stoppedWriteCause (cause : StopCause) (splitScalarOrMarker cleanupFailed : Bool) : StopCause :=
  if cleanupFailed then .writeFailed else if splitScalarOrMarker then .shortWrite else cause

structure Evidence where
  backend : String
  nativeVersion : Option String
  ruleId : String
  screenSeq : UInt64
  digest : String
  deriving DecidableEq, Repr

def nullable (f : α → Wire.Value) (o : Option α) : Wire.Value := o.elim .null f
def integer (value : Int) : Wire.Value := .num ⟨value, 0⟩
def natural (value : Nat) : Wire.Value := integer value

structure Reference where
  eventId : Nat
  runId : Nat
  memberId : Nat
  fleetId : Nat
  directorMemberId : Nat
  kind : Kind
  deriving DecidableEq, Repr

private def Reference.identities (ref : Reference) : List (String × Nat) :=
  [("event_id", ref.eventId), ("run_id", ref.runId), ("member_id", ref.memberId),
    ("fleet_id", ref.fleetId), ("director_member_id", ref.directorMemberId)]

private def Reference.validId (id : Int) : Bool :=
  0 < id && id ≤ 9223372036854775807

@[spec_entry] def Reference.encode (ref : Reference) : Except String String := do
  for (key, id) in ref.identities do
    require (Reference.validId id) key "positive event reference identifier required"
  Wire.encode (.obj ((ref.identities.map fun (key, id) => (key, natural id)) ++
    [("kind", .str ref.kind.text)]))

@[spec_entry] def Reference.ofPayload (payload : Wire.Value) : Except String Reference := do
  let .obj fields := payload | throw "event reference requires an object"
  let field := fun key => (fields.find? (fun entry => entry.1 == key)).map Prod.snd
  let id := fun key => do
    let some (.num value) := field key
      | throw (invalid key "positive event reference identifier required")
    require (value.exponent == 0 && Reference.validId value.mantissa) key
      "positive event reference identifier required"
    return value.mantissa.toNat
  let some (.str kind) := field "kind" | throw (invalid "kind" "event kind required")
  let kinds : List Kind := [.opened, .closed, .exited, .lost, .degraded, .result, .stalled]
  let some kind := kinds.find? (·.text == kind) | throw (invalid "kind" "event kind required")
  return ⟨← id "event_id", ← id "run_id", ← id "member_id", ← id "fleet_id",
    ← id "director_member_id", kind⟩

private def evidenceFields (backend : String) (version : Option String) (rule : String)
    (seq : UInt64) : List (String × Wire.Value) :=
  [("backend", .str backend), ("native_version", nullable .str version),
    ("rule_id", .str rule), ("screen_seq", natural seq.toNat)]

def evidencePreimage (e : Evidence) : Except String String :=
  Wire.canonical (.obj (evidenceFields e.backend e.nativeVersion e.ruleId e.screenSeq))

def validateEvidence (backend : String) (e : Evidence) :
    Except String Unit := do
  require (!e.backend.isEmpty && e.backend.utf8ByteSize <= 256) "backend"
    "bounded evidence identity required"
  require (e.backend == backend) "evidence.backend" "backend mismatch"
  require (!e.ruleId.isEmpty && e.ruleId.utf8ByteSize <= 256) "rule_id"
    "bounded evidence identity required"
  require (e.nativeVersion.all (fun s => s.utf8ByteSize <= 256)) "native_version"
    "nullable bounded string required"
  let preimage ← evidencePreimage e
  let digest ← Digest.sha256 preimage.toUTF8
  require (e.digest == digest) "evidence_digest" "evidence digest mismatch"

def decodeEvidence (backend : String) (raw : Wire.Value) : Except String Evidence := do
  let .obj fields := raw | throw (invalid "evidence_json" "object required")
  let allowed := ["backend", "native_version", "rule_id", "screen_seq", "evidence_digest"]
  let field := fun key => (fields.find? (fun p => p.1 == key)).map Prod.snd
  require (fields.length == allowed.length && allowed.all (fun key => (field key).isSome))
    "evidence_json" "metadata evidence has exactly its identity fields and digest"
  let some (.str storedBackend) := field "backend"
    | throw (invalid "backend" "bounded evidence identity required")
  let some (.str rule) := field "rule_id"
    | throw (invalid "rule_id" "bounded evidence identity required")
  let version ← match field "native_version" with
    | some .null => pure none
    | some (.str version) => pure (some version)
    | _ => throw (invalid "native_version" "nullable bounded string required")
  let some (.num sequence) := field "screen_seq"
    | throw (invalid "screen_seq" "nonnegative sequence required")
  require (sequence.exponent == 0 && sequence.mantissa >= 0 &&
    sequence.mantissa <= 18446744073709551615) "screen_seq" "nonnegative sequence required"
  let some (.str digest) := field "evidence_digest"
    | throw (invalid "evidence_digest" "evidence digest mismatch")
  let decoded : Evidence := ⟨storedBackend, version, rule, sequence.mantissa.toNat.toUInt64, digest⟩
  validateEvidence backend decoded
  return decoded

private def takeUtf8 (budget : Nat) : List Char → List Char
  | [] => []
  | c :: rest =>
    let n := (String.singleton c).utf8ByteSize
    if n <= budget then c :: takeUtf8 (budget - n) rest else []

private def diagnosticControl (c : Char) : Bool := c.toNat <= 31 || c.toNat == 127

private def diagnosticWhitespace (c : Char) : Bool :=
  let n := c.toNat
  [32, 133, 160, 5760, 8232, 8233, 8239, 8287, 12288].contains n || (8192 <= n && n <= 8202)

def diagnosticText (message : String) : Except String String := do
  let replaced := message.toList.map (fun c => if diagnosticControl c then ' ' else c)
  let trimmed := ((replaced.dropWhile diagnosticWhitespace).reverse.dropWhile diagnosticWhitespace).reverse
  let bounded := String.ofList ((takeUtf8 512 trimmed).reverse.dropWhile diagnosticWhitespace).reverse
  if bounded.isEmpty then throw "a runner diagnostic is a non-empty error message"
  return bounded

def validTimestamp (s : String) : Bool :=
  (Timestamp.parse s).isSome

inductive GapCause where
  | storagePressure | storageRecovered | observerError
  deriving DecidableEq, Repr

def GapCause.text : GapCause → String
  | .storagePressure => "storage_pressure"
  | .storageRecovered => "storage_recovered"
  | .observerError => "observer_error"

inductive EventBody where
  | opened (episode : Nat) (classification : Classification)
  | closed (episode : Nat) (classification : Classification) (reason : CloseReason)
  | exited (exitCode exitSignal : Option Int)
  | lost (runtimePathMissing : Bool)
  | gap (cause : GapCause) (count : Option Int) (startedAt endedAt : Option String)
  | rejected (kind : Kind) (observedAt error : String)
  | result (inputId : Nat) (stage : Stage) (stopCause : Option StopCause)
  | stalled (id : Nat) (blocker : Bool) (waitingSince : String)
  deriving DecidableEq, Repr

def EventBody.kind : EventBody → Kind
  | .opened .. => .opened
  | .closed .. => .closed
  | .exited .. => .exited
  | .lost .. => .lost
  | .gap .. | .rejected .. => .degraded
  | .result .. => .result
  | .stalled .. => .stalled

structure Transition where
  runId : Nat
  eventSeq : Nat
  observedAt : String
  evidence : Evidence
  body : EventBody
  deriving DecidableEq, Repr

private def int64 (value : Int) : Bool :=
  -9223372036854775808 <= value && value <= 9223372036854775807

def validateTransition (runId : Nat) (backend : String)
    (transition : Transition) : Except String Unit := do
  require (transition.runId == runId && transition.eventSeq > 0) "event_seq" "run or sequence mismatch"
  require (validTimestamp transition.observedAt) "observed_at" "RFC 3339 timestamp required"
  validateEvidence backend transition.evidence
  match transition.body with
  | .opened episode _ | .closed episode _ _ =>
    require (episode > 0) "episode_seq" "positive episode required"
  | .exited code signal =>
    require (code.all int64 && signal.all int64 && (code.isSome || signal.isSome)) "cause_json"
      "actual native exit status required"
  | .gap _ count started ended =>
    require (count.all int64) "gap_count" "nullable integer required"
    require (started.all validTimestamp) "gap_started_at" "RFC 3339 timestamp required"
    require (ended.all validTimestamp) "gap_ended_at" "RFC 3339 timestamp required"
  | .rejected _ atTime error =>
    require (validTimestamp atTime) "cause_json.rejected_observed_at" "RFC 3339 timestamp required"
    let clean ← diagnosticText error
    require (error == clean) "cause_json.error" "a sanitized diagnostic text required"
  | .result inputId _ _ =>
    require (inputId > 0) "cause_json" "a delivery result names its input and its stage"
  | .stalled id _ since =>
    require (id > 0) "cause_json" "a stalled record names exactly one waiting input or blocker and its wait start"
    require (validTimestamp since) "waiting_since" "RFC 3339 timestamp required"
  | .lost _ => pure ()

inductive ReceiptState where
  | ready | inProgress | uncertain | accepted
  | settledSubmitted | settledNotSubmitted | settledAbandoned
  deriving DecidableEq, Repr

inductive DeliveryMethod where
  | profile
  deriving DecidableEq, Repr

def DeliveryMethod.text : DeliveryMethod → String
  | .profile => "profile"

inductive DeliveryStatus where
  | queued | held | uncertain | submitted | notSubmitted
  deriving DecidableEq, Repr

def DeliveryStatus.text : DeliveryStatus → String
  | .queued => "queued"
  | .held => "held"
  | .uncertain => "uncertain"
  | .submitted => "submitted"
  | .notSubmitted => "not_submitted"

structure Receipt where
  id : Nat
  runId : Nat
  state : ReceiptState
  deferred : Option (String × String)
  method : Option DeliveryMethod
  reason : Option String
  stopCause : Option StopCause
  deriving DecidableEq, Repr

structure InputRow where
  receipt : Receipt
  operationKey : String
  kind : String
  payloadDigest : String
  createdAt : String
  updatedAt : String
  evidenceRef : Option String
  deriving DecidableEq, Repr

structure Delivery where
  status : DeliveryStatus
  method : Option DeliveryMethod
  reason : Option String
  deriving DecidableEq, Repr

def projectDelivery (r : Receipt) : Except String Delivery := do
  let selectedReason : Except String (Option String) := match r.method, r.reason with
    | some .profile, none => pure none
    | _, _ => throw (invalid "member_input_operations.delivery_method" "unknown stored delivery combination")
  match r.state with
  | .ready =>
    match r.deferred with
    | some (_, reason) =>
      require (r.method.isNone && r.reason.isNone) "member_input_operations.delivery_method"
        "a queued input has no selected method"
      pure ⟨.queued, none, some reason⟩
    | none =>
      require (r.method.isNone && r.reason.isNone) "member_input_operations.delivery_method"
        "a ready input has no selected method"
      pure ⟨.held, none, some "zero_bytes_ready"⟩
  | .settledNotSubmitted =>
    let reason ← if r.method.isNone then pure (some (r.reason.getD "method_unrecorded")) else selectedReason
    pure ⟨.notSubmitted, r.method, reason⟩
  | .inProgress | .uncertain | .accepted | .settledSubmitted | .settledAbandoned =>
    let reason ← selectedReason
    let status := if r.state == .accepted || r.state == .settledSubmitted then
        DeliveryStatus.submitted else .uncertain
    pure ⟨status, r.method, reason⟩

def cachedStage (state : ReceiptState) : Stage :=
  match state with
  | .ready => .zeroBytes
  | .accepted | .settledSubmitted => .submitted
  | _ => .unknown

def resultDue (r : Receipt) : Bool :=
  r.stopCause.isSome ||
    (r.deferred.isSome && r.state != .ready &&
      !(r.state == .settledNotSubmitted && r.method.isNone && r.reason.isNone))

def firstDeliveryResult (r : Receipt) (observed : Stage := .unknown) :
    Except String (Option (Delivery × Stage × Option StopCause)) := do
  let delivery ← projectDelivery r
  if let some cause := r.stopCause then
    require r.method.isSome "delivery_method" "a stopped attempt retains its selection"
    return some (⟨.uncertain, r.method, r.reason⟩, observed, some cause)
  if !resultDue r then return none
  match delivery.status with
  | .submitted => return some (delivery, .submitted, none)
  | .notSubmitted => return some (delivery, if r.method.isNone then .zeroBytes else observed, none)
  | .uncertain => return some (delivery, observed, none)
  | .queued | .held => throw (invalid "delivery" "an attempted delivery result is required")

structure StallWait where
  id : Nat
  blocker : Bool
  sinceTick : Nat
  sinceWall : String
  deriving DecidableEq, Repr

def stepStallWait (previous : Option StallWait) (head blocker : Option Nat)
    (headAttempted interactionOrInsufficientGeometry : Bool) (tick : Nat) (wall : String) :
    Option StallWait :=
  match head, blocker with
  | none, _ => none
  | some _, some id =>
    previous.filter (fun w => w.id == id && w.blocker) <|> some ⟨id, true, tick, wall⟩
  | some id, none =>
    if headAttempted || interactionOrInsufficientGeometry then none
    else previous.filter (fun w => w.id == id && !w.blocker) <|> some ⟨id, false, tick, wall⟩

def stalledAt (wait : StallWait) (now : Nat) : Option EventBody :=
  if now >= wait.sinceTick + 180000 then some (.stalled wait.id wait.blocker wait.sinceWall)
  else none

inductive ArchiveReason where
  | memberInactive | fleetDeleted | directorInactive | headNotReady | duplicateDelivery
  deriving DecidableEq, Repr

inductive Notification where
  | inbox (messageId : Nat)
  | archived (reason : ArchiveReason)
  deriving DecidableEq, Repr

inductive Mode where
  | live | recovery
  deriving DecidableEq, Repr

structure Run where
  owner : Lifecycle.Ownership
  memberId : Nat
  fleetId : Nat
  directorId : Nat
  backend : String
  nativeVersion : Option String
  status : Lifecycle.RunStatus
  endedAt : Option String
  exitCode : Option Int
  recoveryOriginStatus : Option Lifecycle.RunStatus := none
  deriving Repr

structure HistoricalOwnership where
  memberFleet : Nat
  directorFleet : Nat
  recordedDirector : Nat
  memberActive : Bool
  fleetActive : Bool
  directorActive : Bool
  deriving Repr

def historicalArchive (run : Run) (history : HistoricalOwnership) :
    Except String (Option ArchiveReason) := do
  require (history.memberFleet == run.fleetId && history.directorFleet == run.fleetId &&
    history.recordedDirector == run.directorId && run.memberId != run.directorId)
    "member_runs.ownership" "member/fleet/Director mismatch"
  if !history.fleetActive then return some .fleetDeleted
  if !history.memberActive then return some .memberInactive
  if !history.directorActive then return some .directorInactive
  return none

structure Interaction where
  id : Nat
  runId : Nat
  episode : Nat
  classification : Classification
  openedAt : String
  openingEvidence : Evidence
  closed : Option (String × CloseReason)
  deriving DecidableEq, Repr

structure Message where
  id : Nat
  sender : Nat
  recipient : Nat
  text : String
  deriving DecidableEq, Repr

structure Row where
  id : Nat
  original : Transition
  interactionId : Option Nat
  notification : Notification
  payload : String
  publishedDelivery : Option Delivery
  deriving DecidableEq, Repr

structure State where
  run : Run
  interactions : List Interaction
  events : List Row
  messages : List Message
  inputs : List InputRow := []
  deriving Repr

def State.openInteractionIds (state : State) : List Nat :=
  state.interactions.filterMap fun row =>
    if row.runId == state.run.owner.runId && row.closed.isNone then some row.id else none

def State.unresolvedInputIds (state : State) : List Nat :=
  (state.inputs.filterMap fun row =>
    let receipt := row.receipt
    if receipt.runId != state.run.owner.runId then none else
    match receipt.state with
    | .inProgress | .accepted | .uncertain => some receipt.id
    | .ready => if receipt.deferred.isSome then some receipt.id else none
    | _ => none).mergeSort (· ≤ ·)

structure Allocation where
  eventId : Nat
  interactionId : Nat
  messageId : Nat
  deriving Repr

structure Context where
  requestedOwner : Lifecycle.Ownership
  selectedDatabase : Lifecycle.DatabaseIdentity
  mode : Mode
  history : HistoricalOwnership
  receipts : List Receipt
  defaultDatabasePath : Except String String
  allocation : Allocation

private def reviewInstruction :=
  "Verify this event and the current request. Evaluate the operation and its risk. In the Director session's effective auto mode, decide allow or deny; otherwise obtain the user's permission. Submit the selected answer through the request-bound CAFleet response command, or give that complete command to the user. Inspect the native result and continuation afterward."

private def questionInstruction :=
  "Verify this event and the current question. Inspect it for the choices CAFleet can answer and their scope. In the Director session's effective auto mode, choose one of those choices; otherwise obtain the user's choice. Submit it through the request-bound CAFleet response command with that choice, or give that complete command to the user. When the inspection lists no choice, ask the user to answer on the member's native surface. Inspect the native result and continuation afterward."

private def stalledInstruction :=
  "Capture the member's pane. When the composer holds text, submit or clear it with member press keys the capture establishes, or ask the user to clear or submit it on the member's native surface."

private def blockerInstruction :=
  "Inspect the uncertain input and the member's pane, then settle the input with input reconcile from that evidence. The next eligible writer can proceed once the receipt and its independent write protections allow it."

private def inspectAction (run : Run) (defaultPath : Except String String)
    (kind instruction : String) (argv : List String) : Except String Wire.Value := do
  let defaultPath ← defaultPath
  let recordedPath := run.owner.database.canonicalPath
  let args := if recordedPath == defaultPath then argv
    else argv ++ ["--database-url", "sqlite:///" ++ recordedPath]
  return .obj [("kind", .str kind), ("instruction", .str instruction),
    ("inspect_argv", .arr (args.map Wire.Value.str))]

def directorAction (run : Run) (defaultPath : Except String String) (eventId : Nat)
    (interactionId : Option Nat) (body : EventBody) : Except String Wire.Value := do
  match body with
  | .opened _ classification =>
    let some (kind, instruction) := (match classification with
      | .permissionRequest => some ("review_permission_request", reviewInstruction)
      | .question => some ("review_question", questionInstruction)
      | .unknownInteraction => none)
      | return .null
    let some id := interactionId
      | throw (invalid "interaction_id" "an answerable opening requires an interaction")
    require (eventId > 0 && id > 0 && run.directorId > 0) "director_action"
      "allocated positive action identities required"
    inspectAction run defaultPath kind instruction ["cafleet", "permission", "inspect",
      toString id, "--event-id", toString eventId, "--from-member-id", toString run.directorId, "--json"]
  | .stalled id true _ =>
    inspectAction run defaultPath "reconcile_uncertain_input" blockerInstruction
      ["cafleet", "input", "show", toString id, "--json"]
  | .stalled _ false _ =>
    inspectAction run defaultPath "review_stalled_delivery" stalledInstruction
      ["cafleet", "member", "capture", toString run.memberId, "--json"]
  | _ => pure .null

private def cause (kind : String) (rest : List (String × Wire.Value) := []) : String × Wire.Value :=
  ("cause", .obj (("kind", .str kind) :: rest))

private def publishedCause (body : EventBody) (delivery : Delivery) : List (String × Wire.Value) :=
  match body with
  | .result _ _ (some stop) =>
    if delivery.status == .uncertain then [cause stop.text] else []
  | _ => []

def eventPayload (run : Run) (t : Transition) (id : Nat) (interactionId : Option Nat)
    (delivery : Option Delivery) (defaultPath : Except String String) : Except String String := do
  let classification := match t.body with
    | .opened _ c | .closed _ c _ => some c
    | _ => none
  let extra ← match t.body with
    | .opened .. => pure []
    | .closed _ _ reason => pure [("close_reason", .str reason.text)]
    | .exited code signal =>
      pure [cause "native_exit" [("exit_code", nullable integer code), ("exit_signal", nullable integer signal)]]
    | .lost pathMissing => pure [cause (if pathMissing then "runtime_path_missing" else "monitor_lost")]
    | .gap kind count started ended =>
      pure [cause kind.text [("gap_count", nullable integer count),
        ("gap_started_at", nullable .str started), ("gap_ended_at", nullable .str ended)]]
    | .rejected kind atTime error =>
      pure [cause "event_rejected" [("rejected_kind", .str kind.text),
        ("rejected_observed_at", .str atTime), ("error", .str error)]]
    | .result inputId stage _ =>
      let some d := delivery | throw (invalid "payload_json.delivery" "delivery projection required")
      pure (publishedCause t.body d ++ [("input_id", natural inputId), ("delivery",
        .obj [("status", .str d.status.text), ("method", nullable (fun m => .str m.text) d.method),
          ("reason", nullable .str d.reason)]), ("stage", .str stage.text)])
    | .stalled inputId blocker since =>
      pure [("input_id", if blocker then .null else natural inputId),
        ("blocked_by_input_id", if blocker then natural inputId else .null), ("waiting_since", .str since)]
  let action ← directorAction run defaultPath id interactionId t.body
  let e := t.evidence
  let common := [("event_id", natural id), ("run_id", natural t.runId),
    ("event_seq", natural t.eventSeq), ("member_id", natural run.memberId),
    ("fleet_id", natural run.fleetId), ("director_member_id", natural run.directorId),
    ("kind", .str t.body.kind.text), ("interaction_id", nullable natural interactionId),
    ("classification", nullable (fun c => .str c.text) classification),
    ("observed_at", .str t.observedAt),
    ("source", .str (if classification.isSome then "runner_screen" else "runner_lifecycle")),
    ("evidence", .obj (evidenceFields e.backend e.nativeVersion e.ruleId e.screenSeq ++
      [("evidence_digest", .str e.digest)]))]
  let encoded ← Wire.encode (.obj (common ++ extra ++ [("director_action", action)]))
  require (encoded.utf8ByteSize <= 16384) "payload_json" "complete payload exceeds bound"
  return encoded

private def applyInteraction (state : State) (t : Transition) (newId : Nat) :
    Except String (Option Nat × List Interaction) := do
  let own := state.interactions.filter (fun i => i.runId == t.runId)
  match t.body with
  | .opened episode classification =>
    require (own.all (fun i => i.episode < episode)) "episode_seq" "episode sequence is not increasing"
    require (!own.any (fun i => i.closed.isNone)) "interaction_id" "another interaction is open"
    require (newId > 0 && !state.interactions.any (fun i => i.id == newId)) "interaction_id"
      "new interaction identity required"
    let entry : Interaction := ⟨newId, t.runId, episode, classification, t.observedAt, t.evidence, none⟩
    return (some newId, state.interactions ++ [entry])
  | .closed episode classification reason =>
    let some entry := own.find? (fun i => i.episode == episode)
      | throw (invalid "interaction_id" "interaction episode missing")
    require (entry.classification == classification && entry.closed.isNone) "interaction_id"
      "episode is closed or classification changed"
    let updated := state.interactions.map (fun i =>
      if i.id == entry.id then {i with closed := some (t.observedAt, reason)} else i)
    return (some entry.id, updated)
  | _ => return (none, state.interactions)

private def lookupReceipt (receipts : List Receipt) (id : Nat) : Except String Receipt :=
  match receipts.find? (fun r => r.id == id) with
  | some receipt => .ok receipt
  | none => .error s!"Input {id} not found"

private def requireResultReceipt (r : Receipt) (runId : Nat) : Except String Unit := do
  require (r.runId == runId && (r.deferred.isSome || r.stopCause.isSome)) "input_id"
    "delivery results describe this run's deferred or stopped ordinary inputs"

private def deliveryFields (t : Transition) (receipts : List Receipt) :
    Except String (Option Delivery × Bool) := do
  match t.body with
  | .result id stage stop =>
    let r ← lookupReceipt receipts id
    requireResultReceipt r t.runId
    let some (delivery, expectedStage, expectedCause) ← firstDeliveryResult r stage
      | throw (invalid "input_id" "the input has no publishable first result")
    require (stage == expectedStage && stop == expectedCause) "event_seq" "conflicting original transition"
    return (some delivery, false)
  | .stalled id blocker _ =>
    let r ← lookupReceipt receipts id
    if blocker then
      require (r.runId == t.runId) "blocked_by_input_id" "a stalled blocker is an input of this run"
    else
      require (r.runId == t.runId && r.deferred.isSome) "input_id"
        "a stalled head is a queued ordinary input of this run"
    return (none, !blocker && r.state != .ready)
  | _ => return (none, false)

private def deliveryKey : EventBody → Option (Kind × Nat × Bool)
  | .result id .. => some (.result, id, false)
  | .stalled id blocker _ => some (.stalled, id, blocker)
  | _ => none

def submittedResultCommitted (receipt : Receipt) (events : List Row) : Bool :=
  let first := (events.filter fun row =>
    row.original.runId == receipt.runId &&
      deliveryKey row.original.body == some (.result, receipt.id, false)).head?
  first.any fun row =>
    row.original.body == .result receipt.id .submitted none &&
      receipt.method.isSome && receipt.stopCause.isNone &&
      row.publishedDelivery == some ⟨.submitted, receipt.method, receipt.reason⟩

private def sameDelivery (t : Transition) (old : Row) : Bool :=
  t.runId == old.original.runId && (deliveryKey t.body).isSome &&
    deliveryKey t.body == deliveryKey old.original.body

def validateRead (state : State) (context : Context) (row : Row) :
    Except String Row := do
  let _ ← historicalArchive state.run context.history
  let t := row.original
  validateTransition state.run.owner.runId state.run.backend t
  let checked ← match t.body with
    | .result id stage stop =>
      let input ← lookupReceipt context.receipts id
      requireResultReceipt input t.runId
      let hasReconciliationEvidence := state.inputs.any fun stored =>
        stored.receipt == input &&
          stored.evidenceRef.any (fun evidence => !evidence.toList.all Backend.whitespace)
      if input.state == .settledNotSubmitted && input.deferred.isSome &&
          input.method.isNone && input.reason.isNone then
        require hasReconciliationEvidence "evidence_ref"
          "an explicitly cancelled queue entry requires reconciliation evidence"
      let current ← firstDeliveryResult input stage
      let some published := row.publishedDelivery
        | throw (invalid "payload_json.delivery" "delivery projection required")
      let dispositionChanged := input.state == .settledNotSubmitted || input.state == .settledAbandoned
      let sameSelection := published.method == input.method && published.reason == input.reason
      let previouslySubmitted := published.status == .submitted && stage == .submitted &&
        input.deferred.isSome && input.stopCause.isNone && input.method.isSome &&
        dispositionChanged && sameSelection && hasReconciliationEvidence
      let previouslyUncertain := published.status == .uncertain && input.deferred.isSome &&
        input.state != .ready && input.method.isSome && sameSelection
      let projection ← projectDelivery input
      let legacyCancellation := published.status == .notSubmitted && stage == .zeroBytes &&
        projection == published
      let same := current == some (published, stage, stop) || previouslySubmitted ||
        previouslyUncertain || legacyCancellation
      require same "payload_json.delivery" "delivery must match the input receipt's settled result"
      require (stop == (if published.status == .uncertain then input.stopCause else none))
        "payload_json" "stored payload does not match its event"
      pure (some published)
    | _ =>
      let (d, _) ← deliveryFields t context.receipts
      pure d
  match t.body with
  | .opened episode c | .closed episode c _ =>
    require (state.interactions.any (fun i => some i.id == row.interactionId &&
      i.runId == t.runId && i.episode == episode && i.classification == c)) "interaction_id"
      "event/interaction association mismatch"
  | _ =>
    require row.interactionId.isNone "interaction_id" "run-level events have no interaction"
  let rederived ← eventPayload state.run t row.id row.interactionId checked context.defaultDatabasePath
  let parsed ← Wire.parseOrdered row.payload
  let actual ← Wire.canonical parsed
  let expected ← Wire.parseOrdered rederived >>= Wire.canonical
  require (actual == expected) "payload_json" "stored payload does not match its event"
  match row.notification with
  | .archived _ => return row
  | .inbox id =>
    let stored ← Wire.encode parsed
    require (state.messages.any (fun m => m.id == id && m.sender == state.run.memberId &&
      m.recipient == state.run.directorId && m.text == stored))
      "message_id" "event/message association mismatch"
    return row

def persist (state : State) (context : Context) (transition : Transition) :
    Except String (State × Row × Bool) := do
  let run := state.run
  require (run.owner == context.requestedOwner) "member_runs.owner" "stale ownership token"
  require (run.owner.database == context.selectedDatabase) "member_runs.database_identity_json"
    "database identity changed"
  let historical ← historicalArchive run context.history
  validateTransition run.owner.runId run.backend transition
  require (context.mode != .recovery || run.owner.kind == .reconciler) "owner_kind"
    "recovery requires reconciler ownership"
  let current := state.events.filter (fun row => row.original.runId == transition.runId)
  if let some row := current.find? (fun row => row.original.eventSeq == transition.eventSeq) then
    let row ← validateRead state context row
    require (row.original == transition) "event_seq" "conflicting original transition"
    return (state, row, false)
  require (context.mode == .recovery || !run.status.terminal) "member_runs.status"
    "terminal runs accept only committed retries or owned recovery"
  require (transition.body.kind != .lost || context.mode == .recovery) "kind"
    "observer loss requires explicit recovery ownership"
  require (context.mode == .recovery || (historical.isNone && run.owner.kind == .runner))
    "notification_state" "live notification requires active runner ownership"
  let duplicate := current.find? (sameDelivery transition)
  let (delivery, headNotReady) ← match transition.body, duplicate with
    | .result _ _ stop, some original => do
      let original ← validateRead state context original
      let .result _ _ originalStop := original.original.body
        | throw (invalid "event_seq" "duplicate result requires an earlier result")
      require (stop == originalStop) "event_seq" "conflicting original transition"
      pure (original.publishedDelivery, false)
    | _, _ => deliveryFields transition context.receipts
  let archived := historical <|>
    (if duplicate.isSome then some .duplicateDelivery
     else if headNotReady then some .headNotReady else none)
  let latest := current.foldl (fun seq row => max seq row.original.eventSeq) 0
  require (transition.eventSeq == latest + 1) "event_seq" "event sequence is not the run's next value"
  let ids := context.allocation
  let (interactionId, interactions) ← applyInteraction state transition ids.interactionId
  require (ids.eventId > 0 && !state.events.any (fun row => row.id == ids.eventId)) "event_id"
    "new event identity required"
  let payload ← eventPayload run transition ids.eventId interactionId delivery context.defaultDatabasePath
  let (notification, messages) ← match archived with
    | some reason => pure (Notification.archived reason, state.messages)
    | none => do
      require (ids.messageId > 0 && !state.messages.any (fun m => m.id == ids.messageId)) "message_id"
        "new message identity required"
      let message : Message := ⟨ids.messageId, run.memberId, run.directorId, payload⟩
      pure (.inbox ids.messageId, state.messages ++ [message])
  let row : Row := ⟨ids.eventId, transition, interactionId, notification, payload, delivery⟩
  let updatedRun := match transition.body with
    | .exited code _ => {run with status := .exited, endedAt := some transition.observedAt, exitCode := code}
    | _ => run
  let updated := {
    state with
    run := updatedRun
    interactions := interactions
    events := state.events ++ [row]
    messages := messages
  }
  let checked ← validateRead updated context row
  return (updated, checked, true)

def rejection (run : Run) (original : Transition) (observedAt message : String) :
    Except String Transition := do
  let error ← diagnosticText message
  let fields := evidenceFields run.backend run.nativeVersion "runner-lifecycle" original.evidence.screenSeq
  let preimage ← Wire.canonical (.obj fields)
  let digest ← Digest.sha256 preimage.toUTF8
  return {
    original with
    observedAt := observedAt
    evidence := ⟨run.backend, run.nativeVersion, "runner-lifecycle", original.evidence.screenSeq, digest⟩
    body := .rejected original.body.kind original.observedAt error
  }

def lifecycleEvidence (run : Run) (rule : String) (screenSeq : UInt64) : Except String Evidence := do
  let fields := evidenceFields run.backend run.nativeVersion rule screenSeq
  let preimage ← Wire.canonical (.obj fields)
  let digest ← Digest.sha256 preimage.toUTF8
  let e : Evidence := ⟨run.backend, run.nativeVersion, rule, screenSeq, digest⟩
  validateEvidence run.backend e
  return e

def settleLostDeferred (runId : Nat) (receipts : List Receipt) : List Receipt :=
  receipts.map (fun r =>
    if r.runId == runId && r.state == .ready && r.deferred.isSome then
      {r with state := .settledNotSubmitted, method := none, reason := some "runner_lost"}
    else r)

def unpublishedResults (state : State) (receipts : List Receipt) : Except String (List EventBody) := do
  let runId := state.run.owner.runId
  let candidates := receipts.filter (fun r => r.runId == runId && resultDue r &&
    !state.events.any (fun event => event.original.runId == runId &&
      deliveryKey event.original.body == some (.result, r.id, false)))
  (candidates.mergeSort (fun a b => a.id <= b.id)).filterMapM fun r => do
    let result ← firstDeliveryResult r
    return result.map fun (_, stage, stop) => .result r.id stage stop

structure RecoveryPlan where
  terminal : Lifecycle.RunStatus
  records : List EventBody
  receipts : List Receipt
  cleanupDiagnostic : Option String
  deriving Repr

def planRecovery (state : State) (receipts : List Receipt)
    (missingPath : Bool) : Except String RecoveryPlan := do
  let runId := state.run.owner.runId
  let terminalEvents := state.events.filterMap fun row =>
    if row.original.runId != runId then none
    else match row.original.body with
      | .exited .. => some (row.original.eventSeq, Lifecycle.RunStatus.exited)
      | .lost _ => some (row.original.eventSeq, .lost)
      | _ => none
  let outcome := Lifecycle.terminalOutcome terminalEvents state.run.recoveryOriginStatus state.run.status
  let records := if outcome.isSome then [] else
    let openEpisode := state.interactions.find? (fun i => i.runId == runId && i.closed.isNone)
    (openEpisode.toList.map (fun i => EventBody.closed i.episode i.classification .monitorLost)) ++
      [.lost missingPath]
  let settled := settleLostDeferred runId receipts
  let results ← unpublishedResults state settled
  return ⟨outcome.getD .lost, records ++ results, settled,
    if missingPath then some "runtime_path_missing" else none⟩

structure RecoveryWrite where
  observedAt : String
  ids : Allocation
  deriving Repr

def databaseOnlyRecovery (state : State) (context : Context) (observed : Lifecycle.RecoveryEvidence)
    (nextOwner : Lifecycle.ProcessIdentity)
    (writes : List RecoveryWrite) (endedAt : String) :
    Except String (State × List Receipt × Option String) := do
  require (context.selectedDatabase == state.run.owner.database) "member_runs.database_identity_json"
    "database identity changed"
  require (observed.status == state.run.status) "member_runs.status" "recovery ownership changed before CAS"
  let action ← Lifecycle.recoveryAction observed
  if action == .recovered then return (state, context.receipts, none)
  require (action == .databaseOnlyTakeover) "member_runs.owner" "missing-path recovery requires verified owner loss"
  let owner ← Lifecycle.takeover context.requestedOwner state.run.owner nextOwner action
  let plan ← planRecovery state context.receipts true
  let origin := state.run.recoveryOriginStatus <|> some state.run.status
  let recovering := {state with run := {state.run with owner, status := .recovering, recoveryOriginStatus := origin}}
  require (plan.records.length == writes.length) "event_seq" "recovery event observations do not match the records"
  let current := state.events.filter (fun row => row.original.runId == owner.runId)
  let first := current.foldl (fun seq row => max seq row.original.eventSeq) 0
  let mut changed := recovering
  let mut sequence := first + 1
  let evidence ← lifecycleEvidence changed.run "runtime-recovery" 0
  for (body, write) in plan.records.zip writes do
    let transitionEvidence ← match body with
      | .closed episode _ _ =>
        let some opening := state.interactions.find? (fun i => i.runId == owner.runId && i.episode == episode)
          | throw "pending recovery interaction missing"
        pure opening.openingEvidence
      | _ => pure evidence
    let transition : Transition := ⟨owner.runId, sequence, write.observedAt, transitionEvidence, body⟩
    let recoveryContext := {
      context with
      requestedOwner := owner
      mode := .recovery
      receipts := plan.receipts
      allocation := write.ids
    }
    let (after, _, fresh) ← persist changed recoveryContext transition
    require fresh "event_seq" "missing-path recovery requires fresh transitions"
    changed := after
    sequence := sequence + 1
  let run := {changed.run with status := plan.terminal, endedAt := changed.run.endedAt <|> some endedAt}
  let inputs := changed.inputs.map (fun input =>
    match plan.receipts.find? (fun receipt => input.receipt.id == receipt.id) with
    | some receipt => {input with receipt}
    | none => input)
  return ({changed with run := run, inputs := inputs}, plan.receipts, plan.cleanupDiagnostic)

inductive WriteFailure where
  | busy | locked | deadline | ioErr | full | cantOpen | noMem | readOnly | protocol
  | permanent (cause : String)
  deriving DecidableEq, Repr

def WriteFailure.transient : WriteFailure → Bool
  | .permanent _ => false
  | _ => true

structure Writer where
  queue : List Transition
  retryAt : Nat
  attempts : Nat
  gapCount : Nat
  gapStarted : Option Nat
  unsaved : Nat
  fenced : Bool
  writerDiagnostic : Option String
  deriving Repr

def backoffMs (attempt : Nat) : Nat :=
  min 2000 (100 * 2 ^ min attempt 5)

def writeDeadline (now : Nat) (shutdown : Option Nat) : Nat :=
  shutdown.elim (now + 5000) (min (now + 5000))

def writeHoldsInput (writer : Writer) : Bool :=
  writer.fenced || writer.gapStarted.isSome || writer.writerDiagnostic.isSome

def enqueue (writer : Writer) (now : Nat) (transition : Transition) (retained : Bool := false) : Writer × Bool :=
  if writer.fenced || writer.writerDiagnostic.isSome || (writer.gapStarted.isSome && !retained) then (writer, false)
  else if writer.queue.length >= 64 then
    ({
      writer with
      gapStarted := writer.gapStarted <|> some now
      gapCount := if writer.gapStarted.isSome then writer.gapCount + 1 else 1
      writerDiagnostic := some "runtime observation channel is full or unavailable"
    }, false)
  else ({writer with queue := writer.queue ++ [transition]}, true)

inductive WriterEffect where
  | commitNext | retrySame | replaceSameSlot | fenceAndCount
  deriving DecidableEq, Repr

def writeEffect (isReplacement : Bool) (result : Except WriteFailure Unit) : WriterEffect :=
  match result with
  | .ok _ => .commitNext
  | .error failure =>
    if failure.transient then .retrySame else
      if isReplacement then .fenceAndCount else .replaceSameSlot

def writeRetry (w : Writer) (now : Nat) (diagnostic : String) : Except String Writer := do
  let message ← diagnosticText diagnostic
  return {
    w with
    retryAt := now + backoffMs w.attempts
    attempts := w.attempts + 1
    writerDiagnostic := some message
  }

def fenceWriter (w : Writer) (now : Nat) (cause : String) : Except String Writer := do
  let text ← diagnosticText ("event writer fenced: " ++ cause)
  return {
    w with
    queue := []
    fenced := true
    unsaved := w.unsaved + w.queue.length
    writerDiagnostic := some text
    gapStarted := w.gapStarted <|> some now
  }

def WriteFailure.text : WriteFailure → String
  | .busy => "SQLITE_BUSY" | .locked => "SQLITE_LOCKED" | .deadline => "deadline expired"
  | .ioErr => "SQLITE_IOERR" | .full => "SQLITE_FULL" | .cantOpen => "SQLITE_CANTOPEN"
  | .noMem => "SQLITE_NOMEM" | .readOnly => "SQLITE_READONLY" | .protocol => "SQLITE_PROTOCOL"
  | .permanent cause => cause

structure CommitObservation where
  responseAt : Nat
  response : Except WriteFailure Unit
  deriving Repr

structure WorkerStep where
  state : State
  writer : Writer
  effect : WriterEffect
  replacement : Option Transition
  deriving Repr

private def attemptWrite (state : State) (context : Context) (transition : Transition)
    (now deadline : Nat) (observed : CommitObservation) : Except WriteFailure State := do
  if observed.responseAt < now || observed.responseAt >= deadline then throw .deadline
  let (updated, _, _) ← (persist state context transition).mapError WriteFailure.permanent
  observed.response
  return updated

def serviceWriter (state : State) (writer : Writer) (context : Context) (now : Nat)
    (shutdown : Option Nat) (first : CommitObservation)
    (replacement : Option CommitObservation) (wall : String) : Except String WorkerStep := do
  if writer.fenced then throw "event writer is fenced"
  if now < writer.retryAt then throw "event writer retry is not due"
  let transition :: rest := writer.queue | throw "event writer has no transition to persist"
  let stopped := match transition.body with | .rejected .. => true | _ => false
  let clearBackoff := {writer with queue := rest, attempts := 0, retryAt := 0, writerDiagnostic := none}
  match attemptWrite state context transition now (writeDeadline now shutdown) first with
  | .ok updated => return ⟨updated, clearBackoff, .commitNext, none⟩
  | .error failure =>
    if failure.transient then
      let retained ← writeRetry writer now failure.text
      return ⟨state, retained, .retrySame, none⟩
    if stopped then
      let fenced ← fenceWriter writer now failure.text
      return ⟨state, fenced, .fenceAndCount, none⟩
    let rejected ← rejection state.run transition wall failure.text
    let some second := replacement | throw "event writer replacement response unavailable"
    let retryFrom := max now first.responseAt
    match attemptWrite state context rejected retryFrom (writeDeadline retryFrom shutdown) second with
    | .ok updated => return ⟨updated, clearBackoff, .replaceSameSlot, some rejected⟩
    | .error next =>
      if next.transient then
        let retained ← writeRetry {writer with queue := rejected :: rest} retryFrom next.text
        return ⟨state, retained, .retrySame, some rejected⟩
      let fenced ← fenceWriter writer retryFrom next.text
      return ⟨state, fenced, .fenceAndCount, some rejected⟩

structure Diagnostic where
  source : String
  message : String
  count : Nat
  firstAt : String
  lastAt : String
  deriving DecidableEq, Repr

structure DiagnosticBuffer where
  entries : List Diagnostic
  dropped : Nat
  retryAt : Nat
  deriving Repr

private def Diagnostic.merge (before after : Diagnostic) : Diagnostic :=
  {before with
    count := before.count + after.count
    firstAt := min before.firstAt after.firstAt
    lastAt := max before.lastAt after.lastAt}

private def mergeDiagnostic (entries : List Diagnostic) (next : Diagnostic) : List Diagnostic :=
  match entries with
  | [] => [next]
  | held :: rest =>
    if held.source == next.source && held.message == next.message then held.merge next :: rest
    else held :: mergeDiagnostic rest next

private def diagnosticCount (entries : List Diagnostic) : Nat :=
  entries.foldl (fun sum e => sum + e.count) 0

private def boundDiagnostics (entries : List Diagnostic) (dropped retryAt : Nat) : DiagnosticBuffer :=
  let excess := entries.length - 32
  ⟨entries.drop excess, dropped + diagnosticCount (entries.take excess), retryAt⟩

def bufferDiagnostic (buffer : DiagnosticBuffer) (source message atTime : String) :
    Except String DiagnosticBuffer := do
  let clean ← diagnosticText message
  let next : Diagnostic := ⟨source, clean, 1, atTime, atTime⟩
  return boundDiagnostics (mergeDiagnostic buffer.entries next) buffer.dropped buffer.retryAt

def flushDiagnostics (buffer : DiagnosticBuffer) (now : Nat)
    (result : Except WriteFailure Unit) (during : DiagnosticBuffer := ⟨[], 0, 0⟩) : DiagnosticBuffer :=
  match result with
  | .ok () => {during with retryAt := now}
  | .error failure =>
    let dropped := buffer.dropped + during.dropped
    if failure.transient then
      boundDiagnostics (during.entries.foldl mergeDiagnostic buffer.entries) dropped (now + 1000)
    else {during with dropped := dropped + diagnosticCount buffer.entries, retryAt := now + 1000}

def diagnosticFlushDeadline (now : Nat) (shutdown : Option Nat) : Nat :=
  shutdown.elim (now + 500) (min (now + 500))

structure StoredDiagnostic where
  id : Nat
  runId : Nat
  item : Diagnostic
  deriving DecidableEq, Repr

def diagnosticStderr (source : String) (isTerminal : Bool) (message : String) : Option String :=
  if source == "preview_sweep" && isTerminal then none else some ("member runtime: " ++ message ++ "\n")

def persistDiagnostics (existing : List StoredDiagnostic) (nextId runId : Nat)
    (buffer : DiagnosticBuffer) (wall : String) : List StoredDiagnostic × Nat := Id.run do
  let additions := if buffer.dropped == 0 then buffer.entries else
    buffer.entries ++ [⟨"event_writer", s!"diagnostic buffer overflow: {buffer.dropped} entries dropped",
      1, wall, wall⟩]
  let mut rows := existing
  let mut sequence := nextId
  for addition in additions do
    let same := fun (row : StoredDiagnostic) =>
      row.runId == runId && row.item.source == addition.source && row.item.message == addition.message
    if rows.any same then
      rows := rows.map (fun row => if same row then
        {row with item := row.item.merge addition}
        else row)
    else
      rows := rows ++ [⟨sequence, runId, addition⟩]
      sequence := sequence + 1
  let rank := fun (a b : StoredDiagnostic) =>
    a.item.lastAt > b.item.lastAt || (a.item.lastAt == b.item.lastAt && a.id >= b.id)
  let own := ((rows.filter (fun row => row.runId == runId)).mergeSort rank).take 256
  return (rows.filter (fun row => row.runId != runId) ++ own, sequence)

inductive ComposerFailure where
  | expiredComparison | unconfirmedVerification | unsupportedLayout | ambiguousLayout
  deriving DecidableEq, Repr

structure ComposerDiagnostic where
  inputId : Nat
  role : String
  backend : String
  mux : String
  phase : String
  stage : Stage
  layout : String
  cursor : String
  before : String
  after : String
  framing : String
  counts : Option (Nat × Nat)
  settleMs : Nat
  cause : String

def composerDiagnostic (reason : ComposerFailure) (d : ComposerDiagnostic)
    (retainedNewline : Bool) : Except String String := do
  let layoutHold : String → String × Stage × String × String × String × Option (Nat × Nat) × String :=
    fun classification => ("admission", .zeroBytes, "unknown", classification, "unknown", none, "composer_busy")
  let (phase, stage, before, after, framing, counts, cause) := match reason with
    | ComposerFailure.unsupportedLayout => layoutHold "unsupported_layout"
    | ComposerFailure.ambiguousLayout => layoutHold "ambiguous_layout"
    | ComposerFailure.expiredComparison => (d.phase, d.stage, d.before, d.after, d.framing, d.counts, d.cause)
    | ComposerFailure.unconfirmedVerification =>
      let after := if retainedNewline then "literal_with_trailing_newline" else d.after
      (d.phase, d.stage, d.before, after, d.framing, d.counts, d.cause)
  let heading := s!"composer input={d.inputId} role={d.role} backend={d.backend} mux={d.mux} phase={phase} stage={stage.text} layout={d.layout} cursor={d.cursor} before={before} after={after} framing={framing}"
  let lengths := counts.elim "" (fun (bytes, scalars) => s!" bytes={bytes} scalars={scalars}")
  diagnosticText (heading ++ lengths ++ s!" settle_ms={d.settleMs} cause={cause}")

theorem permanentReplacementFences (cause : String) :
    writeEffect true (.error (.permanent cause)) = .fenceAndCount := rfl

theorem writeDoesNotExtendShutdown (now shutdown : Nat) :
    writeDeadline now (some shutdown) ≤ shutdown := Nat.min_le_right ..

attribute [spec_entry] evidencePreimage validateEvidence diagnosticText validTimestamp validateTransition
  projectDelivery cachedStage stoppedWriteCause resultDue stepStallWait stalledAt historicalArchive
  directorAction eventPayload validateRead persist rejection WriteFailure.transient backoffMs writeDeadline
  writeHoldsInput enqueue writeEffect writeRetry fenceWriter bufferDiagnostic flushDiagnostics
  diagnosticFlushDeadline permanentReplacementFences writeDoesNotExtendShutdown decodeEvidence
  lifecycleEvidence settleLostDeferred unpublishedResults planRecovery databaseOnlyRecovery serviceWriter
  diagnosticStderr persistDiagnostics composerDiagnostic firstDeliveryResult submittedResultCommitted

end Events

attribute [guide_entry] Events.evidencePreimage Events.validateEvidence Events.decodeEvidence
  Events.validateTransition Events.validateRead Events.resultDue Events.unpublishedResults
  Events.stepStallWait Events.stalledAt Events.WriteFailure.transient Events.backoffMs
  Events.composerDiagnostic Events.projectDelivery Events.cachedStage Events.stoppedWriteCause
  Events.firstDeliveryResult Events.submittedResultCommitted
