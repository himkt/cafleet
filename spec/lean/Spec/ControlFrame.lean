import Spec.Backend
import Spec.Events

namespace ControlFrame

abbrev Value := Wire.Value
abbrev Fields := List (String × Value)

def maxBody : Nat := 65536

private def maxWord : Nat := 18446744073709551615
private def maxId : Nat := 9223372036854775807

private def require (condition : Bool) (reason : String) : Except String Unit :=
  unless condition do throw reason

@[spec_entry] def splitFrame (bytes : ByteArray) : Except String (ByteArray × ByteArray) := do
  require (bytes.size ≥ 4) "truncated control frame"
  let header := bytes.extract 0 4
  let length := header.data.foldl (fun n byte => n * 256 + byte.toNat) 0
  require (length ≤ maxBody) "control frame exceeds size limit"
  let last := length + 4
  require (bytes.size ≥ last) "truncated control frame"
  return (bytes.extract 4 last, bytes.extract last bytes.size)

private def fields : Value → Except String Fields
  | .obj entries => pure entries
  | _ => throw "malformed control request object"

private def field (entries : Fields) (name : String) : Except String Value :=
  match entries.lookup name with
  | some value => pure value
  | none => throw s!"missing control field {name}"

private def exact (entries : Fields) (names : List String) : Except String Unit :=
  require (entries.length == names.length && (entries.map Prod.fst).all names.contains)
    "control object requires its exact fields"

private def ordered (entries : Fields) (names : List String) : Except String Unit :=
  require (entries.map Prod.fst == names) "control object requires its exact ordered fields"

private def text : Value → Except String String
  | .str value => pure value
  | _ => throw "control string required"

private def flag : Value → Except String Bool
  | .bool value => pure value
  | _ => throw "control boolean required"

private def array : Value → Except String (List Value)
  | .arr values => pure values
  | _ => throw "control array required"

private def integer (low high : Int) : Value → Except String Int
  | .num value => do
    require (value.exponent == 0 && low ≤ value.mantissa && value.mantissa ≤ high)
      "control integer outside its range"
    return value.mantissa
  | _ => throw "control integer required"

private def nat (low high : Nat) (value : Value) : Except String Nat :=
  Int.toNat <$> integer low high value

private def id := nat 1 maxId
private def word := nat 0 maxWord

private def nullable (decode : Value → Except String α) : Value → Except String (Option α)
  | .null => pure none
  | value => some <$> decode value

private def read (entries : Fields) (name : String) (decode : Value → Except String α) :
    Except String α := (field entries name >>= decode).mapError (fun reason => s!"{name}: {reason}")

private def choose (domain : List String) (value : Value) : Except String String := do
  let name ← text value
  require (domain.contains name) s!"unknown control value {repr name}"
  return name

private def nonblank (value : String) : Bool := !value.toList.all Backend.whitespace

private def noControls (value : String) : Bool :=
  value.toList.all (fun c => c.toNat > 31 && c.toNat != 127)

def validateEvidenceReference (value : String) : Except String Unit :=
  require (nonblank value && value.utf8ByteSize ≤ 2048 && noControls value)
    "a nonblank evidence reference of 1-2048 UTF-8 bytes without control characters is required"

private def hex (length : Nat) (value : String) : Bool :=
  value.utf8ByteSize == length && value.toList.all (fun c => c.isDigit || ('a' ≤ c && c ≤ 'f'))

private def verifyVersion (root : Fields) : Except String Unit :=
  match read root "protocol_version" (nat 1 1) with
  | .ok _ => pure ()
  | .error _ => throw "control frame requires integer protocol_version 1"

private def decodeBody (bytes : ByteArray) (request : Bool) : Except String Fields := do
  let (body, rest) ← splitFrame bytes
  require rest.isEmpty "trailing bytes after control frame"
  let value ← (Wire.decodeUtf8 body >>= Wire.parseOrdered).mapError
    (fun reason =>
      if request && (reason.splitOn "duplicate JSON object key").length == 1 then
        "malformed control request object"
      else "malformed or duplicate control JSON fields")
  let root ← (fields value).mapError (fun reason =>
    if request then reason else "control frame requires integer protocol_version 1")
  verifyVersion root
  return root

