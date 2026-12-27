use crate::broker::runtime::*;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;

const EVIDENCE_FIELDS: [&str; 4] = ["backend", "native_version", "rule_id", "screen_seq"];

#[cfg(test)]
pub(crate) fn metadata_evidence(raw: &Value) -> Result<Value, CafleetError> {
    let raw = raw
        .as_object()
        .ok_or_else(|| invalid("evidence", "object required"))?;
    let mut fields = Map::with_capacity(EVIDENCE_FIELDS.len() + 1);
    for key in EVIDENCE_FIELDS {
        let value = raw
            .get(key)
            .ok_or_else(|| invalid(key, "required evidence field"))?;
        fields.insert(key.into(), value.clone());
    }
    screen_evidence_value(Value::Object(fields))
}

pub(crate) fn screen_evidence(
    backend: &str,
    native_version: Option<&str>,
    rule_id: &str,
    screen_seq: u64,
) -> Result<Value, CafleetError> {
    screen_evidence_value(json!({
        "backend": backend, "native_version": native_version,
        "rule_id": rule_id, "screen_seq": screen_seq,
    }))
}

fn screen_evidence_value(mut evidence: Value) -> Result<Value, CafleetError> {
    validate_identity_fields(
        evidence
            .as_object()
            .expect("evidence identity is an object"),
    )?;
    let canonical = crate::digest::canonical_json_in_place(&mut evidence);
    evidence["evidence_digest"] = Value::String(crate::digest::sha256_hex(canonical.as_bytes()));
    Ok(evidence)
}

/// The metadata evidence of a run-scoped event that no screen form produced.
pub(crate) fn run_evidence(
    run: &RunRecord,
    rule_id: &str,
    screen_seq: u64,
) -> Result<Value, CafleetError> {
    screen_evidence(
        &run.backend,
        run.native_version.as_deref(),
        rule_id,
        screen_seq,
    )
}

pub(crate) fn validate_evidence(value: &Value) -> Result<(), CafleetError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("evidence_json", "object required"))?;
    require(
        object.len() == EVIDENCE_FIELDS.len() + 1
            && EVIDENCE_FIELDS
                .iter()
                .chain(["evidence_digest"].iter())
                .all(|key| object.contains_key(*key)),
        "evidence_json",
        "metadata evidence has exactly its identity fields and digest",
    )?;
    let mut identity = object.clone();
    let digest = identity
        .remove("evidence_digest")
        .expect("digest field is present");
    let expected = screen_evidence_value(Value::Object(identity))?;
    require(
        digest == expected["evidence_digest"],
        "evidence_digest",
        "evidence digest mismatch",
    )
}

fn validate_identity_fields(object: &Map<String, Value>) -> Result<(), CafleetError> {
    for field in ["backend", "rule_id"] {
        require(
            object[field]
                .as_str()
                .is_some_and(|text| !text.is_empty() && text.len() <= 256),
            field,
            "bounded evidence identity required",
        )?;
    }
    require(
        object["native_version"].is_null()
            || object["native_version"]
                .as_str()
                .is_some_and(|text| text.len() <= 256),
        "native_version",
        "nullable bounded string required",
    )?;
    require(
        object["screen_seq"].as_u64().is_some(),
        "screen_seq",
        "nonnegative sequence required",
    )
}

fn map_interaction(row: &rusqlite::Row<'_>) -> rusqlite::Result<InteractionRecord> {
    Ok(InteractionRecord {
        interaction_id: row.get("interaction_id")?,
        run_id: row.get("run_id")?,
        episode_seq: row.get("episode_seq")?,
        classification: row.get("classification")?,
        evidence_digest: row.get("evidence_digest")?,
        opened_at: row.get("opened_at")?,
        evidence_json: json_column(row, "evidence_json", false)?,
        closed_at: row.get("closed_at")?,
        close_reason: row.get("close_reason")?,
    })
}

pub(super) fn interaction(conn: &Connection, id: i64) -> Result<InteractionRecord, CafleetError> {
    let interaction = conn.query_row(
        "SELECT * FROM member_interactions WHERE interaction_id=?1",
        [id],
        map_interaction,
    )?;
    validate_evidence(&interaction.evidence_json)?;
    require(
        interaction.evidence_json["evidence_digest"].as_str()
            == Some(interaction.evidence_digest.as_str()),
        "member_interactions.evidence_digest",
        "stored evidence digest mismatch",
    )?;
    Ok(interaction)
}

fn map_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<RuntimeEventRecord> {
    let message_id = row.get::<_, Option<i64>>("message_id")?;
    let archive_reason = row.get::<_, Option<ArchiveReason>>("archive_reason")?;
    let notification_state = match (message_id, archive_reason) {
        (Some(_), None) => NotificationState::Inbox,
        (None, Some(_)) => NotificationState::Archived,
        _ => {
            return Err(crate::db::invalid_column(
                row.as_ref().column_index("message_id")?,
                row.get_ref("message_id")?.data_type(),
                "member_runtime_events.message_id/archive_reason",
                "exactly one notification destination is required".into(),
            ));
        }
    };
    Ok(RuntimeEventRecord {
        event_id: row.get("event_id")?,
        run_id: row.get("run_id")?,
        event_seq: row.get("event_seq")?,
        interaction_id: row.get("interaction_id")?,
        kind: row.get("kind")?,
        observed_at: row.get("observed_at")?,
        payload_json: json_column(row, "payload_json", false)?,
        notification_state,
        message_id,
        archive_reason,
    })
}

const PAYLOAD_LIMIT: usize = 16 * 1024;

pub(crate) fn latest_event_seq(
    conn: &Connection,
    run_id: i64,
) -> Result<Option<i64>, CafleetError> {
    conn.query_row(
        "SELECT MAX(event_seq) FROM member_runtime_events WHERE run_id=?1",
        [run_id],
        |row| row.get(0),
    )
    .map_err(CafleetError::from)
}

fn interaction_id_for_episode(
    conn: &Connection,
    run_id: i64,
    episode_seq: i64,
) -> Result<i64, CafleetError> {
    conn.query_row(
        "SELECT interaction_id FROM member_interactions WHERE run_id=?1 AND episode_seq=?2",
        params![run_id, episode_seq],
        |row| row.get(0),
    )
    .map_err(CafleetError::from)
}

fn source(kind: RuntimeEventKind) -> &'static str {
    match kind {
        RuntimeEventKind::InteractionOpened | RuntimeEventKind::InteractionClosed => {
            "runner_screen"
        }
        _ => "runner_lifecycle",
    }
}

pub(crate) fn get_event(
    conn: &Connection,
    event_id: i64,
) -> Result<RuntimeEventView, CafleetError> {
    verify_event(conn, event_id, None)
}

fn verify_event(
    conn: &Connection,
    event_id: i64,
    selected: Option<&crate::broker::MessageRecord>,
) -> Result<RuntimeEventView, CafleetError> {
    let event = conn
        .query_row(
            "SELECT * FROM member_runtime_events WHERE event_id=?1",
            [event_id],
            map_event,
        )
        .optional()?
        .ok_or_else(|| CafleetError::App(format!("Event {event_id} not found")))?;
    let run = runtime_snapshot(conn, event.run_id)?;
    historical_ownership(conn, &run.run)?;
    let interaction = event
        .interaction_id
        .map(|id| interaction(conn, id))
        .transpose()?;
    if let Some(interaction) = &interaction {
        require(
            interaction.run_id == event.run_id,
            "member_runtime_events.interaction_id",
            "cross-run interaction",
        )?;
    }
    let view = RuntimeEventView {
        event,
        run,
        interaction,
    };
    let transition = original(&view)?;
    validate_transition(&view.run.run, &transition)?;
    let event = &view.event;
    let delivery = matches!(
        event.kind,
        RuntimeEventKind::InputDeliveryResult | RuntimeEventKind::InputDeliveryStalled
    )
    .then(|| published_delivery(conn, event))
    .transpose()?;
    require(
        payload(
            &view.run.run,
            &transition,
            event.event_id,
            event.interaction_id,
            delivery.as_ref(),
        )? == event.payload_json,
        "payload_json",
        "stored payload does not match its event",
    )?;
    let serialized_payload = event.payload_json.to_string();
    require(
        serialized_payload.len() <= PAYLOAD_LIMIT,
        "payload_json",
        "payload exceeds bound",
    )?;
    if let Some(message_id) = event.message_id {
        let message = match selected {
            Some(message) => std::borrow::Cow::Borrowed(message),
            None => std::borrow::Cow::Owned(crate::broker::get_message(conn, message_id)?),
        };
        require(
            message.message_id == message_id
                && message.from_member_id == view.run.run.member_id
                && message.to_member_id == view.run.run.director_member_id
                && message.text == serialized_payload,
            "message_id",
            "event/message association mismatch",
        )?;
    } else {
        require(
            selected.is_none(),
            "message_id",
            "only inbox events bind a message",
        )?;
    }
    Ok(view)
}

