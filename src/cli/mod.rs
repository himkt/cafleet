use crate::config::Settings;
use crate::db::invocation_connection;
use crate::error::CafleetError;
use crate::output::format_json;
use crate::runtime::system::read_stdin;
use clap::Parser;
use clap::Subcommand;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use serde_json::Value;
use std::borrow::Cow;
use std::ffi::OsString;
use std::io::Write;

mod delivery;
pub(crate) mod fleet;
pub(crate) mod member;
mod message;
mod runtime;
mod setup;

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(
    name = "cafleet",
    version,
    about = "CAFleet — CLI for the message broker and member registry."
)]
struct CliArgs {
    /// SQLite database URL `sqlite:///<path>` [default: the running version's database under
    /// ~/.local/share/cafleet].
    #[arg(long = "database-url", value_name = "URL", global = true)]
    database_url: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a command in an interactive PTY inside tmux or herdr.
    #[command(
        override_usage = "cafleet launch [--database-url URL] -- COMMAND [ARG...]",
        after_help = "Example\n  cafleet launch -- codex resume\n  cafleet launch -- codex --no-daemon --model MODEL\n\nDirector delivery can insert a message into a verified chat draft. Automatic Enter submits the whole editor."
    )]
    Launch {
        /// Command followed by the arguments to forward literally.
        #[arg(last = true, required = true, num_args = 1.., value_name = "COMMAND")]
        native: Vec<String>,
    },
    #[command(name = "__member-run", hide = true)]
    MemberRun {
        #[arg(long, value_name = "ABSOLUTE_PATH")]
        descriptor: std::path::PathBuf,
    },
    /// Initialize the version's database and install embedded coding-agent skills/presets.
    Setup(setup::SetupArgs),
    /// Report independent environment, database and backend checks.
    Doctor(setup::DoctorArgs),
    /// Fleet lifecycle.
    #[command(subcommand)]
    Fleet(fleet::FleetCommand),
    /// Member lifecycle and pane interaction.
    #[command(subcommand)]
    Member(member::MemberCommand),
    /// Durable point-to-point messages.
    #[command(subcommand)]
    Message(message::MessageCommand),
    /// Read a durable runtime event and current state.
    #[command(subcommand)]
    Event(runtime::EventCommand),
    /// Read / settle a durable input receipt.
    #[command(subcommand)]
    Input(runtime::InputCommand),
    /// Inspect / answer the current native permission request.
    #[command(subcommand)]
    Permission(runtime::PermissionCommand),
}

pub fn run() -> Result<(), CafleetError> {
    run_args(std::env::args_os())
}

pub(crate) fn is_launch_argv(argv: &[String]) -> crate::error::Result<bool> {
    let parsed = CliArgs::try_parse_from(argv)
        .map_err(|_| CafleetError::App("cannot identify ancestor CAFleet command".into()))?;
    Ok(matches!(parsed.command, Command::Launch { .. }))
}

fn run_args(args: impl IntoIterator<Item = OsString>) -> Result<(), CafleetError> {
    let args = CliArgs::try_parse_from(args).unwrap_or_else(|error| exit_parse_error(error));
    match args.command {
        Command::Launch { native } => {
            let code = crate::runtime::director::run(
                args.database_url,
                native,
                &crate::runtime::SystemProcessTable,
            )?;
            std::process::exit(code)
        }
        command => dispatch(&Settings::new(args.database_url)?, command),
    }
}

fn exit_parse_error(error: clap::Error) -> ! {
    let Some(mut headline) = parse_error_headline(&error) else {
        error.exit();
    };
    if let Some(ContextValue::StyledStr(usage)) = error.get(ContextKind::Usage) {
        headline.push_str(&format!("\n\n{usage}"));
    }
    headline.push_str("\n\nFor more information, try '--help'.\n");
    clap::Error::raw(error.kind(), headline).exit()
}

fn parse_error_headline(error: &clap::Error) -> Option<String> {
    match error.kind() {
        ErrorKind::MissingRequiredArgument => {
            let ContextValue::Strings(arguments) = error.get(ContextKind::InvalidArg)? else {
                return None;
            };
            Some(format!(
                "the following required arguments were not provided: {}",
                arguments.join(", ")
            ))
        }
        ErrorKind::ArgumentConflict => {
            let ContextValue::String(argument) = error.get(ContextKind::InvalidArg)? else {
                return None;
            };
            let ContextValue::Strings(prior) = error.get(ContextKind::PriorArg)? else {
                return None;
            };
            Some(format!(
                "the argument '{argument}' cannot be used with: {}",
                prior.join(", ")
            ))
        }
        ErrorKind::InvalidValue => {
            let ContextValue::String(argument) = error.get(ContextKind::InvalidArg)? else {
                return None;
            };
            let ContextValue::String(value) = error.get(ContextKind::InvalidValue)? else {
                return None;
            };
            let ContextValue::Strings(choices) = error.get(ContextKind::ValidValue)? else {
                return None;
            };
            Some(format!(
                "invalid value '{value}' for '{argument}' (possible values: {})",
                choices.join(", ")
            ))
        }
        _ => None,
    }
}

/// A Director-only command: its name, the query from its subject to the subject's fleet, the
/// subject id and its `--from-member-id`.
struct DirectorOnly {
    name: &'static str,
    fleet_query: &'static str,
    subject: i64,
    director_member_id: i64,
}

const MEMBER_FLEET: &str = "SELECT fleet_id FROM members WHERE member_id=?1 AND status='active'";
/// Recovery also reconciles a deregistered member's run, so its subject keeps its fleet.
const INPUT_FLEET: &str = "SELECT r.fleet_id FROM member_input_operations i JOIN member_runs r ON r.run_id=i.run_id WHERE i.input_id=?1";
const INTERACTION_FLEET: &str = "SELECT r.fleet_id FROM member_interactions i JOIN member_runs r ON r.run_id=i.run_id WHERE i.interaction_id=?1";

fn director_only(command: &Command) -> Option<DirectorOnly> {
    use member::MemberCommand as M;
    let (name, fleet_query, subject, director_member_id) = match command {
        Command::Member(M::Prompt {
            member_id,
            director_member_id,
            ..
        }) => ("member prompt", MEMBER_FLEET, member_id, director_member_id),
        Command::Member(M::Exec {
            member_id,
            director_member_id,
            ..
        }) => ("member exec", MEMBER_FLEET, member_id, director_member_id),
        Command::Member(M::Press {
            member_id,
            director_member_id,
            ..
        }) => ("member press", MEMBER_FLEET, member_id, director_member_id),
        Command::Permission(runtime::PermissionCommand::Respond {
            interaction_id,
            director_member_id,
            ..
        }) => (
            "permission respond",
            INTERACTION_FLEET,
            interaction_id,
            director_member_id,
        ),
        Command::Input(runtime::InputCommand::Reconcile {
            input_id,
            director_member_id,
            ..
        }) => ("input reconcile", INPUT_FLEET, input_id, director_member_id),
        _ => return None,
    };
    Some(DirectorOnly {
        name,
        fleet_query,
        subject: *subject,
        director_member_id: *director_member_id,
    })
}

