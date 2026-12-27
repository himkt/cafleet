use crate::broker;
use crate::cli::emit;
use crate::cli::resolve_body;
use crate::error::CafleetError;
use crate::output::format_message;
use crate::output::format_message_sent;
use clap::Args;
use clap::Subcommand;
use rusqlite::Connection;

#[derive(Args)]
#[group(required = true, multiple = false)]
pub(crate) struct BodyArgs {
    /// Inline message body. Exactly one of TEXT / --file.
    #[arg(value_name = "TEXT")]
    text: Option<String>,
    /// UTF-8 file carrying the body (`-` = stdin).
    #[arg(long, value_name = "PATH")]
    file: Option<String>,
}

#[derive(Subcommand)]
pub(crate) enum MessageCommand {
    /// Queue a message for automatic delivery to one recipient.
    Send {
        /// Sender's member ID.
        #[arg(long = "from-member-id")]
        from_member_id: i64,
        /// Recipient member ID.
        #[arg(long = "to-member-id")]
        to_member_id: i64,
        #[command(flatten)]
        body: BodyArgs,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Read the original message body and PTY write state.
    Show {
        /// Message to fetch.
        #[arg(value_name = "MESSAGE_ID")]
        message_id: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
}

pub(crate) fn run(conn: &mut Connection, command: MessageCommand) -> Result<(), CafleetError> {
    match command {
        MessageCommand::Send {
            from_member_id,
            to_member_id,
            body,
            json,
        } => {
            let text = resolve_body(body.text.as_deref(), body.file.as_deref())?;
            let deadline = crate::time::Deadline::new();
            let message = crate::db::with_database_budget(conn, deadline, |conn| {
                broker::send_message(conn, from_member_id, to_member_id, &text)
            })?;
            emit(
                json,
                || crate::output::json::message_receipt(&message),
                || format_message_sent(&message),
            )
        }
        MessageCommand::Show { message_id, json } => {
            let tx = conn.transaction()?;
            let message = broker::get_message(&tx, message_id)?;
            let event_id = broker::runtime::verified_message_event_id(&tx, &message)?;
            tx.commit()?;
            emit(
                json,
                || crate::output::json::message_show(&message, event_id),
                || format_message(&message),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::broker::{MessageStatus, get_message};
    use crate::cli::test_support::isolated_cli_with;
    use crate::config::Settings;

    #[test]
    fn send_with_missing_messages_table_reports_failure_before_commit_or_output() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = crate::db::test_support::initialized_file_conn(&dir);
        let (_, member) =
            crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "send");
        conn.execute_batch("DROP TABLE messages").unwrap();
        let path = conn.path().unwrap();
        let settings = Settings::for_database(std::path::Path::new(path));
        let trace = dir.path().join("message-send.sql");
        std::fs::write(&trace, "").unwrap();
        let member = member.to_string();
        let (output, _) = isolated_cli_with(
            &settings,
            &[
                "message",
                "send",
                "--from-member-id",
                &member,
                "--to-member-id",
                &member,
                "test",
                "--json",
            ],
            &[],
            &[("CAFLEET_TEST_SQL_TRACE", trace.to_str().unwrap())],
        );
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("no such table: messages"), "{stderr}");
        let sql = std::fs::read_to_string(trace).unwrap();
        let transactions = sql
            .lines()
            .map(str::trim)
            .filter(|line| {
                line.starts_with("BEGIN")
                    || line.starts_with("COMMIT")
                    || line.starts_with("ROLLBACK")
            })
            .collect::<Vec<_>>();
        assert_eq!(transactions, ["BEGIN IMMEDIATE", "ROLLBACK"], "{sql}");
        let reader = rusqlite::Connection::open(path).unwrap();
        assert_eq!(
            reader
                .query_row("SELECT cafleet_version FROM cafleet_database", [], |row| {
                    row.get::<_, String>(0)
                })
                .unwrap(),
            crate::cli::VERSION
        );
        assert!(
            crate::db::test_support::table_rows(
                &reader,
                "SELECT name FROM sqlite_schema WHERE name='messages'"
            )
            .is_empty()
        );
    }

    #[test]
    fn show_reports_invalid_utf8_with_the_stored_field_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = crate::db::test_support::initialized_file_conn(&dir);
        let (fleet, from) =
            crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "show");
        let to =
            crate::broker::members::test_support::register(&mut conn, fleet, "recipient", None);
        let id = crate::broker::send_message(&mut conn, from, to, "test")
            .unwrap()
            .message_id;
        assert_eq!(
            conn.execute(
                "UPDATE messages SET created_at=CAST(X'80' AS TEXT) WHERE message_id=?1",
                [id],
            )
            .unwrap(),
            1
        );
        let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
        let id = id.to_string();
        for (format, options) in [("text", &[][..]), ("JSON", &["--json"][..])] {
            let mut args = vec!["message", "show", &id];
            args.extend_from_slice(options);
            let (output, _) = isolated_cli_with(&settings, &args, &[], &[]);
            assert_eq!(output.status.code(), Some(1), "{format}: {output:?}");
            assert!(output.stdout.is_empty(), "{format}: {output:?}");
            assert_eq!(
                String::from_utf8(output.stderr).unwrap(),
                "Error: invalid stored value for messages.created_at: not valid UTF-8\n",
                "{format}"
            );
        }
    }