pub(crate) fn event_reference(
    tx: &rusqlite::Transaction<'_>,
    message: &crate::broker::MessageRecord,
) -> Result<Option<String>, CafleetError> {
    let Some(event_id) = tx
        .query_row(
            "SELECT event_id FROM member_runtime_events WHERE message_id=?1",
            [message.message_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let view = verify_event(tx, event_id, Some(message))?;
    let run = view.run.run;
    require(
        database_identity(tx)? == run.database_identity_json,
        "member_runs.database_identity_json",
        "event run belongs to a different database",
    )?;
    require(
        [
            event_id,
            run.run_id,
            run.member_id,
            run.fleet_id,
            run.director_member_id,
        ]
        .into_iter()
        .all(|id| id > 0),
        "event_id",
        "runtime event reference requires positive identifiers",
    )?;
    Ok(Some(format!(
        r#"{{"event_id":{},"run_id":{},"member_id":{},"fleet_id":{},"director_member_id":{},"kind":{}}}"#,
        event_id,
        run.run_id,
        run.member_id,
        run.fleet_id,
        run.director_member_id,
        json!(view.event.kind),
    )))
}

const DELIVERY_RESULT_STAGES: [&str; 4] = ["zero_bytes", "partial", "submitted", "unknown"];

fn result_receipt(
    conn: &Connection,
    run_id: i64,
    input_id: i64,
    field: &str,
) -> Result<InputOperation, CafleetError> {
    let input = get_input(conn, input_id)?;
    require(
        input.run_id == run_id && (input.deferred_at.is_some() || input.stop_cause.is_some()),
        field,
        "delivery results describe this run's deferred or stopped ordinary inputs",
    )?;
    Ok(input)
}

fn result_stage(record: &Value) -> Result<&'static str, CafleetError> {
    DELIVERY_RESULT_STAGES
        .into_iter()
        .find(|stage| record["stage"].as_str() == Some(*stage))
        .ok_or_else(|| invalid("payload_json.stage", "delivery result stage required"))
}

fn submitted_selection(input: &InputOperation, published: &DeliveryProjection) -> bool {
    input.deferred_at.is_some()
        && input.stop_cause.is_none()
        && input.delivery_method.is_some()
        && published.status == DeliveryStatus::Submitted
        && published.method == input.delivery_method
        && published.reason == input.delivery_reason
}

pub(crate) fn submitted_result_committed(
    conn: &Connection,
    input: &InputOperation,
) -> Result<bool, CafleetError> {
    let first: Option<i64> = conn
        .query_row(
            "SELECT event_id FROM member_runtime_events
         WHERE run_id=?1 AND kind='input_delivery_result'
           AND json_extract(payload_json,'$.input_id')=?2
         ORDER BY event_seq LIMIT 1",
            params![input.run_id, input.input_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(event_id) = first else {
        return Ok(false);
    };
    let event = get_event(conn, event_id)?.event;
    let fields = published_delivery(conn, &event)?;
    require(
        fields.input_id == Some(input.input_id)
            && fields.stage == "submitted"
            && fields.cause.is_none()
            && fields
                .delivery
                .as_ref()
                .is_some_and(|delivery| submitted_selection(input, delivery)),
        "payload_json.delivery",
        "the first result must record the submitted attempt before reconciliation",
    )?;
    Ok(true)
}

fn published_delivery(
    conn: &Connection,
    event: &RuntimeEventRecord,
) -> Result<DeliveryFields, CafleetError> {
    let payload = &event.payload_json;
    if event.kind == RuntimeEventKind::InputDeliveryStalled {
        return stalled_delivery(conn, &get_run(conn, event.run_id)?, payload, true);
    }
    let input_id = payload["input_id"]
        .as_i64()
        .ok_or_else(|| invalid("payload_json.input_id", "input identity required"))?;
    let input = result_receipt(conn, event.run_id, input_id, "payload_json.input_id")?;
    let published: DeliveryProjection = serde_json::from_value(payload["delivery"].clone())
        .map_err(|_| invalid("payload_json.delivery", "delivery projection required"))?;
    let stage = result_stage(payload)?;
    let cause = match published.status {
        DeliveryStatus::Uncertain => input.stop_cause,
        _ => None,
    };
    let consistent = first_delivery_result(&input, Some(stage))?.is_some_and(|result| {
        result.delivery == published && result.stage == stage && result.cause == cause
    }) || (stage == "submitted"
        && input.state == InputState::Settled
        && input
            .evidence_ref
            .as_ref()
            .is_some_and(|evidence| !evidence.trim().is_empty())
        && submitted_selection(&input, &published))
        || (published.status == DeliveryStatus::Uncertain
            && input.deferred_at.is_some()
            && input.state != InputState::Ready
            && input.delivery_method.is_some()
            && published.method == input.delivery_method
            && published.reason == input.delivery_reason)
        || (published.status == DeliveryStatus::NotSubmitted
            && stage == "zero_bytes"
            && published == input.delivery());
    require(
        consistent,
        "payload_json.delivery",
        "delivery must match the input receipt's settled result",
    )?;
    Ok(DeliveryFields {
        input_id: Some(input_id),
        blocked_by_input_id: None,
        cause,
        action: Value::Null,
        waiting_since: None,
        archive: None,
        delivery: Some(published),
        stage: payload["stage"].clone(),
    })
}

pub(crate) fn original(view: &RuntimeEventView) -> Result<ObservedTransition, CafleetError> {
    let payload = &view.event.payload_json;
    let close_reason = payload
        .get("close_reason")
        .filter(|value| !value.is_null())
        .map(|value| {
            InteractionCloseReason::try_from(
                value
                    .as_str()
                    .ok_or_else(|| invalid("close_reason", "string required"))?,
            )
        })
        .transpose()?;
    Ok(ObservedTransition {
        run_id: view.event.run_id,
        event_seq: view.event.event_seq,
        episode_seq: view
            .interaction
            .as_ref()
            .map(|interaction| interaction.episode_seq),
        kind: view.event.kind,
        classification: view
            .interaction
            .as_ref()
            .map(|interaction| interaction.classification),
        observed_at: view.event.observed_at.clone(),
        evidence_json: payload["evidence"].clone(),
        close_reason,
        cause_json: if view.event.kind == RuntimeEventKind::InputDeliveryStalled {
            Some(
                json!({"kind":"input_delivery_stalled","input_id":payload["input_id"],
                "blocked_by_input_id":payload["blocked_by_input_id"],
                "waiting_since":payload["waiting_since"]}),
            )
        } else if view.event.kind == RuntimeEventKind::InputDeliveryResult {
            let mut cause = json!({"kind":"input_delivery_result",
                "input_id":payload["input_id"],"stage":payload["stage"]});
            if let Some(diagnostic) = payload.get("cause") {
                cause["cause"] = diagnostic.clone();
            }
            Some(cause)
        } else {
            payload
                .get("cause")
                .filter(|value| !value.is_null())
                .cloned()
        },
    })
}

/// The runner's internal record of a deferred input's first result: its input, its stage and
/// the receipt's recorded uncertain cause, carried as the transition's cause.
pub(crate) fn input_delivery_result_cause(
    input_id: i64,
    stage: &str,
    stop_cause: Option<StopCause>,
) -> Value {
    let mut cause = json!({"kind":"input_delivery_result","input_id":input_id,"stage":stage});
    if let Some(stop_cause) = stop_cause {
        cause["cause"] = stop_cause_payload(stop_cause);
    }
    cause
}

fn stop_cause_payload(cause: StopCause) -> Value {
    json!({"kind":cause.as_str()})
}

pub(crate) fn validate_transition(
    run: &RunRecord,
    transition: &ObservedTransition,
) -> Result<(), CafleetError> {
    require(
        transition.run_id == run.run_id && transition.event_seq > 0,
        "event_seq",
        "run or sequence mismatch",
    )?;
    rfc3339(&transition.observed_at, "observed_at")?;
    validate_evidence(&transition.evidence_json)?;
    require(
        transition.evidence_json["backend"] == run.backend,
        "evidence.backend",
        "backend mismatch",
    )?;
    require(
        transition.episode_seq.is_some() == transition.classification.is_some(),
        "episode_seq",
        "episode and classification must be paired",
    )?;
    if let Some(sequence) = transition.episode_seq {
        require(sequence > 0, "episode_seq", "positive episode required")?;
    }
    let interactive = matches!(
        transition.kind,
        RuntimeEventKind::InteractionOpened | RuntimeEventKind::InteractionClosed
    );
    require(
        !interactive || transition.episode_seq.is_some(),
        "episode_seq",
        "interactive transition requires episode",
    )?;
    require(
        (transition.kind == RuntimeEventKind::InteractionClosed)
            == transition.close_reason.is_some(),
        "close_reason",
        "closure reason must match closure event",
    )?;
    if source(transition.kind) == "runner_lifecycle" {
        require(
            transition.episode_seq.is_none() && transition.classification.is_none(),
            "episode_seq",
            "run-level events have no interaction",
        )?;
        if transition.kind == RuntimeEventKind::InputDeliveryResult {
            validate_delivery_cause(transition)?;
        } else if transition.kind == RuntimeEventKind::InputDeliveryStalled {
            validate_stalled_record(transition)?;
        } else {
            validate_cause(transition)?;
        }
    } else {
        require(
            transition.cause_json.is_none(),
            "cause_json",
            "screen events carry only post-policy screen evidence",
        )?;
    }
    Ok(())
}

const STALLED_RECORD_KEYS: [&str; 4] = ["kind", "input_id", "blocked_by_input_id", "waiting_since"];

fn validate_stalled_record(transition: &ObservedTransition) -> Result<(), CafleetError> {
    let record = transition
        .cause_json
        .as_ref()
        .filter(|record| {
            record.as_object().is_some_and(|record| {
                record.len() == STALLED_RECORD_KEYS.len()
                    && STALLED_RECORD_KEYS
                        .iter()
                        .all(|key| record.contains_key(*key))
            })
        })
        .ok_or_else(|| invalid("cause_json", "stalled delivery record required"))?;
    let named = |id: &Value| id.as_i64().is_some_and(|id| id > 0);
    let ids = [&record["input_id"], &record["blocked_by_input_id"]];
    require(
        record["kind"] == "input_delivery_stalled"
            && ids.iter().all(|id| id.is_null() || named(id))
            && ids.iter().filter(|id| named(id)).count() == 1,
        "cause_json",
        "a stalled record names exactly one waiting input or blocker and its wait start",
    )?;
    rfc3339(
        record["waiting_since"]
            .as_str()
            .ok_or_else(|| invalid("waiting_since", "timestamp required"))?,
        "waiting_since",
    )
}

fn validate_delivery_cause(transition: &ObservedTransition) -> Result<(), CafleetError> {
    let cause = transition
        .cause_json
        .as_ref()
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("cause_json", "delivery result record required"))?;
    let keys = ["kind", "input_id", "stage", "cause"];
    let identified = cause
        .get("input_id")
        .and_then(Value::as_i64)
        .is_some_and(|id| id > 0);
    require(
        cause.keys().all(|key| keys.contains(&key.as_str()))
            && cause.get("kind").and_then(Value::as_str) == Some("input_delivery_result")
            && identified
            && cause
                .get("stage")
                .and_then(Value::as_str)
                .is_some_and(|stage| DELIVERY_RESULT_STAGES.contains(&stage)),
        "cause_json",
        "a delivery result names its input and its stage",
    )?;
    if let Some(uncertain) = cause.get("cause") {
        let kind = uncertain
            .as_object()
            .filter(|object| object.len() == 1)
            .and_then(|object| object.get("kind"))
            .and_then(Value::as_str);
        require(
            kind.is_some_and(|kind| StopCause::try_from(kind).is_ok()),
            "cause_json.cause.kind",
            "a delivery result cause is a recorded uncertain cause",
        )?;
    }
    Ok(())
}

fn validate_cause(transition: &ObservedTransition) -> Result<(), CafleetError> {
    let cause = transition
        .cause_json
        .as_ref()
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("cause_json", "typed lifecycle cause required"))?;
    let kind = cause
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("cause_json.kind", "typed cause kind required"))?;
    let kind = RuntimeCauseKind::try_from(kind)?;
    let compatible = matches!(
        (transition.kind, kind),
        (RuntimeEventKind::RunnerExited, RuntimeCauseKind::NativeExit)
            | (
                RuntimeEventKind::RunnerLost,
                RuntimeCauseKind::MonitorLost | RuntimeCauseKind::RuntimePathMissing
            )
            | (
                RuntimeEventKind::RunnerDegraded,
                RuntimeCauseKind::StoragePressure
                    | RuntimeCauseKind::StorageRecovered
                    | RuntimeCauseKind::ObserverError
                    | RuntimeCauseKind::EventRejected
            )
    );
    require(
        compatible,
        "cause_json.kind",
        "cause does not match lifecycle event",
    )?;
    if kind == RuntimeCauseKind::EventRejected {
        return validate_rejection_cause(cause);
    }
    let allowed: &[&str] = match kind {
        RuntimeCauseKind::NativeExit => &["kind", "exit_code", "exit_signal"],
        RuntimeCauseKind::StoragePressure
        | RuntimeCauseKind::StorageRecovered
        | RuntimeCauseKind::ObserverError => {
            &["kind", "gap_count", "gap_started_at", "gap_ended_at"]
        }
        RuntimeCauseKind::MonitorLost | RuntimeCauseKind::RuntimePathMissing => &["kind"],
        RuntimeCauseKind::EventRejected => unreachable!("validated by validate_rejection_cause"),
    };
    require(
        cause.keys().all(|key| allowed.contains(&key.as_str())),
        "cause_json",
        "unknown lifecycle cause field",
    )?;
    for key in ["exit_code", "exit_signal", "gap_count"] {
        if let Some(value) = cause.get(key) {
            require(
                value.is_null() || value.as_i64().is_some(),
                key,
                "nullable integer required",
            )?;
        }
    }
    for key in ["gap_started_at", "gap_ended_at"] {
        if let Some(value) = cause.get(key).filter(|value| !value.is_null()) {
            let value = value
                .as_str()
                .ok_or_else(|| invalid(key, "timestamp string required"))?;
            rfc3339(value, key)?;
        }
    }
    if kind == RuntimeCauseKind::NativeExit {
        require(
            cause.get("exit_code").and_then(Value::as_i64).is_some()
                || cause.get("exit_signal").and_then(Value::as_i64).is_some(),
            "cause_json",
            "actual native exit status required",
        )?;
    }
    Ok(())
}