@[spec_entry] def encodeFrame (value : Value) : Except String ByteArray := do
  verifyVersion (← fields value)
  let body := (← Wire.encode value).toUTF8
  let length := body.size
  require (length ≤ maxBody) "control frame exceeds size limit"
  let header := #[((length / 16777216) % 256).toUInt8, ((length / 65536) % 256).toUInt8,
    ((length / 256) % 256).toUInt8, (length % 256).toUInt8]
  return ByteArray.mk header ++ body

structure Identity where
  database : String
  fleetId : Nat
  memberId : Nat
  directorId : Nat
  runId : Nat
  ownerEpoch : Nat
  launchNonce : String
  deriving BEq, Repr

structure Request where
  kind : String
  identity : Identity
  expiration : Option Nat
  fields : Fields
  deriving Repr

inductive Reply where
  | result (value : Value)
  | remoteError (text : String)
  deriving Repr

private def databaseIdentity (value : Value) : Except String String := do
  let data ← fields value
  exact data ["canonical_path", "instance_id", "device", "inode"]
  require ((← read data "canonical_path" text).startsWith "/") "absolute canonical path required"
  require (hex 32 (← read data "instance_id" text)) "invalid database instance ID"
  let _ ← read data "device" word
  let _ ← read data "inode" word
  Wire.canonical value

private def decodeIdentity (value : Value) : Except String Identity := do
  let entries ← fields value
  exact entries ["database_identity_json", "fleet_id", "member_id", "director_member_id", "run_id",
    "owner_epoch", "launch_nonce"]
  let database ← read entries "database_identity_json" databaseIdentity
  let nonce ← read entries "launch_nonce" text
  require (hex 64 nonce) "invalid control launch nonce"
  return ⟨database, ← read entries "fleet_id" id, ← read entries "member_id" id,
    ← read entries "director_member_id" id, ← read entries "run_id" id,
    ← read entries "owner_epoch" id, nonce⟩

private def choiceId (value : Value) : Except String String := do
  let label ← text value
  let components := label.splitOn "-"
  require (label.utf8ByteSize ≤ 64 && components.all (fun segment => !segment.isEmpty &&
    segment.toList.all (fun c => c.isDigit || ('a' ≤ c && c ≤ 'z'))))
    "control choice requires the choice-id shape"
  return label

private def decisions := ["allow", "deny"]
private def dispositions := ["submitted", "not_submitted", "abandoned_uncertain"]
private def inputStates := ["ready", "in_progress", "accepted", "uncertain", "settled"]

private inductive AnswerKey where
  | decision (value : String)
  | choice (value : String)
  deriving BEq

private def requestAnswer (entries : Fields) (base : List String) : Except String AnswerKey := do
  match entries.lookup "decision", entries.lookup "choice" with
  | some value, none =>
    exact entries (base ++ ["decision"])
    AnswerKey.decision <$> choose decisions value
  | none, some value =>
    exact entries (base ++ ["choice"])
    AnswerKey.choice <$> choiceId value
  | _, _ => throw "control answer requires exactly one decision or choice"

private def verifyOperationKey (entries : Fields) : Except String Unit :=
  do require (nonblank (← read entries "operation_key" text)) "a nonblank operation key is required"

private def verifyInputRequest (entries : Fields) (identity : Identity) (kind : String) :
    Except String Nat := do
  let common := ["protocol_version", "kind", "identity", "expires_at_mono_ns"]
  let expiration ← read entries "expires_at_mono_ns" (nat 1 maxWord)
  match kind with
  | "submit_prompt" | "submit_exec" =>
    exact entries (common ++ ["operation_key", "input_kind", "literal"])
    verifyOperationKey entries
    let literal ← read entries "literal" text
    require (nonblank literal && noControls literal) "valid single-line input literal required"
    let expected := if kind == "submit_prompt" then "prompt" else "exec"
    require ((← read entries "input_kind" text) == expected) "control input kind must match the operation"
  | "permission_inspect" =>
    exact entries (common ++ ["interaction_id", "event_id", "director_member_id"])
    let _ ← read entries "interaction_id" id
    let _ ← read entries "event_id" id
    require ((← read entries "director_member_id" id) == identity.directorId)
      "control Director identity mismatch"
  | "permission_respond" =>
    let _ ← requestAnswer entries (common ++ ["interaction_id", "event_id", "director_member_id",
      "expected_run_id", "expected_owner_epoch", "request_token"])
    let _ ← read entries "interaction_id" id
    let _ ← read entries "event_id" id
    let director ← read entries "director_member_id" id
    let run ← read entries "expected_run_id" id
    let epoch ← read entries "expected_owner_epoch" id
    require (director == identity.directorId && run == identity.runId && epoch == identity.ownerEpoch)
      "control permission identity mismatch"
    require (hex 64 (← read entries "request_token" text)) "a lowercase 64-hex request token is required"
  | "receipt" =>
    match ← read entries "action" (choose ["query", "retire", "reconcile"]) with
    | "query" =>
      exact entries (common ++ ["action", "operation_key"])
      verifyOperationKey entries
    | "retire" =>
      exact entries (common ++ ["action", "input_id"])
      let _ ← read entries "input_id" id
      pure ()
    | _ =>
      exact entries (common ++ ["action", "input_id", "expected_state", "disposition", "evidence_ref"])
      let _ ← read entries "input_id" id
      let _ ← read entries "expected_state" (choose inputStates)
      let _ ← read entries "disposition" (choose dispositions)
      let evidence ← read entries "evidence_ref" text
      validateEvidenceReference evidence
  | _ => throw "invalid input control fields"
  return expiration