/// Requires a Director-only command's `--from-member-id` to be the root Director of the live
/// fleet that owns its subject. An unknown subject passes, so the command reports its own
/// not-found error.
fn require_director(
    conn: &rusqlite::Connection,
    guarded: Option<&DirectorOnly>,
) -> Result<(), CafleetError> {
    use rusqlite::OptionalExtension;
    let Some(guarded) = guarded else {
        return Ok(());
    };
    let Some(fleet_id) = conn
        .query_row(guarded.fleet_query, [guarded.subject], |row| {
            row.get::<_, i64>(0)
        })
        .optional()?
    else {
        return Ok(());
    };
    let is_root_director = conn
        .query_row(
            "SELECT 1 FROM fleets WHERE fleet_id=?1 AND deleted_at IS NULL AND director_member_id=?2",
            [fleet_id, guarded.director_member_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if is_root_director {
        return Ok(());
    }
    Err(CafleetError::App(format!(
        "'cafleet {}' is a Director-only command and member {} is not the root Director of fleet {fleet_id}; send the request to your Director.",
        guarded.name, guarded.director_member_id
    )))
}

fn dispatch(settings: &Settings, command: Command) -> Result<(), CafleetError> {
    let director = director_only(&command);
    match command {
        Command::Launch { .. } => unreachable!("launch dispatches before database settings"),
        Command::Setup(cmd) => setup::run(settings, cmd),
        Command::Doctor(cmd) => setup::doctor(settings, cmd),
        Command::MemberRun { descriptor } => {
            let code = crate::runtime::run(settings, &descriptor)?;
            std::process::exit(code)
        }
        Command::Member(member::MemberCommand::Press {
            member_id,
            keys,
            json,
            ..
        }) => {
            let deadline = crate::time::Deadline::inherited_or_new();
            let keys = crate::multiplexer::PressKeys::parse(&keys)?;
            let mut conn =
                invocation_connection(&settings.database_url, deadline).map_err(|cause| {
                    CafleetError::WithDiagnostics {
                        cause: Box::new(cause),
                        diagnostics: vec![format!(
                            "keys were not dispatched to member {member_id}."
                        )],
                    }
                })?;
            require_director(&conn, director.as_ref())?;
            member::press(&mut conn, settings, member_id, &keys, json, deadline)
        }
        Command::Permission(command) => {
            let deadline = crate::time::Deadline::new();
            let mut conn = invocation_connection(&settings.database_url, deadline)
                .map_err(|source| runtime::permission_error(&command, source))?;
            require_director(&conn, director.as_ref())?;
            runtime::permission(&mut conn, settings, command, deadline)
        }
        mut command => {
            let mut conn =
                invocation_connection(&settings.database_url, crate::time::Deadline::new())?;
            require_director(&conn, director.as_ref())?;
            if let Command::Member(command) = &mut command {
                member::prepare_input(command)?;
            }
            let deadline = crate::time::Deadline::new();
            match command {
                Command::Fleet(cmd) => fleet::run(&mut conn, settings, cmd, deadline),
                Command::Member(cmd) => member::run(&mut conn, settings, cmd, deadline),
                Command::Message(cmd) => message::run(&mut conn, cmd),
                Command::Event(cmd) => runtime::event(&conn, cmd),
                Command::Input(cmd) => runtime::input(&mut conn, settings, cmd, deadline),
                Command::Setup(_)
                | Command::Launch { .. }
                | Command::Doctor(_)
                | Command::MemberRun { .. }
                | Command::Permission(_) => {
                    unreachable!("handled above")
                }
            }
        }
    }
}

pub(crate) fn database_option(database_url: Option<&str>) -> String {
    database_url.map_or_else(String::new, |url| {
        format!(" --database-url {}", shell_word(url))
    })
}

fn shell_word(value: &str) -> Cow<'_, str> {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_./:~@%+=,-".contains(c);
    if value.chars().all(safe) {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(format!("'{}'", value.replace('\'', r"'\''")))
    }
}

pub(crate) fn checked(
    validate: fn(&str) -> Result<(), CafleetError>,
) -> impl Fn(&str) -> Result<String, String> + Clone + Send + Sync + 'static {
    move |value| {
        validate(value).map_err(|cause| cause.to_string())?;
        Ok(value.into())
    }
}

pub(crate) fn nonblank(
    message: &'static str,
) -> impl Fn(&str) -> Result<String, String> + Clone + Send + Sync + 'static {
    move |value| {
        if value.trim().is_empty() {
            Err(message.into())
        } else {
            Ok(value.into())
        }
    }
}

pub(crate) fn resolve_body(
    inline: Option<&str>,
    file: Option<&str>,
) -> Result<String, CafleetError> {
    let body = read_body(inline, file)?;
    if !body.chars().all(char::is_whitespace) {
        return Ok(body);
    }
    Err(match file {
        None => CafleetError::Usage("text may not be empty.".to_string()),
        Some("-") => CafleetError::App("--file -: stdin is empty.".to_owned()),
        Some(path) => CafleetError::App(format!("--file {path}: file is empty.")),
    })
}

pub(crate) fn resolve_command_body(
    inline: Option<&str>,
    file: Option<&str>,
) -> Result<String, CafleetError> {
    let mut body = read_body(inline, file)?;
    if file.is_some() {
        if body.ends_with("\r\n") {
            body.truncate(body.len() - 2);
        } else if body.ends_with('\n') {
            body.pop();
        }
    }
    if !crate::pane_lock::valid_input(&body) {
        return Err(CafleetError::Usage(
            "command must be one non-empty line without control characters.".into(),
        ));
    }
    Ok(body)
}

fn read_body(inline: Option<&str>, file: Option<&str>) -> Result<String, CafleetError> {
    match (inline, file) {
        (Some(text), None) => Ok(text.to_string()),
        (None, Some("-")) => {
            let bytes = read_stdin().map_err(|e| CafleetError::App(format!("--file -: {e}")))?;
            String::from_utf8(bytes)
                .map_err(|_| CafleetError::App("--file -: file is not valid UTF-8.".to_owned()))
        }
        (None, Some(path)) => {
            let bytes = std::fs::read(path).map_err(|e| {
                let message = match e.kind() {
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::IsADirectory => {
                        format!("--file {path}: file does not exist or is not a regular file.")
                    }
                    _ => format!("--file {path}: file is not readable."),
                };
                CafleetError::App(format!("{message} ({e})"))
            })?;
            String::from_utf8(bytes)
                .map_err(|_| CafleetError::App(format!("--file {path}: file is not valid UTF-8.")))
        }
        (Some(_), Some(_)) | (None, None) => {
            unreachable!("clap's required argument group supplies exactly one body source")
        }
    }
}

pub(crate) fn emit(
    json: bool,
    payload: impl FnOnce() -> Value,
    text: impl FnOnce() -> String,
) -> Result<(), CafleetError> {
    let line = if json {
        format_json(&payload())
    } else {
        text()
    };
    write_output(&line)
}