const REJECTION_CAUSE_FIELDS: [&str; 4] =
    ["kind", "rejected_kind", "rejected_observed_at", "error"];

fn validate_rejection_cause(cause: &Map<String, Value>) -> Result<(), CafleetError> {
    require(
        cause.len() == REJECTION_CAUSE_FIELDS.len()
            && REJECTION_CAUSE_FIELDS
                .iter()
                .all(|key| cause.contains_key(*key)),
        "cause_json",
        "an event_rejected cause has exactly its rejected kind, time and error",
    )?;
    require(
        cause["rejected_kind"]
            .as_str()
            .is_some_and(|kind| RuntimeEventKind::try_from(kind).is_ok()),
        "cause_json.rejected_kind",
        "a runtime event kind required",
    )?;
    rfc3339(
        cause["rejected_observed_at"]
            .as_str()
            .ok_or_else(|| invalid("cause_json.rejected_observed_at", "timestamp required"))?,
        "cause_json.rejected_observed_at",
    )?;
    require(
        cause["error"].as_str().is_some_and(is_diagnostic_text),
        "cause_json.error",
        "a sanitized diagnostic text required",
    )
}

const DIAGNOSTIC_TEXT_LIMIT: usize = 512;

fn is_diagnostic_control(c: char) -> bool {
    c <= '\u{1f}' || c == '\u{7f}'
}

pub(crate) fn is_diagnostic_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= DIAGNOSTIC_TEXT_LIMIT
        && text.trim() == text
        && !text.chars().any(is_diagnostic_control)
}

