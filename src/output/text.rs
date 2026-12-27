use crate::broker::CreatedFleet;
use crate::broker::DeletedFleet;
use crate::broker::FleetRecord;
use crate::broker::FleetSummary;
use crate::broker::MemberActivity;
use crate::broker::MemberRecord;
use crate::broker::MessageRecord;
use crate::broker::Placement;
use crate::broker::RegisteredMember;
use crate::broker::runtime::DeliveryProjection;
use crate::broker::runtime::DeliveryStatus;
use crate::broker::runtime::InputOperation;
use crate::broker::runtime::RuntimeEventView;
use crate::broker::runtime::RuntimeSnapshot;
use crate::output::truncate_text;

const TEXT_BODY_LIMIT: usize = 200;

pub(crate) fn format_message(message: &MessageRecord) -> String {
    let header = format!(
        "[{} | from:{} | {}]",
        message.message_id, message.from_member_id, message.status_timestamp
    );
    let body = truncate_text(&message.text, TEXT_BODY_LIMIT);
    format!("{header}\n{body}")
}

pub(crate) fn format_message_sent(message: &MessageRecord) -> String {
    format!("Message sent.\n{}", format_message(message))
}

pub(crate) fn format_fleet_list(fleets: &[FleetSummary]) -> String {
    if fleets.is_empty() {
        return "No fleets found.".into();
    }
    let mut lines = vec!["FLEET_ID DIRECTOR NAME MEMBERS CREATED_AT".into()];
    for fleet in fleets {
        lines.push(format!(
            "{} {} {} {} {}",
            fleet.fleet_id,
            fleet.director_member_id,
            fleet.name,
            fleet.member_count,
            fleet.created_at
        ));
    }
    lines.join("\n")
}

pub(crate) fn format_fleet_show(fleet: &FleetRecord) -> String {
    let mut text = format!(
        "fleet_id: {}\nname: {}\ncreated_at: {}",
        fleet.fleet_id, fleet.name, fleet.created_at
    );
    if let Some(deleted) = &fleet.deleted_at {
        text.push_str(&format!("\ndeleted_at: {deleted}"));
    }
    text
}

pub(crate) fn format_member_delete(member_id: i64, pane_status: &str) -> String {
    format!("Member deleted.\n  member_id: {member_id}\n  pane_id:   {pane_status}")
}

fn with_delivery(
    mut text: String,
    input_id: Option<i64>,
    delivery: &DeliveryProjection,
    database_url: Option<&str>,
) -> String {
    text.push_str(&format!(
        "\nDelivery: status={} method={} reason={}",
        delivery.status.as_str(),
        delivery.method.map_or("-", |method| method.as_str()),
        delivery.reason.as_deref().unwrap_or("-")
    ));
    if let Some(id) = input_id {
        text.push_str(&format!("\nInput: {id}"));
        if delivery.status == DeliveryStatus::Queued {
            let suffix = crate::cli::database_option(database_url);
            text.push_str(&format!(
                "\nThe member's runner will retry it after the blocking work ends; run cafleet input show {id} --json{suffix} for its result."
            ));
        }
    }
    text
}

pub(crate) fn format_member_prompt(
    member_id: i64,
    text: &str,
    name: &str,
    pane: &str,
    input_id: Option<i64>,
    delivery: &DeliveryProjection,
    database_url: Option<&str>,
) -> String {
    let first = if delivery.status == DeliveryStatus::Queued {
        format!("Queued prompt for member {member_id} ({pane}).")
    } else {
        format!("Sent prompt {text:?} to member {name} ({pane}).")
    };
    with_delivery(first, input_id, delivery, database_url)
}

pub(crate) fn format_member_exec(
    member_id: i64,
    pane: &str,
    input_id: Option<i64>,
    delivery: &DeliveryProjection,
    database_url: Option<&str>,
) -> String {
    let first = if delivery.status == DeliveryStatus::Queued {
        format!("Queued native command for member {member_id} ({pane}).")
    } else {
        format!(
            "Dispatched native command to member {member_id} ({pane}). Inspect the pane for its result."
        )
    };
    with_delivery(first, input_id, delivery, database_url)
}

pub(crate) fn format_member_press(value: &crate::runtime::KeyAcknowledgment) -> String {
    format!(
        "Acknowledged keys {} for member {} ({}).",
        serde_json::to_string(&value.keys).expect("key strings serialize"),
        value.member_id,
        value.pane_id
    )
}

/// The placement's window name, or `(pending)` while creation has not published it.
fn window_label(placement: &Placement) -> &str {
    placement.mux_window_name.as_deref().unwrap_or(PENDING)
}

const PENDING: &str = "(pending)";

pub(crate) fn format_member_detail(member: &MemberRecord) -> String {
    let mut text = format!(
        "{} {} {} window={}",
        member.member_id,
        member.name,
        member.status.as_str(),
        window_label(&member.placement)
    );
    if let Some(runtime) = &member.runtime {
        text.push('\n');
        text.push_str(&crate::output::format_runtime_snapshot(runtime));
    }
    text
}

