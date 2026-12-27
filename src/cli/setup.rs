use crate::assets::agent_paths;
use crate::assets::install_agent;
use crate::broker::fleets::visit_live_director_placements;
use crate::broker::runtime::RunRecord;
use crate::cli::database_option;
use crate::cli::delivery::{Delivery, Source};
use crate::cli::member::ObservationProbe;
use crate::cli::member::probe_observation;
use crate::coding_agent::CodingAgent;
use crate::coding_agent::SpawnProbe;
use crate::config::EnvLookup;
use crate::config::Settings;
use crate::db;
use crate::db::SchemaState;
use crate::error::CafleetError;
use crate::multiplexer::MultiplexerContext;
use crate::multiplexer::caller;
use crate::multiplexer::caller::Ancestry;
use crate::multiplexer::caller::CallerMux;
use crate::multiplexer::caller::Verification;
use crate::runtime::ProcessTable;
use crate::runtime::SystemProcessTable;
use crate::runtime::director_status::{
    self, DirectorDelivery, DirectorDeliveryState, StatusIdentity,
};
use crate::runtime::preview::MessageDelivery;
use crate::runtime::system::SystemProbe;
use crate::runtime::system::SystemRunner;
use clap::Args;
use jiff::Timestamp;
use serde::Serialize;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use std::time::Instant;

#[derive(Args)]
pub(crate) struct SetupArgs {
    /// Install selected backends' assets (repeatable; default: every backend).
    #[arg(long = "coding-agent", value_name = "AGENT", num_args = 1.., value_enum)]
    coding_agent: Vec<CodingAgent>,
}

pub(crate) fn run(settings: &Settings, args: SetupArgs) -> Result<(), CafleetError> {
    let home = crate::config::home_dir()?;
    prepare_database(settings)?;
    install_selected(&args.coding_agent, &crate::config::process_env, &home)
}

fn prepare_database(settings: &Settings) -> Result<(), CafleetError> {
    prepare_database_with(settings, |live| {
        db::classify_selected_schema(live, &settings.database_url).require_current()
    })
}

fn prepare_database_with(
    settings: &Settings,
    validate_live: impl FnOnce(&rusqlite::Connection) -> Result<(), CafleetError>,
) -> Result<(), CafleetError> {
    let path = crate::db::database_path(&settings.database_url)?;
    let db_file = Path::new(path);
    if let Some(parent) = db_file.parent().filter(|path| !path.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|error| {
            CafleetError::App(format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    let preflight =
        db::classify_existing_schema(&settings.database_url, crate::time::Deadline::new());
    match preflight {
        SchemaState::Missing | SchemaState::Current => {}
        _ => preflight.require_current()?,
    }
    let mut conn = crate::db::connect(&settings.database_url)?;
    let outcome = match db::classify_selected_schema(&conn, &settings.database_url) {
        SchemaState::Missing => db::initialize(&mut conn, &settings.database_url)?,
        SchemaState::Current => db::Initialization::AlreadyCurrent,
        schema => return schema.require_current(),
    };
    validate_live(&conn)?;
    let prefix = match outcome {
        db::Initialization::Applied => "Initialized database at",
        db::Initialization::AlreadyCurrent => "Database already initialized at",
    };
    crate::cli::write_output(&format!("{prefix} {}.", db_file.display()))
}

fn install_selected(
    selected: &[CodingAgent],
    env: EnvLookup<'_>,
    home: &Path,
) -> Result<(), CafleetError> {
    for agent in CodingAgent::all() {
        if selected.is_empty() || selected.contains(agent) {
            let paths = agent_paths(env, home, *agent)?;
            install_agent(*agent, &paths, &mut std::io::stdout())?;
        }
    }
    Ok(())
}

#[derive(Args)]
pub(crate) struct DoctorArgs {
    /// Output in JSON format.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckStatus {
    Ok,
    Info,
    Warn,
    Error,
}

impl CheckStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    fn terminal_label(self) -> (&'static str, u8) {
        match self {
            Self::Ok => ("OK", 32),
            Self::Info => ("INFO", 36),
            Self::Warn => ("WARN", 33),
            Self::Error => ("ERROR", 31),
        }
    }
}

#[derive(Debug, Serialize)]
struct Check {
    name: String,
    #[serde(serialize_with = "status_text")]
    status: CheckStatus,
    detail: String,
}

fn status_text<S: serde::Serializer>(status: &CheckStatus, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(status.as_str())
}

impl Check {
    fn new(name: impl Into<String>, status: CheckStatus, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status,
            detail: detail.into(),
        }
    }

    /// A row that rerunning setup for its backend (the row's name prefix) fixes.
    fn fixable(name: impl Into<String>, status: CheckStatus, detail: impl Into<String>) -> Self {
        let name = name.into();
        let backend = name
            .split('.')
            .next()
            .expect("split yields a first segment")
            .to_owned();
        let detail = format!(
            "{}; run 'cafleet setup --coding-agent {backend}'",
            detail.into()
        );
        Self::new(name, status, detail)
    }
}

enum CallerReading {
    /// Row 1 refused before any multiplexer command.
    SharedServer {
        label: String,
        pid: i64,
        message: String,
    },
    Unavailable(CafleetError),
    Resolved {
        name: &'static str,
        server: String,
        pane: Result<PaneReading, CafleetError>,
    },
}

enum PaneReading {
    Verified {
        variable: &'static str,
        context: MultiplexerContext,
    },
    /// The `unverified_message` or `unset_message` body.
    Unverified { detail: String },
}

/// Everything doctor reads from outside the process.
struct DoctorInputs<'a> {
    caller: &'a dyn Fn() -> CallerReading,
    settings: &'a Settings,
    probe: &'a dyn SpawnProbe,
}

struct Report {
    environment: Vec<Check>,
    sessions: Vec<Check>,
    backends: Vec<BackendReport>,
}

struct BackendReport {
    agent: CodingAgent,
    checks: Vec<Check>,
}

impl Report {
    fn checks(&self) -> impl Iterator<Item = &Check> {
        self.environment
            .iter()
            .chain(&self.sessions)
            .chain(self.backends.iter().flat_map(|backend| &backend.checks))
    }

    fn has_errors(&self) -> bool {
        self.checks()
            .any(|check| check.status == CheckStatus::Error)
    }
}

enum Presentation {
    Flat,
    Terminal { color: bool },
    Json,
}

pub(crate) fn doctor(settings: &Settings, args: DoctorArgs) -> Result<(), CafleetError> {
    doctor_with(settings, args, &SystemProcessTable)
}

fn doctor_with(
    settings: &Settings,
    args: DoctorArgs,
    table: &dyn ProcessTable,
) -> Result<(), CafleetError> {
    let report = gather(&DoctorInputs {
        caller: &|| detect_caller(table),
        settings,
        probe: &SystemProbe,
    });
    let presentation = if args.json {
        Presentation::Json
    } else if cafleet_terminal::attached::is_terminal(&std::io::stdout()) {
        Presentation::Terminal {
            color: terminal_color(),
        }
    } else {
        Presentation::Flat
    };
    crate::cli::write_output(&render(&report, presentation))?;
    if report.has_errors() {
        Err(CafleetError::App("doctor found errors".into()))
    } else {
        Ok(())
    }
}

fn terminal_color() -> bool {
    std::env::var("TERM").is_ok_and(|term| !term.is_empty() && term != "dumb")
        && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
}

/// The `fleet create` verification without `--pane`, as doctor reports it.
fn detect_caller(table: &dyn ProcessTable) -> CallerReading {
    let env = match crate::multiplexer::caller_env() {
        Ok(env) => env,
        Err(cause) => return CallerReading::Unavailable(cause),
    };
    let ancestry = caller::walk(table);
    if let Some(shared) = caller::shared_server(&ancestry) {
        return CallerReading::SharedServer {
            message: caller::shared_server_message(&shared),
            label: shared.label,
            pid: shared.pid,
        };
    }
    let mux = match caller::resolve_env_mux(&env, Rc::new(SystemRunner)) {
        Ok(mux) => mux,
        Err(cause) => return CallerReading::Unavailable(cause),
    };
    CallerReading::Resolved {
        name: mux.backend.name(),
        server: mux.server.clone(),
        pane: read_caller_pane(&mux, &env, table, &ancestry),
    }
}

fn read_caller_pane(
    mux: &CallerMux,
    env: &HashMap<String, String>,
    table: &dyn ProcessTable,
    ancestry: &Ancestry,
) -> Result<PaneReading, CafleetError> {
    let Some(pane) = caller::env_pane(mux.backend, env) else {
        return Ok(PaneReading::Unverified {
            detail: caller::unset_message(mux.backend),
        });
    };
    match caller::verify_pane(mux.mux.as_ref(), table, ancestry, &pane.pane)? {
        Verification::Verified => {
            let context = mux.mux.pane_context(&pane.pane)?.ok_or_else(|| {
                CafleetError::App(format!(
                    "pane {} was not found on the {} server {}",
                    pane.pane,
                    mux.backend.name(),
                    mux.server
                ))
            })?;
            Ok(PaneReading::Verified {
                variable: pane.variable,
                context,
            })
        }
        Verification::Refused(refusal) => Ok(PaneReading::Unverified {
            detail: caller::unverified_message(&pane, &refusal, mux),
        }),
    }
}

