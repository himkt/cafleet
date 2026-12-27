use crate::broker::*;
use serde_json::Value;
use serde_json::json;

pub(crate) fn member_press(value: &crate::runtime::KeyAcknowledgment) -> Value {
    json!({"member_id":value.member_id,"pane_id":value.pane_id,"keys":value.keys,"status":"acknowledged"})
}

pub(crate) fn placement(row: &Placement) -> Value {
    json!({"backend":row.backend,"mux_session":row.mux_session,
        "mux_window_id":row.mux_window_id,"mux_window_name":row.mux_window_name,
        "window_ordinal":row.window_ordinal,"column_side":row.column_side.as_str(),
        "mux_pane_id":row.mux_pane_id,
        "coding_agent":row.coding_agent,"created_at":row.created_at})
}

pub(crate) fn member(row: &MemberRecord) -> Value {
    json!({"member_id":row.member_id,"name":row.name,"description":row.description,
        "status":row.status.as_str(),"registered_at":row.registered_at,
        "kind":row.kind.as_str(),
        "placement":placement(&row.placement),
        "runtime":row.runtime.as_ref().map(runtime_snapshot)})
}

pub(crate) fn runtime_snapshot(row: &crate::broker::runtime::RuntimeSnapshot) -> Value {
    let run = &row.run;
    json!({"run_id":run.run_id,"resolved_mode":run.resolved_mode,"status":run.status.as_str(),
        "owner_epoch":run.owner_epoch,"last_health_at":run.last_health_at,
        "current_interaction_id":row.current_interaction_id,
        "unresolved_input_ids":row.unresolved_input_ids,"owner_kind":run.owner_kind.as_str(),"owner_pid":run.owner_pid,
        "owner_start_identity":run.owner_start_identity,"runner_pid":run.runner_pid,"runner_start_identity":run.runner_start_identity,
        "child_pid":run.child_pid,"child_start_identity":run.child_start_identity})
}

fn runtime_interaction(row: &crate::broker::runtime::InteractionRecord) -> Value {
    json!({"interaction_id":row.interaction_id,"run_id":row.run_id,"episode_seq":row.episode_seq,
        "classification":row.classification.as_str(),"evidence_digest":row.evidence_digest,"opened_at":row.opened_at,
        "evidence_json":row.evidence_json,"closed_at":row.closed_at,"close_reason":row.close_reason.map(|reason| reason.as_str())})
}

pub(crate) fn runtime_event(view: &crate::broker::runtime::RuntimeEventView) -> Value {
    let event = &view.event;
    json!({"event":event.payload_json,"notification_state":event.notification_state.as_str(),
        "message_id":event.message_id,"archive_reason":event.archive_reason.map(|reason| reason.as_str()),
        "run":runtime_snapshot(&view.run),"interaction":view.interaction.as_ref().map(runtime_interaction)})
}

pub(crate) fn input_operation(row: &crate::broker::runtime::InputOperation) -> Value {
    json!({"input":{"input_id":row.input_id,"run_id":row.run_id,"operation_key":row.operation_key,
        "kind":row.kind.as_str(),"payload_digest":row.payload_digest,"state":row.state.as_str(),
        "created_at":row.created_at,"updated_at":row.updated_at,
        "disposition":row.disposition.map(|disposition| disposition.as_str()),"evidence_ref":row.evidence_ref,
        "delivery":row.delivery(),"deferred_at":row.deferred_at,"defer_reason":row.defer_reason,
        "stop_cause":row.stop_cause.map(|cause| cause.as_str())}})
}

pub(crate) fn member_activity(row: &MemberActivity) -> Value {
    json!({"member_id":row.member.member_id,"name":row.member.name,
        "kind":row.member.kind.as_str(),"placement":placement(&row.member.placement),
        "last_sent":row.last_sent,"last_recv":row.last_recv,"idle":row.idle})
}

pub(crate) fn message(row: &MessageRecord) -> Value {
    json!({"message_id":row.message_id,"from_member_id":row.from_member_id,
        "to_member_id":row.to_member_id,"created_at":row.created_at,"status_state":row.status.as_str(),
        "status_timestamp":row.status_timestamp,"text":row.text})
}

pub(crate) fn message_envelope(row: &MessageRecord) -> Value {
    json!({"message":message(row)})
}

pub(crate) fn member_input(row: &super::MemberInputReceipt<'_>) -> Value {
    use super::MemberInput;
    let mut result = json!({"member_id":row.member_id,"pane_id":row.pane_id});
    match row.input {
        MemberInput::Prompt(text) => result["text"] = json!(text),
        MemberInput::Exec(command) => {
            result["coding_agent"] = json!(row.coding_agent);
            result["command"] = json!(command);
            result["dispatched"] =
                json!(row.delivery.status == crate::broker::runtime::DeliveryStatus::Submitted);
        }
    }
    result["input_id"] = json!(row.input_id);
    result["delivery"] = json!(row.delivery);
    result
}