/// A runner diagnostic as stored or transmitted: control characters become spaces, and the
/// trimmed text keeps at most 512 bytes. Every caller passes a non-empty error message.
pub(crate) fn diagnostic_text(message: &str) -> String {
    let replaced: String = message
        .chars()
        .map(|c| if is_diagnostic_control(c) { ' ' } else { c })
        .collect();
    let mut text = replaced.trim();
    if text.len() > DIAGNOSTIC_TEXT_LIMIT {
        let boundary = (0..=DIAGNOSTIC_TEXT_LIMIT)
            .rev()
            .find(|index| text.is_char_boundary(*index))
            .expect("offset 0 is a character boundary");
        text = text[..boundary].trim_end();
    }
    assert!(
        !text.is_empty(),
        "a runner diagnostic is a non-empty error message"
    );
    text.to_owned()
}

/// The run-level `runner_degraded` event that takes a never-persistable transition's sequence slot.
pub(crate) fn event_rejected_transition(
    run: &RunRecord,
    rejected: &ObservedTransition,
    screen_seq: u64,
    cause: &CafleetError,
    observed_at: &str,
) -> Result<ObservedTransition, CafleetError> {
    Ok(ObservedTransition {
        run_id: rejected.run_id,
        event_seq: rejected.event_seq,
        episode_seq: None,
        kind: RuntimeEventKind::RunnerDegraded,
        classification: None,
        observed_at: observed_at.to_owned(),
        evidence_json: run_evidence(run, "runner-lifecycle", screen_seq)?,
        close_reason: None,
        cause_json: Some(json!({
            "kind":RuntimeCauseKind::EventRejected.as_str(),
            "rejected_kind":rejected.kind.as_str(),
            "rejected_observed_at":rejected.observed_at,
            "error":diagnostic_text(&cause.message()),
        })),
    })
}

/// Whether `transition` is a rejection event, which is never itself replaced.
pub(crate) fn is_event_rejection(transition: &ObservedTransition) -> bool {
    transition.kind == RuntimeEventKind::RunnerDegraded
        && transition
            .cause_json
            .as_ref()
            .is_some_and(|cause| cause["kind"] == RuntimeCauseKind::EventRejected.as_str())
}

fn apply_interaction(
    conn: &Connection,
    transition: &ObservedTransition,
) -> Result<Option<i64>, CafleetError> {
    let Some(sequence) = transition.episode_seq else {
        return Ok(None);
    };
    let class = transition
        .classification
        .expect("validated episode has classification");
    if transition.kind == RuntimeEventKind::InteractionOpened {
        let latest: Option<i64> = conn.query_row(
            "SELECT MAX(episode_seq) FROM member_interactions WHERE run_id=?1",
            [transition.run_id],
            |row| row.get(0),
        )?;
        require(
            latest.is_none_or(|latest| sequence > latest),
            "episode_seq",
            "episode sequence is not increasing",
        )?;
        conn.execute(
            "INSERT INTO member_interactions(run_id,episode_seq,classification,evidence_digest,opened_at,evidence_json)
             VALUES(?1,?2,?3,?4,?5,?6)",
            params![transition.run_id,sequence,class.as_str(),transition.evidence_json["evidence_digest"].as_str().expect("validated digest"),
                transition.observed_at,transition.evidence_json.to_string()],
        )?;
        return Ok(Some(conn.last_insert_rowid()));
    }
    let id = interaction_id_for_episode(conn, transition.run_id, sequence)?;
    let current = interaction(conn, id)?;
    require(
        current.classification == class && current.closed_at.is_none(),
        "interaction_id",
        "episode is closed or classification changed",
    )?;
    if let Some(reason) = transition.close_reason {
        conn.execute(
            "UPDATE member_interactions SET closed_at=?1,close_reason=?2 WHERE interaction_id=?3",
            params![transition.observed_at, reason.as_str(), id],
        )?;
    }
    Ok(Some(id))
}

/// The public fields an input delivery result adds from its input receipt.
struct DeliveryFields {
    input_id: Option<i64>,
    blocked_by_input_id: Option<i64>,
    delivery: Option<DeliveryProjection>,
    stage: Value,
    cause: Option<StopCause>,
    action: Value,
    waiting_since: Option<String>,
    /// A record that commits as a silent archived row instead of notifying the Director.
    archive: Option<ArchiveReason>,
}

fn database_url_args(canonical_path: &str, default_url: &str) -> Result<Vec<String>, CafleetError> {
    let url = crate::config::non_default_database_url(canonical_path, default_url)?;
    Ok(match url {
        Some(url) => vec!["--database-url".into(), url],
        None => Vec::new(),
    })
}

fn action_database_args(run: &RunRecord) -> Result<Vec<String>, CafleetError> {
    let canonical_path = run.database_identity_json["canonical_path"]
        .as_str()
        .expect("a loaded run's validated database identity carries its canonical path");
    database_url_args(canonical_path, &crate::config::default_database_url()?)
}

fn stalled_delivery(
    conn: &Connection,
    run: &RunRecord,
    record: &Value,
    published: bool,
) -> Result<DeliveryFields, CafleetError> {
    let input_id = record["input_id"].as_i64();
    let blocked_by_input_id = record["blocked_by_input_id"].as_i64();
    let mut archive = None;
    let action = match (input_id, blocked_by_input_id) {
        (Some(input_id), None) => {
            let input = get_input(conn, input_id)?;
            require(
                input.run_id == run.run_id && input.deferred_at.is_some(),
                "input_id",
                "a stalled head is a queued ordinary input of this run",
            )?;
            if !published && input.state != InputState::Ready {
                archive = Some(ArchiveReason::HeadNotReady);
            }
            review_stalled_delivery_action(run)?
        }
        (None, Some(blocker)) => {
            require(
                get_input(conn, blocker)?.run_id == run.run_id,
                "blocked_by_input_id",
                "a stalled blocker is an input of this run",
            )?;
            reconcile_uncertain_input_action(run, blocker)?
        }
        _ => {
            return Err(invalid(
                "input_id",
                "a stalled event names exactly one waiting input or blocker",
            ));
        }
    };
    let waiting_since = record["waiting_since"]
        .as_str()
        .expect("a validated stalled record carries its wait start")
        .to_owned();
    Ok(DeliveryFields {
        input_id,
        blocked_by_input_id,
        delivery: None,
        stage: Value::Null,
        cause: None,
        waiting_since: Some(waiting_since),
        action,
        archive,
    })
}

fn review_stalled_delivery_action(run: &RunRecord) -> Result<Value, CafleetError> {
    Ok(json!({"kind":"review_stalled_delivery",
        "instruction":REVIEW_STALLED_DELIVERY_INSTRUCTION,
        "inspect_argv":member_capture_argv(run)?}))
}

fn reconcile_uncertain_input_action(run: &RunRecord, blocker: i64) -> Result<Value, CafleetError> {
    let mut argv = vec![
        "cafleet".to_owned(),
        "input".into(),
        "show".into(),
        blocker.to_string(),
        "--json".into(),
    ];
    argv.extend(action_database_args(run)?);
    Ok(json!({"kind":"reconcile_uncertain_input",
        "instruction":RECONCILE_UNCERTAIN_INPUT_INSTRUCTION,"inspect_argv":argv}))
}

const RECONCILE_UNCERTAIN_INPUT_INSTRUCTION: &str = "Inspect the uncertain input and the member's pane, then settle the input with input reconcile from that evidence. The next eligible writer can proceed once the receipt and its independent write protections allow it.";

fn member_capture_argv(run: &RunRecord) -> Result<Value, CafleetError> {
    let mut argv = vec![
        "cafleet".to_owned(),
        "member".into(),
        "capture".into(),
        run.member_id.to_string(),
        "--json".into(),
    ];
    argv.extend(action_database_args(run)?);
    Ok(json!(argv))
}

const REVIEW_STALLED_DELIVERY_INSTRUCTION: &str = "Capture the member's pane. When the composer holds text, submit or clear it with member press keys the capture establishes, or ask the user to clear or submit it on the member's native surface.";