    #[test]
    fn send_and_show_preserve_the_full_body_and_display_the_current_status() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = crate::db::test_support::initialized_file_conn(&dir);
        let (fleet, from) =
            crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "send");
        let to =
            crate::broker::members::test_support::register(&mut conn, fleet, "recipient", None);
        let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
        let run = |args: &[&str]| {
            let (out, _) = isolated_cli_with(&settings, args, &[], &[]);
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            assert!(out.stderr.is_empty(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let path = dir.path().join("body.txt");
        let prefix = "界🦀".repeat(300);
        let body = format!("{prefix}\n\"quoted\"\t\x1b\x7f\r\n  ");
        std::fs::write(&path, &body).unwrap();
        let send = [
            "message",
            "send",
            "--from-member-id",
            &from.to_string(),
            "--to-member-id",
            &to.to_string(),
            "--file",
            path.to_str().unwrap(),
        ];
        let output = run(&[&send[..], &["--json"]].concat());
        let latest = || {
            conn.query_row("SELECT max(message_id) FROM messages", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        let id = latest();
        let queued = get_message(&conn, id).unwrap();
        assert_eq!(queued.status, MessageStatus::Queued);
        assert_eq!(queued.text, body);
        let created = queued.created_at;
        assert_eq!(queued.status_timestamp, created);
        let mut receipt = serde_json::json!({
            "message": {
                "message_id": id,
                "from_member_id": from,
                "to_member_id": to,
                "created_at": created,
                "status_state": "queued",
                "status_timestamp": created,
            }
        });
        assert_eq!(output, format!("{receipt}\n"));

        let stamp = "2026-12-19T00:00:00+00:00";
        conn.execute(
            "UPDATE messages SET status_state='sent', status_timestamp=?2 WHERE message_id=?1",
            rusqlite::params![id, stamp],
        )
        .unwrap();
        let persisted = get_message(&conn, id).unwrap();
        let show = ["message", "show", &id.to_string()];
        receipt["message"]["status_state"] = serde_json::json!("sent");
        receipt["message"]["status_timestamp"] = serde_json::json!(stamp);
        receipt["message"]["text"] = serde_json::json!(body);
        receipt["message"]["event_id"] = serde_json::Value::Null;
        assert_eq!(
            run(&[&show[..], &["--json"]].concat()),
            format!("{receipt}\n")
        );
        assert_eq!(
            run(&show),
            format!("[{id} | from:{from} | {stamp}]\n{}…\n", "界🦀".repeat(100))
        );
        assert_eq!(get_message(&conn, id).unwrap(), persisted);

        let prefix = "界🦀".repeat(100);
        std::fs::write(&path, &prefix).unwrap();
        let text = run(&send);
        let next = get_message(&conn, latest()).unwrap();
        assert_eq!(
            text,
            format!(
                "Message sent.\n[{} | from:{from} | {}]\n",
                next.message_id, next.created_at
            )
        );
        assert_eq!(
            run(&["message", "show", &next.message_id.to_string()]),
            format!(
                "[{} | from:{from} | {}]\n{prefix}\n",
                next.message_id, next.created_at
            )
        );
    }

    #[test]
    fn show_resolves_the_event_link_in_the_selected_database_and_verifies_its_bytes() {
        use crate::broker::runtime::test_support::Fixture;
        use serde_json::{Value, json};

        let mut bound = Fixture::new();
        let owner = bound.activate();
        let event = bound.open(&owner);
        let message_id = event.message_id.unwrap();
        let body = event.payload_json.to_string();
        let mut ordinary = Fixture::new();
        let lookalike = crate::broker::send_message(
            &mut ordinary.conn,
            ordinary.member,
            ordinary.director,
            &body,
        )
        .unwrap();
        assert_eq!(lookalike.message_id, message_id);

        let run = |fixture: &Fixture, command: &[&str]| {
            let path = std::path::Path::new(fixture.conn.path().unwrap());
            let (output, _) = isolated_cli_with(&Settings::for_database(path), command, &[], &[]);
            output
        };
        let message_id_arg = message_id.to_string();
        let show_message = ["message", "show", &message_id_arg, "--json"];
        for (fixture, expected) in [(&bound, json!(event.event_id)), (&ordinary, Value::Null)] {
            let output = run(fixture, &show_message);
            assert!(output.status.success(), "{output:?}");
            let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
            let message = &envelope["message"];
            crate::broker::runtime::test_support::assert_key_order(
                message,
                &[
                    "message_id",
                    "from_member_id",
                    "to_member_id",
                    "created_at",
                    "status_state",
                    "status_timestamp",
                    "text",
                    "event_id",
                ],
            );
            assert_eq!(message["message_id"], message_id);
            assert_eq!(message["from_member_id"], fixture.member);
            assert_eq!(message["to_member_id"], fixture.director);
            assert_eq!(message["text"], body);
            assert_eq!(message["event_id"], expected);
        }

        let event_id_arg = event.event_id.to_string();
        let show_event = ["event", "show", &event_id_arg, "--json"];
        let output = run(&bound, &show_event);
        assert!(output.status.success(), "{output:?}");
        let view: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(view["message_id"], message_id);
        assert_eq!(view["event"], event.payload_json);
        let output = run(&ordinary, &show_event);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");

        bound
            .conn
            .execute(
                "UPDATE messages SET text=text || ' ' WHERE message_id=?1",
                [message_id],
            )
            .unwrap();
        for command in [&show_message, &show_event] {
            let output = run(&bound, command);
            assert_eq!(output.status.code(), Some(1), "{command:?}: {output:?}");
            assert!(output.stdout.is_empty(), "{command:?}: {output:?}");
        }
    }
}
