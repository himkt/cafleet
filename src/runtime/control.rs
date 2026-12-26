use crate::broker::runtime as storage;
use crate::broker::runtime::DeliveryProjection;
use crate::broker::runtime::DeliveryStatus;
use crate::broker::runtime::InputDisposition;
use crate::broker::runtime::InputKind;
use crate::broker::runtime::InputState;
use crate::broker::runtime::InteractionClass;
use crate::broker::runtime::PermissionDecision;
use crate::broker::runtime::RunRecord;
use crate::broker::stored_enum;
use crate::coding_agent::terminal::AnswerKey;
use crate::coding_agent::terminal::ChoiceScope;
use crate::coding_agent::terminal::valid_choice_id;
use crate::runtime::preview::MessageDelivery;
use crate::runtime::*;
use serde::Deserializer;
use serde::de::DeserializeOwned;
use serde::de::IgnoredAny;
use serde::de::MapAccess;
use serde::de::SeqAccess;
use serde::de::Visitor;
use serde::ser::SerializeStruct;
use serde_json::Map;
use serde_json::Number;
use std::fmt;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Instant;

pub(crate) const CONTROL_PROTOCOL_VERSION: u32 = 1;
pub(crate) const MAX_CONTROL_FRAME: usize = 65536;

fn validate_version(frame: &Value) -> Result<()> {
    ensure(
        frame.is_object()
            && frame.get("protocol_version").and_then(Value::as_u64)
                == Some(u64::from(CONTROL_PROTOCOL_VERSION)),
        "control frame requires integer protocol_version 1",
    )
}

pub(crate) fn encode_control_frame(frame: &Value) -> Result<Vec<u8>> {
    validate_version(frame)?;
    let body = serde_json::to_vec(frame).map_err(io_error)?;
    frame_control_body(&body)
}

fn frame_control_body(body: &[u8]) -> Result<Vec<u8>> {
    frame_body(body, MAX_CONTROL_FRAME)
}

pub(super) fn frame_body(body: &[u8], max_length: usize) -> Result<Vec<u8>> {
    ensure(body.len() <= max_length, "control frame exceeds size limit")?;
    let mut bytes = u32::try_from(body.len())
        .map_err(io_error)?
        .to_be_bytes()
        .to_vec();
    bytes.extend_from_slice(body);
    Ok(bytes)
}

fn decode_control_body(body: &[u8]) -> Result<Value> {
    let frame = decode_strict_json(body)?;
    validate_version(&frame)?;
    Ok(frame)
}

pub(super) struct AdmittedControlFrame {
    body: Vec<u8>,
    admitted_at: Instant,
}
impl AdmittedControlFrame {
    pub(super) fn body(&self) -> &[u8] {
        &self.body
    }
    pub(super) fn admitted_at(&self) -> Instant {
        self.admitted_at
    }
}

pub(crate) struct ControlDecoder {
    max_length: usize,
    header: [u8; 4],
    header_len: usize,
    body: Vec<u8>,
    expected: Option<usize>,
    admitted_at: Option<Instant>,
}

impl ControlDecoder {
    pub(crate) fn new() -> Self {
        Self::with_limit(MAX_CONTROL_FRAME)
    }

    pub(super) fn with_limit(max_length: usize) -> Self {
        Self {
            max_length,
            header: [0; 4],
            header_len: 0,
            body: Vec::new(),
            expected: None,
            admitted_at: None,
        }
    }

    pub(super) fn feed_admitted(
        &mut self,
        mut bytes: &[u8],
        observed_at: Instant,
    ) -> Result<Vec<AdmittedControlFrame>> {
        let mut frames = Vec::new();
        while !bytes.is_empty() {
            if self.expected.is_none() {
                if self.header_len == 0 {
                    self.admitted_at = Some(observed_at);
                }
                let count = (4 - self.header_len).min(bytes.len());
                self.header[self.header_len..self.header_len + count]
                    .copy_from_slice(&bytes[..count]);
                self.header_len += count;
                bytes = &bytes[count..];
                if self.header_len < 4 {
                    continue;
                }
                let length = usize::try_from(u32::from_be_bytes(self.header)).map_err(io_error)?;
                ensure(
                    length <= self.max_length,
                    "control frame exceeds size limit",
                )?;
                self.expected = Some(length);
            }
            let length = self
                .expected
                .expect("a complete header declares the body length");
            let count = (length - self.body.len()).min(bytes.len());
            self.body.extend_from_slice(&bytes[..count]);
            bytes = &bytes[count..];
            if self.body.len() == length {
                frames.push(AdmittedControlFrame {
                    body: std::mem::take(&mut self.body),
                    admitted_at: self
                        .admitted_at
                        .take()
                        .expect("a complete frame consumed its first header byte"),
                });
                self.header_len = 0;
                self.expected = None;
            }
        }
        Ok(frames)
    }

    pub(crate) fn finish(&self) -> Result<()> {
        ensure(
            self.header_len == 0 && self.expected.is_none() && self.admitted_at.is_none(),
            "truncated control frame",
        )
    }
}

stored_enum!(SubmissionStatus, "submission.status", {
    Accepted => "accepted",
    Queued => "queued",
    Held => "held",
    Rejected => "rejected",
    Uncertain => "uncertain",
});
stored_enum!(SubmissionStage, "submission.stage", {
    ZeroBytes => "zero_bytes",
    Partial => "partial",
    Submitted => "submitted",
    Unknown => "unknown",
});
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SubmissionResult {
    pub(crate) status: SubmissionStatus,
    pub(crate) input_id: Option<i64>,
    pub(crate) stage: SubmissionStage,
    pub(crate) output_seq: Option<u64>,
    pub(crate) reason: Option<String>,
    #[serde(default)]
    pub(crate) delivery: Option<DeliveryProjection>,
}
impl SubmissionResult {
    pub(crate) fn rejected_before_write(reason: String) -> Self {
        Self {
            status: SubmissionStatus::Rejected,
            input_id: None,
            stage: SubmissionStage::ZeroBytes,
            output_seq: None,
            reason: Some(reason),
            delivery: None,
        }
    }