pub(crate) fn write_output(line: &str) -> Result<(), CafleetError> {
    #[cfg(test)]
    if test_support::CAPTURED_OUTPUT.with_borrow_mut(|output| {
        if let Some(output) = output {
            output.push_str(line);
            output.push('\n');
            true
        } else {
            false
        }
    }) {
        return Ok(());
    }
    output_result(writeln!(std::io::stdout().lock(), "{line}"))
}

/// A reader that closed the pipe has consumed all the output it wants, so a broken pipe ends
/// the output without an error.
pub(crate) fn output_result(result: std::io::Result<()>) -> Result<(), CafleetError> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(CafleetError::App(format!(
            "failed to write output: {error}"
        ))),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    thread_local! {
        pub(crate) static CAPTURED_OUTPUT: std::cell::RefCell<Option<String>> =
            const { std::cell::RefCell::new(None) };
    }

    use super::{CliArgs, Command, Parser};
    use std::process::{Command as Process, Output, Stdio};
    use std::time::{Duration, Instant};

    pub(super) fn expected_recovery(state: &str, lookup: &str) -> String {
        match state {
            "accounting_pending" => format!(
                "Restore write access to the original database and rerun this check. The same PTY owner retries recording automatically. Inspect {lookup} and the pane before submitting the draft or arranging a resend."
            ),
            "fenced" => format!(
                "Inspect {lookup} and the pane or transcript. End or recover the affected runner or Director session through CAFleet to retire its reservation, then check later queued messages before arranging a resend."
            ),
            _ => panic!("unknown delivery state {state}"),
        }
    }

    pub(crate) fn run_cli(args: &[&str]) -> crate::error::Result<()> {
        super::run_args(
            std::iter::once("cafleet")
                .chain(args.iter().copied())
                .map(std::ffi::OsString::from),
        )
    }

    pub(crate) fn parse_launch(args: &[String]) -> (Option<String>, Vec<String>) {
        let parsed =
            CliArgs::parse_from(std::iter::once("cafleet").chain(args.iter().map(String::as_str)));
        let Command::Launch { native } = parsed.command else {
            panic!("the isolated launch subprocess needs a launch command");
        };
        (parsed.database_url, native)
    }

    pub(super) fn parse_cli(args: &[&str]) -> Result<Command, clap::Error> {
        CliArgs::try_parse_from(std::iter::once("cafleet").chain(args.iter().copied()))
            .map(|cli| cli.command)
    }

    pub(crate) fn run_test_child(command: &mut Process, test: &str) -> Output {
        run_test_child_with_timeout(command, test, Duration::from_secs(10))
    }

    pub(super) fn run_test_child_with_timeout(
        command: &mut Process,
        test: &str,
        timeout: Duration,
    ) -> Output {
        use crate::runtime::system::test_support::TestChild;

        let capture = tempfile::tempdir().unwrap();
        let stdout_path = capture.path().join("stdout");
        let stderr_path = capture.path().join("stderr");
        command
            .args(["--exact", test, "--ignored", "--nocapture"])
            .args(["--test-threads=1", "--quiet"])
            .env("RUST_BACKTRACE", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::from(std::fs::File::create(&stdout_path).unwrap()))
            .stderr(Stdio::from(std::fs::File::create(&stderr_path).unwrap()));
        let deadline = Instant::now() + timeout;
        let mut child = TestChild::new(command.spawn().unwrap());
        let Some(status) = child.poll_until(deadline).unwrap() else {
            child.terminate_until(deadline + Duration::from_secs(2));
            let stderr = std::fs::read_to_string(stderr_path).unwrap();
            panic!("{test} exceeded its deadline: {stderr}");
        };
        Output {
            status,
            stdout: std::fs::read(stdout_path).unwrap(),
            stderr: std::fs::read(stderr_path).unwrap(),
        }
    }

    pub(super) const CLI_START: &str = "CAFLEET-CLI-STDOUT";

    pub(super) fn isolated_cli_with(
        settings: &crate::config::Settings,
        args: &[&str],
        executables: &[(&str, &str)],
        environment: &[(&str, &str)],
    ) -> (Output, String) {
        let dir = tempfile::tempdir().unwrap();
        let pane_log = dir.path().join("pane.log");
        for (name, body) in executables {
            crate::coding_agent::test_support::executable_stub(dir.path(), name, body);
        }
        std::fs::write(&pane_log, "").unwrap();
        let mut argv = vec!["--database-url", settings.database_url.as_str()];
        argv.extend_from_slice(args);
        let encoded = serde_json::to_string(&argv).unwrap();
        let mut output = run_test_child(
            Process::new(std::env::current_exe().unwrap())
                .env_clear()
                .env("HOME", dir.path())
                .envs(environment.iter().copied())
                .env("CAFLEET_TEST_ISOLATED_CLI", encoded)
                .env("CAFLEET_TEST_PANE_LOG", &pane_log)
                .env("PATH", dir.path())
                .env("TMUX", "cafleet-test,1,0"),
            crate::cli::tests::isolated_cli_child_path(),
        );
        let stdout = std::str::from_utf8(&output.stdout).unwrap();
        output.stdout = stdout
            .split_once(&format!("{CLI_START}\n"))
            .unwrap_or_else(|| panic!("CLI child did not start: {output:?}"))
            .1
            .as_bytes()
            .to_vec();
        (output, std::fs::read_to_string(pane_log).unwrap())
    }
}

#[cfg(test)]
mod tests {
    use crate::cli::test_support::*;
    use crate::cli::*;
    use clap::error::ErrorKind;

    fn words(line: &str) -> Vec<&str> {
        line.split(' ').collect()
    }

    fn usage_error(args: &[&str]) -> clap::Error {
        parse_cli(args)
            .err()
            .unwrap_or_else(|| panic!("accepted {args:?}"))
    }