pub(crate) fn member_capture(
    member_id: i64,
    pane_id: &str,
    lines: i64,
    content: &str,
    captured_at: &str,
    content_sha256: &str,
) -> Value {
    json!({"member_id":member_id,"pane_id":pane_id,"lines":lines,
        "content":content,"captured_at":captured_at,"content_sha256":content_sha256})
}

pub(crate) fn fleet(row: &FleetRecord) -> Value {
    json!({"fleet_id":row.fleet_id, "name":row.name, "created_at":row.created_at,
        "deleted_at":row.deleted_at, "director_member_id":row.director_member_id})
}

pub(crate) fn fleet_summary(row: &FleetSummary) -> Value {
    json!({"fleet_id":row.fleet_id, "name":row.name, "created_at":row.created_at,
        "director_member_id":row.director_member_id, "member_count":row.member_count})
}

pub(crate) fn created_fleet(row: &CreatedFleet) -> Value {
    json!({"fleet_id":row.fleet_id, "name":row.name, "created_at":row.created_at,
        "director":member(&row.director)})
}

pub(crate) fn deleted_fleet(row: &DeletedFleet) -> Value {
    let members = row
        .members
        .iter()
        .map(|member| json!({"member_id":member.member_id, "pane_status":member.pane_status}))
        .collect::<Vec<_>>();
    json!({"fleet_id":row.fleet_id, "deregistered_count":row.deregistered_count, "members":members})
}

pub(crate) fn permission_response_result(row: &crate::runtime::PermissionResponseResult) -> Value {
    json!({"response":row})
}