    pub(crate) fn held(reason: &str) -> Self {
        Self {
            status: SubmissionStatus::Held,
            input_id: None,
            stage: SubmissionStage::ZeroBytes,
            output_seq: None,
            reason: Some(reason.into()),
            delivery: Some(DeliveryProjection {
                status: DeliveryStatus::Held,
                method: None,
                reason: Some(reason.into()),
            }),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PermissionInspectInput {
    pub(crate) interaction_id: i64,
    pub(crate) event_id: i64,
    pub(crate) director_member_id: i64,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PermissionRespondInput {
    pub(crate) interaction_id: i64,
    pub(crate) event_id: i64,
    pub(crate) director_member_id: i64,
    pub(crate) expected_run_id: i64,
    pub(crate) expected_owner_epoch: i64,
    pub(crate) request_token: String,
    #[serde(flatten, with = "answer_wire")]
    pub(crate) key: AnswerKey,
}
impl PermissionRespondInput {
    pub(crate) fn inspection(&self) -> PermissionInspectInput {
        PermissionInspectInput {
            interaction_id: self.interaction_id,
            event_id: self.event_id,
            director_member_id: self.director_member_id,
        }
    }
}
/// A permission answer's reply. Its `submission` carries the status, stage, output sequence and
/// reason; a permission answer has no input receipt, so `input_id` and `delivery` are absent.
#[derive(Deserialize)]
pub(crate) struct PermissionResponseResult {
    #[serde(flatten)]
    pub(crate) submission: SubmissionResult,
    pub(crate) member_id: i64,
    pub(crate) run_id: i64,
    pub(crate) owner_epoch: i64,
    pub(crate) interaction_id: i64,
    pub(crate) event_id: i64,
    #[serde(flatten, with = "answer_wire")]
    pub(crate) key: AnswerKey,
}

impl Serialize for PermissionResponseResult {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut response = serializer.serialize_struct("PermissionResponseResult", 11)?;
        response.serialize_field("status", &self.submission.status)?;
        response.serialize_field("member_id", &self.member_id)?;
        response.serialize_field("run_id", &self.run_id)?;
        response.serialize_field("owner_epoch", &self.owner_epoch)?;
        response.serialize_field("interaction_id", &self.interaction_id)?;
        response.serialize_field("event_id", &self.event_id)?;
        response.serialize_field("decision", &self.key.decision())?;
        response.serialize_field("choice", &self.key.choice())?;
        response.serialize_field("stage", &self.submission.stage)?;
        response.serialize_field("output_seq", &self.submission.output_seq)?;
        response.serialize_field("reason", &self.submission.reason)?;
        response.end()
    }
}

/// Requests carry the selected key. Replies also name the unused key with a null value.
mod answer_wire {
    use crate::broker::runtime::PermissionDecision;
    use crate::coding_agent::terminal::AnswerKey;
    use serde::Deserialize;
    use serde::Deserializer;
    use serde::Serialize;
    use serde::Serializer;

    #[derive(Serialize, Deserialize)]
    struct Answer {
        #[serde(skip_serializing_if = "Option::is_none")]
        decision: Option<PermissionDecision>,
        #[serde(skip_serializing_if = "Option::is_none")]
        choice: Option<String>,
    }

    pub(super) fn serialize<S: Serializer>(
        key: &AnswerKey,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        Answer {
            decision: key.decision(),
            choice: key.choice().map(str::to_owned),
        }
        .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<AnswerKey, D::Error> {
        match Answer::deserialize(deserializer)? {
            Answer {
                decision: Some(decision),
                choice: None,
            } => Ok(AnswerKey::Decision(decision)),
            Answer {
                decision: None,
                choice: Some(choice),
            } => Ok(AnswerKey::Choice(choice)),
            _ => Err(serde::de::Error::custom(
                "control answer requires exactly one decision or choice",
            )),
        }
    }
}
// Declaration order is also the required reply order.
stored_enum!(values MissingEvidence, "missing_evidence", {
    Operation => "operation",
    Arguments => "arguments",
    Cwd => "cwd",
    Environment => "environment",
    Targets => "targets",
    Effects => "effects",
    ChoiceScope => "choice_scope",
});
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SupportedChoice {
    pub(crate) choice_id: String,
    pub(crate) label: String,
    pub(crate) scope: ChoiceScope,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionInspection {
    pub(crate) event_id: i64,
    pub(crate) message_id: i64,
    pub(crate) member_id: i64,
    pub(crate) fleet_id: i64,
    pub(crate) director_member_id: i64,
    pub(crate) run_id: i64,
    pub(crate) owner_epoch: i64,
    pub(crate) interaction_id: i64,
    pub(crate) episode_seq: i64,
    pub(crate) classification: Option<InteractionClass>,
    pub(crate) visibility: Visibility,
    pub(crate) backend: String,
    pub(crate) native_version: Option<String>,
    pub(crate) answer_rule_id: Option<String>,
    pub(crate) answer_capability: crate::broker::runtime::Coverage,
    pub(crate) capability_reason: Option<String>,
    pub(crate) supported_decisions: Vec<PermissionDecision>,
    pub(crate) supported_choices: Vec<SupportedChoice>,
    pub(crate) request_token: Option<String>,
    pub(crate) output_seq: u64,
    pub(crate) evidence: Value,
    pub(crate) missing_evidence: Vec<MissingEvidence>,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SubmitInput {
    pub(crate) operation_key: String,
    pub(crate) input_kind: InputKind,
    pub(crate) literal: String,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum ReceiptAction {
    Query {
        operation_key: String,
    },
    Retire {
        input_id: i64,
    },
    Reconcile {
        input_id: i64,
        #[serde(rename = "expected_state")]
        expected: InputState,
        disposition: InputDisposition,
        evidence_ref: String,
    },
}
#[derive(Serialize, Deserialize)]
pub(crate) struct InputControlRequest {
    pub(crate) identity: ControlIdentity,
    pub(crate) expires_at_mono_ns: u64,
    #[serde(flatten)]
    pub(crate) operation: InputControlOperation,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum InputControlOperation {
    SubmitPrompt(SubmitInput),
    SubmitExec(SubmitInput),
    PermissionInspect(PermissionInspectInput),
    PermissionRespond(PermissionRespondInput),
    Receipt(ReceiptAction),
}
pub(crate) enum ReceiptReply {
    Missing,
    Present {
        input_id: i64,
        submission: SubmissionResult,
    },
    Retired {
        input_id: i64,
    },
    Settled {
        input_id: i64,
    },
}
pub(crate) enum InputControlReply {
    Submission(SubmissionResult),
    Inspection(Box<PermissionInspection>),
    PermissionResponse(PermissionResponseResult),
    Receipt(ReceiptReply),
}

struct UniqueValue(Value);
impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct UniqueVisitor;
        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = UniqueValue;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("JSON with unique object fields")
            }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Null))
            }
            fn visit_bool<E: serde::de::Error>(
                self,
                value: bool,
            ) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Bool(value)))
            }
            fn visit_i64<E: serde::de::Error>(
                self,
                value: i64,
            ) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Number(value.into())))
            }
            fn visit_u64<E: serde::de::Error>(
                self,
                value: u64,
            ) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Number(value.into())))
            }
            fn visit_f64<E: serde::de::Error>(
                self,
                value: f64,
            ) -> std::result::Result<Self::Value, E> {
                Number::from_f64(value)
                    .map(|number| UniqueValue(Value::Number(number)))
                    .ok_or_else(|| E::custom("finite JSON number required"))
            }
            fn visit_str<E: serde::de::Error>(
                self,
                value: &str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::String(value.into())))
            }
            fn visit_string<E: serde::de::Error>(
                self,
                value: String,
            ) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::String(value)))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueValue(value)) = sequence.next_element()? {
                    values.push(value);
                }
                Ok(UniqueValue(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut entries: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut object = Map::new();
                while let Some(key) = entries.next_key::<String>()? {
                    if object.contains_key(&key) {
                        return Err(serde::de::Error::custom("duplicate JSON field"));
                    }
                    let UniqueValue(value) = entries.next_value()?;
                    object.insert(key, value);
                }
                Ok(UniqueValue(Value::Object(object)))
            }
        }
        deserializer.deserialize_any(UniqueVisitor)
    }
}

pub(super) fn decode_strict_json(body: &[u8]) -> Result<Value> {
    serde_json::from_slice::<UniqueValue>(body)
        .map(|value| value.0)
        .map_err(|_| error("malformed or duplicate control JSON fields"))
}

// Preserve the routing diagnostic on strict parse failures. The probe parses each
// kind as JSON and skips other values, including fields with repeated names.
struct RequestProbe;
impl<'de> Deserialize<'de> for RequestProbe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct RouteVisitor;
        impl<'de> Visitor<'de> for RouteVisitor {
            type Value = RequestProbe;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a control request object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut entries: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while let Some(key) = entries.next_key::<String>()? {
                    if key == "kind" {
                        entries.next_value::<Value>()?;
                    } else {
                        entries.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(RequestProbe)
            }
        }
        deserializer.deserialize_map(RouteVisitor)
    }
}

/// A control frame: `protocol_version` beside the flattened request or reply.
#[derive(Serialize, Deserialize)]
struct Frame<T> {
    protocol_version: u32,
    #[serde(flatten)]
    body: T,
}

fn wire<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(io_error)
}

/// Decodes `value` and requires serialization to reproduce it exactly, so an unknown, missing or
/// defaulted field is refused like a wrongly typed one.
fn decode_exact<T: DeserializeOwned + Serialize>(value: &Value) -> Result<T> {
    let decoded = T::deserialize(value).map_err(|_| error("invalid control fields"))?;
    ensure(
        wire(&decoded)? == *value,
        "control object requires its exact fields",
    )?;
    Ok(decoded)
}

fn positive(ids: &[i64]) -> Result<()> {
    ensure(
        ids.iter().all(|id| *id > 0),
        "positive control identity required",
    )
}

fn validate_choice(key: &AnswerKey) -> Result<()> {
    ensure(
        key.choice().is_none_or(valid_choice_id),
        "control choice requires the choice-id shape",
    )
}

impl InputControlRequest {
    fn validate(&self) -> Result<()> {
        let identity = &self.identity;
        crate::broker::runtime::validate_identity(&identity.database_identity_json)
            .map_err(|_| error("invalid control database identity"))?;
        crate::broker::runtime::hex(&identity.launch_nonce, 64, "launch_nonce")
            .map_err(|_| error("invalid control launch nonce"))?;
        positive(&[
            identity.fleet_id,
            identity.member_id,
            identity.director_member_id,
            identity.run_id,
            identity.owner_epoch,
        ])?;
        ensure(
            self.expires_at_mono_ns > 0,
            "positive input expiration required",
        )?;
        match &self.operation {
            InputControlOperation::SubmitPrompt(input)
            | InputControlOperation::SubmitExec(input) => {
                validate_operation_key(&input.operation_key)?;
                ensure(
                    crate::pane_lock::valid_input(&input.literal),
                    "valid single-line input literal required",
                )?;
                let prompt = matches!(self.operation, InputControlOperation::SubmitPrompt(_));
                let valid_kind = matches!(
                    (prompt, input.input_kind),
                    (true, InputKind::Prompt) | (false, InputKind::Exec)
                );
                ensure(valid_kind, "control input kind must match the operation")
            }
            InputControlOperation::PermissionInspect(input) => {
                positive(&[
                    input.interaction_id,
                    input.event_id,
                    input.director_member_id,
                ])?;
                ensure(
                    input.director_member_id == identity.director_member_id,
                    "control Director identity mismatch",
                )
            }
            InputControlOperation::PermissionRespond(input) => {
                validate_choice(&input.key)?;
                ensure(
                    input.director_member_id == identity.director_member_id
                        && input.expected_run_id == identity.run_id
                        && input.expected_owner_epoch == identity.owner_epoch,
                    "control permission identity mismatch",
                )?;
                crate::runtime::input_client::validate_respond(input)
            }
            InputControlOperation::Receipt(ReceiptAction::Query { operation_key }) => {
                validate_operation_key(operation_key)
            }
            InputControlOperation::Receipt(ReceiptAction::Retire { input_id }) => {
                positive(&[*input_id])
            }
            InputControlOperation::Receipt(ReceiptAction::Reconcile {
                input_id,
                evidence_ref,
                ..
            }) => {
                validate_evidence_reference(evidence_ref)?;
                positive(&[*input_id])
            }
        }
    }
}

/// A lifecycle control request; each variant carries the frame's `protocol_version`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum LifecycleRequest {
    Prepare {
        protocol_version: u32,
        identity: ControlIdentity,
        remaining_ms: u64,
    },
    Start {
        protocol_version: u32,
        identity: ControlIdentity,
        pane_id: String,
    },
    Health {
        protocol_version: u32,
        identity: ControlIdentity,
    },
    Shutdown {
        protocol_version: u32,
        identity: ControlIdentity,
    },
}
impl LifecycleRequest {
    pub(crate) fn health(run: &RunRecord) -> Self {
        Self::Health {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            identity: ControlIdentity::from_run(run),
        }
    }
    pub(crate) fn shutdown(run: &RunRecord) -> Self {
        Self::Shutdown {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            identity: ControlIdentity::from_run(run),
        }
    }
}

pub(in crate::runtime) enum ServiceControlRequest {
    Lifecycle(LifecycleRequest),
    Input(Box<InputControlRequest>),
}
pub(in crate::runtime) fn decode_service_request(body: &[u8]) -> Result<ServiceControlRequest> {
    const MALFORMED: &str = "malformed control request object";
    let value = match decode_strict_json(body) {
        Ok(value) => value,
        Err(cause) => {
            serde_json::from_slice::<RequestProbe>(body).map_err(|_| error(MALFORMED))?;
            return Err(cause);
        }
    };
    ensure(value.is_object(), MALFORMED)?;
    validate_version(&value)?;
    match value.get("kind").and_then(Value::as_str) {
        Some(
            "submit_prompt" | "submit_exec" | "permission_inspect" | "permission_respond"
            | "receipt",
        ) => {
            let request = decode_exact::<Frame<InputControlRequest>>(&value)?.body;
            request.validate()?;
            Ok(ServiceControlRequest::Input(Box::new(request)))
        }
        _ => LifecycleRequest::deserialize(&value)
            .map(ServiceControlRequest::Lifecycle)
            .map_err(|_| error("invalid lifecycle control fields")),
    }
}