pub(crate) fn format_fleet_create(fleet: &CreatedFleet) -> String {
    format!("{} director={}", fleet.fleet_id, fleet.director.member_id)
}

pub(crate) fn format_fleet_delete(deleted: &DeletedFleet) -> String {
    let mut lines = vec![format!(
        "Deleted fleet {}. Deregistered {} members.",
        deleted.fleet_id, deleted.deregistered_count
    )];
    for member in &deleted.members {
        lines.push(format!(
            "  member {}: {}",
            member.member_id, member.pane_status
        ));
    }
    lines.join("\n")
}

pub(crate) fn format_member(member: &RegisteredMember, placement: &Placement) -> String {
    let pane = placement.mux_pane_id.as_deref().unwrap_or(PENDING);
    format!(
        "{} {} backend={} pane={pane} window={}",
        member.member_id,
        member.name,
        placement.coding_agent,
        window_label(placement)
    )
}

fn format_idle(idle: Option<i64>) -> String {
    assert!(
        idle.is_none_or(|seconds| seconds >= 0),
        "member idle is nonnegative"
    );
    match idle {
        None => "-".into(),
        Some(seconds) if seconds < 60 => format!("{seconds}s"),
        Some(seconds) if seconds < 3600 => format!("{}m", seconds / 60),
        Some(seconds) => format!("{}h", seconds / 3600),
    }
}

pub(crate) fn format_member_list(members: &[MemberActivity]) -> String {
    if members.is_empty() {
        return "0 members.".into();
    }
    let plural = if members.len() > 1 { "s" } else { "" };
    let mut lines = vec![
        format!("{} member{plural}:", members.len()),
        "  member_id  name           kind      backend   window         pane_id  idle".into(),
    ];
    for row in members {
        let member = &row.member;
        let backend = member.placement.coding_agent.as_str();
        let window = window_label(&member.placement);
        let pane = member.placement.mux_pane_id.as_deref().unwrap_or(PENDING);
        lines.push(format!(
            "  {:<9}  {:<13}  {:<8}  {backend:<8}  {window:<13}  {pane:<7}  {}",
            member.member_id,
            member.name,
            member.kind.as_str(),
            format_idle(row.idle)
        ));
    }
    lines.join("\n")
}

pub(crate) fn format_runtime_snapshot(snapshot: &RuntimeSnapshot) -> String {
    let run = &snapshot.run;
    format!(
        "Runtime: run={} mode={} status={}",
        run.run_id,
        run.resolved_mode,
        run.status.as_str(),
    )
}

pub(crate) fn format_runtime_event(view: &RuntimeEventView) -> String {
    let event = &view.event;
    let message = event
        .message_id
        .map_or_else(|| "-".into(), |id| id.to_string());
    let mut text = format!(
        "Event: {} run={} seq={} kind={} notification={} message={}\n{}",
        event.event_id,
        event.run_id,
        event.event_seq,
        event.kind.as_str(),
        event.notification_state.as_str(),
        message,
        format_runtime_snapshot(&view.run)
    );
    if let Some(interaction) = &view.interaction {
        text.push_str(&format!(
            "\nInteraction: {} classification={} closed_at={} close_reason={}",
            interaction.interaction_id,
            interaction.classification.as_str(),
            interaction.closed_at.as_deref().unwrap_or("-"),
            interaction
                .close_reason
                .map_or("-", |reason| reason.as_str())
        ));
    }
    text
}

pub(crate) fn format_input_operation(input: &InputOperation) -> String {
    format!(
        "Input: {} run={} kind={} state={} disposition={}",
        input.input_id,
        input.run_id,
        input.kind.as_str(),
        input.state.as_str(),
        input
            .disposition
            .map_or("-", |disposition| disposition.as_str()),
    )
}

pub(crate) fn format_permission_response_result(
    row: &crate::runtime::PermissionResponseResult,
) -> String {
    let mut text = format!(
        "Permission response: interaction={} run={} decision={} choice={} status={} stage={} output_seq={}",
        row.interaction_id,
        row.run_id,
        row.key.decision().map_or("-", |decision| decision.as_str()),
        row.key.choice().unwrap_or("-"),
        row.submission.status.as_str(),
        row.submission.stage.as_str(),
        row.submission
            .output_seq
            .map_or_else(|| "-".into(), |value| value.to_string())
    );
    if let Some(reason) = &row.submission.reason {
        text.push_str(&format!("\nReason: {reason}"));
    }
    text
}

