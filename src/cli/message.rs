use crate::broker;
use crate::cli::emit;
use crate::cli::resolve_body;
use crate::error::CafleetError;
use crate::output::format_message;
use crate::output::format_message_sent;
use crate::output::format_messages;
use clap::Args;
use clap::Subcommand;
use rusqlite::Connection;
use std::borrow::Cow;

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
    /// Send a unicast message.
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
    /// Fetch and consume incoming messages.
    Poll {
        /// Recipient whose inbox is fetched.
        #[arg(value_name = "MEMBER_ID")]
        member_id: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Show one message.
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

fn shell_word(value: &str) -> Cow<'_, str> {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_./:~@%+=,-".contains(c);
    if value.chars().all(safe) {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(format!("'{}'", value.replace('\'', r"'\''")))
    }
}

#[cfg(test)]
mod tests {
    use crate::cli::message::*;

    #[test]
    fn message_poll_preserves_text_and_json_bytes_and_consumes_one_transaction() {
        use crate::broker::fleets::test_support::create_fleet_fixture;
        use crate::broker::members::test_support::register;
        use crate::cli::test_support::CAPTURED_OUTPUT;
        use crate::db::test_support::initialized_file_conn;
        use crate::output::json::MESSAGE_PROJECTIONS;
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;

        for (mode, json, empty) in [
            ("text", false, "No messages found.\n"),
            ("JSON", true, "[]\n"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            let (fleet, director) = create_fleet_fixture(&mut conn, "poll-presentation");
            let member_id = register(&mut conn, fleet, "reader", Some("%2"));
            let prefix = "界🦀".repeat(100);
            let bodies = [format!("{prefix}尾"), format!("{prefix}先")];
            let ids = bodies.each_ref().map(|body| {
                broker::send_message(&mut conn, director, member_id, body)
                    .unwrap()
                    .message_id
            });
            conn.execute(
                "UPDATE messages SET status_timestamp=(SELECT created_at FROM messages WHERE message_id=?1)
                 WHERE message_id IN (?1, ?2)",
                ids,
            )
            .unwrap();
            let commits = Arc::new(AtomicUsize::new(0));
            let observed = commits.clone();
            conn.commit_hook(Some(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                false
            }))
            .unwrap();

            let mut poll = || {
                CAPTURED_OUTPUT.with(|output| {
                    assert!(output.replace(Some(String::new())).is_none());
                });
                let result = run(&mut conn, MessageCommand::Poll { member_id, json });
                let output = CAPTURED_OUTPUT.with(|output| output.take().unwrap());
                result.unwrap();
                output
            };
            MESSAGE_PROJECTIONS.set(0);
            let output = poll();
            let expected_projections = if json { bodies.len() } else { 0 };
            assert_eq!(MESSAGE_PROJECTIONS.get(), expected_projections, "{mode}");
            MESSAGE_PROJECTIONS.set(0);
            assert_eq!(commits.load(Ordering::SeqCst), 1, "{mode}");
            assert_eq!(poll(), empty, "{mode}");
            assert_eq!(MESSAGE_PROJECTIONS.get(), 0, "{mode}");
            assert_eq!(commits.load(Ordering::SeqCst), 2, "{mode}");
            let messages = ids.map(|id| broker::get_message(&conn, id).unwrap());
            let mut rendered = Vec::new();
            for (message, body) in messages.iter().zip(&bodies).rev() {
                assert_eq!(message.status, broker::MessageStatus::Completed, "{mode}");
                assert_eq!(&message.text, body, "{mode}");
                rendered.push(if json {
                    serde_json::json!({
                        "message_id": message.message_id,
                        "from_member_id": director,
                        "to_member_id": member_id,
                        "created_at": message.created_at,
                        "status_state": "completed",
                        "status_timestamp": message.status_timestamp,
                        "text": body
                    })
                    .to_string()
                } else {
                    format!(
                        "[{} | from:{director} | {}]\n{prefix}…",
                        message.message_id, message.status_timestamp
                    )
                });
            }
            let expected = if json {
                format!("[{}]\n", rendered.join(","))
            } else {
                format!("{}\n", rendered.join("\n\n"))
            };
            assert_eq!(output, expected, "{mode}");
        }
    }

    mod runner_pull {
        use crate::runtime::service::test_support::input_service::*;

        #[test]
        fn message_send_stores_the_message_and_writes_no_byte_to_the_recipients_child() {
            with_input_service(|fixture, _| {
                let run = fixture.fixture.run.clone();
                let url = format!("sqlite:///{}", fixture.fixture.conn.path().unwrap());
                let (from, to) = (
                    run.director_member_id.to_string(),
                    run.member_id.to_string(),
                );
                crate::cli::run_args(
                    [
                        "cafleet",
                        "--database-url",
                        &url,
                        "message",
                        "send",
                        "--from-member-id",
                        &from,
                        "--to-member-id",
                        &to,
                        "stored for the runner",
                    ]
                    .map(std::ffi::OsString::from),
                )
                .unwrap();
                assert!(input_service_records(fixture).is_empty());
                let (status, notified_at): (String, Option<String>) = fixture
                    .fixture
                    .conn
                    .query_row(
                        "SELECT status_state,notified_at FROM messages WHERE to_member_id=?1 AND text='stored for the runner'",
                        [run.member_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(status, "input_required");
                assert_eq!(notified_at, None);
            });
        }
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

    mod next_command {
        use crate::cli::message::tests::*;

        #[test]
        fn the_next_poll_command_appends_the_database_url_quoted_only_when_needed() {
            let every_safe_class = "sqlite:///Home/u_1/~x/a-b.c@d%e+f=g,h.db";
            for (name, member, url, expected) in [
                (
                    "omitted database URL",
                    7,
                    None,
                    "cafleet message poll 7 --json".to_owned(),
                ),
                (
                    "only safe characters",
                    7,
                    Some("sqlite:///tmp/fleet.db"),
                    "cafleet message poll 7 --json --database-url sqlite:///tmp/fleet.db"
                        .to_owned(),
                ),
                (
                    "every safe character class",
                    42,
                    Some(every_safe_class),
                    format!("cafleet message poll 42 --json --database-url {every_safe_class}"),
                ),
                (
                    "a space",
                    7,
                    Some("sqlite:///tmp/my fleet.db"),
                    "cafleet message poll 7 --json --database-url 'sqlite:///tmp/my fleet.db'"
                        .to_owned(),
                ),
                (
                    "a single quote closed, escaped and reopened",
                    7,
                    Some("sqlite:///tmp/it's.db"),
                    r"cafleet message poll 7 --json --database-url 'sqlite:///tmp/it'\''s.db'"
                        .to_owned(),
                ),
            ] {
                assert_eq!(poll_command(member, url), expected, "{name}");
            }
        }

        #[test]
        fn every_character_outside_the_safe_set_quotes_the_whole_url() {
            for unsafe_char in ['$', ';', '*', '"', '\\', '&', '|', '`', '#', '!', '\t', 'é'] {
                let url = format!("sqlite:///tmp/a{unsafe_char}b.db");
                assert_eq!(
                    poll_command(3, Some(&url)),
                    format!("cafleet message poll 3 --json --database-url '{url}'"),
                    "{unsafe_char:?}"
                );
            }
        }
    }
}