@[spec_entry] def decodeRequest (bytes : ByteArray) : Except String Request := do
  let entries ← decodeBody bytes true
  let kind ← read entries "kind" text
  let identity ← read entries "identity" decodeIdentity
  let common := ["protocol_version", "kind", "identity"]
  let expiration ← match kind with
    | "prepare" => do
      exact entries (common ++ ["remaining_ms"])
      let _ ← read entries "remaining_ms" word
      pure none
    | "start" => do
      exact entries (common ++ ["pane_id"])
      let _ ← read entries "pane_id" text
      pure none
    | "health" | "shutdown" => exact entries common *> pure none
    | "submit_prompt" | "submit_exec" | "permission_inspect" | "permission_respond" | "receipt" =>
      some <$> verifyInputRequest entries identity kind
    | _ => throw "invalid lifecycle control fields"
  return ⟨kind, identity, expiration, entries⟩

private def process (value : Value) : Except String Unit := do
  let entries ← fields value
  exact entries ["pid", "start_identity"]
  let _ ← read entries "pid" id
  require (nonblank (← read entries "start_identity" text)) "nonblank process start identity required"

private def visibility := ["visible", "obscured", "not_visible", "unknown"]
private def stages := ["zero_bytes", "partial", "submitted", "unknown"]
private def statuses := ["accepted", "queued", "held", "rejected", "uncertain"]

private def healthGeometry (value : Value) : Except String Bool := do
  let entries ← fields value
  ordered entries ["rows", "columns", "min_rows", "min_columns", "below_minimum"]
  let rows ← read entries "rows" (nat 1 65535)
  let cols ← read entries "columns" (nat 1 65535)
  let minRows ← read entries "min_rows" (nat 1 65535)
  let minCols ← read entries "min_columns" (nat 1 65535)
  let below ← read entries "below_minimum" flag
  require (below == (rows < minRows || cols < minCols)) "control health geometry contradicts dimensions"
  return below

def healthObservation (value : Value) : Except String Unit := do
  let entries ← fields value
  ordered entries ["visibility", "eligibility", "degraded", "diagnostic", "writer_diagnostic", "pending_count",
    "gap_count", "gap_open_since", "geometry"]
  let visible ← read entries "visibility" (choose visibility)
  let eligible ← read entries "eligibility" (choose ["composer_empty", "hold:candidate", "hold:interaction",
    "hold:unknown", "hold:geometry", "hold:observer_unavailable", "hold:gap"])
  let degraded ← read entries "degraded" flag
  let diagnostic ← read entries "diagnostic"
    (nullable (choose ["parser_unavailable", "detector_unavailable", "sink_unavailable"]))
  let writer ← read entries "writer_diagnostic" (nullable text)
  let gap ← read entries "gap_open_since" (nullable text)
  let pending ← read entries "pending_count" word
  let _ ← read entries "gap_count" word
  let geometry ← read entries "geometry" (nullable healthGeometry)
  require (pending ≤ 130) "health pending count exceeds capacity"
  require ((← Wire.encode value).utf8ByteSize ≤ 2048) "health observation exceeds encoded limit"
  require (!degraded || diagnostic.isSome) "degraded health omits its diagnostic"
  require (eligible != "hold:geometry" || geometry == some true) "geometry hold requires below-minimum dimensions"
  require (writer.all (fun value => degraded && (Events.diagnosticText value).toOption == some value))
    "invalid control health writer diagnostic"
  require (gap.all (fun time => degraded && eligible == "hold:gap" && Events.validTimestamp time))
    "invalid control health gap timestamp"
  require (eligible != "composer_empty" || (visible == "not_visible" && !degraded && pending == 0))
    "health composer proof conflicts with held state"

