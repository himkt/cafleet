use crate::broker::runtime;
use crate::cli::checked;
use crate::cli::emit;
use crate::cli::nonblank;
use crate::coding_agent::terminal::AnswerKey;
use crate::error::CafleetError;
use crate::runtime::validate_request_token;
use clap::Subcommand;
use clap::builder::PossibleValuesParser;
use clap::builder::TypedValueParser;
use rusqlite::Connection;
use rusqlite::OptionalExtension;

fn choice_id(value: &str) -> Result<String, String> {
    if crate::coding_agent::terminal::valid_choice_id(value) {
        Ok(value.into())
    } else {
        Err("a choice id is 1-64 bytes of lowercase hyphen-separated words".into())
    }
}

fn positive_id(value: &str) -> Result<i64, String> {
    let id = value
        .parse::<i64>()
        .map_err(|_| "a positive assigned ID is required".to_string())?;
    if id > 0 {
        Ok(id)
    } else {
        Err("a positive assigned ID is required".into())
    }
}

#[derive(Subcommand)]
pub(crate) enum EventCommand {
    /// Read a durable runtime event and its current run/interaction state.
    Show {
        /// The runtime event to read.
        #[arg(value_parser = positive_id)]
        event_id: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
}

fn input_disposition() -> impl TypedValueParser<Value = runtime::InputDisposition> {
    PossibleValuesParser::new(["submitted", "not-submitted", "abandoned-uncertain"]).map(|value| {
        runtime::InputDisposition::try_from(value.replace('-', "_").as_str())
            .expect("every CLI disposition has a stored value")
    })
}

#[derive(Subcommand)]
pub(crate) enum InputCommand {
    /// Read a durable programmatic-input receipt.
    Show {
        /// The programmatic-input receipt to read.
        #[arg(value_parser = positive_id)]
        input_id: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Record an evidence-based input disposition under synchronized ownership.
    Reconcile {
        /// The programmatic-input receipt to settle.
        #[arg(value_parser = positive_id)]
        input_id: i64,
        /// The root Director issuing this Director-only command.
        #[arg(long = "from-member-id", value_name = "DIRECTOR_MEMBER_ID", value_parser = clap::value_parser!(i64).range(1..))]
        director_member_id: i64,
        /// The observed input disposition to record.
        #[arg(long, value_parser = input_disposition())]
        disposition: runtime::InputDisposition,
        /// Reference to the Director's recorded evidence for the disposition.
        #[arg(long, value_parser = nonblank("a nonempty evidence reference is required"))]
        evidence_ref: String,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
}

pub(crate) fn event(conn: &Connection, command: EventCommand) -> Result<(), CafleetError> {
    match command {
        EventCommand::Show { event_id, json } => {
            let view = runtime::get_event(conn, event_id)?;
            emit(
                json,
                || crate::output::json::runtime_event(&view),
                || crate::output::format_runtime_event(&view),
            )
        }
    }
}

pub(crate) fn input(
    conn: &mut Connection,
    settings: &crate::config::Settings,
    command: InputCommand,
    deadline: crate::time::Deadline,
) -> Result<(), CafleetError> {
    let (input, json) = match command {
        InputCommand::Show { input_id, json } => (runtime::get_input(conn, input_id)?, json),
        InputCommand::Reconcile {
            input_id,
            director_member_id: _,
            disposition,
            evidence_ref,
            json,
        } => {
            let input = crate::runtime::reconcile_input(
                conn,
                settings,
                input_id,
                disposition,
                &evidence_ref,
                deadline,
            )
            .map_err(CafleetError::from)?;
            (input, json)
        }
    };
    emit(
        json,
        || crate::output::json::input_operation(&input),
        || crate::output::format_input_operation(&input),
    )
}

fn stored_enum<T>(values: &'static [&'static str]) -> impl TypedValueParser<Value = T>
where
    T: for<'a> TryFrom<&'a str, Error = CafleetError> + Clone + Send + Sync + 'static,
{
    PossibleValuesParser::new(values.iter().copied()).map(|value| {
        T::try_from(value.as_str()).expect("possible values are the stored enum values")
    })
}

#[derive(Subcommand)]
pub(crate) enum PermissionCommand {
    /// Read the current native permission request and its answer capability.
    Inspect {
        /// The interaction carrying the request.
        #[arg(value_parser = positive_id)]
        interaction_id: i64,
        /// The runtime event delivered to the Director's inbox.
        #[arg(long, value_parser = positive_id)]
        event_id: i64,
        /// The pinned Director's member ID.
        #[arg(long = "from-member-id", value_parser = positive_id)]
        director_member_id: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Answer the inspected native permission request with a semantic decision, or the inspected
    /// question with a tested choice.
    #[command(group(clap::ArgGroup::new("answer").required(true).args(["decision", "choice"])))]
    Respond {
        /// The interaction carrying the request.
        #[arg(value_parser = positive_id)]
        interaction_id: i64,
        /// The runtime event delivered to the Director's inbox.
        #[arg(long, value_parser = positive_id)]
        event_id: i64,
        /// The pinned Director's member ID.
        #[arg(long = "from-member-id", value_parser = positive_id)]
        director_member_id: i64,
        /// The run ID reported by inspection.
        #[arg(long, value_parser = positive_id)]
        expected_run_id: i64,
        /// The owner epoch reported by inspection.
        #[arg(long, value_parser = positive_id)]
        expected_owner_epoch: i64,
        /// The request token reported by inspection.
        #[arg(long, value_parser = checked(validate_request_token))]
        request_token: String,
        /// The semantic answer to a permission request.
        #[arg(long, value_parser = stored_enum::<runtime::PermissionDecision>(runtime::PermissionDecision::VALUES))]
        decision: Option<runtime::PermissionDecision>,
        /// The tested choice that answers a question.
        #[arg(long, value_parser = choice_id)]
        choice: Option<String>,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
}

pub(crate) fn permission(
    conn: &mut Connection,
    settings: &crate::config::Settings,
    command: PermissionCommand,
    deadline: crate::time::Deadline,
) -> Result<(), CafleetError> {
    permission_with_host(
        conn,
        settings,
        command,
        deadline,
        &mut crate::runtime::input_client::NativeInputHost,
    )
}

fn permission_with_host(
    conn: &mut Connection,
    settings: &crate::config::Settings,
    command: PermissionCommand,
    deadline: crate::time::Deadline,
    host: &mut impl crate::runtime::input_client::InputCommandHost,
) -> Result<(), CafleetError> {
    use crate::runtime::PermissionInspectInput;
    use crate::runtime::PermissionRespondInput;
    use crate::runtime::SubmissionStatus;
    match command {
        PermissionCommand::Inspect {
            interaction_id,
            event_id,
            director_member_id,
            json,
        } => {
            let fleet_id = conn
                .query_row(
                    "SELECT r.fleet_id FROM member_interactions i
                 JOIN member_runs r USING(run_id) WHERE i.interaction_id=?1",
                    [interaction_id],
                    |row| row.get(0),
                )
                .optional()?;
            let _permit = fleet_id
                .map(|fleet_id| {
                    crate::pane_lock::OwnerLock::try_acquire_shared(
                        &settings.database_url,
                        fleet_id,
                    )?
                    .ok_or_else(|| crate::agent::fail("busy", "Director ownership is changing"))
                })
                .transpose()?;
            let (inspection, missing_evidence) = crate::runtime::inspect_permission(
                conn,
                settings,
                &PermissionInspectInput {
                    interaction_id,
                    event_id,
                    director_member_id,
                },
                deadline,
            )
            .map_err(CafleetError::from)?;
            if crate::agent::handover::managed(conn, inspection.fleet_id)? {
                let generation = crate::agent::handover::generation(conn, inspection.fleet_id)?;
                let commands = managed_permission_commands(&inspection, settings, generation);
                return emit(
                    json,
                    || {
                        let mut output = crate::output::json::permission_inspection(
                            &inspection,
                            &missing_evidence,
                        );
                        output["request"]["owner_generation"] = serde_json::json!(generation);
                        output["request"]["response_commands"] = serde_json::json!(commands);
                        output
                    },
                    || {
                        let mut output = crate::output::format_permission_inspection(
                            &inspection,
                            &missing_evidence,
                        );
                        for command in &commands {
                            output.push('\n');
                            output.push_str(command);
                        }
                        output
                    },
                );
            }
            emit(
                json,
                || crate::output::json::permission_inspection(&inspection, &missing_evidence),
                || crate::output::format_permission_inspection(&inspection, &missing_evidence),
            )
        }
        PermissionCommand::Respond {
            interaction_id,
            event_id,
            director_member_id,
            expected_run_id,
            expected_owner_epoch,
            request_token,
            decision,
            choice,
            json,
        } => {
            let key = match (decision, choice) {
                (Some(decision), None) => AnswerKey::Decision(decision),
                (None, Some(choice)) => AnswerKey::Choice(choice),
                _ => unreachable!("clap requires exactly one answer argument"),
            };
            let response = crate::runtime::input_client::respond_permission_with_host(
                conn,
                settings,
                &PermissionRespondInput {
                    interaction_id,
                    event_id,
                    director_member_id,
                    expected_run_id,
                    expected_owner_epoch,
                    request_token,
                    key,
                },
                deadline,
                host,
            )
            .map_err(CafleetError::from)?;
            emit(
                json,
                || crate::output::json::permission_response_result(&response),
                || crate::output::format_permission_response_result(&response),
            )?;
            if response.submission.status == SubmissionStatus::Accepted {
                return Ok(());
            }
            let reason = response
                .submission
                .reason
                .as_deref()
                .expect("a nonaccepted permission response supplies its reason");
            Err(CafleetError::App(format!(
                "permission response {} for interaction {}: {}",
                response.submission.status.as_str(),
                interaction_id,
                reason
            )))
        }
    }
}

pub(crate) fn managed_permission_commands(
    inspection: &crate::runtime::PermissionInspection,
    settings: &crate::config::Settings,
    generation: i64,
) -> Vec<String> {
    let Some(token) = &inspection.request_token else {
        return Vec::new();
    };
    let database = super::database_option(Some(&settings.database_url));
    let prefix = format!(
        "cafleet permission respond {} --event-id {} --from-member-id {} --expected-run-id {} --expected-owner-epoch {} --request-token {} --owner-generation {}{}",
        inspection.interaction_id,
        inspection.event_id,
        inspection.director_member_id,
        inspection.run_id,
        inspection.owner_epoch,
        token,
        generation,
        database,
    );
    inspection
        .supported_decisions
        .iter()
        .map(|decision| format!("{prefix} --decision {}", decision.as_str()))
        .chain(
            inspection.supported_choices.iter().map(|choice| {
                format!("{prefix} --choice {}", super::shell_word(&choice.choice_id))
            }),
        )
        .collect()
}

pub(crate) fn permission_error(command: &PermissionCommand, source: CafleetError) -> CafleetError {
    let (run_id, interaction_id) = match command {
        PermissionCommand::Inspect { interaction_id, .. } => (None, Some(*interaction_id)),
        PermissionCommand::Respond {
            expected_run_id,
            interaction_id,
            ..
        } => (Some(*expected_run_id), Some(*interaction_id)),
    };
    crate::runtime::InputContext {
        run_id,
        interaction_id,
        input_id: None,
        operation_key: None,
    }
    .failure(source)
    .into()
}

#[cfg(test)]
mod tests {
    use crate::broker::runtime as storage;
    use crate::cli::runtime::*;
    use crate::cli::test_support::{CAPTURED_OUTPUT, parse_cli};
    use crate::config::Settings;
    use crate::runtime::service::test_support::input_service::*;
    use crate::time::Deadline;
    use std::time::{Duration, Instant};

    #[test]
    fn live_receipt_cli_reconciles_exec_and_prints_committed_evidence() {
        with_input_service(|fixture, outer| {
            let f = &mut fixture.fixture;
            let owner = storage::get_run(&f.conn, f.run.run_id).unwrap().owner();
            let conn = &mut f.conn;
            let id = storage::test_support::reserve_input(
                conn,
                &owner,
                &storage::NewInput {
                    operation_key: "exec:cli-receipt".into(),
                    kind: storage::InputKind::Exec,
                    payload_digest: "d".repeat(64),
                },
            )
            .unwrap()
            .input_id;
            storage::record_input_uncertain(conn, &owner, id, storage::StopCause::WriteFailed)
                .unwrap();
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            let first = InputCommand::Reconcile {
                input_id: id,
                director_member_id: f.run.director_member_id,
                disposition: storage::InputDisposition::AbandonedUncertain,
                evidence_ref: "audit:original".into(),
                json: true,
            };
            let deadline = Deadline::until(outer.min(Instant::now() + Duration::from_secs(2)));
            assert!(CAPTURED_OUTPUT.replace(Some(String::new())).is_none());
            input(conn, &settings, first, deadline).unwrap();
            let rendered: serde_json::Value =
                serde_json::from_str(&CAPTURED_OUTPUT.take().unwrap()).unwrap();
            assert_eq!(rendered["input"]["input_id"], id);
            assert_eq!(rendered["input"]["disposition"], "abandoned_uncertain");
            assert_eq!(rendered["input"]["evidence_ref"], "audit:original");
            let settled = storage::get_input(conn, id).unwrap();
            assert_eq!(settled.state, storage::InputState::Settled);
            assert_eq!(
                settled.disposition,
                Some(storage::InputDisposition::AbandonedUncertain)
            );
            assert_eq!(settled.evidence_ref.as_deref(), Some("audit:original"));

            input_service_barrier(fixture, outer);
            let records = input_service_records(fixture);
            assert_eq!(records.len(), 1);
            assert_eq!(records[0]["line"], "barrier");
        });
    }

    #[test]
    fn permission_reply_domain_cli_emits_only_decoded_responses_before_returning_status() {
        use crate::runtime::input_client::test_support::{Case, PermissionReplyHost};
        use serde_json::json;

        let mut case = Case::new();
        let run = &case.fixture.run;
        let (event_id, interaction_id): (i64, i64) = case.fixture.conn.query_row(
            "SELECT event_id,interaction_id FROM member_runtime_events WHERE run_id=?1 AND kind='interaction_opened'",
            [run.run_id], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        let cases = [
            ("accepted", "submitted", None, false),
            ("rejected", "zero_bytes", Some("stale token"), true),
            ("queued", "zero_bytes", Some("waiting"), true),
        ];
        for (status, stage, reason, json) in cases {
            let response = json!({
                "status":status,"member_id":run.member_id,"run_id":run.run_id,"owner_epoch":run.owner_epoch,
                "interaction_id":interaction_id,"event_id":event_id,"decision":"deny","choice":null,
                "stage":stage,"output_seq":null,"reason":reason
            });
            let mut host = PermissionReplyHost {
                envelope: Some(json!({"protocol_version":3,"result":{
                    "kind":"permission_response","response":response
                }})),
                decoder_error: None,
            };
            let command = PermissionCommand::Respond {
                interaction_id,
                event_id,
                director_member_id: run.director_member_id,
                expected_run_id: run.run_id,
                expected_owner_epoch: run.owner_epoch,
                request_token: "a".repeat(64),
                decision: Some(runtime::PermissionDecision::Deny),
                choice: None,
                json,
            };
            assert!(
                CAPTURED_OUTPUT.replace(Some(String::new())).is_none(),
                "{status}"
            );
            let result = permission_with_host(
                &mut case.fixture.conn,
                &case.settings,
                command,
                Deadline::new(),
                &mut host,
            );
            let output = CAPTURED_OUTPUT.take().expect("output capture is active");
            match status {
                "accepted" => {
                    result.unwrap();
                    assert_eq!(
                        output,
                        format!(
                            "Permission response: interaction={interaction_id} run={} decision=deny choice=- status=accepted stage=submitted output_seq=-\n",
                            run.run_id
                        ),
                        "{status}"
                    );
                }
                "rejected" => {
                    assert_eq!(output, format!("{{\"response\":{response}}}\n"), "{status}");
                    let expected = format!(
                        "permission response rejected for interaction {interaction_id}: stale token"
                    );
                    assert!(
                        matches!(result, Err(CafleetError::App(message)) if message == expected),
                        "{status}"
                    );
                }
                "queued" => {
                    assert_eq!(output, "", "{status}");
                    let cause = host
                        .decoder_error
                        .expect("queued is invalid for a permission reply");
                    assert!(result.unwrap_err().message().contains(&cause), "{status}");
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn permission_respond_requires_pinned_identity_and_one_valid_answer() {
        let token = format!("--request-token={}", "a".repeat(64));
        let pins = "permission respond 17 --event-id=19 --from-member-id=23 --expected-run-id=29 --expected-owner-epoch=3";
        let parse = |pins: &str, token: &str, answer: &str| {
            let args = format!("{pins} {token} {answer}");
            parse_cli(&args.split_whitespace().collect::<Vec<_>>())
        };
        let decision = "--decision=deny";
        assert!(parse(pins, &token, decision).is_ok());
        assert!(parse(pins, &token, "--choice=not-now").is_ok());
        for answer in ["", "--choice=Decline", "--decision=deny --choice=decline"] {
            assert!(parse(pins, &token, answer).is_err(), "{answer}");
        }
        for pin in pins.split_whitespace().skip(2) {
            let missing = pins.replace(pin, "");
            assert!(parse(&missing, &token, decision).is_err(), "{pin}");
        }
        let zero = pins.replace("17", "0");
        assert!(parse(&zero, &token, decision).is_err());
        assert!(parse(pins, "", decision).is_err());
        assert!(parse(pins, "--request-token=abc", decision).is_err());
    }

    #[test]
    fn input_reconcile_requires_a_positive_id_disposition_and_evidence() {
        for (id, disposition, evidence, valid) in [
            ("17", "submitted", "audit:x", true),
            ("0", "submitted", "audit:x", false),
            ("17", "approved", "audit:x", false),
            ("17", "submitted", "   ", false),
        ] {
            let command = ["input", "reconcile", id, "--from-member-id=1"];
            let flags = ["--disposition", disposition, "--evidence-ref", evidence];
            let args = [command, flags].concat();
            assert_eq!(parse_cli(&args).is_ok(), valid, "{args:?}");
        }
    }
}