pub(crate) fn format_permission_inspection(row: &crate::runtime::PermissionInspection) -> String {
    let decisions = row
        .supported_decisions
        .iter()
        .map(|value| value.as_str())
        .chain(
            row.supported_choices
                .iter()
                .map(|choice| choice.choice_id.as_str()),
        )
        .collect::<Vec<_>>()
        .join(",");
    let visibility = row.visibility.as_str();
    let mut text = format!(
        "Permission: interaction={} event={} member={} run={} epoch={} visibility={} answers={}\nRequest: token={} output_seq={} rule={}",
        row.interaction_id,
        row.event_id,
        row.member_id,
        row.run_id,
        row.owner_epoch,
        visibility,
        if decisions.is_empty() {
            "-"
        } else {
            &decisions
        },
        row.request_token.as_deref().unwrap_or("-"),
        row.output_seq,
        row.answer_rule_id.as_deref().unwrap_or("-")
    );
    if let Some(reason) = &row.capability_reason {
        text.push_str(&format!("\nCapability: {reason}"));
    }
    if !row.missing_evidence.is_empty() {
        text.push_str(&format!(
            "\nMissing evidence: {}",
            row.missing_evidence
                .iter()
                .map(|value| value.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::DeletedMember;
    use crate::broker::runtime::DeliveryMethod::Profile;
    use crate::broker::runtime::test_support::{Fixture, projection};
    use crate::output::{MemberInput, MemberInputReceipt};
    use crate::runtime::control::test_support::{inspection, question_inspection};

    #[test]
    fn queued_prompt_and_exec_name_the_receipt_and_retry() {
        let queued = projection(DeliveryStatus::Queued, None, Some("interaction_open"));
        let retry = "\nDelivery: status=queued method=- reason=interaction_open\nInput: 8\nThe member's runner will retry it after the blocking work ends; run cafleet input show 8 --json for its result.";
        for (input, noun) in [
            (MemberInput::Prompt("do it"), "prompt"),
            (MemberInput::Exec("do it"), "native command"),
        ] {
            assert_eq!(
                format_member_input(&receipt(input, 8, &queued), None),
                format!("Queued {noun} for member 7 (%2).{retry}")
            );
        }
    }

    fn receipt<'a>(
        input: MemberInput<'a>,
        id: i64,
        delivery: &'a DeliveryProjection,
    ) -> MemberInputReceipt<'a> {
        MemberInputReceipt {
            member_id: 7,
            pane_id: "%2",
            name: "worker",
            coding_agent: "codex",
            input,
            input_id: Some(id),
            delivery,
        }
    }

    #[test]
    fn submitted_prompt_quotes_controls_and_preserves_visible_scalars() {
        let sent = projection(DeliveryStatus::Submitted, Some(Profile), None);
        let prompt = "界🦀 \"\\\n\t\x1b\u{200b}e\u{301}";
        assert_eq!(
            format_member_input(&receipt(MemberInput::Prompt(prompt), 5, &sent), None),
            r#"Sent prompt "界🦀 \"\\\n\t\u{1b}\u{200b}e\u{301}" to member worker (%2).
Delivery: status=submitted method=profile reason=-
Input: 5"#
        );
    }

    #[test]
    fn roster_shows_placement_and_idle_units() {
        let mut f = Fixture::new();
        crate::broker::members::test_support::register(&mut f.conn, f.fleet, "pending", None);
        let mut rows = crate::broker::list_members(&f.conn, f.fleet).unwrap();
        rows[1].idle = Some(60);
        let roster = format_member_list(&rows);
        assert!(roster.contains("main           %2       1m"));
        assert!(roster.ends_with("(pending)      (pending)  -"));
        assert_eq!(format_idle(Some(59)), "59s");
        assert_eq!(format_idle(Some(3599)), "59m");
        assert_eq!(format_idle(Some(3600)), "1h");
    }

    #[test]
    fn fleet_deletion_reports_every_ordinary_member_outcome_in_text_and_json() {
        let deleted = DeletedFleet {
            fleet_id: 4,
            deregistered_count: 3,
            members: vec![
                DeletedMember {
                    member_id: 6,
                    pane_status: "%7 (killed)".into(),
                },
                DeletedMember {
                    member_id: 8,
                    pane_status: "(pending — no pane)".into(),
                },
            ],
        };
        assert_eq!(
            format_fleet_delete(&deleted),
            "Deleted fleet 4. Deregistered 3 members.\n  member 6: %7 (killed)\n  member 8: (pending — no pane)"
        );
        assert_eq!(
            crate::output::json::deleted_fleet(&deleted).to_string(),
            r#"{"fleet_id":4,"deregistered_count":3,"members":[{"member_id":6,"pane_status":"%7 (killed)"},{"member_id":8,"pane_status":"(pending — no pane)"}]}"#
        );
    }

    #[test]
    fn inspection_shows_allowed_answers_or_explains_unavailable_authority() {
        let mut request = inspection();
        let token = "a".repeat(64);
        let header = "Permission: interaction=12 event=11 member=3 run=7 epoch=2 visibility=visible answers=";
        assert_eq!(
            format_permission_inspection(&request),
            format!(
                "{header}allow,deny\nRequest: token={token} output_seq=5 rule=opencode-shell-allow-enter\nMissing evidence: arguments,cwd"
            )
        );
        assert_eq!(
            format_permission_inspection(&question_inspection()),
            format!("{header}not-now,dont-show-again\nRequest: token={token} output_seq=5 rule=-")
        );
        request.request_token = None;
        request.answer_rule_id = None;
        request.supported_decisions.clear();
        request.missing_evidence.clear();
        request.capability_reason = Some("native profile unavailable".into());
        assert_eq!(
            format_permission_inspection(&request),
            format!(
                "{header}-\nRequest: token=- output_seq=5 rule=-\nCapability: native profile unavailable"
            )
        );
    }
}