private def deliveryHealth (value : Value) : Except String Unit := do
  let entries ← fields value
  ordered entries ["state", "message_id"]
  let _ ← read entries "state" (choose ["accounting_pending", "fenced"])
  let _ ← read entries "message_id" id
  pure ()

inductive CleanupState where
  | complete | incomplete
  deriving DecidableEq, Repr

structure ShutdownOutcome where
  nativeExit : Option Lifecycle.NativeExit
  cleanupState : CleanupState
  diagnostics : List String
  deriving DecidableEq, Repr

private def nativeExit (value : Value) : Except String Lifecycle.NativeExit := do
  let entries ← fields value
  match entries with
  | [("Code", result)] => Lifecycle.NativeExit.code <$> integer (-2147483648) 2147483647 result
  | [("Signal", result)] => Lifecycle.NativeExit.signal <$> integer (-2147483648) 2147483647 result
  | _ => throw "invalid control native exit"

@[spec_entry] def decodeShutdownOutcome (value : Value) : Except String ShutdownOutcome := do
  let result ← fields value
  ordered result ["native_exit", "cleanup_state", "diagnostics"]
  let native ← read result "native_exit" (nullable nativeExit)
  let cleanup ← read result "cleanup_state" (choose ["complete", "incomplete"])
  let diagnostics ← read result "diagnostics" (fun value => array value >>= (·.mapM text))
  require (cleanup != "complete" || diagnostics.isEmpty) "complete shutdown cleanup has empty diagnostics"
  return ⟨native, if cleanup == "complete" then .complete else .incomplete, diagnostics⟩

private def verifyHealthResult (expected : Identity) (result : Fields) : Except String Unit := do
  let shape : Except String (Identity × Bool) := do
    ordered result ["identity", "runner", "child", "output_seq", "observation", "message_delivery"]
    let identity ← read result "identity" decodeIdentity
    read result "runner" process
    let child ← read result "child" (nullable process)
    let _ ← read result "output_seq" word
    let observation ← read result "observation" (nullable healthObservation)
    let active ← read result "message_delivery" (nullable deliveryHealth)
    return (identity, child.isSome || (observation.isNone && active.isNone))
  let (identity, hasChildEvidence) ← shape.mapError (fun _ => "invalid runner health response")
  require (identity == expected) "control run/database/nonce/epoch identity mismatch"
  require hasChildEvidence "control health evidence requires a started child"

private def verifyLifecycleResult (request : Request) (result : Fields) : Except String Unit := do
  if request.kind == "shutdown" then
    let _ ← decodeShutdownOutcome (.obj result)
    pure ()
  else if request.kind == "health" then verifyHealthResult request.identity result
  else
    let common := ["identity", "runner"]
    match request.kind with
    | "prepare" => do
      exact result common
      let _ ← read request.fields "remaining_ms" (nat 1 10000)
      pure ()
    | "start" => exact result (common ++ ["child"])
    | _ => throw "invalid lifecycle reply kind"
    let identity ← read result "identity" decodeIdentity
    let expected := if request.kind == "prepare" then
      { request.identity with ownerEpoch := request.identity.ownerEpoch + 1 } else request.identity
    require (identity == expected) "control run/database/nonce/epoch identity mismatch"
    read result "runner" process
    if request.kind == "start" then read result "child" process

private structure DeliveryProjection where
  status : String
  method : Option String
  reason : Option String

private def deliveryProjection (value : Value) : Except String DeliveryProjection := do
  let entries ← fields value
  ordered entries ["status", "method", "reason"]
  let state ← read entries "status" (choose ["submitted", "queued", "held", "uncertain", "not_submitted",
    "not_applicable"])
  let method ← read entries "method" (nullable (choose ["profile", "fallback"]))
  let reason ← read entries "reason" (nullable text)
  return ⟨state, method, reason⟩

def validateSubmissionCause (status : String) (reason : Option String) : Except String Unit := do
  if status == "rejected" then
    require (reason.any nonblank) "rejected submission requires a nonblank cause"
  if status == "accepted" then
    require reason.isNone "accepted submission requires an absent cause"

