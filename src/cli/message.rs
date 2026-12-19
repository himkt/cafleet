use crate::broker;
use crate::cli::emit;
use crate::cli::resolve_body;
use crate::cli::shell_word;
use crate::error::CafleetError;
use crate::output::format_message;
use crate::output::format_message_sent;
use crate::output::format_messages;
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
    /// Manually consume queued and manual-only messages.
    Poll {
        /// Recipient whose inbox is fetched.
        #[arg(value_name = "MEMBER_ID")]
        member_id: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Read the original message body and status without consuming it.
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
        MessageCommand::Poll { member_id, json } => {
            let messages = broker::poll_messages(conn, member_id)?;
            emit(
                json,
                || {
                    serde_json::Value::Array(
                        messages.iter().map(crate::output::json::message).collect(),
                    )
                },
                || format_messages(&messages),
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

/// The member's consuming poll, carrying the database URL as one shell word when given.
pub(crate) fn poll_command(member_id: i64, database_url: Option<&str>) -> String {
    let command = format!("cafleet message poll {member_id} --json");
    match database_url {
        Some(url) => format!("{command} --database-url {}", shell_word(url)),
        None => command,
    }
}

#[cfg(test)]
mod tests {
    use crate::cli::message::*;

    #[test]
    fn message_send_reports_the_persisted_id_and_show_reads_body_and_state() {
        use crate::broker::fleets::test_support::create_fleet_fixture;
        use crate::broker::members::test_support::register;
        use crate::cli::test_support::CAPTURED_OUTPUT;
        use crate::db::test_support::initialized_file_conn;

        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let (fleet, director) = create_fleet_fixture(&mut conn, "send-show");
        let recipient = register(&mut conn, fleet, "recipient", None);
        let prefix = "界🦀".repeat(100);
        let body = format!("{prefix}\nquoted \"and exact\" \u{1b}");
        let capture = |conn: &mut Connection, command| {
            CAPTURED_OUTPUT.with(|output| {
                assert!(output.replace(Some(String::new())).is_none());
            });
            let result = run(conn, command);
            let output = CAPTURED_OUTPUT.with(|output| output.take().unwrap());
            result.unwrap();
            output
        };
        let send = capture(
            &mut conn,
            MessageCommand::Send {
                from_member_id: director,
                to_member_id: recipient,
                body: BodyArgs {
                    text: Some(body.clone()),
                    file: None,
                },
                json: true,
            },
        );
        let send: serde_json::Value = serde_json::from_str(&send).unwrap();
        let id = send["message"]["message_id"].as_i64().unwrap();
        let url = format!("sqlite:///{}", conn.path().unwrap());
        let mut reader = crate::db::connect(&url).unwrap();
        reader.pragma_update(None, "query_only", true).unwrap();
        assert_eq!(
            broker::get_message(&reader, id).unwrap().status,
            broker::MessageStatus::Queued
        );
        let stamp = "2026-12-19T00:00:00+00:00";
        conn.execute(
            "UPDATE messages SET status_state='sent', status_timestamp=?2 WHERE message_id=?1",
            rusqlite::params![id, stamp],
        )
        .unwrap();
        let persisted = broker::get_message(&reader, id).unwrap();
        let output = capture(
            &mut reader,
            MessageCommand::Show {
                message_id: id,
                json: true,
            },
        );
        let show: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(show["message"]["text"], body);
        assert_eq!(show["message"]["status_state"], "sent");
        assert_eq!(show["message"]["status_timestamp"], stamp);
        let output = capture(
            &mut reader,
            MessageCommand::Show {
                message_id: id,
                json: false,
            },
        );
        assert_eq!(
            output,
            format!("[{id} | from:{director} | {stamp}]\n{prefix}…\n")
        );
        assert_eq!(broker::get_message(&reader, id).unwrap(), persisted);
    }

    #[test]
    fn message_help_lists_send_and_show() {
        use clap::Subcommand;
        let command = MessageCommand::augment_subcommands(clap::Command::new("message"));
        let verbs = command
            .get_subcommands()
            .map(clap::Command::get_name)
            .collect::<Vec<_>>();
        assert_eq!(verbs, ["send", "show"]);
    }

    #[test]
    fn message_subcommands_outside_the_registry_are_unrecognized() {
        for args in [
            ["message", "ack", "44"],
            ["message", "wait", "17"],
            ["message", "listen", "1"],
        ] {
            let error = crate::cli::test_support::usage_error(&args);
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::InvalidSubcommand,
                "{args:?}: {error}"
            );
            assert!(error.to_string().contains(args[1]), "{args:?}: {error}");
        }
    }
}