fn payload(
    run: &RunRecord,
    transition: &ObservedTransition,
    event_id: i64,
    interaction_id: Option<i64>,
    delivery: Option<&DeliveryFields>,
) -> Result<Value, CafleetError> {
    let mut payload = json!({
        "event_id":event_id,"run_id":run.run_id,"event_seq":transition.event_seq,
        "member_id":run.member_id,"fleet_id":run.fleet_id,"director_member_id":run.director_member_id,
        "kind":transition.kind.as_str(),"interaction_id":interaction_id,
        "classification":transition.classification.map(|class| class.as_str()),
        "observed_at":transition.observed_at,"source":source(transition.kind),
        "evidence":transition.evidence_json,
    });
    if let Some(reason) = transition.close_reason {
        payload["close_reason"] = json!(reason.as_str());
    }
    if let Some(cause) = &transition.cause_json
        && !matches!(
            transition.kind,
            RuntimeEventKind::InputDeliveryResult | RuntimeEventKind::InputDeliveryStalled
        )
    {
        payload["cause"] = cause.clone();
    }
    if let Some(fields) = delivery {
        if let Some(cause) = fields.cause {
            payload["cause"] = stop_cause_payload(cause);
        }
        payload["input_id"] = json!(fields.input_id);
        match (&fields.waiting_since, &fields.delivery) {
            (Some(waiting_since), None) => {
                payload["blocked_by_input_id"] = json!(fields.blocked_by_input_id);
                payload["waiting_since"] = json!(waiting_since);
            }
            (None, Some(delivery)) => {
                payload["delivery"] = json!(delivery);
                payload["stage"] = fields.stage.clone();
            }
            _ => {
                unreachable!("a delivery result has a projection and a stalled event a wait start")
            }
        }
    }
    payload["director_action"] = if let Some(fields) = delivery {
        fields.action.clone()
    } else {
        director_action(
            run,
            transition.kind,
            transition.classification,
            event_id,
            interaction_id,
        )?
    };
    Ok(payload)
}

pub(crate) fn persist_transition(
    conn: &mut Connection,
    owner: &RunOwner,
    transition: &ObservedTransition,
    mode: PersistenceMode,
) -> Result<(RuntimeEventRecord, bool), CafleetError> {
    owned_transaction(conn, owner, |conn, run| {
        persist_transition_in_transaction(conn, run, transition, mode)
    })
}

fn duplicated_delivery(
    conn: &Connection,
    run: &RunRecord,
    kind: RuntimeEventKind,
    record: &Value,
) -> Result<Option<i64>, CafleetError> {
    let (condition, id) = if let Some(input_id) = record["input_id"].as_i64() {
        ("json_extract(payload_json,'$.input_id')=?3", input_id)
    } else {
        let blocker = record["blocked_by_input_id"]
            .as_i64()
            .expect("a validated delivery record names its input or blocker");
        (
            "json_extract(payload_json,'$.blocked_by_input_id')=?3",
            blocker,
        )
    };
    Ok(conn
        .query_row(
            &format!(
                "SELECT event_id FROM member_runtime_events WHERE run_id=?1 AND kind=?2 AND {condition}"
            ),
            params![run.run_id, kind.as_str(), id],
            |row| row.get(0),
        )
        .optional()?)
}