private structure Submission where
  status : String
  inputId : Option Nat
  stage : String
  outputSeq : Option Nat
  reason : Option String
  delivery : Option DeliveryProjection

private def decodeSubmission (value : Value) : Except String Submission := do
  let entries ← fields value
  exact entries ["status", "input_id", "stage", "output_seq", "reason", "delivery"]
  let status ← read entries "status" (choose statuses)
  let inputId ← read entries "input_id" (nullable id)
  let stage ← read entries "stage" (choose stages)
  let sequence ← read entries "output_seq" (nullable word)
  let reason ← read entries "reason" (nullable text)
  let delivery ← read entries "delivery" (nullable deliveryProjection)
  require (inputId.isSome || stage == "zero_bytes") "a submission without a durable input ID requires zero bytes"
  let queued := status == "queued"
  require (queued == delivery.any (·.status == "queued")) "queued submission and queued delivery must agree"
  require (!queued || (stage == "zero_bytes" && inputId.isSome))
    "queued submission requires zero bytes and a durable input ID"
  validateSubmissionCause status reason
  if inputId.isSome then
    require delivery.isSome "durable submission requires its delivery"
  else
    let rowless := match status, delivery with
      | "rejected", none => true
      | "held", some projected =>
        projected.status == "held" && projected.method.isNone && projected.reason == reason
      | _, _ => false
    require (rowless && stage == "zero_bytes" && sequence.isNone)
      "invalid submission without a durable input ID"
  return ⟨status, inputId, stage, sequence, reason, delivery⟩

private def matchesId (entries : Fields) (name : String) (expected : Nat) : Except String Unit :=
  do require ((← read entries name id) == expected) "control reply kind or request identity mismatch"

private def verifyReceiptResult (request : Request) (value : Value) : Except String Unit := do
  let entries ← fields value
  exact entries ["status", "input_id", "submission"]
  let state ← read entries "status" (choose ["missing", "present", "retired", "settled"])
  let input ← read entries "input_id" (nullable id)
  let submission ← read entries "submission" (nullable decodeSubmission)
  match ← read request.fields "action" text, state, input, submission with
  | "query", "missing", none, none => pure ()
  | "query", "present", some id, some submission =>
    require (submission.inputId == some id) "receipt input identity mismatch"
  | "retire", "retired", some id, none | "reconcile", "settled", some id, none =>
    matchesId request.fields "input_id" id
  | _, _, _, _ => throw "control reply kind or request identity mismatch"

private def responseAnswer (entries : Fields) : Except String AnswerKey := do
  let decision ← read entries "decision" (nullable (choose decisions))
  let choice ← read entries "choice" (nullable choiceId)
  match decision, choice with
  | some value, none => pure (.decision value)
  | none, some value => pure (.choice value)
  | _, _ => throw "control answer requires exactly one decision or choice"

private def verifyResponse (request : Request) (value : Value) : Except String Unit := do
  let entries ← fields value
  ordered entries ["status", "member_id", "run_id", "owner_epoch", "interaction_id", "event_id", "decision",
    "choice", "stage", "output_seq", "reason"]
  matchesId entries "member_id" request.identity.memberId
  matchesId entries "run_id" request.identity.runId
  matchesId entries "owner_epoch" request.identity.ownerEpoch
  matchesId entries "interaction_id" (← read request.fields "interaction_id" id)
  matchesId entries "event_id" (← read request.fields "event_id" id)
  let selected ← responseAnswer entries
  let common := ["protocol_version", "kind", "identity", "expires_at_mono_ns", "interaction_id", "event_id",
    "director_member_id", "expected_run_id", "expected_owner_epoch", "request_token"]
  require (selected == (← requestAnswer request.fields common)) "control reply kind or request identity mismatch"
  let status ← read entries "status" (choose statuses)
  let stage ← read entries "stage" (choose stages)
  let _ ← read entries "output_seq" (nullable word)
  let reason ← read entries "reason" (nullable text)
  let valid := match status with
    | "accepted" => stage == "submitted"
    | "held" | "rejected" => stage == "zero_bytes"
    | "uncertain" => ["partial", "submitted", "unknown"].contains stage
    | _ => false
  require valid "invalid permission response status and stage"
  require (status == "accepted" || reason.any nonblank) "a nonaccepted permission response requires a reason"