    pub(super) fn isolated_cli_child_path() -> &'static str {
        test_path!(isolated_cli_child)
    }

    #[test]
    #[ignore = "owned CLI subprocess entry"]
    fn isolated_cli_child() {
        let argv: Vec<String> =
            serde_json::from_str(&std::env::var("CAFLEET_TEST_ISOLATED_CLI").unwrap()).unwrap();
        println!("{CLI_START}");
        let args = argv.iter().map(String::as_str).collect::<Vec<_>>();
        match run_cli(&args) {
            Ok(()) => std::process::exit(0),
            Err(error) => {
                eprintln!("Error: {error}");
                std::process::exit(error.exit_code());
            }
        }
    }

    fn read_cli_database_trace(path: &std::path::Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).expect("database trace event"))
            .collect()
    }

    #[test]
    #[ignore = "writes Rust observations for the Lean CLI replay"]
    fn cli_conformance_driver() {
        use serde_json::json;
        use std::os::unix::ffi::OsStrExt;

        let destination = std::env::var_os("CAFLEET_CLI_EVIDENCE").expect("CLI evidence path");
        let dir = tempfile::tempdir().unwrap();
        let mut conn = crate::db::test_support::initialized_file_conn(&dir);
        let (fleet, from) =
            crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "cli-proof");
        let to = crate::broker::members::test_support::register(&mut conn, fleet, "reader", None);
        assert_eq!((from, to), (1, 2));
        let stamp = "2026-02-03T01:02:00+00:00";
        conn.execute(
            "INSERT INTO messages (message_id, from_member_id, to_member_id, created_at,
                status_state, status_timestamp, text) VALUES (7, 1, 2, ?1, 'queued', ?1, 'paired CLI evidence')",
            [stamp],
        ).unwrap();
        let path = std::path::Path::new(conn.path().unwrap()).to_owned();
        let before = crate::broker::get_message(&conn, 7).unwrap();
        drop(conn);
        let settings = Settings::for_database(&path);
        let trace = dir.path().join("cli-sql");
        let mut evidence = std::fs::File::create(destination).unwrap();
        for (id, args) in [
            ("message-show-missing", &["message", "show"][..]),
            ("message-show-row", &["message", "show", "7", "--json"][..]),
        ] {
            let argv: Vec<_> = ["--database-url", &settings.database_url]
                .into_iter()
                .chain(args.iter().copied())
                .map(OsString::from)
                .collect();
            let parser = match CliArgs::try_parse_from(
                std::iter::once(OsString::from("cafleet")).chain(argv.iter().cloned()),
            ) {
                Ok(CliArgs {
                    database_url,
                    command: Command::Message(message::MessageCommand::Show { message_id, json }),
                }) => {
                    json!({"tag": "parsed", "path": ["message", "show"], "database": database_url,
                        "arguments": {"<MESSAGE_ID>": [message_id], "--json": [json]}})
                }
                Err(error) => {
                    let Some(ContextValue::Strings(fields)) = error.get(ContextKind::InvalidArg)
                    else {
                        panic!("{id}: missing Clap diagnostic fields: {error:?}");
                    };
                    json!({"tag": "early", "category": format!("{:?}", error.kind()),
                        "path": ["message", "show"], "fields": fields})
                }
                Ok(_) => panic!("{id}: unexpected parsed command"),
            };
            std::fs::write(&trace, "").unwrap();
            let (output, pane_log) = isolated_cli_with(
                &settings,
                args,
                &[],
                &[("CAFLEET_TEST_DB_TRACE", trace.to_str().unwrap())],
            );
            assert!(pane_log.is_empty(), "{id}: {pane_log}");
            let database = read_cli_database_trace(&trace);
            if parser["tag"] == "early" {
                assert!(
                    database.is_empty(),
                    "{id}: early exit touched SQLite: {database:?}"
                );
            }
            let record = json!({
                "id": id,
                "argv": argv.iter().map(|arg| crate::digest::hex(arg.as_bytes())).collect::<Vec<_>>(),
                "result": parser,
                "status": output.status.code().expect("CLI child terminated normally"),
                "stdout": crate::digest::hex(&output.stdout),
                "stderr": crate::digest::hex(&output.stderr),
                "database": database,
                "version": VERSION,
            });
            writeln!(evidence, "{record}").unwrap();
        }
        let reopened = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(crate::broker::get_message(&reopened, 7).unwrap(), before);
    }

    mod parser_conformance {
        use super::*;
        use clap::{Arg, ArgAction, ArgMatches, CommandFactory};
        use serde_json::{Map, json};
        use std::any::TypeId;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        use std::path::PathBuf;
        use std::process::Command as Process;

        fn argument_name(arg: &Arg) -> String {
            if let Some(long) = arg.get_long() {
                return format!("--{long}");
            }
            let names = arg.get_value_names().expect("named positional value");
            assert_eq!(names.len(), 1, "positional argument {}", arg.get_id());
            format!("<{}>", names[0])
        }

        fn inventory(command: &clap::Command, path: Vec<String>, output: &mut Vec<Value>) {
            let arguments: Vec<_> = command.get_arguments().map(|arg| {
                let count = arg.get_num_args().expect("built Clap command tree");
                let upper = (count.max_values() != usize::MAX).then(|| count.max_values());
                let conflicts: Vec<_> = command.get_arg_conflicts_with(arg).iter()
                    .map(|other| argument_name(other)).collect();
                let choices: Vec<_> = arg.get_possible_values().into_iter()
                    .map(|choice| choice.get_name().to_owned()).collect();
                json!({ "name": argument_name(arg), "short": arg.get_short(),
                    "index": arg.get_index(), "minimum": count.min_values(), "maximum": upper,
                    "required": arg.is_required_set(), "append": matches!(arg.get_action(), ArgAction::Append),
                    "last": arg.is_last_set(), "global": arg.is_global_set(), "conflicts": conflicts,
                    "choices": choices })
            }).collect();
            let groups: Vec<_> = command
                .get_groups()
                .filter_map(|group| {
                    let mut copy = group.clone();
                    let multiple = copy.is_multiple();
                    if multiple && !group.is_required_set() {
                        return None;
                    }
                    let arguments: Vec<_> = group
                        .get_args()
                        .map(|id| {
                            let arg = command
                                .get_arguments()
                                .find(|argument| argument.get_id() == id)
                                .expect("Clap group member is an argument");
                            argument_name(arg)
                        })
                        .collect();
                    Some(
                        json!({ "arguments": arguments, "required": group.is_required_set(),
                    "multiple": multiple }),
                    )
                })
                .collect();
            let leaf = command
                .get_subcommands()
                .all(|child| child.get_name() == "help");
            output.push(
                json!({"path": path, "hidden": command.is_hide_set(), "leaf": leaf,
                "arguments": arguments, "groups": groups}),
            );
            for child in command
                .get_subcommands()
                .filter(|child| child.get_name() != "help")
            {
                let mut child_path = path.clone();
                child_path.push(child.get_name().to_owned());
                inventory(child, child_path, output);
            }
        }

        fn parsed_arguments(
            root: &clap::Command,
            matches: &ArgMatches,
        ) -> (Vec<String>, Map<String, Value>) {
            let mut path = Vec::new();
            let mut command = root;
            let mut values = matches;
            while let Some((name, child)) = values.subcommand() {
                path.push(name.to_owned());
                command = command
                    .find_subcommand(name)
                    .expect("parsed command in Clap tree");
                values = child;
            }
            let mut arguments = Map::new();
            for arg in command.get_arguments() {
                let id = arg.get_id().as_str();
                if arg.is_global_set()
                    || matches!(arg.get_action(), ArgAction::Help | ArgAction::Version)
                {
                    continue;
                }
                let kind = arg.get_value_parser().type_id();
                let parsed = if kind == TypeId::of::<bool>() {
                    values.get_flag(id).then(|| vec![json!(true)])
                } else if kind == TypeId::of::<i64>() {
                    values
                        .get_many::<i64>(id)
                        .map(|items| items.map(|item| json!(item)).collect())
                } else if kind == TypeId::of::<PathBuf>() {
                    values.get_many::<PathBuf>(id).map(|items| {
                        items.map(|item|
                        json!({"bytes": crate::digest::hex(item.as_os_str().as_bytes())})).collect()
                    })
                } else {
                    values.get_raw(id).map(|items| {
                        items
                            .map(|item| json!(item.to_str().expect("typed textual argument")))
                            .collect()
                    })
                };
                if let Some(parsed) = parsed {
                    arguments.insert(argument_name(arg), Value::Array(parsed));
                }
            }
            (path, arguments)
        }

        #[test]
        #[ignore = "isolated CLI subprocess for raw parser exits"]
        fn render_early_exit() {
            let args: Vec<Vec<u8>> = serde_json::from_str(
                &std::env::var("CAFLEET_TEST_PARSE_ARGV").expect("raw parser argv"),
            )
            .unwrap();
            let args = std::iter::once(OsString::from("cafleet"))
                .chain(args.into_iter().map(OsString::from_vec));
            println!("{CLI_START}");
            let result = run_args(args);
            panic!("parser subprocess expected an early exit, got {result:?}");
        }

        fn rendered_path(
            root: &clap::Command,
            stdout: &[u8],
            stderr: &[u8],
        ) -> Option<Vec<String>> {
            let streams = [stdout, stderr].map(String::from_utf8_lossy);
            let usage = streams
                .iter()
                .flat_map(|stream| stream.lines())
                .find_map(|line| line.trim().strip_prefix("Usage: cafleet"))?;
            let mut path = Vec::new();
            let mut command = root;
            for token in usage.split_whitespace() {
                let Some(child) = command.find_subcommand(token) else {
                    break;
                };
                path.push(token.to_owned());
                command = child;
            }
            Some(path)
        }

        fn early_exit(root: &clap::Command, argv: &[OsString], error: clap::Error) -> Value {
            let raw: Vec<_> = argv.iter().map(|arg| arg.as_bytes()).collect();
            let fixture = tempfile::tempdir().unwrap();
            let home = fixture.path().join("home");
            let trace = fixture.path().join("sql");
            std::fs::create_dir(&home).unwrap();
            std::fs::File::create(&trace).unwrap();
            let output = run_test_child(
                Process::new(std::env::current_exe().unwrap())
                    .env_clear()
                    .env("HOME", &home)
                    .env("PATH", &home)
                    .env("CAFLEET_TEST_SQL_TRACE", &trace)
                    .env(
                        "CAFLEET_TEST_PARSE_ARGV",
                        serde_json::to_string(&raw).unwrap(),
                    ),
                test_path!(render_early_exit),
            );
            let home_entries = home
                .read_dir()
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .len();
            let sql_bytes = std::fs::metadata(&trace).unwrap().len();
            assert_eq!(home_entries, 0, "{argv:?}: early exit wrote to HOME");
            assert_eq!(sql_bytes, 0, "{argv:?}: early exit ran SQL");
            let marker = format!("{CLI_START}\n");
            let start = output
                .stdout
                .windows(marker.len())
                .position(|window| window == marker.as_bytes())
                .unwrap_or_else(|| panic!("parser child output missing marker: {output:?}"));
            let fields: Map<String, Value> = error
                .context()
                .filter_map(|(kind, value)| {
                    let value = match value {
                        ContextValue::String(value) => json!(value),
                        ContextValue::Strings(values) => json!(values),
                        _ => return None,
                    };
                    Some((format!("{kind:?}"), value))
                })
                .collect();
            let stdout = &output.stdout[start + marker.len()..];
            json!({"tag": "early", "category": format!("{:?}", error.kind()), "fields": fields,
                "path": rendered_path(root, stdout, &output.stderr),
                "effects": {"home_entries": home_entries, "sql_bytes": sql_bytes},
                "status": output.status.code().expect("parser subprocess exited normally"),
                "stdout": crate::digest::hex(stdout),
                "stderr": crate::digest::hex(&output.stderr)})
        }

        fn record_case(
            output: &mut std::fs::File,
            root: &clap::Command,
            id: &str,
            argv: Vec<OsString>,
        ) {
            let args = std::iter::once(OsString::from("cafleet")).chain(argv.iter().cloned());
            let result = match CliArgs::try_parse_from(args.clone()) {
                Ok(cli) => {
                    let matches = root.clone().try_get_matches_from(args).unwrap();
                    let (path, arguments) = parsed_arguments(root, &matches);
                    json!({"tag": "parsed", "path": path, "database": cli.database_url,
                        "arguments": arguments})
                }
                Err(error) => early_exit(root, &argv, error),
            };
            let argv: Vec<_> = argv
                .iter()
                .map(|arg| crate::digest::hex(arg.as_bytes()))
                .collect();
            writeln!(
                output,
                "{}",
                json!({"id": id, "argv": argv, "result": result})
            )
            .unwrap();
        }

        #[test]
        #[ignore = "writes Clap inventory and parser observations for Lean"]
        fn parser_conformance_driver() {
            let destination =
                std::env::var_os("CAFLEET_CLI_PARSER_EVIDENCE").expect("CLI parser evidence path");
            let mut root = CliArgs::command();
            root.build();
            let mut paths = Vec::new();
            inventory(&root, Vec::new(), &mut paths);
            let mut output = std::fs::File::create(destination).unwrap();
            writeln!(
                output,
                "{}",
                json!({"inventory": paths, "version": VERSION})
            )
            .unwrap();
            for node in paths {
                let path: Vec<String> = serde_json::from_value(node["path"].clone()).unwrap();
                for (kind, token) in [("help", "--help"), ("unknown", "--cafleet-unknown-option")] {
                    let id = format!("{kind}:{}", path.join("/"));
                    let mut argv: Vec<_> = path.iter().map(OsString::from).collect();
                    argv.push(token.into());
                    record_case(&mut output, &root, &id, argv);
                }
            }
            let token = "1".repeat(64);
            for (id, args) in [
                (
                    "parse:launch",
                    vec!["launch", "--", "cafleet-test", "", "--literal"],
                ),
                (
                    "parse:__member-run",
                    vec!["__member-run", "--descriptor", "/tmp/fixture"],
                ),
                (
                    "parse:setup",
                    vec!["setup", "--coding-agent", "codex", "claude"],
                ),
                ("parse:doctor", vec!["doctor", "--json"]),
                (
                    "parse:fleet/create",
                    vec![
                        "fleet",
                        "create",
                        "--coding-agent",
                        "codex",
                        "--name",
                        "fleet",
                    ],
                ),
                (
                    "parse:fleet/list",
                    vec![
                        "--database-url=root",
                        "fleet",
                        "--database-url=group",
                        "list",
                        "--database-url=leaf",
                    ],
                ),
                ("parse:fleet/show", vec!["fleet", "show", "+7"]),
                ("parse:fleet/delete", vec!["fleet", "delete", "7"]),
                (
                    "parse:member/create",
                    vec![
                        "member",
                        "create",
                        "--fleet-id",
                        "1",
                        "--name",
                        "worker",
                        "--description",
                        "",
                        "--file",
                        "-",
                    ],
                ),
                ("parse:member/delete", vec!["member", "delete", "2"]),
                ("parse:member/show", vec!["member", "show", "2"]),
                ("parse:member/list", vec!["member", "list", "1"]),
                (
                    "parse:member/prompt",
                    vec!["member", "prompt", "2", "--from-member-id=1", "prompt"],
                ),
                (
                    "parse:member/exec",
                    vec!["member", "exec", "2", "--from-member-id=1", "ls"],
                ),
                (
                    "parse:member/press",
                    vec![
                        "member",
                        "press",
                        "2",
                        "--from-member-id=1",
                        "Escape",
                        "Enter",
                    ],
                ),
                (
                    "parse:member/capture",
                    vec!["member", "capture", "2", "--ansi"],
                ),
                (
                    "parse:message/send",
                    vec![
                        "message",
                        "send",
                        "--from-member-id=1",
                        "--to-member-id=2",
                        "body",
                    ],
                ),
                ("parse:message/show", vec!["message", "show", "7", "--json"]),
                ("parse:event/show", vec!["event", "show", "2"]),
                ("parse:input/show", vec!["input", "show", "2"]),
                (
                    "parse:input/reconcile",
                    vec![
                        "input",
                        "reconcile",
                        "2",
                        "--from-member-id=1",
                        "--disposition=submitted",
                        "--evidence-ref=review",
                    ],
                ),
                (
                    "parse:permission/inspect",
                    vec![
                        "permission",
                        "inspect",
                        "2",
                        "--event-id=1",
                        "--from-member-id=1",
                    ],
                ),
                (
                    "parse:permission/respond",
                    vec![
                        "permission",
                        "respond",
                        "2",
                        "--event-id=1",
                        "--from-member-id=1",
                        "--expected-run-id=1",
                        "--expected-owner-epoch=1",
                        "--request-token",
                        &token,
                        "--decision=allow",
                    ],
                ),
                (
                    "edge:attached-repeat",
                    vec!["setup", "--coding-agent=codex", "claude", "--help"],
                ),
                (
                    "edge:detached-repeat",
                    vec!["setup", "--coding-agent", "codex", "claude", "--help"],
                ),
                (
                    "edge:conflict",
                    vec![
                        "message",
                        "send",
                        "--from-member-id=1",
                        "--to-member-id=2",
                        "body",
                        "--file=-",
                    ],
                ),
                ("edge:required", vec!["message", "show"]),
                ("edge:version-first", vec!["-Vh"]),
                ("edge:help-first", vec!["-hV"]),
                ("edge:help-repeat", vec!["-hh"]),
                ("edge:group-help", vec!["member", "-hV"]),
                ("edge:help-command", vec!["help", "help"]),
                ("edge:help-value", vec!["--help=1"]),
                ("edge:root-empty", vec![]),
                ("edge:group-empty", vec!["member"]),
            ] {
                record_case(
                    &mut output,
                    &root,
                    id,
                    args.into_iter().map(OsString::from).collect(),
                );
            }
            let invalid = OsString::from_vec(vec![0x80]);
            for (id, args) in [
                ("edge:invalid-only", vec![invalid.clone()]),
                (
                    "edge:invalid-value",
                    vec!["message".into(), "show".into(), invalid.clone()],
                ),
                (
                    "edge:invalid-before-version",
                    vec![invalid.clone(), "--version".into()],
                ),
                (
                    "edge:invalid-after-version",
                    vec!["--version".into(), invalid.clone()],
                ),
                (
                    "edge:descriptor-bytes",
                    vec!["__member-run".into(), "--descriptor".into(), invalid],
                ),
            ] {
                record_case(&mut output, &root, id, args);
            }
        }
    }

    #[test]
    #[ignore = "writes dispatch observations for the Lean CLI replay"]
    fn cli_dispatch_driver() {
        use crate::db::test_support::{initialized_file_conn, table_snapshot};
        use crate::digest::{hex, sha256_hex};
        use serde_json::json;

        let destination =
            std::env::var_os("CAFLEET_DISPATCH_EVIDENCE").expect("dispatch evidence path");
        let mut evidence = std::fs::File::create(destination).unwrap();
        let token = "a".repeat(64);
        let respond = format!(
            "permission respond 9 --event-id 9 --from-member-id 3 --expected-run-id 8 \
             --expected-owner-epoch 1 --request-token {token} --decision allow"
        );
        for (id, line) in [
            ("launch", "launch -- child"),
            ("__member-run", "__member-run --descriptor relative"),
            ("setup", "setup --coding-agent codex"),
            ("doctor", "doctor --json"),
            (
                "fleet/create",
                "fleet create --name proof --coding-agent codex",
            ),
            ("fleet/list", "fleet list --json"),
            ("fleet/show", "fleet show 1 --json"),
            ("fleet/delete", "fleet delete 1 --json"),
            (
                "member/create",
                "member create --fleet-id 1 --name proof --description proof --coding-agent codex --permission-mode fixture-invalid body",
            ),
            ("member/delete", "member delete 1"),
            ("member/show", "member show 1 --json"),
            ("member/list", "member list 1 --json"),
            ("member/prompt", "member prompt 1 --from-member-id 1 proof"),
            ("member/exec", "member exec 1 --from-member-id 1 proof"),
            ("member/press", "member press 2 --from-member-id 2 Enter"),
            ("member/capture", "member capture 1 --lines 1"),
            (
                "message/send",
                "message send --from-member-id 1 --to-member-id 2 proof",
            ),
            ("event/show", "event show 9"),
            ("input/show", "input show 9"),
            (
                "input/reconcile",
                "input reconcile 9 --from-member-id 3 --disposition submitted --evidence-ref proof",
            ),
            (
                "permission/inspect",
                "permission inspect 9 --event-id 9 --from-member-id 3",
            ),
            ("permission/respond", &respond),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            if id == "setup" {
                assert_eq!(conn.execute(
                    "UPDATE cafleet_database SET cafleet_version='fixture-legacy' WHERE singleton_id=1",
                    [],
                ).unwrap(), 1);
            }
            if id == "member/press" {
                conn.execute(
                    "INSERT INTO sqlite_sequence(name, seq) VALUES ('members', 1)",
                    [],
                )
                .unwrap();
            }
            if matches!(
                id,
                "fleet/show"
                    | "fleet/delete"
                    | "member/create"
                    | "member/delete"
                    | "member/show"
                    | "member/list"
                    | "member/prompt"
                    | "member/exec"
                    | "member/press"
                    | "member/capture"
            ) {
                assert_eq!(
                    crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "proof"),
                    (1, if id == "member/press" { 2 } else { 1 })
                );
                conn.execute_batch(
                    "UPDATE fleets SET created_at='2026-02-03T01:02:00+00:00';
                     UPDATE members SET registered_at='2026-02-03T01:02:00+00:00';
                     UPDATE member_placements SET created_at='2026-02-03T01:02:00+00:00';",
                )
                .unwrap();
            }
            if id == "fleet/delete" {
                conn.execute_batch(
                    "UPDATE fleets SET deleted_at='2026-02-03T01:02:00+00:00';
                     UPDATE members SET status='deregistered';
                     DELETE FROM member_placements;",
                )
                .unwrap();
            }
            let path = std::path::Path::new(conn.path().unwrap()).to_owned();
            let baseline = table_snapshot(&conn, |_| true);
            let before = sha256_hex(format!("{baseline:?}").as_bytes());
            drop(conn);
            let settings = Settings::for_database(&path);
            let trace = dir.path().join("dispatch-sql");
            let args = words(line);
            let argv: Vec<_> = ["--database-url", settings.database_url.as_str()]
                .into_iter()
                .chain(args.iter().copied())
                .collect();
            assert!(
                parse_cli(&argv).is_ok(),
                "{id}: dispatch requires an accepted invocation"
            );
            std::fs::write(&trace, "").unwrap();
            let ancestry = dir.path().join("create-ancestry.json");
            let mut environment = vec![("CAFLEET_TEST_DB_TRACE", trace.to_str().unwrap())];
            if id == "doctor" {
                environment.push(("HOME", "/cafleet-conformance-home"));
            }
            if id == "fleet/create" {
                environment.push(("CAFLEET_TEST_CREATE_ANCESTRY", ancestry.to_str().unwrap()));
            }
            let executables: &[(&str, &str)] = match id {
                "member/capture" => &[(
                    "tmux",
                    r#"printf '%s\n' tmux "$@" >> "$CAFLEET_TEST_PANE_LOG"
printf 'first\nlast\n'"#,
                )],
                "member/press" => &[(
                    "tmux",
                    r#"printf '%s\n' tmux "$@" >> "$CAFLEET_TEST_PANE_LOG"
exit 1"#,
                )],
                _ => &[],
            };
            let (output, pane_log) = isolated_cli_with(&settings, &args, executables, &environment);
            if id != "member/capture" {
                assert!(pane_log.is_empty(), "{id}: {pane_log}");
            }
            let database = read_cli_database_trace(&trace);
            let reopened = rusqlite::Connection::open(&path).unwrap();
            let after = table_snapshot(&reopened, |_| true);
            assert_eq!(after, baseline, "{id}: durable rows");
            let mut record = json!({
                "id": id,
                "argv": argv.iter().map(|arg| hex(arg.as_bytes())).collect::<Vec<_>>(),
                "status": output.status.code().expect("CLI child terminated normally"),
                "stdout": hex(&output.stdout),
                "stderr": hex(&output.stderr),
                "database": database,
                "rows_before": before,
                "rows_after": sha256_hex(format!("{after:?}").as_bytes()),
                "version": VERSION,
            });
            if id == "fleet/create" {
                let raw = std::fs::read(ancestry).expect("fleet create recorded its process walk");
                record["ancestry"] = serde_json::from_slice(&raw).unwrap();
            }
            if id == "member/capture" {
                record["mux_argv"] = json!(pane_log.lines().collect::<Vec<_>>());
            }
            writeln!(evidence, "{record}").unwrap();
        }
    }

    #[test]
    fn ordinary_dispatch_preserves_prior_version_wal_with_older_reader() {
        let fixture = crate::db::test_support::PriorVersionWal::new();
        let settings = Settings::for_database(&fixture.path);
        let expected = crate::db::incompatible_format(fixture.path.to_str().unwrap());
        for line in [
            "fleet list",
            "member show 1 --json",
            "member press 1 --from-member-id 1 Enter",
            "permission inspect 1 --event-id 1 --from-member-id 1",
        ] {
            let error = dispatch(&settings, parse_cli(&words(line)).unwrap()).unwrap_err();
            assert_eq!(error.exit_code(), 1, "{line}");
            let reason = expected.message();
            assert!(
                error.message().lines().any(|s| s == reason),
                "{line}: {error}"
            );
            fixture.assert_unchanged();
        }
    }

    #[test]
    fn member_and_message_require_exactly_one_body_source() {
        for line in [
            "member create --fleet-id 1 --name a --description b",
            "message send --from-member-id 1 --to-member-id 2",
            "member exec 2 --from-member-id 1",
        ] {
            let mut args = words(line);
            let missing = usage_error(&args);
            assert_eq!(missing.exit_code(), 2, "{line}");
            assert_eq!(missing.kind(), ErrorKind::MissingRequiredArgument, "{line}");
            args.extend(["text", "--file", "-"]);
            let conflict = usage_error(&args);
            assert_eq!(conflict.exit_code(), 2, "{line}");
            assert_eq!(conflict.kind(), ErrorKind::ArgumentConflict, "{line}");
        }
    }

    #[test]
    fn parse_errors_name_the_offending_arguments_on_the_first_stderr_line() {
        use crate::coding_agent::CodingAgent;

        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::for_database(&dir.path().join("absent.db"));
        let mut fixed_value_details = vec!["--coding-agent", "bogus"];
        fixed_value_details.extend(CodingAgent::all().iter().map(|agent| agent.name()));
        let cases = [
            ("member show", &["<MEMBER_ID>"][..]),
            (
                "message send --to-member-id 2 hello",
                &["--from-member-id", "<FROM_MEMBER_ID>"],
            ),
            (
                "message send --from-member-id 1 --to-member-id 2",
                &["TEXT", "--file"],
            ),
            (
                "message send --from-member-id 1 --to-member-id 2 hi --file -",
                &["TEXT", "--file"],
            ),
            ("setup --coding-agent bogus", &fixed_value_details),
        ];
        let mut failures = Vec::new();
        for (line, details) in cases {
            let (output, _) = isolated_cli_with(&settings, &words(line), &[], &[]);
            assert_eq!(output.status.code(), Some(2), "{line}: {output:?}");
            assert!(output.stdout.is_empty(), "{line}: {output:?}");
            let stderr = std::str::from_utf8(&output.stderr).unwrap();
            let first_line = stderr.lines().next().expect("a parse error writes stderr");
            if !first_line.starts_with("error: ")
                || !details.iter().all(|detail| first_line.contains(detail))
            {
                failures.push(format!(
                    "{line}: expected {details:?} on line one\n{stderr}"
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn database_url_uses_the_deepest_level_and_rejects_same_level_repeats() {
        for (line, expected) in [
            ("cafleet --database-url root fleet list", "root"),
            (
                "cafleet --database-url root fleet --database-url group list",
                "group",
            ),
            (
                "cafleet --database-url root fleet --database-url group list --database-url leaf",
                "leaf",
            ),
        ] {
            let parsed = CliArgs::try_parse_from(words(line)).unwrap();
            assert_eq!(parsed.database_url.as_deref(), Some(expected), "{line}");
        }
        for line in [
            "--database-url a --database-url b fleet list --database-url leaf",
            "--database-url root fleet --database-url a --database-url b list",
            "--database-url root fleet list --database-url a --database-url b",
        ] {
            let error = usage_error(&words(line));
            assert_eq!(error.exit_code(), 2, "{line}");
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{line}");
            assert!(
                error.to_string().contains("--database-url"),
                "{line}: {error}"
            );
        }
    }

    #[test]
    fn launch_preserves_literals_after_the_separator() {
        let args = [
            "cafleet",
            "launch",
            "--database-url",
            "sqlite:////tmp/test db",
            "--",
            "./a wrapper",
            "",
            "--",
            "--database-url",
            "native value",
            "$x; * | & \"quoted\"",
            "日本語",
        ];
        let argv = args.map(String::from);
        let (url, native) = parse_launch(&argv[1..]);
        assert_eq!(url.as_deref(), Some(args[3]));
        assert_eq!(native, args[5..]);
        assert!(is_launch_argv(&argv).unwrap());
    }

    #[test]
    fn create_help_lists_the_registered_modes_and_defaults() {
        use crate::coding_agent::CodingAgent;
        let help = usage_error(&["member", "create", "--help"]).to_string();
        let text = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for agent in CodingAgent::all() {
            let default = agent.resolve_policy(None).unwrap().resolved_mode();
            let modes = agent.policy_choices().join(", ");
            let entry = format!("{}: {modes} (default {default})", agent.name());
            assert!(text.contains(&entry), "{entry} in {text}");
        }
    }

    #[test]
    fn member_runner_dispatch_rejects_an_unallocated_descriptor_before_runtime_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::test_support::initialized_file_conn(&dir);
        let path = std::path::PathBuf::from(conn.path().unwrap());
        let descriptor = dir.path().join("unallocated.json");
        std::fs::write(&descriptor, b"{\"schema_version\":1}").unwrap();
        let settings = Settings::for_database(&path);
        drop(conn);
        let before = std::fs::read(&path).unwrap();
        let args = ["__member-run", "--descriptor", descriptor.to_str().unwrap()];
        assert!(dispatch(&settings, parse_cli(&args).unwrap()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn native_command_files_strip_only_one_terminal_line_ending() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("command.txt");
        let name = path.to_str().unwrap();
        for (source, expected) in [
            ("printf '界🙂'", "printf '界🙂'"),
            ("echo literal\n", "echo literal"),
            ("echo literal\r\n", "echo literal"),
            ("  echo literal  \n", "  echo literal  "),
        ] {
            std::fs::write(&path, source).unwrap();
            assert_eq!(resolve_command_body(None, Some(name)).unwrap(), expected);
        }
        for source in ["", "echo x\n\n", "echo x\r"] {
            std::fs::write(&path, source).unwrap();
            assert!(
                resolve_command_body(None, Some(name)).is_err(),
                "{source:?}"
            );
        }
        assert!(resolve_command_body(Some("echo literal\n"), None).is_err());
    }

    #[test]
    fn invalid_press_tail_is_usage_before_storage_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.db");
        let args = words("member press 1 --from-member-id 2 Enter Ctrl+1");
        let err = dispatch(&Settings::for_database(&path), parse_cli(&args).unwrap()).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert_eq!(err.message(), "invalid press key at position 2: \"Ctrl+1\"");
        assert!(!path.exists());
    }

    #[test]
    fn guarded_commands_require_the_live_root_before_reading_bodies_or_acting() {
        use crate::broker::runtime::InputKind;
        use crate::broker::runtime::test_support::{Fixture, durable_state};

        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let id = fixture.stopped(&owner, "prompt:guard", InputKind::Prompt);
        let interaction = fixture.open(&owner).interaction_id.unwrap().to_string();
        let (_, other) =
            crate::broker::fleets::test_support::create_fleet_fixture(&mut fixture.conn, "other");
        let settings = Settings::for_database(std::path::Path::new(fixture.conn.path().unwrap()));
        let member = fixture.member.to_string();
        let reconcile = format!("input reconcile {id} --disposition submitted --evidence-ref seen");
        let token = "0".repeat(64);
        let cases = [
            format!("member prompt {member} bad\nprompt"),
            format!("member exec {member} --file absent.txt"),
            format!("member press {member} Enter"),
            format!(
                "permission respond {interaction} --event-id 1 --expected-run-id 1 --expected-owner-epoch 2 --request-token {token} --decision allow"
            ),
            reconcile.clone(),
        ];
        let tmux = r#"echo "$*" >> "$CAFLEET_TEST_PANE_LOG""#;
        let before = durable_state(&fixture.conn);
        let fleet = fixture.fleet;
        for line in cases {
            let args = words(&line);
            let name = args[..2].join(" ");
            let with_caller = |id| [&args[..], &["--from-member-id", id]].concat();
            assert_eq!(usage_error(&args).exit_code(), 2, "{name}");
            assert_eq!(usage_error(&with_caller("0")).exit_code(), 2, "{name}");
            let (out, log) =
                isolated_cli_with(&settings, &with_caller(&member), &[("tmux", tmux)], &[]);
            assert_eq!(out.status.code(), Some(1), "{name}: {out:?}");
            assert_eq!(
                String::from_utf8(out.stderr).unwrap(),
                format!(
                    "Error: 'cafleet {name}' is a Director-only command and member {member} is not the root Director of fleet {fleet}; send the request to your Director.\n"
                ),
                "{name}"
            );
            assert!(out.stdout.is_empty() && log.is_empty(), "{name}: {log}");
            assert_eq!(durable_state(&fixture.conn), before, "{name}");
        }
        let check = |id: i64| {
            let line = format!("{reconcile} --from-member-id {id}");
            let guard = director_only(&parse_cli(&words(&line)).unwrap()).unwrap();
            require_director(&fixture.conn, Some(&guard))
        };
        check(fixture.director).unwrap();
        assert!(check(other).is_err());
        fixture
            .conn
            .execute(
                "UPDATE fleets SET deleted_at='2026-11-07T00:00:00+00:00' WHERE fleet_id=?1",
                [fleet],
            )
            .unwrap();
        assert!(check(fixture.director).is_err());
    }

    #[test]
    fn message_checks_storage_then_body_then_sender() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.db");
        let settings = Settings::for_database(&path);
        let send = words("message send --from-member-id 999 --to-member-id 998");
        let failure = |body: &[&str]| {
            let args = [&send[..], body].concat();
            dispatch(&settings, parse_cli(&args).unwrap()).unwrap_err()
        };
        let blank = [" \u{2028}"];
        let missing = failure(&blank);
        assert_eq!(missing.exit_code(), 1);
        assert_eq!(
            missing.message(),
            "no cafleet database; run 'cafleet setup'"
        );
        assert!(!path.exists());
        let mut conn = crate::db::connect(&settings.database_url).unwrap();
        crate::db::initialize(&mut conn, &settings.database_url).unwrap();
        let invalid = failure(&blank);
        assert_eq!(invalid.exit_code(), 2);
        assert_eq!(invalid.message(), "text may not be empty.");
        let file = dir.path().join("body");
        std::fs::write(&file, [0xff]).unwrap();
        let err = failure(&["--file", file.to_str().unwrap()]);
        assert_eq!(err.exit_code(), 1);
        assert_eq!(
            err.message(),
            format!("--file {}: file is not valid UTF-8.", file.display())
        );
    }
}
