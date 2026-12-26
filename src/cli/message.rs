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
                || crate::output::json::message_envelope(&message),
                || format_message_sent(&message),
            )
        }
        MessageCommand::Show { message_id, json } => {
            let message = broker::get_message(conn, message_id)?;
            emit(
                json,
                || crate::output::json::message_envelope(&message),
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
    fn show_reports_invalid_utf8_with_the_stored_field_name() {
        let mut fixture = crate::broker::runtime::test_support::Fixture::new();
        let id = crate::broker::send_message(
            &mut fixture.conn,
            fixture.director,
            fixture.member,
            "message with a corrupt timestamp",
        )
        .unwrap()
        .message_id;
        assert_eq!(
            fixture
                .conn
                .execute(
                    "UPDATE messages SET created_at=CAST(X'80' AS TEXT) WHERE message_id=?1",
                    [id],
                )
                .unwrap(),
            1
        );
        let settings = Settings::for_database(std::path::Path::new(fixture.conn.path().unwrap()));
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
        let prefix = "界🦀".repeat(100);
        let body = format!("{prefix}\n\"quoted\" \x1b\r\n");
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
        let envelope = |state: &str, timestamp: &str| {
            format!(
                "{{\"message\":{{\"message_id\":{id},\"from_member_id\":{from},\"to_member_id\":{to},\"created_at\":\"{created}\",\"status_state\":\"{state}\",\"status_timestamp\":\"{timestamp}\",\"text\":\"{prefix}\\n\\\"quoted\\\" \\u001b\\r\\n\"}}}}\n"
            )
        };
        assert_eq!(output, envelope("queued", &created));

        let stamp = "2026-12-19T00:00:00+00:00";
        conn.execute(
            "UPDATE messages SET status_state='sent', status_timestamp=?2 WHERE message_id=?1",
            rusqlite::params![id, stamp],
        )
        .unwrap();
        let persisted = get_message(&conn, id).unwrap();
        let show = ["message", "show", &id.to_string()];
        assert_eq!(
            run(&[&show[..], &["--json"]].concat()),
            envelope("sent", stamp)
        );
        assert_eq!(
            run(&show),
            format!("[{id} | from:{from} | {stamp}]\n{prefix}…\n")
        );
        assert_eq!(get_message(&conn, id).unwrap(), persisted);

        std::fs::write(&path, &prefix).unwrap();
        let text = run(&send);
        let next = get_message(&conn, latest()).unwrap();
        assert_eq!(
            text,
            format!(
                "Message sent.\n[{} | from:{from} | {}]\n{prefix}\n",
                next.message_id, next.created_at
            )
        );
    }
}