private def supportedChoice (value : Value) : Except String String := do
  let entries ← fields value
  ordered entries ["choice_id", "label", "scope"]
  let label ← read entries "choice_id" choiceId
  let _ ← read entries "label" text
  let _ ← read entries "scope" (choose ["single_request", "persistent"])
  return label

private def verifyInspection (request : Request) (value : Value) : Except String Unit := do
  let entries ← fields value
  ordered entries ["event_id", "message_id", "member_id", "fleet_id", "director_member_id", "run_id",
    "owner_epoch", "interaction_id", "episode_seq", "classification", "visibility", "backend", "native_version",
    "answer_rule_id", "answer_capability", "capability_reason", "supported_decisions", "supported_choices",
    "request_token", "output_seq", "evidence", "missing_evidence"]
  for (name, expected) in [("member_id", request.identity.memberId), ("fleet_id", request.identity.fleetId),
    ("director_member_id", request.identity.directorId), ("run_id", request.identity.runId),
    ("owner_epoch", request.identity.ownerEpoch), ("event_id", ← read request.fields "event_id" id),
    ("interaction_id", ← read request.fields "interaction_id" id)] do
    matchesId entries name expected
  let _ ← read entries "message_id" id
  let _ ← read entries "episode_seq" id
  let classification ← read entries "classification"
    (nullable (choose ["permission_request", "question", "unknown_interaction"]))
  let visible ← read entries "visibility" (choose visibility)
  let backend ← read entries "backend" text
  let version ← read entries "native_version" (nullable text)
  let rule ← read entries "answer_rule_id" (nullable text)
  require (rule.all (fun label => nonblank label && label.utf8ByteSize ≤ 256)) "invalid control answer rule ID"
  let capability ← read entries "answer_capability" (choose ["tested", "unknown"])
  let reason ← read entries "capability_reason" (nullable text)
  let supported ← read entries "supported_decisions" (fun value => array value >>= (·.mapM (choose decisions)))
  let options ← read entries "supported_choices" (fun value => array value >>= (·.mapM supportedChoice))
  require (decisions.filter supported.contains == supported && options.eraseDups == options)
    "control inspection subset order or uniqueness mismatch"
  let token ← read entries "request_token" (nullable text)
  require (token.all (hex 64)) "a lowercase 64-hex request token is required"
  let outputSeq ← read entries "output_seq" word
  let facts := ["operation", "arguments", "cwd", "environment", "targets", "effects", "choice_scope"]
  let missing ← read entries "missing_evidence" (fun value => array value >>= (·.mapM (choose facts)))
  require (facts.filter missing.contains == missing && (classification != some "question" || missing.isEmpty) &&
    (classification != some "permission_request" || missing == facts))
    "control inspection missing-evidence order mismatch"
  let evidence ← read entries "evidence" (Events.decodeEvidence backend)
  require (evidence.nativeVersion == version) "control inspection native version mismatch"
  require (evidence.screenSeq.toNat == outputSeq) "permission inspection evidence identity mismatch"
  if capability == "tested" then
    let permission := classification == some "permission_request" && !supported.isEmpty && options.isEmpty
    let question := classification == some "question" && supported.isEmpty && !options.isEmpty
    require (visible == "visible" && (permission || question) && token.isSome && reason.isNone)
      "invalid tested control inspection"
  else
    require (supported.isEmpty && options.isEmpty && token.isNone && reason.any nonblank)
      "invalid unknown control inspection"

private def verifyInputResult (request : Request) (result : Fields) : Except String Unit := do
  let (kind, key) ← match request.kind with
    | "submit_prompt" | "submit_exec" => pure ("submission", "submission")
    | "permission_inspect" => pure ("inspection", "request")
    | "permission_respond" => pure ("permission_response", "response")
    | "receipt" => pure ("receipt", "receipt")
    | _ => throw "invalid input control fields"
  require ((← read result "kind" text) == kind) "control reply kind or request identity mismatch"
  exact result ["kind", key]
  let value ← field result key
  match kind with
  | "submission" =>
    let _ ← decodeSubmission value
    pure ()
  | "inspection" => verifyInspection request value
  | "permission_response" => verifyResponse request value
  | _ => verifyReceiptResult request value