pub(crate) fn permission_inspection(row: &crate::runtime::PermissionInspection) -> Value {
    json!({"request":row})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::runtime::test_support::{Fixture, assert_key_order, projection};
    use crate::broker::runtime::{
        DeliveryMethod::Profile, DeliveryStatus::*, InputKind, StopCause,
    };
    use crate::runtime::control::test_support::{inspection, question_inspection};

    fn ordered(value: &Value, fields: &str) {
        assert_key_order(value, &fields.split_whitespace().collect::<Vec<_>>());
    }

    #[test]
    fn member_press_json_is_the_canonical_acknowledgment_without_effect_counts() {
        let keys = crate::multiplexer::PressKeys::parse(&["cTrL+A".into(), ";".into()]).unwrap();
        let value = crate::runtime::KeyAcknowledgment {
            member_id: 42,
            pane_id: "%5".into(),
            keys: keys.canonical(),
        };
        assert_eq!(
            serde_json::to_string(&crate::output::json::member_press(&value)).unwrap(),
            "{\"member_id\":42,\"pane_id\":\"%5\",\"keys\":[\"Ctrl+a\",\";\"],\"status\":\"acknowledged\"}",
        );
        assert_eq!(
            crate::output::format_member_press(&value),
            "Acknowledged keys [\"Ctrl+a\",\";\"] for member 42 (%5)."
        );
    }

    #[test]
    fn exec_receipt_reports_submitted_and_queued_delivery() {
        use crate::output::MemberInput;
        use crate::output::test_support::receipt;

        let submitted = projection(Submitted, Some(Profile), None);
        let queued = projection(Queued, None, Some("interaction_open"));
        let render =
            |delivery| member_input(&receipt(MemberInput::Exec("ls"), 6, delivery)).to_string();
        assert_eq!(
            render(&submitted),
            r#"{"member_id":7,"pane_id":"%2","coding_agent":"codex","command":"ls","input_id":6,"delivery":{"status":"submitted","method":"profile","reason":null}}"#
        );
        assert_eq!(
            render(&queued),
            r#"{"member_id":7,"pane_id":"%2","coding_agent":"codex","command":"ls","input_id":6,"delivery":{"status":"queued","method":null,"reason":"interaction_open"}}"#
        );
    }

    #[test]
    fn activity_keeps_pending_placement_fields_in_order() {
        let mut f = Fixture::new();
        members::test_support::register(&mut f.conn, f.fleet, "pending", None);
        send_message(&mut f.conn, f.director, f.member, "activity").unwrap();
        let stamp = "2026-01-01 08:00:00+09:00";
        f.conn
            .execute("UPDATE messages SET created_at=?1", [stamp])
            .unwrap();
        let rows = list_members(&f.conn, f.fleet).unwrap();
        let activity = member_activity(&rows[1]);
        ordered(
            &activity,
            "member_id name kind placement last_sent last_recv",
        );
        let place = &activity["placement"];
        assert_eq!(activity["last_sent"], Value::Null);
        assert_eq!(activity["last_recv"], stamp);
        let fields = "backend mux_session mux_window_id mux_window_name window_ordinal column_side mux_pane_id coding_agent created_at";
        ordered(place, fields);
        assert_eq!(place["mux_window_id"], "@1");
        assert_eq!(place["mux_window_name"], "main");
        assert_eq!(place["mux_pane_id"], "%2");
        let pending = member_activity(&rows[2]);
        ordered(
            &pending,
            "member_id name kind placement last_sent last_recv",
        );
        assert_eq!(pending["last_sent"], Value::Null);
        assert_eq!(pending["last_recv"], Value::Null);
        let pending = &pending["placement"];
        ordered(pending, fields);
        for key in ["mux_window_id", "mux_window_name", "mux_pane_id"] {
            assert_eq!(pending[key], Value::Null, "{key}");
        }
    }

    #[test]
    fn runtime_includes_deferred_but_excludes_plain_ready_inputs() {
        let mut f = Fixture::new();
        let owner = f.activate();
        let event = f.open(&owner);
        let active = f.input(&owner, "exec:active", InputKind::Exec);
        let queued = f.input(&owner, "prompt:queued", InputKind::Prompt);
        let plain = f.input(&owner, "prompt:plain", InputKind::Prompt);
        f.conn
            .execute(
                "UPDATE member_input_operations SET state='ready' WHERE input_id IN (?1,?2)",
                [queued.input_id, plain.input_id],
            )
            .unwrap();
        f.conn.execute("UPDATE member_input_operations SET deferred_at='2026-10-30T10:00:00Z',defer_reason='interaction_open' WHERE input_id=?1", [queued.input_id]).unwrap();
        let record = active_member(&f.conn, f.member).unwrap();
        let output = member(&record);
        ordered(
            &output,
            "member_id name registered_at kind placement runtime",
        );
        let run = &output["runtime"];
        ordered(
            run,
            "run_id resolved_mode status owner_epoch last_health_at current_interaction_id unresolved_input_ids owner_kind owner_pid owner_start_identity runner_pid runner_start_identity child_pid child_start_identity",
        );
        assert_eq!(run["run_id"], owner.run_id);
        assert_eq!(run["status"], "running");
        assert_eq!(run["current_interaction_id"], event.interaction_id.unwrap());
        assert_eq!(run["owner_start_identity"], "fixture-start-identity");
        assert_eq!(
            run["unresolved_input_ids"],
            json!([active.input_id, queued.input_id])
        );
        assert_eq!(
            crate::output::format_member_detail(&record),
            format!(
                "{} worker window=main\nRuntime: run={} mode=never status=running",
                f.member, owner.run_id
            )
        );
    }

    #[test]
    fn event_and_uncertain_input_keep_field_order_and_compact_text() {
        let mut f = Fixture::new();
        let owner = f.activate();
        let event = f.open(&owner);
        let view = runtime::get_event(&f.conn, event.event_id).unwrap();
        let output = runtime_event(&view);
        ordered(
            &output,
            "event notification_state message_id archive_reason run interaction",
        );
        ordered(
            &output["interaction"],
            "interaction_id run_id episode_seq classification evidence_digest opened_at evidence_json closed_at close_reason",
        );
        assert_eq!(
            crate::output::format_runtime_event(&view),
            format!(
                "Event: {} run={} seq=1 kind=interaction_opened notification=inbox message={}\nRuntime: run={} mode=never status=running\nInteraction: {} classification=permission_request closed_at=- close_reason=-",
                event.event_id,
                owner.run_id,
                event.message_id.unwrap(),
                owner.run_id,
                event.interaction_id.unwrap()
            )
        );
        let id = f.input(&owner, "exec:short", InputKind::Exec).input_id;
        let input = runtime::record_input_uncertain(&mut f.conn, &owner, id, StopCause::ShortWrite)
            .unwrap();
        let row = &input_operation(&input)["input"];
        ordered(
            row,
            "input_id run_id operation_key kind payload_digest state created_at updated_at disposition evidence_ref delivery deferred_at defer_reason stop_cause",
        );
        assert_eq!(row["stop_cause"], "short_write");
        assert_eq!(
            crate::output::format_input_operation(&input),
            format!(
                "Input: {id} run={} kind=exec state=uncertain disposition=-",
                owner.run_id
            )
        );
    }

    #[test]
    fn inspection_orders_capabilities_and_preserves_question_choices() {
        let output = permission_inspection(&inspection());
        ordered(&output, "request");
        let request = &output["request"];
        ordered(
            request,
            "event_id message_id member_id fleet_id director_member_id run_id owner_epoch interaction_id episode_seq classification visibility backend native_version answer_rule_id answer_capability capability_reason supported_decisions supported_choices request_token output_seq evidence missing_evidence",
        );
        assert_eq!(request["answer_rule_id"], "opencode-shell-allow-enter");
        assert_eq!(request["answer_capability"], "tested");
        let question = &permission_inspection(&question_inspection())["request"];
        assert_eq!(question["supported_decisions"], json!([]));
        assert_eq!(
            question["supported_choices"],
            json!([
                {"choice_id":"not-now","label":"Not now","scope":"persistent"},
                {"choice_id":"dont-show-again","label":"Don't show again","scope":"persistent"}
            ])
        );
    }
}