/// Runs every check, the member probes overlapping the backend checks; rows keep their order.
fn gather(inputs: &DoctorInputs<'_>) -> Report {
    let backends = resolve_backends(inputs.probe);
    std::thread::scope(|scope| {
        let mut environment = multiplexer_rows((inputs.caller)());
        let (database_check, runs, directors) = database(inputs.settings);
        environment.push(database_check);
        let probes: Vec<_> = runs
            .into_iter()
            .map(|run| {
                scope.spawn(move || {
                    let probe = probe_observation(&run, &crate::time::SystemClock);
                    (run, probe)
                })
            })
            .collect();
        let backends = agent_checks(&backends);
        let mut sessions = Vec::new();
        let now = Timestamp::now();
        let database_url = inputs
            .settings
            .database_url_explicit
            .then_some(inputs.settings.database_url.as_str());
        for probe in probes {
            let (run, probe) = probe.join().expect("a member probe thread completes");
            sessions.push(member_runtime_check(
                run.member_id,
                &run,
                &probe,
                now,
                database_url,
            ));
            sessions.push(member_geometry_check(run.member_id, &run, &probe));
            if let Some(message) = probe.message_delivery() {
                let delivery = Delivery::new(
                    message,
                    Source::Live,
                    inputs.settings,
                    &run.database_identity_json,
                );
                sessions.push(Check::new(
                    format!("member.{}.delivery", run.member_id),
                    CheckStatus::Warn,
                    delivery.detail("reason"),
                ));
            }
        }
        for director in directors {
            sessions.extend(director.checks(Timestamp::now, inputs.settings));
        }
        Report {
            environment,
            sessions,
            backends,
        }
    })
}