@[spec_entry] def decodeReply (request : Request) (bytes : ByteArray) : Except String Reply := do
  let root ← decodeBody bytes false
  match root.lookup "result", root.lookup "error" with
  | some value, none =>
    exact root ["protocol_version", "result"]
    let result ← (fields value).mapError fun cause =>
      if request.kind == "health" then "invalid runner health response" else cause
    if request.expiration.isSome then verifyInputResult request result else verifyLifecycleResult request result
    return .result value
  | none, some value =>
    exact root ["protocol_version", "error"]
    Reply.remoteError <$> text value
  | _, _ => throw "control reply requires exactly one result or textual error"

structure ClockSample where
  before : Nat
  monotonic : Nat
  after : Nat
  deriving Repr

private def validateSample (sample : ClockSample) : Except String Unit :=
  require (sample.before ≤ sample.after && sample.after ≤ maxWord && sample.monotonic ≤ maxWord)
    "invalid monotonic clock sample order or range"

@[spec_entry] def captureExpiration (deadline : Nat) (sample : ClockSample) : Except String Nat := do
  validateSample sample
  require (sample.after < deadline) "deadline exceeded"
  let remaining := deadline - sample.after
  require (remaining ≤ maxWord) "input deadline duration exceeds monotonic nanoseconds"
  let expiration := sample.monotonic + remaining
  require (expiration ≤ maxWord) "input expiration overflows monotonic nanoseconds"
  return expiration

@[spec_entry] def receiveDeadline (expiration admitted : Nat) (sample : ClockSample) : Except String Nat := do
  validateSample sample
  require (expiration > 0 && expiration ≤ maxWord) "positive input expiration required"
  require (sample.monotonic < expiration) "deadline exceeded"
  let projected := sample.before + (expiration - sample.monotonic)
  require (projected ≤ maxWord) "input expiration exceeds the local clock range"
  let cap := admitted + 5000000000
  require (cap ≤ maxWord) "input admission exceeds the local clock range"
  let deadline := min projected cap
  require (sample.after < deadline) "deadline exceeded"
  return deadline

structure Conversation where
  request : ByteArray
  reply : ByteArray
  originalDeadline : Nat
  firstHeaderAt : Nat
  requestCompleteAt : Nat
  repliedAt : Nat
  sender : Option ClockSample
  receiver : Option ClockSample

structure Admission where
  request : Request
  serviceAfter : Nat
  receiverDeadline : Nat

private def admit (conversation : Conversation) (request : Request) : Except String Admission := do
  require (conversation.firstHeaderAt ≤ conversation.requestCompleteAt) "control request frames arrived out of order"
  require (conversation.requestCompleteAt ≤ conversation.repliedAt) "control reply arrived before the complete request"
  require (conversation.repliedAt < conversation.originalDeadline) "deadline exceeded"
  match request.expiration with
  | none => return ⟨request, conversation.requestCompleteAt, conversation.originalDeadline⟩
  | some expiration =>
    let some sender := conversation.sender | throw "missing sender monotonic clock sample"
    let some receiver := conversation.receiver | throw "missing receiver monotonic clock sample"
    require (sender.after ≤ conversation.firstHeaderAt) "sender clock sampled after request admission"
    require (sender.monotonic ≤ receiver.monotonic) "shared monotonic clock moved backwards"
    let sent ← captureExpiration conversation.originalDeadline sender
    require (sent == expiration) "control input expiration differs from the original deadline"
    require (conversation.requestCompleteAt ≤ receiver.before) "receiver clock sampled before the complete frame"
    require (receiver.after ≤ conversation.repliedAt) "receiver clock sampled after the reply"
    let deadline ← receiveDeadline expiration conversation.firstHeaderAt receiver
    return ⟨request, receiver.after, deadline⟩

@[spec_entry] def admitConversation (owner : Identity) (conversation : Conversation) :
    Except String Admission := do
  let request ← decodeRequest conversation.request
  require (request.identity == owner) "control run/database/nonce/epoch identity mismatch"
  let admitted ← admit conversation request
  require (admitted.serviceAfter ≤ conversation.repliedAt) "control reply arrived before request admission"
  return admitted

@[spec_entry] def verifyConversation (conversation : Conversation) : Except String Reply := do
  let request ← decodeRequest conversation.request
  let _ ← admit conversation request
  decodeReply request conversation.reply

attribute [spec_entry] CleanupState ShutdownOutcome

end ControlFrame

attribute [guide_entry] ControlFrame.decodeRequest ControlFrame.decodeReply
  ControlFrame.decodeShutdownOutcome ControlFrame.verifyConversation