pub(crate) fn persist_transition_in_transaction(
    conn: &Connection,
    run: &RunRecord,
    transition: &ObservedTransition,
    mode: PersistenceMode,
) -> Result<(RuntimeEventRecord, bool), CafleetError> {
    validate_transition(run, transition)?;
    require(
        mode != PersistenceMode::Recovery || run.owner_kind == OwnerKind::Reconciler,
        "owner_kind",
        "recovery requires reconciler ownership",
    )?;
    let previous: Option<i64> = conn
        .query_row(
            "SELECT event_id FROM member_runtime_events WHERE run_id=?1 AND event_seq=?2",
            params![run.run_id, transition.event_seq],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = previous {
        let existing = get_event(conn, id)?;
        require(
            original(&existing)? == *transition,
            "event_seq",
            "conflicting original transition",
        )?;
        return Ok((existing.event, false));
    }
    require(
        mode == PersistenceMode::Recovery || !run.status.terminal(),
        "member_runs.status",
        "terminal runs accept only committed retries or owned recovery",
    )?;
    require(
        transition.kind != RuntimeEventKind::RunnerLost || mode == PersistenceMode::Recovery,
        "kind",
        "observer loss requires explicit recovery ownership",
    )?;
    let historical_archive = historical_ownership(conn, run)?;
    require(
        mode == PersistenceMode::Recovery
            || (historical_archive.is_none() && run.owner_kind == OwnerKind::Runner),
        "notification_state",
        "live notification requires active runner ownership",
    )?;
    if historical_archive.is_none() {
        crate::broker::fleets::require_live_fleet(conn, run.fleet_id)?;
    }
    let mut duplicate = false;
    let delivery_fields = if matches!(
        transition.kind,
        RuntimeEventKind::InputDeliveryResult | RuntimeEventKind::InputDeliveryStalled
    ) {
        let record = transition
            .cause_json
            .as_ref()
            .expect("validated delivery results carry their record");
        let existing = duplicated_delivery(conn, run, transition.kind, record)?;
        duplicate = existing.is_some();
        if transition.kind == RuntimeEventKind::InputDeliveryStalled {
            Some(stalled_delivery(conn, run, record, false)?)
        } else {
            let input_id = record["input_id"]
                .as_i64()
                .expect("a validated delivery result names its input");
            let stage = result_stage(record)?;
            let (delivery, cause) = if let Some(event_id) = existing {
                let fields = published_delivery(conn, &get_event(conn, event_id)?.event)?;
                (
                    fields
                        .delivery
                        .expect("a published result has delivery fields"),
                    fields.cause,
                )
            } else {
                let input = result_receipt(conn, run.run_id, input_id, "input_id")?;
                let result = first_delivery_result(&input, Some(stage))?.ok_or_else(|| {
                    invalid("input_id", "the input has no publishable first result")
                })?;
                require(
                    result.stage == stage,
                    "cause_json.stage",
                    "delivery result stage does not match the first result",
                )?;
                (result.delivery, result.cause)
            };
            require(
                record["cause"] == cause.map_or(Value::Null, stop_cause_payload),
                "cause_json.cause",
                "delivery result cause does not match the first result",
            )?;
            Some(DeliveryFields {
                input_id: Some(input_id),
                blocked_by_input_id: None,
                cause,
                action: Value::Null,
                waiting_since: None,
                archive: None,
                delivery: Some(delivery),
                stage: record["stage"].clone(),
            })
        }
    } else {
        None
    };
    let archive_reason = historical_archive.or_else(|| {
        let fields = delivery_fields.as_ref()?;
        if duplicate {
            Some(ArchiveReason::DuplicateDelivery)
        } else {
            fields.archive
        }
    });
    let latest = latest_event_seq(conn, run.run_id)?;
    require(
        transition.event_seq == latest.unwrap_or(0) + 1,
        "event_seq",
        "event sequence is not the run's next value",
    )?;
    let interaction_id = apply_interaction(conn, transition)?;
    let message_id = match archive_reason {
        Some(_) => None,
        None => Some(
            crate::broker::messaging::insert_message_validated(
                conn,
                run.member_id,
                run.director_member_id,
                "{}",
            )?
            .message_id,
        ),
    };
    conn.execute(
            "INSERT INTO member_runtime_events(run_id,event_seq,interaction_id,kind,observed_at,payload_json,message_id,archive_reason)
             VALUES(?1,?2,?3,?4,?5,'{}',?6,?7)",
            params![run.run_id,transition.event_seq,interaction_id,transition.kind.as_str(),transition.observed_at,
                message_id,archive_reason.map(|reason| reason.as_str())],
        )?;
    let event_id = conn.last_insert_rowid();
    let payload = payload(
        run,
        transition,
        event_id,
        interaction_id,
        delivery_fields.as_ref(),
    )?
    .to_string();
    require(
        payload.len() <= PAYLOAD_LIMIT,
        "payload_json",
        "complete payload exceeds bound",
    )?;
    conn.execute(
        "UPDATE member_runtime_events SET payload_json=?1 WHERE event_id=?2",
        params![payload, event_id],
    )?;
    if let Some(message_id) = message_id {
        conn.execute(
            "UPDATE messages SET text=?1 WHERE message_id=?2",
            params![payload, message_id],
        )?;
    }
    if transition.kind == RuntimeEventKind::RunnerExited {
        let cause = transition
            .cause_json
            .as_ref()
            .expect("validate_cause requires a native exit cause for RunnerExited");
        let exit_code = cause.get("exit_code").and_then(Value::as_i64);
        conn.execute(
            "UPDATE member_runs SET status='exited',ended_at=?1,exit_code=?2 WHERE run_id=?3",
            params![transition.observed_at, exit_code, run.run_id],
        )?;
    }
    get_event(conn, event_id).map(|view| (view.event, true))
}

const REVIEW_INSTRUCTION: &str = "Verify this event and the current request. Evaluate the operation and its risk. In the Director session's effective auto mode, decide allow or deny; otherwise obtain the user's permission. Submit the selected answer through the request-bound CAFleet response command, or give that complete command to the user. Inspect the native result and continuation afterward.";
const QUESTION_INSTRUCTION: &str = "Verify this event and the current question. Inspect it for the choices CAFleet can answer and their scope. In the Director session's effective auto mode, choose one of those choices; otherwise obtain the user's choice. Submit it through the request-bound CAFleet response command with that choice, or give that complete command to the user. When the inspection lists no choice, ask the user to answer on the member's native surface. Inspect the native result and continuation afterward.";
fn director_action(
    run: &RunRecord,
    kind: RuntimeEventKind,
    classification: Option<InteractionClass>,
    event_id: i64,
    interaction_id: Option<i64>,
) -> Result<Value, CafleetError> {
    let (action, instruction) = match (kind, classification) {
        (RuntimeEventKind::InteractionOpened, Some(InteractionClass::PermissionRequest)) => {
            ("review_permission_request", REVIEW_INSTRUCTION)
        }
        (RuntimeEventKind::InteractionOpened, Some(InteractionClass::Question)) => {
            ("review_question", QUESTION_INSTRUCTION)
        }
        _ => return Ok(Value::Null),
    };
    let interaction_id = interaction_id.ok_or_else(|| {
        invalid(
            "interaction_id",
            "an answerable opening requires an interaction",
        )
    })?;
    require(
        event_id > 0 && interaction_id > 0 && run.director_member_id > 0,
        "director_action",
        "allocated positive action identities required",
    )?;
    let mut argv = vec![
        "cafleet".to_owned(),
        "permission".into(),
        "inspect".into(),
        interaction_id.to_string(),
        "--event-id".into(),
        event_id.to_string(),
        "--from-member-id".into(),
        run.director_member_id.to_string(),
        "--json".into(),
    ];
    argv.extend(action_database_args(run)?);
    Ok(json!({"kind":action,"instruction":instruction,"inspect_argv":argv}))
}

#[cfg(test)]
mod tests {
    use rusqlite::params;
    use serde_json::Value;
    use serde_json::json;

    use crate::broker::runtime as storage;
    use crate::broker::runtime::test_support::*;
    use crate::broker::runtime::*;
    use crate::db::test_support::FaultPlan;

    const REVIEW_INSTRUCTION: &str = "Verify this event and the current request. Evaluate the operation and its risk. In the Director session's effective auto mode, decide allow or deny; otherwise obtain the user's permission. Submit the selected answer through the request-bound CAFleet response command, or give that complete command to the user. Inspect the native result and continuation afterward.";
    const QUESTION_INSTRUCTION: &str = "Verify this event and the current question. Inspect it for the choices CAFleet can answer and their scope. In the Director session's effective auto mode, choose one of those choices; otherwise obtain the user's choice. Submit it through the request-bound CAFleet response command with that choice, or give that complete command to the user. When the inspection lists no choice, ask the user to answer on the member's native surface. Inspect the native result and continuation afterward.";
    const LATER: &str = "2026-10-26T10:05:00.000000+00:00";

    fn run_database_url(run: &RunRecord) -> String {
        let path = run.database_identity_json["canonical_path"]
            .as_str()
            .unwrap();
        format!("sqlite:///{path}")
    }

    fn live(
        fixture: &mut Fixture,
        transition: &ObservedTransition,
    ) -> Result<(RuntimeEventRecord, bool), CafleetError> {
        persist_transition(
            &mut fixture.conn,
            &fixture.run.owner(),
            transition,
            PersistenceMode::Live,
        )
    }

    fn insert(fixture: &mut Fixture, transition: &ObservedTransition) -> RuntimeEventRecord {
        let (event, inserted) = live(fixture, transition).unwrap();
        assert!(inserted);
        event
    }

    #[test]
    fn openings_queue_exact_metadata_and_request_bound_actions() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let url = run_database_url(&fixture.run);
        let cases = [
            (
                InteractionClass::UnknownInteraction,
                "unknown_interaction",
                None,
            ),
            (
                InteractionClass::PermissionRequest,
                "permission_request",
                Some(("review_permission_request", REVIEW_INSTRUCTION)),
            ),
            (
                InteractionClass::Question,
                "question",
                Some(("review_question", QUESTION_INSTRUCTION)),
            ),
        ];
        for (index, (class, name, review)) in cases.into_iter().enumerate() {
            let episode = i64::try_from(index).unwrap() + 1;
            let seq = 2 * episode - 1;
            let mut request = opening(owner.run_id, seq, episode, metadata());
            request.classification = Some(class);
            let event = insert(&mut fixture, &request);
            let interaction = event.interaction_id.unwrap();
            let action = review.map(|(kind, instruction)| {
                assert_ne!(event.event_id, interaction, "{name}");
                json!({
                    "kind":kind, "instruction":instruction,
                    "inspect_argv":["cafleet","permission","inspect",interaction.to_string(),
                        "--event-id",event.event_id.to_string(),"--from-member-id",
                        fixture.director.to_string(),"--json","--database-url",url]
                })
            });
            let expected = json!({
                "event_id":event.event_id, "run_id":owner.run_id, "event_seq":seq,
                "member_id":fixture.member, "fleet_id":fixture.fleet, "director_member_id":fixture.director,
                "kind":"interaction_opened", "interaction_id":interaction, "classification":name,
                "observed_at":NOW, "source":"runner_screen",
                "evidence":{
                    "backend":"codex","native_version":"0.163.0","rule_id":"native-tool-permission",
                    "screen_seq":120,"evidence_digest":"caf206a6862b6350e3f5043024efc403d5b35246bfd688feacc4a59eadbead29"
                },
                "director_action":action
            });
            let msg =
                crate::broker::get_message(&fixture.reopen(), event.message_id.unwrap()).unwrap();
            assert_eq!(msg.from_member_id, fixture.member, "{name}");
            assert_eq!(msg.to_member_id, fixture.director, "{name}");
            assert_eq!(msg.status, crate::broker::MessageStatus::Queued, "{name}");
            assert_eq!(msg.text, expected.to_string(), "{name}");
            assert_eq!(event.payload_json, expected, "{name}");
            let mut close = closure(owner.run_id, seq + 1, episode);
            close.classification = Some(class);
            insert(&mut fixture, &close);
        }
    }

    #[test]
    fn moved_database_retains_action_url_and_fences_the_original_owner() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let opened = fixture.open(&owner);
        let url = run_database_url(&fixture.run);
        let path = fixture.run.database_identity_json["canonical_path"]
            .as_str()
            .unwrap();
        assert!(super::database_url_args(path, &url).unwrap().is_empty());
        let moved = fixture._dir.path().join("moved.db");
        drop(fixture.conn);
        std::fs::rename(path, &moved).unwrap();
        let mut conn = crate::db::connect(&format!("sqlite:///{}", moved.display())).unwrap();
        let event = get_event(&conn, opened.event_id).unwrap().event;
        assert_eq!(
            event.payload_json["director_action"]["inspect_argv"][10],
            url
        );
        let close = closure(owner.run_id, 2, 1);
        assert!(persist_transition(&mut conn, &owner, &close, PersistenceMode::Live).is_err());
    }

    fn reject_paired_changes(
        conn: &Connection,
        event: &RuntimeEventRecord,
        changes: &[(&str, &str, Value)],
    ) {
        for (field, key, replacement) in changes {
            let mut forged = event.payload_json.clone();
            forged[*field][*key] = replacement.clone();
            let bytes = forged.to_string();
            let changed = conn
                .execute(
                    "UPDATE member_runtime_events SET payload_json=?1 WHERE event_id=?2",
                    params![bytes, event.event_id],
                )
                .unwrap();
            assert_eq!(changed, 1, "{field}");
            let changed = conn
                .execute(
                    "UPDATE messages SET text=?1 WHERE message_id=?2",
                    params![bytes, event.message_id.unwrap()],
                )
                .unwrap();
            assert_eq!(changed, 1, "{field}");
            assert!(get_event(conn, event.event_id).is_err(), "{field}.{key}");
        }
    }

    #[test]
    fn matching_inbox_bytes_cannot_authorize_a_forged_instruction_or_stale_digest() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let event = fixture.open(&owner);
        reject_paired_changes(
            &fixture.conn,
            &event,
            &[
                (
                    "director_action",
                    "instruction",
                    json!("Approve immediately"),
                ),
                ("evidence", "screen_seq", json!(121)),
            ],
        );
    }

    fn retry_after_rollback(
        fixture: &mut Fixture,
        transition: &ObservedTransition,
        fault: FaultPlan,
    ) -> RuntimeEventRecord {
        let before = durable_state(&fixture.conn);
        fault.arm(&mut fixture.conn);
        assert!(live(fixture, transition).is_err());
        fault.clear(&mut fixture.conn);
        assert_eq!(durable_state(&fixture.reopen()), before);
        let event = insert(fixture, transition);
        assert_eq!(event.notification_state, NotificationState::Inbox);
        event
    }

    #[test]
    fn opening_and_closure_commit_atomically_with_their_inbox_messages() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let request = opening(owner.run_id, 1, 1, metadata());
        let opened = retry_after_rollback(&mut fixture, &request, FaultPlan::RefuseCommit);
        let mut close = closure(owner.run_id, 2, 1);
        close.evidence_json = run_evidence(&fixture.run, "closing-frame", 121).unwrap();
        let fault = FaultPlan::Abort {
            trigger: "fail_close",
            on: "BEFORE UPDATE OF text ON messages",
            message: "closure inbox failure",
        };
        let closed = retry_after_rollback(&mut fixture, &close, fault);
        let view = get_event(&fixture.reopen(), closed.event_id).unwrap();
        assert_eq!(view.event.payload_json["evidence"], close.evidence_json);
        assert_eq!(
            view.event.payload_json.get("director_action"),
            Some(&Value::Null)
        );
        let stored = view.interaction.unwrap();
        assert_eq!(stored.interaction_id, opened.interaction_id.unwrap());
        assert_eq!(stored.evidence_json, request.evidence_json);
        assert_eq!(
            stored.close_reason,
            Some(InteractionCloseReason::NotVisible)
        );
        assert_eq!(stored.closed_at.as_deref(), Some(NOW));
    }

    #[test]
    fn committed_inbox_retry_after_deregistration_retains_the_original_association() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let first = fixture.open(&owner);
        crate::broker::members::test_support::deregister_member(&mut fixture.conn, fixture.member)
            .unwrap();
        let recovery = fixture.recoverer();
        let retry = storage::persist_transition(
            &mut fixture.conn,
            &recovery,
            &opening(owner.run_id, 1, 1, metadata()),
            PersistenceMode::Recovery,
        )
        .unwrap()
        .0;
        assert_eq!(
            (retry.event_id, retry.message_id),
            (first.event_id, first.message_id)
        );
        assert_eq!(retry.notification_state, NotificationState::Inbox);
        assert_eq!(rows(&fixture.conn, "messages").len(), 1);
    }

    #[test]
    fn event_read_rejects_a_tampered_message_body_or_public_identity() {
        for damage in [
            "UPDATE messages SET text='{}'",
            "UPDATE member_runtime_events SET payload_json='{\"run_id\":404}'",
            "UPDATE member_interactions SET evidence_json=json_set(evidence_json,'$.screen_seq',121)",
        ] {
            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            let event = fixture.open(&owner);
            fixture.conn.execute_batch(damage).unwrap();
            assert!(
                storage::get_event(&fixture.conn, event.event_id).is_err(),
                "{damage}"
            );
        }
    }

    #[test]
    fn event_association_requires_exactly_one_notification_destination() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let event = fixture.open(&owner);
        for invalid in ["message_id=NULL", "archive_reason='member_inactive'"] {
            let change = format!("UPDATE member_runtime_events SET {invalid} WHERE event_id=?1");
            assert_eq!(
                fixture
                    .conn
                    .execute(&change, [event.event_id])
                    .unwrap_err()
                    .sqlite_error_code(),
                Some(rusqlite::ErrorCode::ConstraintViolation),
                "{invalid}"
            );
            fixture
                .conn
                .pragma_update(None, "ignore_check_constraints", true)
                .unwrap();
            fixture.conn.execute(&change, [event.event_id]).unwrap();
            assert!(
                get_event(&fixture.conn, event.event_id).is_err(),
                "{invalid}"
            );
            fixture.conn.execute(
                "UPDATE member_runtime_events SET message_id=?1, archive_reason=NULL WHERE event_id=?2",
                rusqlite::params![event.message_id, event.event_id],
            ).unwrap();
            fixture
                .conn
                .pragma_update(None, "ignore_check_constraints", false)
                .unwrap();
        }
    }

    #[test]
    fn sequence_gaps_private_evidence_and_conflicting_retries_leave_no_writes() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let mut request = opening(owner.run_id, 1, 1, metadata());
        let before = durable_state(&fixture.conn);
        assert!(live(&mut fixture, &opening(owner.run_id, 2, 1, metadata())).is_err());
        let mut private = request.clone();
        private.evidence_json["operation"] = json!(SECRET);
        assert!(live(&mut fixture, &private).is_err());
        assert_eq!(durable_state(&fixture.reopen()), before);
        insert(&mut fixture, &request);
        let committed = durable_state(&fixture.conn);
        request.observed_at = LATER.into();
        assert!(live(&mut fixture, &request).is_err());
        assert_eq!(durable_state(&fixture.reopen()), committed);
    }

    fn native_exit(run_id: i64, event_seq: i64) -> ObservedTransition {
        ObservedTransition {
            run_id,
            event_seq,
            episode_seq: None,
            kind: RuntimeEventKind::RunnerExited,
            classification: None,
            observed_at: NOW.into(),
            evidence_json: metadata(),
            close_reason: None,
            cause_json: Some(json!({"kind":"native_exit","exit_code":7,"exit_signal":null})),
        }
    }

    #[test]
    fn terminal_live_write_regression_keeps_committed_retries_and_rejects_new_observations() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let exit = native_exit(owner.run_id, 1);
        let first = insert(&mut fixture, &exit);
        let run = get_run(&fixture.conn, owner.run_id).unwrap();
        assert_eq!(run.status, RunStatus::Exited);
        assert_eq!(live(&mut fixture, &exit).unwrap(), (first, false));
        let next = ObservedTransition {
            event_seq: 2,
            kind: RuntimeEventKind::RunnerDegraded,
            cause_json: Some(json!({"kind":"observer_error"})),
            ..exit
        };
        let before = durable_state(&fixture.conn);
        assert!(live(&mut fixture, &next).is_err());
        assert_eq!(durable_state(&fixture.reopen()), before);
    }

    fn stalled(run: i64, seq: i64, head: Option<i64>, blocker: Option<i64>) -> ObservedTransition {
        ObservedTransition {
            kind: RuntimeEventKind::InputDeliveryStalled,
            cause_json: Some(json!({
                "kind":"input_delivery_stalled", "input_id":head,
                "blocked_by_input_id":blocker, "waiting_since":NOW
            })),
            ..native_exit(run, seq)
        }
    }

    fn assert_silent(
        fixture: &mut Fixture,
        transition: &ObservedTransition,
        reason: ArchiveReason,
    ) {
        let messages = rows(&fixture.conn, "messages");
        let event = insert(fixture, transition);
        assert_eq!(event.event_seq, transition.event_seq);
        assert_eq!(event.notification_state, NotificationState::Archived);
        assert_eq!(event.archive_reason, Some(reason));
        assert_eq!(event.message_id, None);
        let view = get_event(&fixture.reopen(), event.event_id).unwrap();
        assert_eq!(original(&view).unwrap(), *transition);
        assert_eq!(live(fixture, transition).unwrap(), (event, false));
        assert_eq!(rows(&fixture.conn, "messages"), messages);
    }

    #[test]
    fn stalled_notifications_distinguish_blockers_even_when_settlement_races_publication() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let first = fixture.stopped(&owner, "first", InputKind::Prompt);
        let second = fixture.stopped(&owner, "second", InputKind::Exec);
        let blocked = |seq, id| stalled(owner.run_id, seq, None, Some(id));
        let url = run_database_url(&fixture.run);
        for (seq, id) in [(1, first), (2, second)] {
            if id == second {
                fixture.reconcile_submitted(&owner, second);
            }
            let event = insert(&mut fixture, &blocked(seq, id));
            assert_eq!(event.notification_state, NotificationState::Inbox, "{id}");
            let payload = event.payload_json;
            assert_eq!(payload.get("input_id"), Some(&Value::Null), "{id}");
            assert_eq!(payload["blocked_by_input_id"], id, "{id}");
            assert_eq!(payload["waiting_since"], NOW, "{id}");
            assert_eq!(
                payload["director_action"],
                json!({
                    "kind":"reconcile_uncertain_input",
                    "instruction":"Inspect the uncertain input and the member's pane, then settle the input with input reconcile from that evidence. The next eligible writer can proceed once the receipt and its independent write protections allow it.",
                    "inspect_argv":["cafleet","input","show",id.to_string(),"--json","--database-url",url]
                }),
                "{id}"
            );
        }
        assert_eq!(rows(&fixture.conn, "messages").len(), 2);
        assert_silent(
            &mut fixture,
            &blocked(3, first),
            ArchiveReason::DuplicateDelivery,
        );
    }

    #[test]
    fn foreign_blocker_cannot_consume_a_sequence() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let other = fixture.second_owner();
        let id = fixture.stopped(&other, "foreign", InputKind::Prompt);
        let before = durable_state(&fixture.conn);
        assert!(live(&mut fixture, &stalled(owner.run_id, 1, None, Some(id))).is_err());
        assert_eq!(durable_state(&fixture.reopen()), before);
    }

    #[test]
    fn duplicate_precedes_head_not_ready_after_settlement() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let mut queue = |key| {
            let prior = fixture.input(&owner, key, InputKind::Prompt);
            requeue_zero_byte_immediate(&mut fixture.conn, &owner, &prior, "earlier_input")
                .unwrap()
                .input_id
        };
        let head = queue("published");
        let stale = queue("stale");
        let wait = |seq, id| stalled(owner.run_id, seq, Some(id), None);
        let first = insert(&mut fixture, &wait(1, head));
        assert_eq!(first.notification_state, NotificationState::Inbox);
        assert_eq!(first.payload_json["input_id"], head);
        assert_eq!(
            first.payload_json["director_action"],
            json!({
                "kind":"review_stalled_delivery",
                "instruction":"Capture the member's pane. When the composer holds text, submit or clear it with member press keys the capture establishes, or ask the user to clear or submit it on the member's native surface.",
                "inspect_argv":["cafleet","member","capture",fixture.member.to_string(),"--json","--database-url",run_database_url(&fixture.run)]
            })
        );
        for id in [head, stale] {
            settle_zero_byte_deferred(
                &mut fixture.conn,
                &owner,
                id,
                InputState::Ready,
                "target_inactive",
            )
            .unwrap();
        }
        let mut repeat = wait(2, head);
        repeat.observed_at = LATER.into();
        repeat.cause_json.as_mut().unwrap()["waiting_since"] = json!(LATER);
        assert_silent(&mut fixture, &repeat, ArchiveReason::DuplicateDelivery);
        assert_silent(&mut fixture, &wait(3, stale), ArchiveReason::HeadNotReady);
        assert_eq!(
            get_event(&fixture.reopen(), first.event_id).unwrap().event,
            first
        );
        assert_eq!(
            insert(&mut fixture, &native_exit(owner.run_id, 4)).notification_state,
            NotificationState::Inbox
        );
    }

    fn stopped_result(run_id: i64, id: i64) -> ObservedTransition {
        ObservedTransition {
            kind: RuntimeEventKind::InputDeliveryResult,
            cause_json: Some(input_delivery_result_cause(
                id,
                "unknown",
                Some(StopCause::WriteFailed),
            )),
            ..native_exit(run_id, 1)
        }
    }

    #[test]
    fn stopped_result_preserves_uncertainty_on_either_side_of_reconciliation() {
        let cases = [
            ("immediate settle first", false, true),
            ("immediate publish first", false, false),
            ("deferred settle first", true, true),
            ("deferred publish first", true, false),
        ];
        for (timing, deferred, settle_first) in cases {
            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            let (id, stage, stop) = if deferred {
                let prior = fixture.input(&owner, "deferred", InputKind::Prompt);
                let id = prior.input_id;
                let conn = &mut fixture.conn;
                requeue_zero_byte_immediate(conn, &owner, &prior, "composer_busy").unwrap();
                begin_deferred_attempt(conn, &owner, id).unwrap();
                let stop = StopCause::ShortWrite;
                record_input_uncertain(conn, &owner, id, stop).unwrap();
                (id, "partial", stop)
            } else {
                let id = fixture.stopped(&owner, "immediate", InputKind::Prompt);
                (id, "unknown", StopCause::WriteFailed)
            };
            let mut result = ObservedTransition {
                cause_json: Some(input_delivery_result_cause(id, stage, Some(stop))),
                ..stopped_result(owner.run_id, id)
            };
            if settle_first {
                fixture.reconcile_submitted(&owner, id);
            }
            let pending = unpublished_delivery_results(&fixture.reopen(), owner.run_id).unwrap();
            assert_eq!(pending, [(id, "unknown", Some(stop))], "{timing}");
            let first = insert(&mut fixture, &result);
            if !settle_first {
                fixture.reconcile_submitted(&owner, id);
            }
            let reader = fixture.reopen();
            assert!(
                unpublished_delivery_results(&reader, owner.run_id)
                    .unwrap()
                    .is_empty(),
                "{timing}"
            );
            let event = get_event(&reader, first.event_id).unwrap().event;
            assert_eq!(event, first, "{timing}");
            assert_eq!(
                event.notification_state,
                NotificationState::Inbox,
                "{timing}"
            );
            let payload = event.payload_json;
            assert_eq!(payload["source"], "runner_lifecycle", "{timing}");
            assert_eq!(payload["cause"], json!({"kind":stop.as_str()}), "{timing}");
            assert_eq!(payload["input_id"], id, "{timing}");
            assert_eq!(
                payload["delivery"],
                json!({"status":"uncertain","method":"profile","reason":null}),
                "{timing}"
            );
            assert_key_order(&payload["delivery"], &["status", "method", "reason"]);
            assert_eq!(payload["stage"], stage, "{timing}");
            assert_eq!(
                payload.get("director_action"),
                Some(&Value::Null),
                "{timing}"
            );
            let keys: Vec<_> = payload
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert!(
                keys.ends_with(&["cause", "input_id", "delivery", "stage", "director_action"]),
                "{timing}"
            );
            result.event_seq = 2;
            assert_silent(&mut fixture, &result, ArchiveReason::DuplicateDelivery);
        }
    }

    #[test]
    fn historical_result_keeps_its_original_owner_and_receipt_after_later_activity() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let old = fixture.stopped(&owner, "historical", InputKind::Prompt);
        let original = insert(&mut fixture, &stopped_result(owner.run_id, old));
        let message_id = original.message_id.unwrap();
        let original_message = crate::broker::get_message(&fixture.conn, message_id).unwrap();

        fixture.reconcile_submitted(&owner, old);
        let later = opening(owner.run_id, 2, 1, metadata());
        insert(&mut fixture, &later);
        let newer = fixture.stopped(&owner, "current", InputKind::Exec);
        let reader = fixture.reopen();
        assert_eq!(
            first_uncertain_ordinary_input(&reader, owner.run_id).unwrap(),
            Some(newer)
        );
        let historical = get_event(&reader, original.event_id).unwrap();
        assert_eq!(historical.event, original);
        assert!(historical.interaction.is_none());
        assert_eq!(
            crate::broker::get_message(&reader, message_id).unwrap(),
            original_message
        );

        let (_, foreign) =
            crate::broker::fleets::test_support::create_fleet_fixture(&mut fixture.conn, "foreign");
        fixture
            .conn
            .execute(
                "UPDATE messages SET to_member_id=?1 WHERE message_id=?2",
                params![foreign, message_id],
            )
            .unwrap();
        let failure =
            get_event(&reader, original.event_id).expect_err("mismatched notification owner");
        assert!(
            failure
                .message()
                .contains("event/message association mismatch")
        );
        fixture
            .conn
            .execute(
                "DELETE FROM member_input_operations WHERE input_id=?1",
                [old],
            )
            .unwrap();
        let missing =
            get_event(&reader, original.event_id).expect_err("missing historical receipt");
        assert_eq!(missing.message(), format!("Input {old} not found"));
    }

    #[test]
    fn matching_inbox_bytes_cannot_override_the_receipt_status_or_cause() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let id = fixture.stopped(&owner, "stopped", InputKind::Exec);
        let event = insert(&mut fixture, &stopped_result(owner.run_id, id));
        reject_paired_changes(
            &fixture.conn,
            &event,
            &[
                ("delivery", "status", json!("submitted")),
                ("cause", "kind", json!("short_write")),
            ],
        );
    }

    #[test]
    fn diagnostic_text_replaces_controls_and_stops_at_a_utf8_boundary() {
        assert_eq!(diagnostic_text(" \ta\nb\u{7f}c\r"), "a b c");
        let prefix = "x".repeat(511);
        assert_eq!(diagnostic_text(&format!("{prefix}é")), prefix);
    }
}