fn render(report: &Report, presentation: Presentation) -> String {
    match presentation {
        Presentation::Json => serde_json::to_string(&report.checks().collect::<Vec<_>>())
            .expect("doctor checks serialize"),
        Presentation::Terminal { color } => render_terminal(report, color),
        Presentation::Flat => report
            .checks()
            .map(|check| {
                format!(
                    "{} {}: {}",
                    check.status.as_str(),
                    check.name,
                    escape(&check.detail)
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn render_terminal(report: &Report, color: bool) -> String {
    let mut output = String::from("Environment");
    append_terminal_checks(&mut output, &report.environment, "  ", color);
    if !report.sessions.is_empty() {
        output.push_str("\n\nSessions");
        append_terminal_checks(&mut output, &report.sessions, "  ", color);
    }
    output.push_str("\n\nBackends");
    let mut separator = "\n";
    for backend in &report.backends {
        write!(output, "{separator}  {}", backend.agent.name()).expect("write to String");
        append_terminal_checks(&mut output, &backend.checks, "    ", color);
        separator = "\n\n";
    }
    output
}

fn append_terminal_checks(output: &mut String, checks: &[Check], indent: &str, color: bool) {
    for check in checks {
        let (label, sgr) = check.status.terminal_label();
        let padding = 5 - label.len();
        write!(output, "\n{indent}").expect("write to String");
        if color {
            write!(output, "\x1b[{sgr}m{label}\x1b[0m").expect("write to String");
        } else {
            output.push_str(label);
        }
        write!(
            output,
            "{:padding$}  {}: {}",
            "",
            check.name,
            escape(&check.detail)
        )
        .expect("write to String");
    }
}

/// The `multiplexer` and `multiplexer.caller_pane` checks.
fn multiplexer_rows(reading: CallerReading) -> Vec<Check> {
    let ((mux_status, mux_detail), (pane_status, pane_detail)) = match reading {
        CallerReading::SharedServer {
            label,
            pid,
            message: detail,
        } => (
            (
                CheckStatus::Info,
                format!(
                    "not checked: a shared {label} server (pid {pid}) supplies the caller environment"
                ),
            ),
            (CheckStatus::Warn, detail),
        ),
        CallerReading::Unavailable(cause) => (
            (CheckStatus::Error, cause.to_string()),
            (
                CheckStatus::Info,
                "unavailable: the multiplexer is unavailable".to_owned(),
            ),
        ),
        CallerReading::Resolved { name, server, pane } => {
            let mux = (CheckStatus::Ok, format!("{name} server={server}"));
            match pane {
                Ok(PaneReading::Verified { variable, context }) => (
                    mux,
                    (
                        CheckStatus::Ok,
                        format!(
                            "{variable}={} session={} window={}",
                            context.pane_id, context.session, context.window_id
                        ),
                    ),
                ),
                Ok(PaneReading::Unverified { detail }) => (mux, (CheckStatus::Warn, detail)),
                Err(cause) => (mux, (CheckStatus::Error, cause.to_string())),
            }
        }
    };
    vec![
        Check::new("multiplexer", mux_status, mux_detail),
        Check::new("multiplexer.caller_pane", pane_status, pane_detail),
    ]
}

fn database_row(settings: &Settings, schema: &SchemaState) -> Check {
    let (status, detail) = match schema {
        SchemaState::Current => {
            let path = crate::db::database_path(&settings.database_url)
                .expect("a current schema was opened through a valid database URL");
            (
                CheckStatus::Ok,
                format!("cafleet {} at {path}", crate::cli::VERSION),
            )
        }
        schema => (
            CheckStatus::Error,
            schema
                .require_current()
                .expect_err("a schema that is not current is unavailable")
                .to_string(),
        ),
    };
    Check::new("database", status, detail)
}

pub(super) fn escape(detail: &str) -> String {
    detail.replace('\n', "\\n").replace('\r', "\\r")
}

struct DirectorPane {
    fleet_id: i64,
    director_member_id: i64,
    placement: crate::broker::Placement,
    session: Option<DirectorHealth>,
}

struct DirectorHealth {
    identity: StatusIdentity,
    observed_at: Option<Timestamp>,
    dimensions: Option<(crate::runtime::TerminalSize, crate::runtime::TerminalSize)>,
    sample: Option<DirectorReading>,
    last_uncertain: Option<(i64, String)>,
}

#[derive(Clone)]
struct DirectorReading {
    delivery: DirectorDelivery,
    source: Source,
    message: Option<MessageDelivery>,
}

impl DirectorHealth {
    fn from_row(
        row: &rusqlite::Row<'_>,
        database_identity: serde_json::Value,
        fleet_id: i64,
        director_id: i64,
    ) -> Result<Self, CafleetError> {
        let observed_at = row
            .get::<_, Option<String>>("observed_at")?
            .map(|stamp| {
                stamp
                    .parse::<Timestamp>()
                    .map_err(|_| CafleetError::InvalidStoredValue {
                        field: "director_sessions.observed_at".into(),
                        value: stamp,
                    })
            })
            .transpose()?;
        let dimensions = match (
            row.get::<_, Option<u16>>("rows")?,
            row.get::<_, Option<u16>>("min_rows")?,
        ) {
            (Some(rows), Some(min_rows)) => Some((
                crate::runtime::TerminalSize {
                    rows,
                    cols: row.get("columns")?,
                },
                crate::runtime::TerminalSize {
                    rows: min_rows,
                    cols: row.get("min_columns")?,
                },
            )),
            _ => None,
        };
        let state: Option<String> = row.get("delivery_state")?;
        let reason: Option<String> = row.get("reason")?;
        let sample = match (observed_at, state, reason) {
            (None, None, None) => None,
            (Some(_), Some(state), Some(reason)) => {
                let delivery_state = match state.as_str() {
                    "ready" => DirectorDeliveryState::Ready,
                    "held" => DirectorDeliveryState::Held,
                    "unavailable" => DirectorDeliveryState::Unavailable,
                    _ => {
                        return Err(CafleetError::InvalidStoredValue {
                            field: "director_sessions.delivery_state".into(),
                            value: state,
                        });
                    }
                };
                let delivery = DirectorDelivery {
                    delivery_state,
                    reason,
                    message_id: row.get("message_id")?,
                };
                delivery
                    .validate()
                    .map_err(|cause| CafleetError::InvalidStoredValue {
                        field: "director_sessions.reason".into(),
                        value: format!("{}: {cause}", delivery.reason),
                    })?;
                Some(DirectorReading::validated(delivery, Source::Sampled))
            }
            (_, state, reason) => {
                return Err(CafleetError::InvalidStoredValue {
                    field: "director_sessions.delivery_state".into(),
                    value: format!(
                        "incomplete delivery sample: {observed_at:?}, {state:?}, {reason:?}"
                    ),
                });
            }
        };
        let last_uncertain = row
            .get::<_, Option<String>>("last_uncertain_at")?
            .map(|at| row.get("last_uncertain_message_id").map(|id| (id, at)))
            .transpose()?;
        Ok(Self {
            identity: StatusIdentity {
                database_identity,
                session_id: row.get("session_id")?,
                runner_pid: row.get("runner_pid")?,
                runner_start_identity: row.get("runner_started_at")?,
                native_pid: row.get("native_pid")?,
                native_start_identity: row.get("native_started_at")?,
                fleet_id,
                director_id,
            },
            observed_at,
            dimensions,
            sample,
            last_uncertain,
        })
    }

    fn live(&self) -> Result<bool, CafleetError> {
        let runner = crate::runtime::ProcessIdentity {
            pid: self.identity.runner_pid,
            start_identity: self.identity.runner_start_identity.clone(),
        };
        let native = crate::runtime::ProcessIdentity {
            pid: self.identity.native_pid,
            start_identity: self.identity.native_start_identity.clone(),
        };
        Ok(runner.is_alive()? && native.is_alive()?)
    }

    fn fresh(&self, now: Timestamp) -> bool {
        self.observed_at.is_some_and(|at| {
            at <= now && now.duration_since(at) <= jiff::SignedDuration::from_secs(5)
        })
    }

    fn delivery(&self, wall_now: impl FnOnce() -> Timestamp) -> (Option<DirectorReading>, bool) {
        let live = director_status::probe(&self.identity, &crate::time::SystemClock);
        let fresh = self.fresh(wall_now());
        let reading = match live {
            Ok(delivery) => Some(DirectorReading::validated(delivery, Source::Live)),
            Err(_) if fresh => self.sample.clone(),
            Err(_) => None,
        };
        (reading, fresh)
    }

    fn read(
        conn: &rusqlite::Connection,
        fleet_id: i64,
        director_id: i64,
        placement: &crate::broker::Placement,
        identity: &mut Option<serde_json::Value>,
    ) -> Result<Option<Self>, CafleetError> {
        let (Some(window), Some(pane)) = (&placement.mux_window_id, &placement.mux_pane_id) else {
            return Ok(None);
        };
        crate::coding_agent::coding_agent(&placement.coding_agent).ok_or_else(|| {
            CafleetError::InvalidStoredValue {
                field: "member_placements.coding_agent".into(),
                value: placement.coding_agent.clone(),
            }
        })?;
        let mut query = conn.prepare(
            "SELECT * FROM director_sessions WHERE fleet_id=?1 AND coding_agent=?2
             AND mux_backend=?3 AND mux_server=?4 AND mux_session=?5
             AND mux_window_id=?6 AND mux_pane_id=?7",
        )?;
        let mut rows = query.query(rusqlite::params![
            fleet_id,
            placement.coding_agent,
            placement.backend,
            placement.mux_server,
            placement.mux_session,
            window,
            pane,
        ])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let raw: String = row.get("database_identity")?;
        let recorded =
            serde_json::from_str(&raw).map_err(|_| CafleetError::InvalidStoredValue {
                field: "director_sessions.database_identity".into(),
                value: raw,
            })?;
        crate::broker::runtime::validate_identity(&recorded)?;
        if identity.is_none() {
            *identity = Some(crate::broker::runtime::database_identity(conn)?);
        }
        (identity.as_ref() == Some(&recorded))
            .then(|| Self::from_row(row, recorded, fleet_id, director_id))
            .transpose()
    }
}

pub(super) fn director_message_delivery(
    conn: &rusqlite::Connection,
    member: &crate::broker::MemberRecord,
    settings: &Settings,
) -> Result<Option<Delivery>, CafleetError> {
    let Some(session) = DirectorHealth::read(
        conn,
        member.fleet_id,
        member.member_id,
        &member.placement,
        &mut None,
    )?
    else {
        return Ok(None);
    };
    if !matches!(session.live(), Ok(true)) {
        return Ok(None);
    }
    let (reading, _) = session.delivery(Timestamp::now);
    Ok(reading.and_then(|reading| {
        reading.message.map(|message| {
            Delivery::new(
                message,
                reading.source,
                settings,
                &session.identity.database_identity,
            )
        })
    }))
}

impl DirectorPane {
    fn checks(self, wall_now: impl FnOnce() -> Timestamp, settings: &Settings) -> Vec<Check> {
        let id = self.director_member_id;
        let name = format!("fleet.{}.director", self.fleet_id);
        let delivery = |status, detail: String| {
            Check::new(
                format!("{name}.delivery"),
                status,
                format!("director={id} {detail}"),
            )
        };
        let recreate = |reason| {
            vec![delivery(
                CheckStatus::Warn,
                format!(
                    "{reason}; inspect or tear down this fleet, then start a supported Director and register a new fleet"
                ),
            )]
        };
        let Some(session) = self.session else {
            return recreate("no live Director launch binding");
        };
        let unavailable = |reason: String| {
            Check::new(
                format!("{name}.geometry"),
                CheckStatus::Info,
                format!("director={id} geometry=unavailable: {reason}"),
            )
        };
        match session.live() {
            Ok(false) => return recreate("Director launch process exited"),
            Err(cause) => {
                return vec![
                    delivery(CheckStatus::Warn, format!("process unavailable: {cause}")),
                    unavailable("process unavailable".into()),
                ];
            }
            Ok(true) => {}
        }
        let (reading, fresh) = session.delivery(wall_now);
        let (status, detail) = match reading {
            Some(reading) => reading.check_detail(
                settings,
                &session.identity.database_identity,
                session.last_uncertain.as_ref().filter(|_| fresh),
            ),
            None => (
                CheckStatus::Warn,
                "missing or stale sample; check that cafleet launch is responsive and rerun doctor"
                    .into(),
            ),
        };
        let geometry = match session.dimensions.filter(|_| fresh) {
            Some((size, minimum)) => director_geometry_check(
                self.fleet_id,
                id,
                &self.placement.coding_agent,
                size,
                minimum,
            ),
            None => unavailable("no fresh size and minimum".into()),
        };
        vec![delivery(status, detail), geometry]
    }
}

impl DirectorReading {
    fn validated(delivery: DirectorDelivery, source: Source) -> Self {
        let message = delivery
            .message_delivery()
            .expect("validated Director delivery has consistent exceptional evidence");
        Self {
            delivery,
            source,
            message,
        }
    }

    fn check_detail(
        self,
        settings: &Settings,
        database_identity: &serde_json::Value,
        last_uncertain: Option<&(i64, String)>,
    ) -> (CheckStatus, String) {
        if let Some(message) = self.message {
            let detail =
                Delivery::new(message, self.source, settings, database_identity).detail("reason");
            return (CheckStatus::Warn, detail);
        }
        let state = self.delivery.delivery_state;
        let mut detail = format!("{} reason={}", state.as_str(), self.delivery.reason);
        if let Some(message) = self.delivery.message_id {
            detail.push_str(&format!(" message={message}"));
        }
        if let Some((message, at)) = last_uncertain {
            detail.push_str(&format!(" last_uncertain={message} at={at}"));
        }
        detail.push_str(&format!(" source={}", self.source.as_str()));
        let status = match state {
            DirectorDeliveryState::Ready => CheckStatus::Ok,
            DirectorDeliveryState::Held => CheckStatus::Info,
            DirectorDeliveryState::Unavailable => {
                detail.push_str("; resolve the reported reason (check database availability for storage_unavailable)");
                CheckStatus::Warn
            }
        };
        (status, detail)
    }
}

/// The `database` row, and the runs and Director panes that get rows when that row is `ok`.
fn database(settings: &Settings) -> (Check, Vec<RunRecord>, Vec<DirectorPane>) {
    let preflight =
        db::classify_existing_schema(&settings.database_url, crate::time::Deadline::new());
    if !matches!(preflight, SchemaState::Current) {
        return (database_row(settings, &preflight), Vec::new(), Vec::new());
    }
    let conn = match crate::db::open_existing(&settings.database_url, true) {
        Ok(Some(conn)) => conn,
        Ok(None) => {
            return (
                database_row(settings, &SchemaState::Missing),
                Vec::new(),
                Vec::new(),
            );
        }
        Err(cause) => {
            return (
                database_row(settings, &SchemaState::Unreachable { cause }),
                Vec::new(),
                Vec::new(),
            );
        }
    };
    let check = database_row(
        settings,
        &db::classify_selected_schema(&conn, &settings.database_url),
    );
    if check.status != CheckStatus::Ok {
        return (check, Vec::new(), Vec::new());
    }
    match (
        crate::broker::runtime::live_member_runs(&conn),
        director_panes(&conn),
    ) {
        (Ok(runs), Ok(panes)) => (check, runs, panes),
        (Err(cause), _) | (_, Err(cause)) => (
            Check::new("database", CheckStatus::Error, cause.to_string()),
            Vec::new(),
            Vec::new(),
        ),
    }
}

fn director_panes(conn: &rusqlite::Connection) -> Result<Vec<DirectorPane>, CafleetError> {
    let mut panes = Vec::new();
    let mut identity = None;
    visit_live_director_placements(conn, |fleet_id, director_member_id, placement, _| {
        if placement.mux_pane_id.is_none() {
            return Ok(());
        }
        let session = DirectorHealth::read(
            conn,
            fleet_id,
            director_member_id,
            &placement,
            &mut identity,
        )?;
        panes.push(DirectorPane {
            fleet_id,
            director_member_id,
            placement,
            session,
        });
        Ok(())
    })?;
    Ok(panes)
}

const DOCTOR_GAP_ERROR_AGE: Duration = Duration::from_secs(30);

fn member_runtime_check(
    member_id: i64,
    run: &RunRecord,
    probe: &ObservationProbe,
    now: Timestamp,
    database_url: Option<&str>,
) -> Check {
    let run_id = run.run_id;
    let hint = || recovery_hint(member_id, database_url);
    let (status, detail) = match probe {
        ObservationProbe::Skipped => (
            CheckStatus::Info,
            format!("run={run_id} status={}: not probed", run.status.as_str()),
        ),
        ObservationProbe::Failed(cause) => (
            CheckStatus::Error,
            format!("run={run_id} health probe failed: {cause}; {}", hint()),
        ),
        ObservationProbe::Answered(None, _) => (
            CheckStatus::Info,
            format!("run={run_id} observation=pending"),
        ),
        ObservationProbe::Answered(Some(health), _) => {
            let observation = format!(
                "run={run_id} observation={}",
                String::from(health.eligibility)
            );
            if health.degraded {
                let degraded = format!(
                    "{observation} diagnostic={}",
                    health
                        .diagnostic
                        .as_deref()
                        .expect("validated degraded health names its diagnostic")
                );
                match health
                    .gap_open_since
                    .as_deref()
                    .filter(|since| gap_age(since, now) > DOCTOR_GAP_ERROR_AGE)
                {
                    Some(since) => (
                        CheckStatus::Error,
                        format!("{degraded} gap_open_since={since}; {}", hint()),
                    ),
                    None => (CheckStatus::Warn, degraded),
                }
            } else {
                (CheckStatus::Ok, observation)
            }
        }
    };
    Check::new(format!("member.{member_id}.runtime"), status, detail)
}

/// The member's live pane size against its backend's minimum, from the runtime row's probe.
fn member_geometry_check(member_id: i64, run: &RunRecord, probe: &ObservationProbe) -> Check {
    let run_id = run.run_id;
    let geometry = match probe {
        ObservationProbe::Answered(Some(health), _) => health.geometry,
        ObservationProbe::Skipped
        | ObservationProbe::Failed(_)
        | ObservationProbe::Answered(None, _) => None,
    };
    let (status, detail) = match geometry {
        None => (
            CheckStatus::Info,
            format!("run={run_id} geometry=unavailable"),
        ),
        Some(geometry) if geometry.below_minimum => (
            CheckStatus::Warn,
            format!(
                "run={run_id} rows={} columns={} below the {} minimum {}x{}; previews shorten or hold until the pane grows",
                geometry.rows,
                geometry.columns,
                run.backend,
                geometry.min_rows,
                geometry.min_columns
            ),
        ),
        Some(geometry) => (
            CheckStatus::Ok,
            format!(
                "run={run_id} rows={} columns={}",
                geometry.rows, geometry.columns
            ),
        ),
    };
    Check::new(format!("member.{member_id}.geometry"), status, detail)
}

/// The sampled PTY size against the minimum selected by the live launch.
fn director_geometry_check(
    fleet_id: i64,
    director_member_id: i64,
    backend: &str,
    size: crate::runtime::TerminalSize,
    minimum: crate::runtime::TerminalSize,
) -> Check {
    let (status, detail) = if size.rows < minimum.rows || size.cols < minimum.cols {
        (
            CheckStatus::Warn,
            format!(
                "director={director_member_id} rows={} columns={} below the {backend} minimum {}x{}; Director previews shorten or hold until the pane grows",
                size.rows, size.cols, minimum.rows, minimum.cols
            ),
        )
    } else {
        (
            CheckStatus::Ok,
            format!(
                "director={director_member_id} rows={} columns={}",
                size.rows, size.cols
            ),
        )
    };
    Check::new(
        format!("fleet.{fleet_id}.director.geometry"),
        status,
        detail,
    )
}

fn gap_age(since: &str, now: Timestamp) -> Duration {
    let since =
        crate::time::parse_rfc3339(since).expect("validated health carries an RFC 3339 gap start");
    let age = now
        .as_duration()
        .checked_sub(since.utc_since_epoch)
        .expect("observation gap age fits in a signed duration");
    if age.is_negative() {
        return Duration::ZERO;
    }
    Duration::try_from(age).expect("a nonnegative observation gap age fits in Duration")
}

fn recovery_hint(member_id: i64, database_url: Option<&str>) -> String {
    let suffix = database_option(database_url);
    format!(
        "inspect with `cafleet member show {member_id} --json{suffix}`; if it does not recover, run `cafleet member delete {member_id}{suffix}` and create a replacement member"
    )
}

struct BackendPaths {
    base: PathBuf,
    skills: PathBuf,
}

struct Backend {
    agent: CodingAgent,
    paths: Result<BackendPaths, CafleetError>,
    executable: Option<PathBuf>,
}

fn resolve_backends(probe: &dyn SpawnProbe) -> Vec<Backend> {
    let home = probe.home_dir();
    CodingAgent::all()
        .iter()
        .map(|&agent| {
            let paths = home.as_ref().map_err(Clone::clone).and_then(|home| {
                let base = agent.config_dir(&|name| probe.env_var(name), home)?;
                let skills = crate::assets::skills_dir(agent, &base, home);
                Ok(BackendPaths { base, skills })
            });
            Backend {
                agent,
                paths,
                executable: probe.resolve_binary(agent.name()),
            }
        })
        .collect()
}

fn installation_check(
    name: String,
    paths: &Result<&BackendPaths, String>,
    inspect: impl FnOnce(String, &BackendPaths) -> Check,
) -> Check {
    match paths {
        Ok(paths) => inspect(name, paths),
        Err(reason) => Check::new(name, CheckStatus::Info, reason),
    }
}

fn agent_checks(backends: &[Backend]) -> Vec<BackendReport> {
    std::thread::scope(|scope| {
        let probes: Vec<_> = backends
            .iter()
            .map(|backend| {
                scope.spawn(move || BackendReport {
                    agent: backend.agent,
                    checks: backend_checks(backend),
                })
            })
            .collect();
        probes
            .into_iter()
            .map(|probe| probe.join().expect("backend checks complete"))
            .collect()
    })
}

fn version_check(agent: CodingAgent, executable: Option<&Path>) -> Check {
    let name = format!("{}.version", agent.name());
    let Some(path) = executable else {
        return Check::new(name, CheckStatus::Info, "unavailable: executable is absent");
    };
    let minimum = agent.director_minimum_version();
    let deadline = Instant::now() + Duration::from_secs(2);
    let detail = match agent.probe_native_version(path, deadline) {
        Ok(version) if agent.director_pty(&version).is_some() => {
            return Check::new(
                name,
                CheckStatus::Ok,
                format!("{version} supports Director PTY delivery"),
            );
        }
        Ok(version) => format!("{version} is below the Director PTY minimum of {minimum}"),
        Err(error) => format!("{error} (minimum Director version: {minimum})"),
    };
    Check::new(name, CheckStatus::Warn, detail)
}

fn backend_checks(backend: &Backend) -> Vec<Check> {
    let mut checks = Vec::new();
    let agent = backend.agent;
    let name = agent.name();
    let (status, detail) = match &backend.paths {
        Ok(paths) => (CheckStatus::Ok, paths.base.display().to_string()),
        Err(cause) => (CheckStatus::Error, cause.to_string()),
    };
    checks.push(Check::new(format!("{name}.configuration"), status, detail));
    let (status, detail) = if backend.executable.is_some() {
        (CheckStatus::Ok, format!("{name} is on PATH"))
    } else {
        (
            CheckStatus::Info,
            format!("{name} is optional and absent from PATH"),
        )
    };
    checks.push(Check::new(format!("{name}.executable"), status, detail));
    checks.push(version_check(agent, backend.executable.as_deref()));
    let paths = match &backend.paths {
        Err(cause) => Err(format!("unavailable: configuration failed: {cause}")),
        Ok(_) if backend.executable.is_none() => {
            Err("unavailable: executable is absent".to_owned())
        }
        Ok(paths) => Ok(paths),
    };
    if agent == CodingAgent::Opencode {
        let default_mode = agent
            .resolve_policy(None)
            .expect("registered backend has a valid default policy")
            .resolved_mode();
        for mode in agent.policy_choices() {
            let row = if *mode == default_mode {
                format!("{name}.preset")
            } else {
                format!("{name}.preset.{mode}")
            };
            checks.push(installation_check(row, &paths, |row, paths| {
                preset_check(row, agent, mode, &paths.base)
            }));
        }
        checks.push(installation_check(
            format!("{name}.extension"),
            &paths,
            |row, paths| opencode_extension_check(row, &paths.base),
        ));
    }
    checks.push(installation_check(
        format!("{name}.skills"),
        &paths,
        |row, paths| skills_check(row, &paths.skills),
    ));
    checks
}

/// Compares every embedded skill file with its installed copy under the backend's skills dir.
fn skills_check(check_name: String, dir: &Path) -> Check {
    let files = crate::assets::skill_files(dir);
    let absent = |target: &Path| {
        std::fs::symlink_metadata(target)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    };
    if files.iter().all(|(target, _)| absent(target)) {
        return Check::fixable(
            check_name,
            CheckStatus::Warn,
            format!("skills not installed at {}", dir.display()),
        );
    }
    for (target, embedded) in &files {
        if let Some(cause) = crate::assets::installed_file_problem(target, embedded) {
            return Check::fixable(
                check_name,
                CheckStatus::Error,
                format!("{}: {cause}", target.display()),
            );
        }
    }
    Check::new(check_name, CheckStatus::Ok, dir.display().to_string())
}

fn preset_check(check_name: String, agent: CodingAgent, mode: &str, base: &Path) -> Check {
    let preset = agent
        .required_preset(base, mode)
        .expect("OpenCode has a required preset for every launch policy");
    match std::fs::read(&preset) {
        Ok(_) => Check::new(check_name, CheckStatus::Ok, preset.display().to_string()),
        Err(cause) => Check::fixable(
            check_name,
            CheckStatus::Error,
            format!("{}: {cause}", preset.display()),
        ),
    }
}

fn opencode_extension_check(name: String, base: &Path) -> Check {
    use crate::assets::{
        OPENCODE_EXECUTABLE_RECORD, OPENCODE_EXTENSION_PREFIX, embedded_extension,
        executable_record_problem, installed_file_problem, opencode_plugins_dir,
    };

    let dir = opencode_plugins_dir(base);
    let mut installed_paths = Vec::new();
    for (relative, embedded) in embedded_extension(OPENCODE_EXTENSION_PREFIX) {
        let target = dir.join(relative);
        if let Some(cause) = installed_file_problem(&target, embedded) {
            return Check::fixable(
                name,
                CheckStatus::Error,
                format!("{}: {cause}", target.display()),
            );
        }
        installed_paths.push(target.display().to_string());
    }
    let record = dir.join(OPENCODE_EXECUTABLE_RECORD);
    if let Some(cause) = executable_record_problem(&record) {
        return Check::fixable(
            name,
            CheckStatus::Error,
            format!("{}: {cause}", record.display()),
        );
    }
    Check::new(name, CheckStatus::Ok, installed_paths.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::runtime::test_support::{Fixture, assert_key_order};
    use crate::cli::test_support::{
        expected_recovery, isolated_cli_with, parse_cli, run_test_child,
    };
    use crate::coding_agent::test_support::executable_stub;
    use crate::db::test_support::PriorVersionWal;
    use crate::runtime::test_support::FixtureProcessTable;
    use serde_json::Value;
    use std::fs;
    use std::process::Command;

    #[test]
    fn director_inventory_hides_message_bodies_and_suppresses_stale_geometry() {
        use crate::runtime::TerminalSize;
        use crate::runtime::director_session::{Sample, test_support::Launch};

        let dir = tempfile::tempdir().unwrap();
        let mut conn = db::test_support::initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let bound = launch.bind(&mut conn);
        let director = bound.director_id;
        let id = crate::broker::send_message(&mut conn, director, director, "private")
            .unwrap()
            .message_id;
        let sample = Sample {
            size: TerminalSize { rows: 9, cols: 80 },
            minimum: Some(TerminalSize { rows: 10, cols: 80 }),
            state: "held",
            reason: "waiting_for_clear",
            message_id: Some(id),
            uncertain_message_id: Some(id),
        };
        launch
            .session
            .publish_sample(&conn, &bound, sample)
            .unwrap();
        let now = Timestamp::now();
        let settings = Settings::for_database(Path::new(conn.path().unwrap()));
        let inventory = |at| {
            director_panes(&conn)
                .unwrap()
                .pop()
                .unwrap()
                .checks(|| at, &settings)
        };
        let rows = inventory(now);
        let delivery = &rows[0];
        assert_eq!(
            delivery.name,
            format!("fleet.{}.director.delivery", bound.fleet_id)
        );
        assert_eq!(delivery.status, CheckStatus::Info);
        assert!(delivery.detail.contains(&format!(
            "held reason=waiting_for_clear message={id} last_uncertain={id} at="
        )));
        assert!(!delivery.detail.contains("private"));
        assert_eq!(rows[1].status, CheckStatus::Warn);
        assert!(
            rows[1]
                .detail
                .contains("rows=9 columns=80 below the codex minimum 10x80")
        );

        for (case, seconds) in [("future", -6), ("stale", 6)] {
            let rows = inventory(
                now.checked_add(jiff::SignedDuration::from_secs(seconds))
                    .unwrap(),
            );
            assert_eq!(rows[0].status, CheckStatus::Warn, "{case}");
            assert!(rows[0].detail.contains("rerun doctor"), "{case}");
            assert_eq!(rows[1].status, CheckStatus::Info, "{case}");
            assert!(rows[1].detail.contains("geometry=unavailable"), "{case}");
        }
        launch.stop_native();
        let exited = inventory(now);
        assert_eq!(exited.len(), 1);
        assert_eq!(exited[0].status, CheckStatus::Warn);
        assert!(exited[0].detail.contains("process exited"));
        assert!(exited[0].detail.contains("register a new fleet"));
    }

    #[test]
    fn missing_director_placement_requires_fleet_recreation() {
        let fixture = Fixture::new();
        fixture
            .conn
            .execute(
                "DELETE FROM member_placements WHERE member_id=?1",
                [fixture.director],
            )
            .unwrap();
        let error = director_panes(&fixture.conn)
            .err()
            .expect("missing placement");
        assert_eq!(
            error.message(),
            format!(
                "fleet {} has no recorded Director placement; re-create the fleet with 'cafleet fleet create'.",
                fixture.fleet
            )
        );
    }

    #[test]
    fn a_gap_becomes_an_error_one_nanosecond_after_thirty_seconds() {
        use crate::runtime::observation::{
            GateReason, InputEligibility, ObservationHealth, Visibility,
        };

        let run = Fixture::new().run;
        let since = "2017-01-01T00:00:00Z";
        let health = ObservationHealth {
            visibility: Visibility::Unknown,
            eligibility: InputEligibility::Hold(GateReason::Gap),
            pending_count: 0,
            gap_count: 1,
            degraded: true,
            diagnostic: Some("sink_unavailable".into()),
            writer_diagnostic: None,
            gap_open_since: Some(since.into()),
            geometry: None,
        };
        health.validate().unwrap();
        let probe = ObservationProbe::Answered(Some(health), None);
        for (at, status) in [
            ("2017-01-01T00:00:30Z", CheckStatus::Warn),
            ("2017-01-01T00:00:30.000000001Z", CheckStatus::Error),
        ] {
            let check =
                member_runtime_check(run.member_id, &run, &probe, at.parse().unwrap(), None);
            assert_eq!(check.status, status, "{at}");
            assert!(check.detail.contains("diagnostic=sink_unavailable"), "{at}");
            assert_eq!(
                check.detail.contains(since),
                status == CheckStatus::Error,
                "{at}"
            );
        }
    }

    fn setup(path: &Path, args: &[&str], broken_codex: bool) -> std::process::Output {
        let home = path.parent().unwrap().to_str().unwrap();
        let mut vars = vec![("HOME", home)];
        if broken_codex {
            vars.push(("CODEX_HOME", "relative"));
        }
        isolated_cli_with(&Settings::for_database(path), args, &[], &vars).0
    }

    #[test]
    fn setup_initializes_the_release_specific_default_database() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        let (output, _) =
            crate::cli::test_support::isolated_cli_args(&["setup"], &[], &[("HOME", home)]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let package_version = env!("CARGO_PKG_VERSION");
        let path = dir
            .path()
            .join(format!(".local/share/cafleet/cafleet_{package_version}.db"));
        assert!(path.is_file(), "{}", path.display());
        let url = Settings::for_database(&path).database_url;
        let conn = db::connect_read_only(&url).unwrap();
        let version: String = conn
            .query_row("SELECT cafleet_version FROM cafleet_database", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, package_version);
    }

    #[test]
    fn setup_rejects_invalid_home_before_initializing_an_explicit_database() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("new");
        let settings = Settings::for_database(&parent.join("registry.db"));
        for home in ["", "relative"] {
            let (output, _) = isolated_cli_with(&settings, &["setup"], &[], &[("HOME", home)]);
            assert_eq!(output.status.code(), Some(1), "HOME={home:?}: {output:?}");
            assert!(output.stdout.is_empty(), "HOME={home:?}: {output:?}");
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains("HOME must be an absolute path"), "{stderr}");
            assert!(!parent.exists(), "HOME={home:?}");
        }
    }

    #[test]
    fn setup_preserves_completed_steps_and_skips_unselected_configuration_on_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.db");
        let failed = setup(&path, &["setup"], true);
        assert_eq!(failed.status.code(), Some(1));
        assert!(
            String::from_utf8(failed.stderr)
                .unwrap()
                .contains("CODEX_HOME")
        );
        let output = String::from_utf8(failed.stdout).unwrap();
        let lines: Vec<_> = output.lines().collect();
        assert_eq!(lines.len(), 2, "{output}");
        assert!(lines[0].starts_with("Initialized database at "));
        assert!(lines[1].starts_with("claude: installed "));
        let url = Settings::for_database(&path).database_url;
        db::classify_existing_schema(&url, crate::time::Deadline::new())
            .require_current()
            .unwrap();
        let skill = dir.path().join(".claude/skills/cafleet/SKILL.md");
        let original = fs::read(&skill).unwrap();
        fs::write(&skill, "obsolete").unwrap();
        let args = [
            "setup",
            "--coding-agent",
            "claude",
            "--coding-agent",
            "claude",
        ];
        let retry = setup(&path, &args, true);
        assert!(retry.status.success(), "{retry:?}");
        let output = String::from_utf8(retry.stdout).unwrap();
        assert!(output.starts_with("Database already initialized"));
        assert_eq!(output.matches("claude: installed ").count(), 1);
        assert_eq!(fs::read(skill).unwrap(), original);
        assert!(!dir.path().join(".config/opencode").exists());
    }

    const SETUP_MARKER: &str = "setup output begins";
    const SETUP_DATABASE_PATH: &str = "CAFLEET_TEST_SETUP_DATABASE_PATH";

    #[test]
    #[ignore = "owned setup live-read subprocess entry"]
    fn setup_live_read_child() {
        let path = std::env::var_os(SETUP_DATABASE_PATH).unwrap();
        let settings = Settings::for_database(Path::new(&path));
        println!("{SETUP_MARKER}");
        let error = prepare_database_with(&settings, |conn| {
            assert!(conn.is_autocommit());
            let reader = rusqlite::Connection::open(&path).unwrap();
            assert_eq!(
                db::test_support::table_rows(&reader, "SELECT * FROM cafleet_database").len(),
                1
            );
            Err(CafleetError::App(
                "database error: live setup read failed".into(),
            ))
        })
        .unwrap_err();
        eprintln!("Error: {error}");
        std::process::exit(error.exit_code());
    }

    #[test]
    fn setup_reports_live_read_failure_without_printing_success() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registry.db");
        for outcome in ["applied", "already current"] {
            let output = run_test_child(
                Command::new(std::env::current_exe().unwrap()).env(SETUP_DATABASE_PATH, &path),
                test_path!(setup_live_read_child),
            );
            assert_eq!(output.status.code(), Some(1), "{outcome}: {output:?}");
            assert_eq!(
                output.stderr, b"Error: database error: live setup read failed\n",
                "{outcome}"
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert_eq!(
                stdout.split_once(&format!("{SETUP_MARKER}\n")).unwrap().1,
                "",
                "{outcome}"
            );
        }
        let retry = setup(&path, &["setup", "--coding-agent", "claude"], false);
        assert!(retry.status.success(), "{retry:?}");
        assert!(
            String::from_utf8(retry.stdout)
                .unwrap()
                .starts_with(&format!(
                    "Database already initialized at {}.\n",
                    path.display()
                ))
        );
    }

    const DOCTOR_DB: &str = "CAFLEET_TEST_DOCTOR_DB";
    const MARKER: &str = "doctor output begins";

    #[test]
    #[ignore = "owned doctor subprocess entry"]
    fn doctor_child() {
        let path = std::env::var(DOCTOR_DB).unwrap();
        let settings = Settings::for_database(Path::new(&path));
        let mut argv = vec!["doctor"];
        if std::env::var_os("CAFLEET_TEST_DOCTOR_JSON").is_some() {
            argv.push("--json");
        }
        let crate::cli::Command::Doctor(args) = parse_cli(&argv).unwrap() else {
            panic!("doctor command")
        };
        let pid = i64::from(std::process::id());
        let table = FixtureProcessTable::new(pid).process(pid, 1, &["cafleet", "doctor"]);
        println!("{MARKER}");
        if let Err(error) = doctor_with(&settings, args, &table) {
            eprintln!("Error: {error}");
            std::process::exit(error.exit_code());
        }
        std::process::exit(0);
    }

    #[derive(Clone, Copy)]
    enum DoctorFormat {
        Text,
        Json,
    }

    fn doctor_command(path: &Path, format: DoctorFormat, claude: Option<&str>) -> Command {
        let home = path.parent().unwrap();
        let bin = home.join("bin");
        fs::create_dir_all(&bin).unwrap();
        executable_stub(
            &bin,
            "tmux",
            r#"
case "$# $*" in
  '7 -S cafleet-test display-message -p -t %1 #{pane_id}|#{pane_pid}') echo "%1|$PPID" ;;
  '7 -S cafleet-test display-message -p -t %1 #{session_name}|#{window_id}|#{pane_id}') echo 'main|@1|%1' ;;
  *) exit 2 ;;
esac"#,
        );
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .env_clear()
            .env("HOME", home)
            .env(DOCTOR_DB, path)
            .env("PATH", bin)
            .env("TMUX", "cafleet-test,1,0")
            .env("TMUX_PANE", "%1");
        if matches!(format, DoctorFormat::Json) {
            command.env("CAFLEET_TEST_DOCTOR_JSON", "1");
        }
        if let Some(config) = claude {
            command.env("CLAUDE_CONFIG_DIR", config);
        }
        command
    }

    fn doctor_output(child: std::process::Output, code: i32, case: &str) -> String {
        assert_eq!(child.status.code(), Some(code), "{case}: {child:?}");
        let error = if code == 0 {
            ""
        } else {
            "Error: doctor found errors\n"
        };
        assert_eq!(String::from_utf8(child.stderr).unwrap(), error, "{case}");
        let stdout = String::from_utf8(child.stdout).unwrap();
        stdout
            .split_once(&format!("{MARKER}\n"))
            .unwrap()
            .1
            .to_owned()
    }

    fn doctor_process(
        path: &Path,
        format: DoctorFormat,
        code: i32,
        claude: Option<&str>,
    ) -> String {
        let child = run_test_child(
            &mut doctor_command(path, format, claude),
            test_path!(doctor_child),
        );
        doctor_output(child, code, "redirected stdout")
    }

    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "the doctor fixture attaches only stdout and captures its exact terminal bytes"
    )]
    fn doctor_terminal(command: &mut Command, code: i32, case: &str) -> String {
        use crate::runtime::system::test_support::TestChild;
        use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
        use nix::sys::termios::{OutputFlags, SetArg, tcgetattr, tcsetattr};
        use std::io::{ErrorKind, Read, Seek};
        use std::process::{Output, Stdio};

        let pair = nix::pty::openpty(None, None).unwrap();
        for fd in [&pair.master, &pair.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
        }
        let mut attributes = tcgetattr(&pair.slave).unwrap();
        attributes.output_flags.remove(OutputFlags::OPOST);
        tcsetattr(&pair.slave, SetArg::TCSANOW, &attributes).unwrap();
        fcntl(&pair.master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).unwrap();
        let mut master = fs::File::from(pair.master);
        let mut stderr = tempfile::tempfile().unwrap();
        command
            .args([
                "--exact",
                test_path!(doctor_child),
                "--ignored",
                "--nocapture",
            ])
            .args(["--test-threads=1", "--quiet"])
            .stdin(Stdio::null())
            .stdout(fs::File::from(pair.slave))
            .stderr(stderr.try_clone().unwrap());
        let mut child = TestChild::new(command.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stdout = Vec::new();
        let status = loop {
            let status = child.try_wait().unwrap();
            // The command retains the slave so draining the master ends at WouldBlock on Unix.
            match master.read_to_end(&mut stdout) {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                result => panic!("{case}: PTY read ended unexpectedly: {result:?}"),
            }
            if let Some(status) = status {
                break status;
            }
            assert!(Instant::now() < deadline, "{case}: doctor child timed out");
            std::thread::sleep(Duration::from_millis(2));
        };
        stderr.rewind().unwrap();
        let mut errors = Vec::new();
        stderr.read_to_end(&mut errors).unwrap();
        doctor_output(
            Output {
                status,
                stdout,
                stderr: errors,
            },
            code,
            case,
        )
    }

    fn installed(home: &Path) -> PathBuf {
        let path = home.join("registry.db");
        let output = setup(&path, &["setup"], false);
        assert!(output.status.success(), "{output:?}");
        let bin = home.join("bin");
        fs::create_dir(&bin).unwrap();
        for agent in CodingAgent::all() {
            let version = match agent {
                CodingAgent::Claude => "2.1.336",
                CodingAgent::Codex => "0.177.4",
                CodingAgent::Opencode => "2.4.5",
            };
            executable_stub(
                &bin,
                agent.name(),
                &format!("test \"$# $1\" = '1 --version' || exit 2\necho {version}"),
            );
        }
        path
    }

    fn rows(path: &Path, code: i32) -> Vec<Value> {
        serde_json::from_str(&doctor_process(path, DoctorFormat::Json, code, None)).unwrap()
    }

    fn expected_terminal_report(checks: &[Value], color: bool) -> String {
        use std::fmt::Write;

        let mut report = String::from("Environment\n");
        let append = |report: &mut String, row: &Value, indent: &str| {
            let (label, padding, sgr) = match row["status"].as_str().unwrap() {
                "ok" => ("OK", "   ", 32),
                "info" => ("INFO", " ", 36),
                "warn" => ("WARN", " ", 33),
                "error" => ("ERROR", "", 31),
                status => panic!("unexpected doctor status {status}"),
            };
            report.push_str(indent);
            if color {
                write!(report, "\x1b[{sgr}m{label}\x1b[0m").unwrap();
            } else {
                report.push_str(label);
            }
            let name = row["name"].as_str().unwrap();
            let detail = row["detail"]
                .as_str()
                .unwrap()
                .replace('\n', "\\n")
                .replace('\r', "\\r");
            writeln!(report, "{padding}  {name}: {detail}").unwrap();
        };
        for row in &checks[..3] {
            append(&mut report, row, "  ");
        }
        let sessions = checks[3..].iter().take_while(|row| {
            let name = row["name"].as_str().unwrap();
            name.starts_with("member.") || name.starts_with("fleet.")
        });
        if sessions.clone().next().is_some() {
            report.push_str("\nSessions\n");
            for row in sessions {
                append(&mut report, row, "  ");
            }
        }
        report.push_str("\nBackends");
        for agent in CodingAgent::all() {
            writeln!(report, "\n  {}", agent.name()).unwrap();
            for row in checks.iter().filter(|row| {
                row["name"]
                    .as_str()
                    .unwrap()
                    .split_once('.')
                    .is_some_and(|(prefix, _)| prefix == agent.name())
            }) {
                append(&mut report, row, "    ");
            }
        }
        report
    }

    #[test]
    fn setup_and_doctor_refuse_incompatible_wal_without_disturbing_an_older_reader() {
        let wal = PriorVersionWal::new();
        let expected = db::incompatible_format(wal.path.to_str().unwrap()).to_string();
        let output = setup(&wal.path, &["setup"], false);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("Error: {expected}\n")
        );
        wal.assert_unchanged();
        let checks = rows(&wal.path, 1);
        assert_eq!(
            checks[2],
            serde_json::json!({"name":"database", "status":"error", "detail":expected})
        );
        wal.assert_unchanged();
    }

    #[test]
    fn doctor_prints_ordered_checks_and_escapes_multiline_errors() {
        let home = tempfile::tempdir().unwrap();
        let path = installed(home.path());
        for (case, config, code) in [
            ("warning", None, 0),
            ("bad config", Some("rel\nat\rive"), 1),
        ] {
            let json = doctor_process(&path, DoctorFormat::Json, code, config);
            let checks: Vec<Value> = serde_json::from_str(&json).unwrap();
            assert_eq!(
                json,
                format!("{}\n", serde_json::to_string(&checks).unwrap()),
                "{case}"
            );
            let order = checks
                .iter()
                .filter_map(|row| row["name"].as_str().unwrap().strip_suffix(".configuration"));
            assert!(
                order.eq(CodingAgent::all().iter().map(|agent| agent.name())),
                "{case}"
            );
            let mut expected = String::new();
            for row in &checks {
                assert_key_order(row, &["name", "status", "detail"]);
                let status = row["status"].as_str().unwrap();
                let name = row["name"].as_str().unwrap();
                let detail = row["detail"]
                    .as_str()
                    .unwrap()
                    .replace('\n', "\\n")
                    .replace('\r', "\\r");
                expected.push_str(&format!("{status} {name}: {detail}\n"));
            }
            let text = doctor_process(&path, DoctorFormat::Text, code, config);
            assert_eq!(text, expected, "{case}");
            assert!(text.starts_with("ok multiplexer: tmux server=cafleet-test\nok multiplexer.caller_pane: TMUX_PANE=%1 session=main window=@1\nok database: "), "{case}");
            assert!(
                text.contains(
                    "warn claude.version: 2.1.336 is below the Director PTY minimum of 2.1.337"
                ),
                "{case}"
            );
            assert!(text.contains("ok codex.version: 0.177.4 supports Director PTY delivery"));
            assert!(text.contains("ok opencode.extension:"), "{case}");
            if config.is_some() {
                assert!(text.contains(r"error claude.configuration: CLAUDE_CONFIG_DIR must be an absolute path (got 'rel\nat\rive')"));
                assert!(text.contains("info claude.skills: unavailable: configuration failed"));
            } else {
                assert_eq!(checks.iter().filter(|row| row["status"] != "ok").count(), 1);
            }
            let terminal = doctor_terminal(
                &mut doctor_command(&path, DoctorFormat::Text, config),
                code,
                case,
            );
            assert_eq!(terminal, expected_terminal_report(&checks, false), "{case}");
        }
    }

    #[test]
    fn doctor_round_trips_the_database_path_and_probes_path_entries_as_os_strings() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let home = tempfile::tempdir().unwrap();
        let original = installed(home.path());
        let path = original.with_file_name("team\nregistry.db");
        fs::rename(&original, &path).unwrap();
        let bin = home.path().join("bin");
        let raw_bin = home
            .path()
            .join(OsString::from_vec(b"native-\xff".to_vec()));
        let version = match fs::create_dir(&raw_bin) {
            Ok(()) => {
                executable_stub(
                    &raw_bin,
                    "codex",
                    "test \"$1\" = '--version' || exit 2\necho 0.177.5",
                );
                "0.177.5"
            }
            Err(error) if error.raw_os_error() == Some(nix::libc::EILSEQ) => "0.177.4",
            Err(error) => panic!("create native executable directory: {error}"),
        };
        let search_path = std::env::join_paths([raw_bin, bin]).unwrap();
        let run = |format| {
            let mut command = doctor_command(&path, format, None);
            command.env("PATH", &search_path);
            let output = run_test_child(&mut command, test_path!(doctor_child));
            doctor_output(output, 0, "LF database path and native PATH")
        };
        let checks: Vec<Value> = serde_json::from_str(&run(DoctorFormat::Json)).unwrap();
        let detail = |name| {
            checks.iter().find(|check| check["name"] == name).unwrap()["detail"]
                .as_str()
                .unwrap()
        };
        let expected = format!("cafleet {} at {}", crate::cli::VERSION, path.display());
        assert_eq!(detail("database"), expected);
        assert_eq!(
            detail("codex.version"),
            format!("{version} supports Director PTY delivery")
        );
        let text = run(DoctorFormat::Text);
        assert!(
            text.lines()
                .any(|line| line == format!("ok database: {}", expected.replace('\n', "\\n")))
        );
        assert!(!text.contains("team\nregistry.db"));
    }

    #[test]
    fn doctor_names_damaged_assets_and_the_backend_to_reinstall() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = installed(home);
        let skill = home.join(".config/opencode/skills/cafleet/SKILL.md");
        let preset = home.join(".config/opencode/agents/cafleet-ask.md");
        let plugin = home.join(".config/opencode/plugins/cafleet.ts");
        let record = plugin.with_file_name("cafleet.executable");
        let original = fs::read(&plugin).unwrap();
        fs::write(&skill, "changed").unwrap();
        fs::remove_file(&preset).unwrap();
        fs::write(&plugin, "changed").unwrap();
        let text = doctor_process(&path, DoctorFormat::Text, 1, None);
        let assert_fix = |text: &str, name: &str, target: &Path, cause: &str| {
            let prefix = format!("error opencode.{name}: {}: ", target.display());
            let row = text.lines().find(|row| row.starts_with(&prefix)).unwrap();
            assert!(row.contains(cause), "{row}");
            assert!(
                row.ends_with("run 'cafleet setup --coding-agent opencode'"),
                "{row}"
            );
        };
        let changed = "differs from the embedded copy";
        assert_fix(&text, "skills", &skill, changed);
        assert_fix(&text, "preset", &preset, "os error 2");
        assert_fix(&text, "extension", &plugin, changed);
        fs::write(&plugin, original).unwrap();
        fs::write(&record, skill.to_str().unwrap()).unwrap();
        let text = doctor_process(&path, DoctorFormat::Text, 1, None);
        assert_fix(&text, "extension", &record, "not an executable file");
    }

    #[test]
    fn doctor_terminal_preserves_session_guidance_and_applies_color_policy() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let mut fixture = Fixture::new();
        fixture.activate();
        let path = Path::new(fixture.conn.path().unwrap());
        let bin = path.parent().unwrap().join("bin");
        fs::create_dir(&bin).unwrap();
        executable_stub(&bin, "claude", "echo 2.1.336");
        let json = doctor_process(path, DoctorFormat::Json, 1, None);
        let checks: Vec<Value> = serde_json::from_str(&json).unwrap();
        let member = fixture.member;
        assert_eq!(checks[2]["name"], "database");
        assert_eq!(checks[2]["status"], "ok");
        assert_eq!(checks[3]["name"], format!("member.{member}.runtime"));
        assert_eq!(checks[3]["status"], "error");
        let detail = checks[3]["detail"].as_str().unwrap();
        assert!(detail.contains("health probe failed"));
        let url = Settings::for_database(path).database_url;
        assert_eq!(detail.matches(url.as_str()).count(), 2);
        assert_eq!(checks[4]["name"], format!("member.{member}.geometry"));
        assert_eq!(checks[4]["status"], "info");
        assert!(
            checks[4]["detail"]
                .as_str()
                .unwrap()
                .contains("geometry=unavailable")
        );
        assert!(checks.iter().any(|row| row["status"] == "warn"));

        let terminal_json = doctor_terminal(
            doctor_command(path, DoctorFormat::Json, None).env("TERM", "xterm"),
            1,
            "JSON with color-capable terminal stdout",
        );
        assert_eq!(terminal_json, json);

        let invalid = OsStr::from_bytes(b"\xff");
        for (case, term, no_color, color) in [
            ("color", OsStr::new("xterm"), None, true),
            (
                "empty NO_COLOR",
                OsStr::new("xterm"),
                Some(OsStr::new("")),
                true,
            ),
            (
                "NO_COLOR opt-out",
                OsStr::new("xterm"),
                Some(OsStr::new("1")),
                false,
            ),
            (
                "invalid NO_COLOR",
                OsStr::new("xterm"),
                Some(invalid),
                false,
            ),
            ("dumb TERM", OsStr::new("dumb"), None, false),
            ("empty TERM", OsStr::new(""), None, false),
            ("invalid TERM", invalid, None, false),
        ] {
            let mut command = doctor_command(path, DoctorFormat::Text, None);
            command.env("TERM", term);
            if let Some(no_color) = no_color {
                command.env("NO_COLOR", no_color);
            }
            assert_eq!(
                doctor_terminal(&mut command, 1, case),
                expected_terminal_report(&checks, color),
                "{case}"
            );
        }
    }

    #[test]
    fn recovery_commands_round_trip_the_database_as_one_shell_word() {
        let url = "sqlite:////tmp/O'Brien team/fleet.db";
        let hint = recovery_hint(7, Some(url));
        let parts: Vec<_> = hint.split('`').collect();
        assert_eq!(parts.len(), 5);
        for (command, mut expected) in [
            (parts[1], vec!["cafleet", "member", "show", "7", "--json"]),
            (parts[3], vec!["cafleet", "member", "delete", "7"]),
        ] {
            expected.extend(["--database-url", url]);
            let output = Command::new("sh")
                .args(["-c", &format!(r#"set -- {command}; printf '%s\000' "$@""#)])
                .output()
                .unwrap();
            assert!(output.status.success(), "{command}");
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert_eq!(
                stdout.split_terminator('\0').collect::<Vec<_>>(),
                expected,
                "{command}"
            );
        }
    }

    #[test]
    fn doctor_warns_for_live_member_delivery_while_observation_is_healthy() {
        use crate::runtime::control::test_support::with_health_reply;
        use crate::runtime::test_support::Fixture as RunnerFixture;
        use serde_json::json;

        let mut fixture = RunnerFixture::new();
        let member = fixture.run.member_id;
        let id = crate::broker::send_message(
            &mut fixture.conn,
            fixture.run.director_member_id,
            member,
            "private notification body",
        )
        .unwrap()
        .message_id;
        with_health_reply(
            &mut fixture,
            json!({"state":"fenced","message_id":id}),
            |fixture| {
                let path = Path::new(fixture.conn.path().unwrap());
                let url = Settings::for_database(path).database_url;
                let name = format!("member.{member}.delivery");
                let lookup = format!("cafleet message show {id} --json --database-url {url}");
                let recovery = expected_recovery("fenced", &lookup);
                let detail = format!("reason=fenced message={id} source=live. {recovery}");
                let checks = rows(path, 0);
                assert!(
                    checks.contains(&json!({
                        "name":format!("member.{member}.runtime"),
                        "status":"ok",
                        "detail":format!("run={} observation=composer_empty", fixture.run.run_id)
                    })),
                    "{checks:?}"
                );
                assert!(
                    checks.contains(&json!({"name":name,"status":"warn","detail":detail})),
                    "{checks:?}"
                );
                let text = doctor_process(path, DoctorFormat::Text, 0, None);
                assert!(
                    text.lines()
                        .any(|line| line == format!("warn {name}: {detail}")),
                    "{text}"
                );
                assert!(!text.contains("private notification body"), "{text}");
            },
        );
    }

    #[test]
    fn doctor_uses_the_live_director_reason_and_independent_sample_geometry() {
        use crate::runtime::TerminalSize;
        use crate::runtime::control::test_support::SilentServer;
        use crate::runtime::director_session::{Sample, test_support::Launch};
        use crate::runtime::director_status::{
            DirectorDelivery, DirectorDeliveryState, socket_path,
            test_support::with_status_endpoint,
        };
        use nix::poll::{PollFd, PollFlags, poll};
        use std::io::Read;
        use std::os::fd::AsFd;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = crate::runtime::test_support::short_tempdir();
        let mut conn = db::test_support::initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let director = binding.director_id;
        let id = crate::broker::send_message(&mut conn, director, director, "private")
            .unwrap()
            .message_id;
        let prior =
            crate::broker::send_message(&mut conn, director, director, "prior notification")
                .unwrap()
                .message_id;
        let path = Path::new(conn.path().unwrap());
        let name = format!("fleet.{}.director", binding.fleet_id);
        let url = Settings::for_database(path).database_url;
        let lookup = format!("cafleet message show {id} --json --database-url {url}");
        for (state, reason) in [("held", "accounting_pending"), ("unavailable", "fenced")] {
            launch
                .session
                .publish_sample(
                    &conn,
                    &binding,
                    Sample {
                        size: TerminalSize {
                            rows: 30,
                            cols: 100,
                        },
                        minimum: Some(TerminalSize { rows: 10, cols: 80 }),
                        state,
                        reason,
                        message_id: Some(id),
                        uncertain_message_id: None,
                    },
                )
                .unwrap();
            let checks = rows(path, 0);
            let recovery = expected_recovery(reason, &lookup);
            let expected = serde_json::json!({
                "name":format!("{name}.delivery"),
                "status":"warn",
                "detail":format!("director={director} reason={reason} message={id} source=sampled. {recovery}")
            });
            assert!(checks.contains(&expected), "{reason}: {checks:?}");
        }
        conn.execute(
            "UPDATE director_sessions SET last_uncertain_at=?1, last_uncertain_message_id=?2",
            rusqlite::params!["2026-01-01T00:00:00Z", prior],
        )
        .unwrap();

        let delivery = DirectorDelivery {
            delivery_state: DirectorDeliveryState::Ready,
            reason: "ready".into(),
            message_id: None,
        };
        let identity = launch.session.status_identity(&binding).unwrap();
        with_status_endpoint(identity.clone(), delivery, || {
            let checks = rows(path, 0);
            for (suffix, detail) in [
                (
                    "delivery",
                    format!(
                        "ready reason=ready last_uncertain={prior} at=2026-01-01T00:00:00Z source=live"
                    ),
                ),
                ("geometry", "rows=30 columns=100".to_owned()),
            ] {
                let expected = serde_json::json!({
                    "name":format!("{name}.{suffix}"),
                    "status":"ok",
                    "detail":format!("director={director} {detail}")
                });
                assert!(checks.contains(&expected), "{suffix}: {checks:?}");
            }
        });

        let listener = SilentServer::start(&socket_path(&identity).unwrap()).0;
        let pane = director_panes(&conn).unwrap().pop().unwrap();
        let sample = pane.session.as_ref().unwrap().observed_at.unwrap();
        let cutoff = sample
            .checked_add(jiff::SignedDuration::from_secs(5))
            .unwrap();
        let expired = cutoff
            .checked_add(jiff::SignedDuration::from_nanos(1))
            .unwrap();
        let probe_received = AtomicBool::new(false);
        let settings = Settings::for_database(path);
        let checks = std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut ready = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
                assert_eq!(poll(&mut ready, 1000_u16).unwrap(), 1);
                let (mut peer, _) = listener.accept().unwrap();
                peer.set_nonblocking(false).unwrap();
                peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                peer.read_exact(&mut [0; 4]).unwrap();
                probe_received.store(true, Ordering::Release);
                drop(peer);
            });
            pane.checks(
                || {
                    if probe_received.load(Ordering::Acquire) {
                        expired
                    } else {
                        cutoff
                    }
                },
                &settings,
            )
        });
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert_eq!(
            checks[0].detail,
            format!(
                "director={director} missing or stale sample; check that cafleet launch is responsive and rerun doctor"
            )
        );
        assert_eq!(checks[1].status, CheckStatus::Info);
        assert!(
            checks[1].detail.contains("geometry=unavailable"),
            "{checks:?}"
        );
    }

    #[test]
    fn doctor_uses_the_latest_run_before_filtering_terminal_members() {
        use crate::broker::runtime::test_support::{Fixture as Runs, create_run};

        let home = tempfile::tempdir().unwrap();
        let path = installed(home.path());
        let settings = Settings::for_database(&path);
        let mut conn = crate::db::connect(&settings.database_url).unwrap();
        let (fleet, director) =
            crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "doctor-runs");
        let register = crate::broker::members::test_support::register;
        let worker = register(&mut conn, fleet, "worker", Some("%2"));
        let pending = register(&mut conn, fleet, "pending", None);
        let mut spec = Runs::spec(&conn, fleet, director, worker);
        let prior = create_run(&mut conn, &spec).unwrap();
        let fail = "UPDATE member_runs SET status='failed' WHERE run_id=?1";
        conn.execute(fail, [prior.run_id]).unwrap();
        spec.launch_nonce = "b".repeat(64);
        spec.runtime_path.push_str("-new");
        let current = create_run(&mut conn, &spec).unwrap();
        conn.execute(fail, [current.run_id]).unwrap();
        conn.execute(
            "UPDATE member_runs SET status='starting' WHERE run_id=?1",
            [prior.run_id],
        )
        .unwrap();

        let checks = rows(&path, 0);
        for member in [worker, pending] {
            let prefix = format!("member.{member}.");
            assert!(
                checks
                    .iter()
                    .all(|check| !check["name"].as_str().unwrap().starts_with(&prefix)),
                "{checks:?}"
            );
        }
    }

    #[test]
    fn doctor_reports_the_live_runner_observation() {
        crate::runtime::service::test_support::input_service::with_input_service(|service, _| {
            let fixture = &service.fixture;
            let checks = rows(Path::new(fixture.conn.path().unwrap()), 0);
            assert_eq!(
                checks[3],
                serde_json::json!({
                    "name": format!("member.{}.runtime", fixture.run.member_id),
                    "status": "ok",
                    "detail": format!("run={} observation=composer_empty", fixture.run.run_id),
                })
            );
        });
    }
}