fn encode_frame<T: Serialize>(body: T) -> Result<Vec<u8>> {
    let frame = Frame {
        protocol_version: CONTROL_PROTOCOL_VERSION,
        body,
    };
    frame_control_body(&serde_json::to_vec(&frame).map_err(io_error)?)
}

pub(in crate::runtime) fn encode_input_request(request: &InputControlRequest) -> Result<Vec<u8>> {
    request.validate()?;
    encode_frame(request)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReplyBody<T> {
    Result(T),
    Error(String),
}

/// The `{protocol_version, result | error}` reply envelope.
pub(in crate::runtime) fn encode_reply<T: Serialize>(
    reply: std::result::Result<T, &CafleetError>,
) -> Result<Vec<u8>> {
    encode_frame(match reply {
        Ok(result) => ReplyBody::Result(result),
        Err(cause) => ReplyBody::Error(cause.message().into_owned()),
    })
}

/// Decodes an exact reply envelope; a runner error becomes `runner control: <cause>`.
fn decode_reply<T: Serialize + DeserializeOwned>(body: &[u8]) -> Result<T> {
    let value = decode_control_body(body)?;
    match decode_exact::<Frame<ReplyBody<T>>>(&value)?.body {
        ReplyBody::Error(cause) => Err(error(format!("runner control: {cause}"))),
        ReplyBody::Result(result) => Ok(result),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ResultWire {
    Submission { submission: Value },
    Inspection { request: Value },
    PermissionResponse { response: Value },
    Receipt { receipt: ReceiptWire },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ReceiptWire {
    Missing { input_id: (), submission: () },
    Present { input_id: i64, submission: Value },
    Retired { input_id: i64, submission: () },
    Settled { input_id: i64, submission: () },
}

fn positive_input(submission: &SubmissionResult) -> Result<()> {
    ensure(
        submission.input_id.is_none_or(|id| id > 0),
        "positive control input ID required",
    )
}

pub(super) fn validate_submission(submission: &SubmissionResult) -> Result<()> {
    positive_input(submission)?;
    let queued = submission.status == SubmissionStatus::Queued;
    ensure(
        queued
            == submission
                .delivery
                .as_ref()
                .is_some_and(|delivery| delivery.status == DeliveryStatus::Queued),
        "queued submission and queued delivery must agree",
    )?;
    if queued {
        ensure(
            submission.stage == SubmissionStage::ZeroBytes && submission.input_id.is_some(),
            "queued submission requires zero bytes and a durable input ID",
        )?;
    }
    match submission.status {
        SubmissionStatus::Rejected => ensure(
            submission
                .reason
                .as_deref()
                .is_some_and(|reason| !reason.trim().is_empty()),
            "rejected submission requires a nonblank cause",
        )?,
        SubmissionStatus::Accepted => ensure(
            submission.reason.is_none(),
            "accepted submission requires an absent cause",
        )?,
        _ => {}
    }
    if submission.input_id.is_some() {
        return ensure(
            submission.delivery.is_some(),
            "durable submission requires its delivery",
        );
    }
    let rowless = match (submission.status, &submission.delivery) {
        (SubmissionStatus::Rejected, None) => true,
        (SubmissionStatus::Held, Some(delivery)) => {
            delivery.status == DeliveryStatus::Held
                && delivery.method.is_none()
                && delivery.reason == submission.reason
        }
        _ => false,
    };
    ensure(
        rowless
            && submission.stage == SubmissionStage::ZeroBytes
            && submission.output_seq.is_none(),
        "invalid submission without a durable input ID",
    )
}

fn validate_inspection(inspection: &PermissionInspection) -> Result<()> {
    positive(&[
        inspection.event_id,
        inspection.message_id,
        inspection.member_id,
        inspection.fleet_id,
        inspection.director_member_id,
        inspection.run_id,
        inspection.owner_epoch,
        inspection.interaction_id,
        inspection.episode_seq,
    ])?;
    if let Some(token) = &inspection.request_token {
        validate_request_token(token)?;
    }
    validate_order(
        inspection
            .supported_decisions
            .iter()
            .map(|decision| decision.as_str()),
        PermissionDecision::VALUES,
    )?;
    validate_order(
        inspection
            .missing_evidence
            .iter()
            .map(|missing| missing.as_str()),
        MissingEvidence::VALUES,
    )?;
    let mut choices = std::collections::BTreeSet::new();
    ensure(
        inspection
            .supported_choices
            .iter()
            .all(|choice| valid_choice_id(&choice.choice_id) && choices.insert(&choice.choice_id)),
        "control inspection choices require unique shaped choice ids",
    )?;
    ensure(
        inspection.supported_choices.is_empty()
            || (inspection.supported_decisions.is_empty()
                && inspection.classification == Some(InteractionClass::Question)),
        "control inspection choices belong only to a question",
    )?;
    crate::broker::runtime::validate_evidence(&inspection.evidence)
        .map_err(|_| error("invalid control inspection evidence"))?;
    ensure(
        inspection.evidence["screen_seq"].as_u64() == Some(inspection.output_seq),
        "permission inspection evidence identity mismatch",
    )
}

fn validate_order<'a>(values: impl Iterator<Item = &'a str>, domain: &[&str]) -> Result<()> {
    let mut previous = None;
    for value in values {
        let position = domain
            .iter()
            .position(|item| *item == value)
            .expect("serde admits only the enum's wire values");
        ensure(
            previous.is_none_or(|prior| position > prior),
            "control inspection subset order mismatch",
        )?;
        previous = Some(position);
    }
    Ok(())
}

fn validate_permission_response(response: &PermissionResponseResult) -> Result<()> {
    let submission = &response.submission;
    ensure(
        submission.input_id.is_none() && submission.delivery.is_none(),
        "a permission response carries no input receipt",
    )?;
    let valid_stage = match submission.status {
        SubmissionStatus::Accepted => submission.stage == SubmissionStage::Submitted,
        SubmissionStatus::Held | SubmissionStatus::Rejected => {
            submission.stage == SubmissionStage::ZeroBytes
        }
        SubmissionStatus::Uncertain => matches!(
            submission.stage,
            SubmissionStage::Partial | SubmissionStage::Submitted | SubmissionStage::Unknown
        ),
        SubmissionStatus::Queued => false,
    };
    ensure(valid_stage, "invalid permission response status and stage")?;
    if submission.status != SubmissionStatus::Accepted {
        ensure(
            submission
                .reason
                .as_ref()
                .is_some_and(|reason| !reason.trim().is_empty()),
            "a nonaccepted permission response requires a reason",
        )?;
    }
    positive(&[
        response.member_id,
        response.run_id,
        response.owner_epoch,
        response.interaction_id,
        response.event_id,
    ])?;
    validate_choice(&response.key)
}

fn validate_reply(reply: &InputControlReply) -> Result<()> {
    match reply {
        InputControlReply::Submission(submission) => validate_submission(submission),
        InputControlReply::Inspection(inspection) => validate_inspection(inspection),
        InputControlReply::PermissionResponse(response) => validate_permission_response(response),
        InputControlReply::Receipt(ReceiptReply::Missing) => Ok(()),
        InputControlReply::Receipt(ReceiptReply::Present {
            input_id,
            submission,
        }) => {
            positive(&[*input_id])?;
            validate_submission(submission)?;
            ensure(
                submission.input_id == Some(*input_id),
                "receipt input identity mismatch",
            )
        }
        InputControlReply::Receipt(
            ReceiptReply::Retired { input_id } | ReceiptReply::Settled { input_id },
        ) => positive(&[*input_id]),
    }
}

fn decode_result(result: ResultWire) -> Result<InputControlReply> {
    Ok(match result {
        ResultWire::Submission { submission } => {
            InputControlReply::Submission(decode_exact(&submission)?)
        }
        ResultWire::Inspection { request } => {
            InputControlReply::Inspection(Box::new(decode_exact(&request)?))
        }
        ResultWire::PermissionResponse { response } => {
            InputControlReply::PermissionResponse(decode_exact(&response)?)
        }
        ResultWire::Receipt { receipt } => InputControlReply::Receipt(match receipt {
            ReceiptWire::Missing { .. } => ReceiptReply::Missing,
            ReceiptWire::Present {
                input_id,
                submission,
            } => ReceiptReply::Present {
                input_id,
                submission: decode_exact(&submission)?,
            },
            ReceiptWire::Retired { input_id, .. } => ReceiptReply::Retired { input_id },
            ReceiptWire::Settled { input_id, .. } => ReceiptReply::Settled { input_id },
        }),
    })
}

fn validate_binding(reply: &InputControlReply, request: &InputControlRequest) -> Result<()> {
    let identity = &request.identity;
    let matches = match (&request.operation, reply) {
        (
            InputControlOperation::SubmitPrompt(_) | InputControlOperation::SubmitExec(_),
            InputControlReply::Submission(_),
        ) => true,
        (
            InputControlOperation::PermissionInspect(input),
            InputControlReply::Inspection(result),
        ) => {
            result.event_id == input.event_id
                && result.interaction_id == input.interaction_id
                && result.director_member_id == input.director_member_id
                && result.member_id == identity.member_id
                && result.fleet_id == identity.fleet_id
                && result.run_id == identity.run_id
                && result.owner_epoch == identity.owner_epoch
        }
        (
            InputControlOperation::PermissionRespond(input),
            InputControlReply::PermissionResponse(result),
        ) => {
            result.event_id == input.event_id
                && result.interaction_id == input.interaction_id
                && result.member_id == identity.member_id
                && result.run_id == input.expected_run_id
                && result.owner_epoch == input.expected_owner_epoch
                && result.key == input.key
        }
        (InputControlOperation::Receipt(action), InputControlReply::Receipt(result)) => {
            match (action, result) {
                (
                    ReceiptAction::Query { .. },
                    ReceiptReply::Missing | ReceiptReply::Present { .. },
                ) => true,
                (
                    ReceiptAction::Retire { input_id: expected },
                    ReceiptReply::Retired { input_id },
                )
                | (
                    ReceiptAction::Reconcile {
                        input_id: expected, ..
                    },
                    ReceiptReply::Settled { input_id },
                ) => expected == input_id,
                _ => false,
            }
        }
        _ => false,
    };
    ensure(matches, "control reply kind or request identity mismatch")
}

pub(in crate::runtime) fn decode_input_reply(
    body: &[u8],
    request: &InputControlRequest,
) -> Result<InputControlReply> {
    let reply = decode_result(decode_reply(body)?)?;
    validate_reply(&reply)?;
    validate_binding(&reply, request)?;
    Ok(reply)
}

fn encode_result(reply: &InputControlReply) -> Result<ResultWire> {
    Ok(match reply {
        InputControlReply::Submission(submission) => ResultWire::Submission {
            submission: wire(submission)?,
        },
        InputControlReply::Inspection(inspection) => ResultWire::Inspection {
            request: wire(inspection)?,
        },
        InputControlReply::PermissionResponse(response) => ResultWire::PermissionResponse {
            response: wire(response)?,
        },
        InputControlReply::Receipt(receipt) => ResultWire::Receipt {
            receipt: match receipt {
                ReceiptReply::Missing => ReceiptWire::Missing {
                    input_id: (),
                    submission: (),
                },
                ReceiptReply::Present {
                    input_id,
                    submission,
                } => ReceiptWire::Present {
                    input_id: *input_id,
                    submission: wire(submission)?,
                },
                ReceiptReply::Retired { input_id } => ReceiptWire::Retired {
                    input_id: *input_id,
                    submission: (),
                },
                ReceiptReply::Settled { input_id } => ReceiptWire::Settled {
                    input_id: *input_id,
                    submission: (),
                },
            },
        },
    })
}

pub(in crate::runtime) fn encode_input_reply(
    reply: std::result::Result<&InputControlReply, &CafleetError>,
) -> Result<Vec<u8>> {
    let result = match reply {
        Ok(reply) => {
            validate_reply(reply)?;
            Ok(encode_result(reply)?)
        }
        Err(cause) => Err(cause),
    };
    encode_reply(result)
}

pub(super) fn pause(deadline: Instant, clock: &dyn crate::time::Clock) -> Result<()> {
    check_deadline(clock.now(), deadline)?;
    nap_until(clock, deadline);
    Ok(())
}
pub(super) struct ControlClient {
    stream: UnixStream,
    decoder: ControlDecoder,
}

#[derive(Clone, Copy)]
enum EndpointPhase {
    Starting,
    Ready,
}

impl ControlClient {
    #[cfg(test)]
    pub(crate) fn stream_mut(&mut self) -> &mut UnixStream {
        &mut self.stream
    }
    pub(super) fn connect(
        path: &Path,
        deadline: Instant,
        clock: &dyn crate::time::Clock,
    ) -> Result<Self> {
        Self::connect_in_phase(path, deadline, EndpointPhase::Ready, clock)
    }

    pub(super) fn connect_starting(
        path: &Path,
        deadline: Instant,
        clock: &dyn crate::time::Clock,
    ) -> Result<Self> {
        Self::connect_in_phase(path, deadline, EndpointPhase::Starting, clock)
    }

    pub(super) fn connect_with_limit(
        path: &Path,
        deadline: Instant,
        clock: &dyn crate::time::Clock,
        max_length: usize,
    ) -> Result<Self> {
        let mut client = Self::connect(path, deadline, clock)?;
        client.decoder = ControlDecoder::with_limit(max_length);
        Ok(client)
    }

    fn connect_in_phase(
        path: &Path,
        deadline: Instant,
        phase: EndpointPhase,
        clock: &dyn crate::time::Clock,
    ) -> Result<Self> {
        use nix::sys::socket::AddressFamily;
        use nix::sys::socket::SockFlag;
        use nix::sys::socket::SockType;
        use nix::sys::socket::UnixAddr;
        use nix::sys::socket::connect;
        use nix::sys::socket::socket;
        loop {
            check_deadline(clock.now(), deadline)?;
            let meta = match std::fs::symlink_metadata(path) {
                Ok(meta) => meta,
                Err(cause)
                    if cause.kind() == ErrorKind::NotFound
                        && matches!(phase, EndpointPhase::Starting) =>
                {
                    pause(deadline, clock)?;
                    continue;
                }
                Err(cause) => return Err(io_error(cause)),
            };
            ensure(
                meta.file_type().is_socket() && meta.uid() == nix::unistd::geteuid().as_raw(),
                "private control socket identity required",
            )?;
            if meta.mode() & 0o777 != 0o600 {
                if matches!(phase, EndpointPhase::Starting) {
                    pause(deadline, clock)?;
                    continue;
                }
                return Err(error("private control socket identity required"));
            }
            let fd = socket(
                AddressFamily::Unix,
                SockType::Stream,
                SockFlag::empty(),
                None,
            )
            .map_err(io_error)?;
            nix::fcntl::fcntl(
                &fd,
                nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
            )
            .map_err(io_error)?;
            nix::fcntl::fcntl(
                &fd,
                nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
            )
            .map_err(io_error)?;
            match connect(fd.as_raw_fd(), &UnixAddr::new(path).map_err(io_error)?) {
                Ok(()) | Err(nix::errno::Errno::EINPROGRESS) => {
                    return Ok(Self {
                        stream: UnixStream::from(fd),
                        decoder: ControlDecoder::new(),
                    });
                }
                Err(nix::errno::Errno::EAGAIN) => pause(deadline, clock)?,
                Err(nix::errno::Errno::ECONNREFUSED | nix::errno::Errno::ENOENT)
                    if matches!(phase, EndpointPhase::Starting) =>
                {
                    pause(deadline, clock)?;
                }
                Err(cause) => return Err(io_error(cause)),
            }
        }
    }
    pub(super) fn exchange(
        &mut self,
        request: &LifecycleRequest,
        deadline: Instant,
        clock: &dyn crate::time::Clock,
    ) -> Result<Value> {
        let bytes = encode_control_frame(&wire(request)?)?;
        let frame = self.exchange_bytes(&bytes, deadline, clock)?;
        decode_reply(frame.body())
    }
    pub(super) fn exchange_input(
        &mut self,
        request: &InputControlRequest,
        deadline: Instant,
        clock: &dyn crate::time::Clock,
    ) -> Result<InputControlReply> {
        check_deadline(clock.now(), deadline)?;
        let bytes = encode_input_request(request)?;
        let frame = self.exchange_bytes(&bytes, deadline, clock)?;
        let reply = decode_input_reply(frame.body(), request)?;
        check_deadline(clock.now(), deadline)?;
        Ok(reply)
    }
    pub(super) fn exchange_bytes(
        &mut self,
        bytes: &[u8],
        deadline: Instant,
        clock: &dyn crate::time::Clock,
    ) -> Result<AdmittedControlFrame> {
        let mut offset = 0;
        while offset < bytes.len() {
            check_deadline(clock.now(), deadline)?;
            match self.stream.write(&bytes[offset..]) {
                Ok(0) => return Err(error("control endpoint disconnected during write")),
                Ok(count) => offset += count,
                Err(cause)
                    if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
                {
                    pause(deadline, clock)?
                }
                Err(cause) => return Err(io_error(cause)),
            }
        }
        loop {
            check_deadline(clock.now(), deadline)?;
            let mut bytes = [0; 4096];
            match self.stream.read(&mut bytes) {
                Ok(0) => {
                    self.decoder.finish()?;
                    return Err(error("control endpoint disconnected before reply"));
                }
                Ok(count) => {
                    let observed_at = clock.now();
                    let frames = self.decoder.feed_admitted(&bytes[..count], observed_at)?;
                    if !frames.is_empty() {
                        ensure(frames.len() == 1, "unexpected multiple control replies")?;
                        self.decoder.finish()?;
                        return Ok(frames.into_iter().next().expect("one control reply"));
                    }
                }
                Err(cause)
                    if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
                {
                    pause(deadline, clock)?
                }
                Err(cause) => return Err(io_error(cause)),
            }
        }
    }
}
pub(super) fn request(
    run: &RunRecord,
    request: LifecycleRequest,
    deadline: Instant,
    clock: &dyn crate::time::Clock,
) -> Result<Value> {
    let paths = RuntimePaths::for_run(&run.database_identity_json, run.run_id)?;
    ControlClient::connect(&paths.control_socket, deadline, clock)?
        .exchange(&request, deadline, clock)
}

pub(crate) fn request_shutdown(
    conn: &mut rusqlite::Connection,
    run: &RunRecord,
    deadline: Instant,
    clock: &dyn crate::time::Clock,
) -> Result<ShutdownOutcome> {
    validate_run_paths(conn, run)?;
    let result = request(run, LifecycleRequest::shutdown(run), deadline, clock)?;
    let outcome: ShutdownOutcome = serde_json::from_value(result).map_err(io_error)?;
    let current = storage::get_run(conn, run.run_id)?;
    ensure(
        current.owner_epoch == run.owner_epoch,
        "shutdown ownership changed",
    )?;
    Ok(outcome)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HealthSnapshot {
    pub(crate) identity: ControlIdentity,
    pub(crate) runner: ProcessIdentity,
    pub(crate) child: Option<ProcessIdentity>,
    pub(crate) output_seq: u64,
    pub(crate) observation: Option<ObservationHealth>,
    pub(crate) message_delivery: Option<MessageDelivery>,
}
impl HealthSnapshot {
    pub(crate) fn decode(value: Value, run: &RunRecord) -> Result<Self> {
        const FIELDS: [&str; 6] = [
            "identity",
            "runner",
            "child",
            "output_seq",
            "observation",
            "message_delivery",
        ];
        let invalid = || error("invalid runner health response");
        let fields = value.as_object().ok_or_else(invalid)?;
        ensure(
            fields.keys().map(String::as_str).eq(FIELDS),
            "invalid runner health response",
        )?;
        let result = Self::deserialize(&value).map_err(|_| invalid())?;
        ensure(
            serde_json::to_vec(&result).map_err(io_error)?
                == serde_json::to_vec(&value).map_err(io_error)?,
            "invalid runner health response",
        )?;
        storage::validate_identity(&result.identity.database_identity_json)
            .map_err(|_| invalid())?;
        ensure(
            result
                .identity
                .database_identity_json
                .as_object()
                .is_some_and(|identity| identity.len() == 4),
            "invalid runner health response",
        )?;
        result.validate(run)?;
        Ok(result)
    }
    fn validate(&self, run: &RunRecord) -> Result<()> {
        self.identity.validate(run)?;
        if let Some(observation) = &self.observation {
            ensure(
                self.child.is_some(),
                "health observation requires a started child",
            )?;
            observation
                .validate()
                .map_err(|_| error("invalid runner health response"))?;
        }
        if let Some(delivery) = self.message_delivery {
            ensure(
                delivery.message_id > 0,
                "health delivery message ID must be positive",
            )?;
            ensure(
                self.child.is_some(),
                "health delivery requires a started child",
            )?;
        }
        ensure(
            run.runner_pid == Some(self.runner.pid)
                && run.runner_start_identity.as_deref()
                    == Some(self.runner.start_identity.as_str())
                && run.owner_pid == self.runner.pid
                && run.owner_start_identity == self.runner.start_identity
                && self.runner.matches()?,
            "health runner generation mismatch",
        )?;
        match &self.child {
            Some(child) => ensure(
                run.child_pid == Some(child.pid)
                    && run.child_start_identity.as_deref() == Some(child.start_identity.as_str())
                    && child.matches()?,
                "health child generation mismatch",
            ),
            None => ensure(
                run.child_pid.is_none(),
                "health omitted native child identity",
            ),
        }
    }
}
pub(crate) fn probe_health(
    run: &RunRecord,
    deadline: Instant,
    clock: &dyn crate::time::Clock,
) -> Result<HealthSnapshot> {
    let reply = request(run, LifecycleRequest::health(run), deadline, clock)?;
    HealthSnapshot::decode(reply, run)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::fs::PermissionsExt;

    use std::os::unix::net::UnixListener;

    use rusqlite::params;
    use serde_json::json;
    use std::path::Path;
    use std::time::Duration;

    use nix::sys::socket::AddressFamily;
    use nix::sys::socket::Backlog;
    use nix::sys::socket::SockFlag;
    use nix::sys::socket::SockType;
    use nix::sys::socket::UnixAddr;
    use nix::sys::socket::bind;
    use nix::sys::socket::listen;
    use nix::sys::socket::socket;

    use crate::runtime::control::*;
    use crate::runtime::test_support::Fixture;

    pub(in crate::runtime) struct Endpoint {
        pub(in crate::runtime) fixture: Fixture,
        artifacts: RunArtifacts,
        pub(in crate::runtime) descriptor: LaunchDescriptor,
    }

    impl Endpoint {
        pub(in crate::runtime) fn new() -> Self {
            let mut fixture = Fixture::new();
            let artifacts = fixture.artifacts();
            let descriptor = LaunchDescriptor::new(&fixture.run, fixture.spec()).unwrap();
            Self {
                fixture,
                artifacts,
                descriptor,
            }
        }

        pub(in crate::runtime) fn path(&self) -> &Path {
            &self.artifacts.paths.control_socket
        }

        pub(in crate::runtime) fn prepared(&self) -> Prepared {
            let mut identity = ControlIdentity::from_run(&self.fixture.run);
            identity.owner_epoch += 1;
            Prepared {
                identity,
                runner: ProcessIdentity::current().unwrap(),
            }
        }
    }

    pub(in crate::runtime) fn bound_socket(
        path: &Path,
        mode: u32,
        listening: bool,
    ) -> UnixListener {
        let fd = socket(
            AddressFamily::Unix,
            SockType::Stream,
            SockFlag::empty(),
            None,
        )
        .unwrap();
        bind(fd.as_raw_fd(), &UnixAddr::new(path).unwrap()).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        let listener = UnixListener::from(fd);
        listener.set_nonblocking(true).unwrap();
        assert!(
            std::fs::symlink_metadata(path)
                .unwrap()
                .file_type()
                .is_socket()
        );
        if listening {
            listen(&listener, Backlog::new(8).unwrap()).unwrap();
        }
        listener
    }

    #[derive(Clone, Copy)]
    pub(in crate::runtime) enum StartupInterval {
        Bound,
        BeforePrivateMode,
    }

    /// A `u32` big-endian length prefix followed by `body`, built without the production framer.
    pub(crate) fn independent_frame(body: &[u8]) -> Vec<u8> {
        let mut bytes = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
        bytes.extend_from_slice(body);
        bytes
    }

    pub(crate) fn activate(fixture: &mut Fixture) -> (RunArtifacts, RunLock) {
        let artifacts = fixture.artifacts();
        let held = transfer_setting(
            fixture,
            "status='running',runner_pid=?1,runner_start_identity=?2,child_pid=?1,child_start_identity=?2",
        );
        (artifacts, held)
    }

    /// Transfers the run to this process, then applies the `member_runs` SET list `columns`,
    /// where `?1` is this process's pid and `?2` its start identity.
    pub(crate) fn transfer_setting(fixture: &mut Fixture, columns: &str) -> RunLock {
        let held = RunLock::acquire(&fixture.conn, &fixture.run.owner())
            .unwrap()
            .unwrap();
        let process = ProcessIdentity::current().unwrap();
        let next = held
            .transfer_to_runner(&mut fixture.conn, &fixture.run.owner(), process.clone())
            .unwrap();
        fixture
            .conn
            .execute(
                &format!("UPDATE member_runs SET {columns} WHERE run_id=?3"),
                params![process.pid, process.start_identity, next.run_id],
            )
            .unwrap();
        fixture.run = storage::get_run(&fixture.conn, next.run_id).unwrap();
        held
    }

    pub(crate) struct SilentServer(pub(crate) UnixListener);

    impl SilentServer {
        pub(crate) fn start(path: &Path) -> Self {
            Self(bound_socket(path, 0o600, true))
        }
    }

    pub(crate) fn health(run: &RunRecord) -> Value {
        json!({
            "identity": ControlIdentity::from_run(run),
            "runner": {"pid":run.runner_pid.unwrap(), "start_identity":run.runner_start_identity},
            "child": {"pid":run.child_pid.unwrap(), "start_identity":run.child_start_identity},
            "output_seq":17, "observation":{
                "visibility":"not_visible", "eligibility":"composer_empty", "degraded":false,
                "diagnostic":null, "writer_diagnostic":null,
                "pending_count":0, "gap_count":0, "gap_open_since":null, "geometry":null
            },
            "message_delivery":null
        })
    }

    pub(crate) fn read_fixture_request(peer: &mut UnixStream) -> Value {
        let frame = read_fixture_frame(peer);
        serde_json::from_slice(&frame[4..]).unwrap()
    }

    pub(crate) fn read_fixture_frame(peer: &mut UnixStream) -> Vec<u8> {
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut header = [0; 4];
        peer.read_exact(&mut header).unwrap();
        let length = u32::from_be_bytes(header) as usize;
        assert!((1..=1024).contains(&length));
        let mut frame = header.to_vec();
        frame.resize(4 + length, 0);
        peer.read_exact(&mut frame[4..]).unwrap();
        frame
    }

    pub(crate) fn with_health_reply<T>(
        fixture: &mut Fixture,
        delivery: Value,
        check: impl FnOnce(&Fixture) -> T,
    ) -> T {
        with_recorded_health_reply(fixture, delivery, check).0
    }

    pub(crate) fn with_recorded_health_reply<T>(
        fixture: &mut Fixture,
        delivery: Value,
        check: impl FnOnce(&Fixture) -> T,
    ) -> (T, Vec<Value>) {
        let (artifacts, _lock) = activate(fixture);
        let listener = SilentServer::start(&artifacts.paths.control_socket).0;
        let mut snapshot = health(&fixture.run);
        snapshot["message_delivery"] = delivery;
        let reply = encode_reply(Ok(snapshot)).unwrap();
        let expected = serde_json::to_value(LifecycleRequest::health(&fixture.run)).unwrap();
        std::thread::scope(|scope| {
            let (stop, stopped) = std::sync::mpsc::channel::<()>();
            let server = scope.spawn(move || {
                let mut requests = Vec::new();
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    stopped.recv_timeout(Duration::from_millis(1))
                {
                    let (mut peer, _) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == ErrorKind::WouldBlock => continue,
                        Err(error) => panic!("health fixture could not accept: {error}"),
                    };
                    let start = Instant::now();
                    let frame = read_fixture_frame(&mut peer);
                    assert_eq!(
                        serde_json::from_slice::<Value>(&frame[4..]).unwrap(),
                        expected
                    );
                    peer.write_all(&reply).unwrap();
                    requests.push(json!({
                        "elapsed_ms": start.elapsed().as_millis(),
                        "request_hex": crate::digest::hex(&frame),
                        "reply_hex": crate::digest::hex(&reply)
                    }));
                }
                requests
            });
            let result = check(fixture);
            drop(stop);
            (result, server.join().unwrap())
        })
    }

    /// A tested, visible permission inspection with every identity field set.
    pub(crate) fn inspection() -> PermissionInspection {
        serde_json::from_value(json!({
            "event_id":11,"message_id":14,"member_id":3,"fleet_id":2,"director_member_id":1,
            "run_id":7,"owner_epoch":2,"interaction_id":12,"episode_seq":1,
            "classification":"permission_request","visibility":"visible",
            "backend":"opencode","native_version":"2.1.4","answer_rule_id":"opencode-shell-allow-enter",
            "answer_capability":"tested","capability_reason":null,"supported_decisions":["allow","deny"],
            "supported_choices":[],
            "request_token":"a".repeat(64),"output_seq":5,"evidence":{"rule_id":"opencode-shell-permission"},
            "missing_evidence":["arguments","cwd"]
        }))
        .expect("the fixture inspection matches the reply shape")
    }

    /// A tested, visible question inspection offering two dismissal choices.
    pub(crate) fn question_inspection() -> PermissionInspection {
        serde_json::from_value(question_fields()).expect("the question matches the reply shape")
    }

    pub(super) fn question_fields() -> Value {
        json!({
            "event_id":11,"message_id":14,"member_id":3,"fleet_id":2,"director_member_id":1,
            "run_id":7,"owner_epoch":2,"interaction_id":12,"episode_seq":1,
            "classification":"question","visibility":"visible",
            "backend":"claude","native_version":"2.1.312","answer_rule_id":null,
            "answer_capability":"tested","capability_reason":null,"supported_decisions":[],
            "supported_choices":[
                {"choice_id":"not-now","label":"Not now","scope":"persistent"},
                {"choice_id":"dont-show-again","label":"Don't show again","scope":"persistent"}
            ],
            "request_token":"a".repeat(64),"output_seq":5,"evidence":{"rule_id":"claude-auto-startup"},
            "missing_evidence":[]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::runtime::test_support::Fixture;
    use crate::time::test_support::TestClock;
    use serde_json::json;
    use std::net::Shutdown;
    use std::time::Duration;

    fn later(origin: Instant, millis: u64) -> Instant {
        origin.checked_add(Duration::from_millis(millis)).unwrap()
    }

    #[test]
    fn frames_partial_complete_and_new_tail_keep_each_first_header_time() {
        let bodies = [b"first".as_slice(), b"second", b"third"];
        let encoded = bodies.map(independent_frame);
        let t = Instant::now();
        let mut decoder = ControlDecoder::new();
        assert!(
            decoder
                .feed_admitted(&encoded[0][..2], t)
                .unwrap()
                .is_empty()
        );
        let mut next = encoded[0][2..].to_vec();
        next.extend_from_slice(&encoded[1]);
        next.extend_from_slice(&encoded[2][..1]);
        let frames = decoder.feed_admitted(&next, later(t, 10)).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].body(), bodies[0]);
        assert_eq!(frames[0].admitted_at(), t);
        assert_eq!(frames[1].body(), bodies[1]);
        assert_eq!(frames[1].admitted_at(), later(t, 10));
        assert!(decoder.finish().is_err());
        let tail = decoder
            .feed_admitted(&encoded[2][1..], later(t, 20))
            .unwrap();
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].body(), bodies[2]);
        assert_eq!(tail[0].admitted_at(), later(t, 10));
        decoder.finish().unwrap();
    }

    #[test]
    fn frames_inclusive_body_limit_and_header_only_oversize_rejection() {
        let t = Instant::now();
        let body = vec![b'x'; 65536];
        let mut decoder = ControlDecoder::new();
        let frames = decoder.feed_admitted(&independent_frame(&body), t).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].body(), body);
        assert_eq!(frames[0].admitted_at(), t);
        decoder.finish().unwrap();
        for size in [65537u32, u32::MAX] {
            let mut decoder = ControlDecoder::new();
            let header = size.to_be_bytes();
            for byte in &header[..3] {
                assert!(decoder.feed_admitted(&[*byte], t).unwrap().is_empty());
            }
            assert!(
                decoder.feed_admitted(&header[3..], later(t, 10)).is_err(),
                "declared {size}"
            );
        }
    }

    #[test]
    fn runner_readiness_post_start_health_preserves_strict_endpoint_failures() {
        for interval in [StartupInterval::Bound, StartupInterval::BeforePrivateMode] {
            let mut endpoint = Endpoint::new();
            let _held = transfer_setting(
                &mut endpoint.fixture,
                "status='running',child_pid=?1,child_start_identity=?2",
            );
            let listener = match interval {
                StartupInterval::Bound => bound_socket(endpoint.path(), 0o600, false),
                StartupInterval::BeforePrivateMode => bound_socket(endpoint.path(), 0o644, true),
            };
            let started = Instant::now();
            let result = probe_health(
                &endpoint.fixture.run,
                started + Duration::from_secs(1),
                &crate::time::SystemClock,
            );
            assert!(result.is_err(), "{result:?}");
            assert!(started.elapsed() < Duration::from_millis(500));
            if matches!(interval, StartupInterval::BeforePrivateMode) {
                assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
            }
        }
    }

    #[test]
    fn runner_health_real_silent_endpoint_is_bounded_and_probe_is_read_only() {
        let mut fixture = Fixture::new();
        let (artifacts, _held) = activate(&mut fixture);
        let server = SilentServer::start(&artifacts.paths.control_socket);
        let before = std::fs::read(fixture.conn.path().unwrap()).unwrap();
        let start = Instant::now();
        let deadline = start + Duration::from_millis(80);
        assert!(matches!(
            probe_health(&fixture.run, deadline, &crate::time::SystemClock),
            Err(CafleetError::DeadlineExceeded)
        ));
        server.0.accept().unwrap();
        assert!(start.elapsed() < Duration::from_millis(750));
        assert_eq!(std::fs::read(fixture.conn.path().unwrap()).unwrap(), before);
    }

    #[test]
    fn health_decode_keeps_delivery_independent_of_observation_and_requires_a_started_child() {
        let mut fixture = Fixture::new();
        let (_artifacts, _lock) = activate(&mut fixture);
        let mut stopped = fixture.run.clone();
        stopped.child_pid = None;
        stopped.child_start_identity = None;
        let good = health(&fixture.run);
        let cases = [
            (
                "pending",
                json!({"state":"accounting_pending","message_id":1}),
                true,
                true,
            ),
            (
                "fenced",
                json!({"state":"fenced","message_id":37}),
                true,
                true,
            ),
            (
                "unknown state",
                json!({"state":"ready","message_id":37}),
                true,
                false,
            ),
            (
                "zero ID",
                json!({"state":"fenced","message_id":0}),
                true,
                false,
            ),
            (
                "no child",
                json!({"state":"accounting_pending","message_id":37}),
                false,
                false,
            ),
            ("routine before child start", json!(null), false, true),
        ];
        for (name, delivery, started, accepted) in cases {
            let mut reply = good.clone();
            reply["message_delivery"] = delivery;
            let run = if started {
                &fixture.run
            } else {
                reply["child"] = Value::Null;
                reply["observation"] = Value::Null;
                reply["output_seq"] = json!(0);
                &stopped
            };
            let decoded = HealthSnapshot::decode(reply.clone(), run);
            if accepted {
                let decoded = decoded.unwrap_or_else(|cause| panic!("{name}: {cause}"));
                assert_eq!(
                    serde_json::to_string(&decoded.message_delivery).unwrap(),
                    reply["message_delivery"].to_string(),
                    "{name}"
                );
                assert_eq!(
                    decoded.observation.as_ref().map(|o| o.degraded),
                    started.then_some(false),
                    "{name}"
                );
            } else {
                assert!(decoded.is_err(), "{name}");
            }
        }
    }

    #[test]
    fn health_decode_refuses_private_diagnostics_and_gap_times_outside_a_degraded_gap() {
        let mut fixture = Fixture::new();
        let (_artifacts, _lock) = activate(&mut fixture);
        let run = &fixture.run;
        let mut gap = health(run);
        let since = "2026-11-21T12:04:08.000000+00:00";
        gap["observation"] = json!({
            "visibility":"unknown", "eligibility":"hold:gap", "degraded":true,
            "diagnostic":"sink_unavailable", "writer_diagnostic":"database is locked",
            "pending_count":0, "gap_count":1, "gap_open_since":since, "geometry":null
        });
        let repeated = duplicate(&reply(gap.clone()), "/result/observation/eligibility");
        let Err(error) = decode_reply::<Value>(repeated.as_bytes()) else {
            panic!("accepted duplicate observation eligibility");
        };
        assert_eq!(
            error.message(),
            "malformed or duplicate control JSON fields"
        );
        for (field, replacement) in [
            ("eligibility", json!({"state":"hold","reason":"gap"})),
            ("eligibility", json!("hold:undefined")),
            ("eligibility", json!("hold:unknown")),
            ("eligibility", Value::Null),
            ("screen", json!("private screen")),
            ("diagnostic", json!("private exception")),
            ("writer_diagnostic", json!("x".repeat(513))),
        ] {
            let mut bad = gap.clone();
            bad["observation"][field] = replacement.clone();
            let decoded = decode_reply(&bytes(&reply(bad)))
                .and_then(|result| HealthSnapshot::decode(result, run));
            assert!(decoded.is_err(), "{field}={replacement}");
        }
        let result = decode_reply(&bytes(&reply(gap.clone()))).unwrap();
        let snapshot = HealthSnapshot::decode(result, run).unwrap();
        let observation = snapshot.observation.unwrap();
        assert_eq!(observation.gap_open_since.as_deref(), Some(since));
        assert_eq!(
            observation.writer_diagnostic.as_deref(),
            Some("database is locked")
        );
        gap["observation"]["degraded"] = json!(false);
        gap["observation"]["diagnostic"] = Value::Null;
        gap["observation"]["writer_diagnostic"] = Value::Null;
        assert!(HealthSnapshot::decode(gap, run).is_err());
    }

    #[test]
    fn health_decode_requires_hold_for_visibility_pressure_and_degradation() {
        let mut fixture = Fixture::new();
        let (_artifacts, _lock) = activate(&mut fixture);
        let good = health(&fixture.run);
        HealthSnapshot::decode(good.clone(), &fixture.run).unwrap();
        for (field, replacement) in [
            ("visibility", json!("visible")),
            ("visibility", json!("obscured")),
            ("visibility", json!("unknown")),
            ("pending_count", json!(1)),
            ("degraded", json!(true)),
        ] {
            let mut bad = good.clone();
            bad["observation"][field] = replacement.clone();
            if field == "degraded" {
                bad["observation"]["diagnostic"] = json!("sink_unavailable");
            }
            assert!(
                HealthSnapshot::decode(bad, &fixture.run).is_err(),
                "{field}={replacement}"
            );
        }
    }

    #[test]
    fn health_decode_preserves_process_generation_and_control_identity_checks() {
        let mut fixture = Fixture::new();
        let (_artifacts, _lock) = activate(&mut fixture);
        let good = health(&fixture.run);
        HealthSnapshot::decode(good.clone(), &fixture.run).unwrap();
        for field in ["epoch", "nonce", "runner", "child"] {
            let mut value = good.clone();
            match field {
                "epoch" => value["identity"]["owner_epoch"] = json!(fixture.run.owner_epoch + 1),
                "nonce" => value["identity"]["launch_nonce"] = json!("b".repeat(64)),
                "runner" => value["runner"]["start_identity"] = json!("stale generation"),
                _ => value["child"]["start_identity"] = json!("stale generation"),
            }
            let error = HealthSnapshot::decode(value, &fixture.run).unwrap_err();
            assert_ne!(error.message(), "invalid runner health response", "{field}");
        }
    }

    #[test]
    fn health_decode_requires_nullable_keys_and_masks_malformed_wire_values() {
        let mut fixture = Fixture::new();
        let (_artifacts, _lock) = activate(&mut fixture);
        let mut good = health(&fixture.run);
        good["observation"] = Value::Null;
        assert!(HealthSnapshot::decode(good.clone(), &fixture.run).is_ok());
        for key in [
            "identity",
            "runner",
            "child",
            "output_seq",
            "observation",
            "message_delivery",
        ] {
            let mut value = good.clone();
            value.as_object_mut().unwrap().shift_remove(key).unwrap();
            let error = HealthSnapshot::decode(value, &fixture.run).unwrap_err();
            assert_eq!(error.message(), "invalid runner health response", "{key}");
        }
        let cases = [
            ("non-object", json!(["private wire value"])),
            (
                "runner type",
                json!({"runner":{"pid":"private wire value","start_identity":"x"}}),
            ),
            (
                "output sequence type",
                json!({"output_seq":"private wire value"}),
            ),
            (
                "delivery enum",
                json!({"message_delivery":{"state":"private wire value","message_id":1}}),
            ),
        ];
        for (case, patch) in cases {
            let value = if let Some(fields) = patch.as_object() {
                let mut reply = good.clone();
                reply.as_object_mut().unwrap().extend(fields.clone());
                reply
            } else {
                patch
            };
            let error = HealthSnapshot::decode(value, &fixture.run).unwrap_err();
            assert_eq!(error.message(), "invalid runner health response", "{case}");
        }
        let mut childless = good;
        childless["child"] = Value::Null;
        assert!(HealthSnapshot::decode(childless, &fixture.run).is_err());
    }

    fn identity() -> Value {
        json!({
            "database_identity_json":{
                "canonical_path":"/private/db", "instance_id":"b".repeat(32), "device":1, "inode":2
            },
            "fleet_id":2, "member_id":3, "director_member_id":1, "run_id":7,
            "owner_epoch":2, "launch_nonce":"c".repeat(64)
        })
    }

    fn input(fields: Value) -> Value {
        let mut request = json!({
            "protocol_version":1, "identity":identity(), "expires_at_mono_ns":50_000_000_000u64
        });
        let Value::Object(fields) = fields else {
            panic!("input fields must be an object");
        };
        request.as_object_mut().unwrap().extend(fields);
        request
    }

    fn prompt() -> Value {
        input(json!({
            "kind":"submit_prompt", "operation_key":"fixture:prompt",
            "input_kind":"prompt", "literal":"private literal 世界"
        }))
    }

    fn inspect() -> Value {
        input(json!({
            "kind":"permission_inspect", "interaction_id":12, "event_id":11, "director_member_id":1
        }))
    }

    fn respond(answer: Value) -> Value {
        let mut request = input(json!({
            "kind":"permission_respond", "interaction_id":12, "event_id":11, "director_member_id":1,
            "expected_run_id":7, "expected_owner_epoch":2, "request_token":"a".repeat(64)
        }));
        let Value::Object(answer) = answer else {
            panic!("permission answer fields must be an object");
        };
        request.as_object_mut().unwrap().extend(answer);
        request
    }

    fn query() -> Value {
        input(json!({"kind":"receipt","action":"query","operation_key":"fixture:query"}))
    }

    fn reconcile() -> Value {
        input(json!({
            "kind":"receipt", "action":"reconcile", "input_id":13, "expected_state":"uncertain",
            "disposition":"submitted", "evidence_ref":"private evidence"
        }))
    }

    fn bytes(value: &Value) -> Vec<u8> {
        serde_json::to_vec(value).unwrap()
    }

    #[track_caller]
    fn decoded(value: &Value) -> InputControlRequest {
        match decode_service_request(&bytes(value)) {
            Ok(ServiceControlRequest::Input(request)) => *request,
            Ok(ServiceControlRequest::Lifecycle(_)) => panic!("{value} must route to input"),
            Err(error) => panic!("{value} decodes: {error}"),
        }
    }

    fn padded(mut value: Value, pointer: &str, target: usize) -> Value {
        *value.pointer_mut(pointer).unwrap() = json!("");
        let overhead = bytes(&value).len();
        assert!(target >= overhead + 3);
        *value.pointer_mut(pointer).unwrap() =
            json!(format!("界{}", "x".repeat(target - overhead - 3)));
        assert_eq!(bytes(&value).len(), target);
        value
    }

    #[test]
    fn request_encoding_is_flat_with_required_nulls_and_exact_utf8_frame_cap() {
        let exec = input(json!({
            "kind":"submit_exec", "operation_key":"fixture:exec", "input_kind":"exec", "literal":"pwd"
        }));
        let retire = input(json!({"kind":"receipt", "action":"retire", "input_id":13}));
        for good in [
            prompt(),
            exec,
            inspect(),
            respond(json!({"decision":"allow"})),
            respond(json!({"choice":"not-now"})),
            query(),
            retire,
            reconcile(),
        ] {
            let encoded = encode_input_request(&decoded(&good)).unwrap();
            assert_eq!(encoded, independent_frame(&bytes(&good)), "{good}");
        }
        let good = padded(prompt(), "/literal", 65536);
        let mut request = decoded(&good);
        assert_eq!(
            encode_input_request(&request).unwrap(),
            independent_frame(&bytes(&good))
        );
        let InputControlOperation::SubmitPrompt(input) = &mut request.operation else {
            panic!("expected prompt");
        };
        input.literal.push('x');
        assert!(encode_input_request(&request).is_err());
        let mut request = decoded(&prompt());
        request.expires_at_mono_ns = 0;
        assert!(encode_input_request(&request).is_err());
    }

    fn duplicate(value: &Value, path: &str) -> String {
        let (_, field) = path.rsplit_once('/').unwrap();
        let pair = format!(r#""{field}":{}"#, value.pointer(path).unwrap());
        let original = value.to_string();
        assert_eq!(original.matches(&pair).count(), 1, "{path}");
        original.replacen(&pair, &format!("{pair},{pair}"), 1)
    }

    fn assert_private(error: CafleetError) {
        let diagnostic = format!("{error:?} {error} {}", error.message());
        for secret in [
            "private literal",
            "private evidence",
            &"a".repeat(64),
            "/private/db",
            "private-id",
        ] {
            assert!(!diagnostic.contains(secret), "{diagnostic}");
        }
    }

    #[test]
    fn exact_reencoding_refuses_defaulted_flattened_float_and_duplicated_fields() {
        let health = json!({"protocol_version":1, "kind":"health", "identity":identity()});
        assert!(matches!(
            decode_service_request(&bytes(&health)).unwrap(),
            ServiceControlRequest::Lifecycle(LifecycleRequest::Health { .. })
        ));
        for (request, field) in [
            (health, "/kind"),
            (prompt(), "/identity/database_identity_json/instance_id"),
        ] {
            let repeated = duplicate(&request, field);
            assert!(
                decode_service_request(repeated.as_bytes()).is_err(),
                "{field}"
            );
        }
        for answer in [
            json!({}),
            json!({"decision":null}),
            json!({"choice":null}),
            json!({"decision":"allow","choice":null}),
            json!({"decision":null,"choice":"not-now"}),
            json!({"decision":"allow","choice":"not-now"}),
        ] {
            let request = respond(answer.clone());
            let Err(error) = decode_service_request(&bytes(&request)) else {
                panic!("accepted invalid permission answer {answer}");
            };
            assert_private(error);
        }
        for (mut request, field, value) in [
            (prompt(), "protocol_version", json!(1.0)),
            (prompt(), "expires_at_mono_ns", json!(50_000_000_000.0)),
            (prompt(), "input_kind", json!("exec")),
            (query(), "input_id", json!(13)),
            (
                respond(json!({"choice":"not-now"})),
                "expected_owner_epoch",
                json!(1),
            ),
            (reconcile(), "evidence_ref", json!("private evidence\n")),
        ] {
            request[field] = value;
            let Err(error) = decode_service_request(&bytes(&request)) else {
                panic!("accepted invalid {field}");
            };
            assert_private(error);
        }
    }

    #[test]
    fn identity_decode_and_encode_refuse_invalid_database_and_nonce_privately() {
        for field in ["database_identity_json", "launch_nonce"] {
            let mut bad = prompt();
            if field == "database_identity_json" {
                bad["identity"][field]["canonical_path"] = json!("private-id/relative");
            } else {
                bad["identity"][field] = json!("private-id");
            }
            let Err(error) = decode_service_request(&bytes(&bad)) else {
                panic!("decoded invalid {field}");
            };
            assert_private(error);
            let mut request = decoded(&prompt());
            request.identity = serde_json::from_value(bad["identity"].take()).unwrap();
            assert_private(encode_input_request(&request).unwrap_err());
        }
    }

    fn queued() -> Value {
        json!({
            "status":"queued", "input_id":13, "stage":"zero_bytes", "output_seq":null,
            "reason":"waiting", "delivery":{"status":"queued","method":null,"reason":"interaction_open"}
        })
    }

    fn reply(result: Value) -> Value {
        json!({"protocol_version":1,"result":result})
    }

    #[track_caller]
    fn check_reply(request: &InputControlRequest, good: &Value) -> InputControlReply {
        let body = bytes(good);
        let actual = decode_input_reply(&body, request).unwrap();
        assert_eq!(
            encode_input_reply(Ok(&actual)).unwrap(),
            independent_frame(&body)
        );
        actual
    }

    #[track_caller]
    fn reject_changes(request: &InputControlRequest, good: &Value, changes: &[(&str, Value)]) {
        check_reply(request, good);
        for (path, value) in changes {
            let mut bad = good.clone();
            *bad.pointer_mut(path).unwrap() = value.clone();
            let Err(error) = decode_input_reply(&bytes(&bad), request) else {
                panic!("accepted {path}={value}");
            };
            assert_private(error);
        }
    }

    #[test]
    fn reply_queued_submission_requires_zero_bytes_a_durable_id_and_a_delivery_projection() {
        let request = decoded(&prompt());
        let mut good = reply(json!({"kind":"submission","submission":queued()}));
        reject_changes(
            &request,
            &good,
            &[
                ("/protocol_version", json!(1.0)),
                ("/result/submission/input_id", Value::Null),
                ("/result/submission/stage", json!("partial")),
                ("/result/submission/delivery", Value::Null),
                ("/result/submission/delivery/status", json!("held")),
            ],
        );
        let repeated = duplicate(&good, "/result/submission/input_id");
        assert!(decode_input_reply(repeated.as_bytes(), &request).is_err());
        let exact = padded(good.clone(), "/result/submission/reason", 65536);
        let mut actual = check_reply(&request, &exact);
        let InputControlReply::Submission(submission) = &mut actual else {
            panic!("expected submission");
        };
        submission.reason.as_mut().unwrap().push('x');
        assert!(encode_input_reply(Ok(&actual)).is_err());
        good["error"] = json!("failed");
        assert!(decode_input_reply(&bytes(&good), &request).is_err());
    }

    #[test]
    fn ordinary_submission_codec_requires_a_cause_only_for_refusals() {
        let request = decoded(&prompt());
        let rejection = json!({
            "status":"rejected", "input_id":null, "stage":"zero_bytes", "output_seq":null,
            "reason":"plain_limit", "delivery":null
        });
        let acceptance = json!({
            "status":"accepted", "input_id":8, "stage":"submitted", "output_seq":null,
            "reason":null, "delivery":{"status":"submitted","method":"profile","reason":null}
        });
        for (case, mut submission, reason) in [
            ("missing rejection cause", rejection.clone(), Value::Null),
            ("blank rejection cause", rejection.clone(), json!(" \t")),
            (
                "acceptance with cause",
                acceptance.clone(),
                json!("private wire value"),
            ),
        ] {
            submission["reason"] = reason;
            let wire = reply(json!({"kind":"submission","submission":submission}));
            let error = decode_input_reply(&bytes(&wire), &request)
                .err()
                .expect(case);
            assert_private(error);
            let typed = serde_json::from_value(submission).unwrap();
            assert!(
                encode_input_reply(Ok(&InputControlReply::Submission(typed))).is_err(),
                "{case}"
            );
        }
        for submission in [rejection, acceptance] {
            check_reply(
                &request,
                &reply(json!({"kind":"submission","submission":submission})),
            );
        }
    }

    #[test]
    fn reply_question_inspection_carries_unique_choices_for_the_requested_event_and_owner() {
        let mut question = question_fields();
        question["evidence"] = storage::metadata_evidence(&json!({
            "backend":"claude","native_version":"2.1.312","rule_id":"claude-auto-startup","screen_seq":5
        })).unwrap();
        let good = reply(json!({"kind":"inspection", "request":question}));
        reject_changes(
            &decoded(&inspect()),
            &good,
            &[
                ("/result/request/event_id", json!(12)),
                ("/result/request/owner_epoch", json!(3)),
                ("/result/request/supported_decisions", json!(["allow"])),
                (
                    "/result/request/supported_choices/1/choice_id",
                    json!("not-now"),
                ),
                (
                    "/result/request/evidence/rule_id",
                    json!("private evidence"),
                ),
            ],
        );
    }

    #[test]
    fn reply_permission_response_names_the_requested_answer_and_includes_the_unused_null() {
        for (selected, answer, mismatch, unused, other_answer) in [
            ("decision", "allow", "deny", "choice", "not-now"),
            ("choice", "not-now", "later", "decision", "allow"),
        ] {
            let request = serde_json::from_value::<Frame<InputControlRequest>>(respond(
                json!({(selected):answer}),
            ))
            .unwrap()
            .body;
            let (decision, choice) = if selected == "decision" {
                (Some(answer), None)
            } else {
                (None, Some(answer))
            };
            let mut good = reply(json!({"kind":"permission_response","response":{
                "status":"uncertain", "member_id":3, "run_id":7, "owner_epoch":2,
                "interaction_id":12, "event_id":11, "decision":decision, "choice":choice,
                "stage":"partial", "output_seq":2, "reason":"short write"
            }}));
            let selected_path = format!("/result/response/{selected}");
            let unused_path = format!("/result/response/{unused}");
            reject_changes(
                &request,
                &good,
                &[
                    (&selected_path, json!(mismatch)),
                    (&selected_path, Value::Null),
                    (&unused_path, json!(other_answer)),
                    ("/result/response/status", json!("accepted")),
                    ("/result/response/reason", json!(" ")),
                    ("/result/response/event_id", json!(12)),
                ],
            );
            good["result"]["response"]
                .as_object_mut()
                .unwrap()
                .remove(unused)
                .unwrap();
            assert!(
                decode_input_reply(&bytes(&good), &request).is_err(),
                "{selected} reply requires an explicit null {unused}"
            );
        }
    }

    #[test]
    fn reply_receipts_match_action_and_inner_and_outer_input_ids() {
        let present = reply(json!({"kind":"receipt","receipt":{
            "status":"present", "input_id":13, "submission":queued()
        }}));
        reject_changes(
            &decoded(&query()),
            &present,
            &[("/result/receipt/submission/input_id", json!(14))],
        );
        assert!(decode_input_reply(&bytes(&present), &decoded(&prompt())).is_err());
        let mut settled = reply(json!({"kind":"receipt","receipt":{
            "status":"settled", "input_id":13, "submission":null
        }}));
        let request = decoded(&reconcile());
        reject_changes(
            &request,
            &settled,
            &[
                ("/result/receipt/input_id", json!(14)),
                ("/result/receipt/status", json!("retired")),
            ],
        );
        settled["result"]["receipt"]
            .as_object_mut()
            .unwrap()
            .remove("submission")
            .unwrap();
        assert!(decode_input_reply(&bytes(&settled), &request).is_err());
    }

    fn exchange(response: &[u8], eof: bool, budget: Duration) -> Result<InputControlReply> {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        peer.write_all(response).unwrap();
        if eof {
            peer.shutdown(Shutdown::Write).unwrap();
        }
        let mut client = ControlClient {
            stream,
            decoder: ControlDecoder::new(),
        };
        let start = Instant::now();
        let clock = TestClock::starting_at(start);
        let result = client.exchange_input(&decoded(&prompt()), start + budget, &clock);
        if !budget.is_zero() {
            let expected = independent_frame(&bytes(&prompt()));
            let mut actual = vec![0; expected.len()];
            peer.read_exact(&mut actual).unwrap();
            assert_eq!(actual, expected);
        }
        assert_eq!(
            peer.read(&mut [0]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        if matches!(result, Err(CafleetError::DeadlineExceeded)) {
            assert_eq!(clock.elapsed(), budget);
        }
        result
    }

    #[test]
    fn exchange_rejects_extra_reply_trailing_partial_and_premature_eof() {
        let budget = Duration::from_millis(15);
        let response = reply(json!({"kind":"submission","submission":{
            "status":"uncertain","input_id":13,"stage":"partial","output_seq":null,
            "reason":"short write","delivery":{"status":"uncertain","method":"fallback","reason":null}
        }}));
        let good = independent_frame(&bytes(&response));
        let InputControlReply::Submission(actual) = exchange(&good, false, budget).unwrap() else {
            panic!("expected submission");
        };
        assert_eq!(json!(actual), response["result"]["submission"]);
        let error = independent_frame(br#"{"protocol_version":1,"error":"failed"}"#);
        assert!(matches!(exchange(&error, false, budget),
            Err(CafleetError::App(message)) if message == "runner control: failed"));
        for (case, data, reason) in [
            (
                "extra reply",
                good.repeat(2),
                "unexpected multiple control replies",
            ),
            (
                "partial tail",
                [&good[..], &good[..2]].concat(),
                "truncated control frame",
            ),
            ("header EOF", good[..2].to_vec(), "truncated control frame"),
            (
                "body EOF",
                good[..good.len() - 1].to_vec(),
                "truncated control frame",
            ),
        ] {
            let Err(error) = exchange(&data, true, budget) else {
                panic!("accepted {case}");
            };
            assert_eq!(error.message(), reason, "{case}");
        }
    }

    #[test]
    fn expired_and_stalled_exchanges_keep_the_original_deadline() {
        for budget in [Duration::ZERO, Duration::from_millis(15)] {
            assert!(
                matches!(
                    exchange(&[0, 0], false, budget),
                    Err(CafleetError::DeadlineExceeded)
                ),
                "{budget:?}"
            );
        }
    }
}
