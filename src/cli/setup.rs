use crate::assets::agent_paths;
use crate::assets::install_agent;
use crate::broker::fleets::visit_live_director_placements;
use crate::broker::runtime::RunRecord;
use crate::cli::member::ObservationProbe;
use crate::cli::member::probe_observation;
use crate::cli::shell_word;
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
use crate::runtime::control::CheckStatus;
use crate::runtime::system::SystemProbe;
use crate::runtime::system::SystemRunner;
use clap::Args;
use jiff::Timestamp;
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

#[derive(Args)]
pub(crate) struct SetupArgs {
    /// Install selected backends' assets (repeatable; default: every backend).
    #[arg(long = "coding-agent", value_name = "AGENT", num_args = 1.., value_enum)]
    coding_agent: Vec<CodingAgent>,
}

pub(crate) fn run(settings: &Settings, args: SetupArgs) -> Result<(), CafleetError> {
    prepare_database(settings)?;
    let home = crate::config::home_dir()?;
    install_selected(&args.coding_agent, &crate::config::process_env, &home)
}

fn prepare_database(settings: &Settings) -> Result<(), CafleetError> {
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
    let schema = crate::db::classify_selected_schema(&conn, &settings.database_url);
    match schema {
        SchemaState::Missing => {
            crate::db::initialize(&mut conn, &settings.database_url)?;
            crate::db::classify_selected_schema(&conn, &settings.database_url).require_current()?;
            crate::cli::write_output(&format!("Initialized database at {}.", db_file.display()))?;
        }
        SchemaState::Current => crate::cli::write_output(&format!(
            "Database already initialized at {}.",
            db_file.display()
        ))?,
        _ => schema.require_current()?,
    }
    Ok(())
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

#[derive(Debug, Serialize)]
pub(crate) struct Check {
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

pub(crate) enum CallerReading {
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

pub(crate) enum PaneReading {
    Verified {
        variable: &'static str,
        context: MultiplexerContext,
    },
    /// The `unverified_message` or `unset_message` body.
    Unverified { detail: String },
}

/// Everything doctor reads from outside the process.
pub(crate) struct DoctorInputs<'a> {
    pub(crate) caller: &'a dyn Fn() -> CallerReading,
    pub(crate) settings: &'a Settings,
    pub(crate) probe: &'a dyn SpawnProbe,
    pub(crate) home: &'a Result<PathBuf, CafleetError>,
}

pub(crate) struct Report {
    checks: Vec<Check>,
}

impl Report {
    fn has_errors(&self) -> bool {
        self.checks
            .iter()
            .any(|check| check.status == CheckStatus::Error)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Text,
    Json,
}

pub(crate) fn doctor(settings: &Settings, args: DoctorArgs) -> Result<(), CafleetError> {
    doctor_with(settings, args, &SystemProcessTable)
}

pub(crate) fn doctor_with(
    settings: &Settings,
    args: DoctorArgs,
    table: &dyn ProcessTable,
) -> Result<(), CafleetError> {
    let home = crate::config::home_dir();
    let report = gather(&DoctorInputs {
        caller: &|| detect_caller(table),
        settings,
        probe: &SystemProbe,
        home: &home,
    });
    let mode = if args.json { Mode::Json } else { Mode::Text };
    crate::cli::write_output(&render(&report, mode))?;
    if report.has_errors() {
        Err(CafleetError::App("doctor found errors".into()))
    } else {
        Ok(())
    }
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
pub(crate) fn gather(inputs: &DoctorInputs<'_>) -> Report {
    let backends = resolve_backends(inputs.probe, inputs.home);
    std::thread::scope(|scope| {
        let mut checks = multiplexer_rows((inputs.caller)());
        let (database_check, runs, directors) = database(inputs.settings);
        checks.push(database_check);
        let probes: Vec<_> = runs
            .into_iter()
            .map(|run| {
                scope.spawn(move || {
                    let probe = probe_observation(&run, &crate::time::SystemClock);
                    (run, probe)
                })
            })
            .collect();
        let agents = agent_checks(&backends);
        let now = Timestamp::now();
        let database_url = inputs
            .settings
            .database_url_explicit
            .then_some(inputs.settings.database_url.as_str());
        for probe in probes {
            let (run, probe) = probe.join().expect("a member probe thread completes");
            checks.push(member_runtime_check(
                run.member_id,
                &run,
                &probe,
                now,
                database_url,
            ));
            checks.push(member_geometry_check(run.member_id, &run, &probe));
        }
        for director in directors {
            checks.extend(director.checks(now, database_url));
        }
        checks.extend(agents);
        Report { checks }
    })
}

pub(crate) fn render(report: &Report, mode: Mode) -> String {
    match mode {
        Mode::Json => serde_json::to_string(&report.checks).expect("doctor checks serialize"),
        Mode::Text => report
            .checks
            .iter()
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

fn escape(detail: &str) -> String {
    detail.replace('\n', "\\n").replace('\r', "\\r")
}

struct DirectorPane {
    fleet_id: i64,
    director_member_id: i64,
    placement: crate::broker::Placement,
    session: Option<DirectorHealth>,
}

struct DirectorHealth {
    runner: crate::runtime::ProcessIdentity,
    native: crate::runtime::ProcessIdentity,
    observed_at: Option<Timestamp>,
    dimensions: Option<(crate::runtime::TerminalSize, crate::runtime::TerminalSize)>,
    state: Option<String>,
    detail: String,
}

impl DirectorHealth {
    fn from_row(row: &rusqlite::Row<'_>) -> Result<Self, CafleetError> {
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
        let mut detail = String::new();
        if observed_at.is_some() {
            detail = format!("reason={}", row.get::<_, String>("reason")?);
            if let Some(message) = row.get::<_, Option<i64>>("message_id")? {
                detail.push_str(&format!(" message={message}"));
            }
        }
        if let Some(at) = row.get::<_, Option<String>>("last_uncertain_at")? {
            detail.push_str(&format!(
                " last_uncertain={} at={at}",
                row.get::<_, i64>("last_uncertain_message_id")?
            ));
        }
        Ok(Self {
            runner: crate::runtime::ProcessIdentity {
                pid: row.get("runner_pid")?,
                start_identity: row.get("runner_started_at")?,
            },
            native: crate::runtime::ProcessIdentity {
                pid: row.get("native_pid")?,
                start_identity: row.get("native_started_at")?,
            },
            observed_at,
            dimensions,
            state: row.get("delivery_state")?,
            detail,
        })
    }

    fn live(&self) -> Result<bool, CafleetError> {
        Ok(self.runner.is_alive()? && self.native.is_alive()?)
    }
}

impl DirectorPane {
    fn checks(self, now: Timestamp, database_url: Option<&str>) -> Vec<Check> {
        let id = self.director_member_id;
        let name = format!("fleet.{}.director", self.fleet_id);
        let delivery = |status, detail: String| {
            Check::new(
                format!("{name}.delivery"),
                status,
                format!("director={id} {detail}"),
            )
        };
        let manual = || {
            vec![delivery(
                CheckStatus::Info,
                format!(
                    "manual poll: {}",
                    crate::cli::poll_command(id, database_url)
                ),
            )]
        };
        let Some(session) = self.session else {
            return manual();
        };
        let unavailable = |reason: String| {
            Check::new(
                format!("{name}.geometry"),
                CheckStatus::Info,
                format!("director={id} geometry=unavailable: {reason}"),
            )
        };
        match session.live() {
            Ok(false) => return manual(),
            Err(cause) => {
                return vec![
                    delivery(CheckStatus::Warn, format!("process unavailable: {cause}")),
                    unavailable("process unavailable".into()),
                ];
            }
            Ok(true) => {}
        }
        let fresh = session.observed_at.is_some_and(|at| {
            at <= now && now.duration_since(at) <= jiff::SignedDuration::from_secs(5)
        });
        let (status, detail) = match session.state.as_deref().filter(|_| fresh) {
            Some("ready") => (CheckStatus::Ok, format!("ready {}", session.detail)),
            Some("held") => (CheckStatus::Info, format!("held {}", session.detail)),
            Some(_) => (
                CheckStatus::Warn,
                format!("unavailable {}; use manual poll", session.detail),
            ),
            None => (
                CheckStatus::Warn,
                "missing or stale sample; use manual poll".into(),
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
    visit_live_director_placements(conn, |fleet_id, director_member_id, placement, row| {
        if placement.mux_pane_id.is_none() {
            return Ok(());
        }
        crate::coding_agent::coding_agent(&placement.coding_agent).ok_or_else(|| {
            CafleetError::InvalidStoredValue {
                field: "member_placements.coding_agent".into(),
                value: placement.coding_agent.clone(),
            }
        })?;
        let session = if let Some(raw) = row.get::<_, Option<String>>("database_identity")? {
            let recorded = serde_json::from_str::<serde_json::Value>(&raw).map_err(|_| {
                CafleetError::InvalidStoredValue {
                    field: "director_sessions.database_identity".into(),
                    value: raw,
                }
            })?;
            crate::broker::runtime::validate_identity(&recorded)?;
            if identity.is_none() {
                identity = Some(crate::broker::runtime::database_identity(conn)?);
            }
            (identity.as_ref() == Some(&recorded))
                .then(|| DirectorHealth::from_row(row))
                .transpose()?
        } else {
            None
        };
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

pub(crate) const DOCTOR_GAP_ERROR_AGE: Duration = Duration::from_secs(30);

pub(crate) fn member_runtime_check(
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
        ObservationProbe::Answered(None) => (
            CheckStatus::Info,
            format!("run={run_id} observation=pending"),
        ),
        ObservationProbe::Answered(Some(health)) => {
            let observation = format!(
                "run={run_id} observation={}",
                health.eligibility.rendering()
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
pub(crate) fn member_geometry_check(
    member_id: i64,
    run: &RunRecord,
    probe: &ObservationProbe,
) -> Check {
    let run_id = run.run_id;
    let geometry = match probe {
        ObservationProbe::Answered(Some(health)) => health.geometry,
        ObservationProbe::Skipped
        | ObservationProbe::Failed(_)
        | ObservationProbe::Answered(None) => None,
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
    let suffix = database_url.map_or_else(String::new, |url| {
        format!(" --database-url {}", shell_word(url))
    });
    format!(
        "inspect with `cafleet member show {member_id} --json{suffix}`; if it does not recover, run `cafleet member delete {member_id}{suffix}` and create a replacement member"
    )
}

/// One backend's configuration base, skills directory and executable, each resolved once.
struct Backend {
    agent: CodingAgent,
    paths: Result<PathBuf, CafleetError>,
    skills: Result<PathBuf, CafleetError>,
    executable: Option<PathBuf>,
}

fn resolve_backends(probe: &dyn SpawnProbe, home: &Result<PathBuf, CafleetError>) -> Vec<Backend> {
    CodingAgent::all()
        .iter()
        .map(|agent| {
            let paths = home
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|home| agent.config_dir(&|name| probe.env_var(name), home));
            let skills = match (&paths, home) {
                (Ok(base), Ok(home)) => Ok(crate::assets::skills_dir(*agent, base, home)),
                (Err(cause), _) | (_, Err(cause)) => Err(cause.clone()),
            };
            Backend {
                agent: *agent,
                paths,
                skills,
                executable: probe.resolve_binary(agent.name()),
            }
        })
        .collect()
}

/// The `info` row of a check whose backend configuration failed or whose executable is absent.
fn unavailable(
    name: &str,
    paths: &Result<PathBuf, CafleetError>,
    available: bool,
) -> Option<Check> {
    let detail = match (paths, available) {
        (Err(cause), _) => format!("unavailable: configuration failed: {cause}"),
        (_, false) => "unavailable: executable is absent".to_owned(),
        (Ok(_), true) => return None,
    };
    Some(Check::new(name, CheckStatus::Info, detail))
}

fn agent_checks(backends: &[Backend]) -> Vec<Check> {
    let mut checks = Vec::new();
    for backend in backends {
        let agent = backend.agent;
        let name = agent.name();
        let paths = &backend.paths;
        let available = backend.executable.is_some();
        let (status, detail) = match paths {
            Ok(path) => (CheckStatus::Ok, path.display().to_string()),
            Err(cause) => (CheckStatus::Error, cause.to_string()),
        };
        checks.push(Check::new(format!("{name}.configuration"), status, detail));
        let (status, detail) = if available {
            (CheckStatus::Ok, format!("{name} is on PATH"))
        } else {
            (
                CheckStatus::Info,
                format!("{name} is optional and absent from PATH"),
            )
        };
        checks.push(Check::new(format!("{name}.executable"), status, detail));
        if agent == CodingAgent::Opencode {
            let default_mode = agent
                .resolve_policy(None)
                .expect("registered backend has a valid default policy")
                .resolved_mode();
            for mode in agent.policy_choices() {
                checks.push(preset_check(
                    agent,
                    mode,
                    *mode == default_mode,
                    paths,
                    available,
                ));
            }
            checks.push(opencode_extension_check(paths, available));
        }
        checks.push(skills_check(name, &backend.skills, available));
    }
    checks
}

/// Compares every embedded skill file with its installed copy under the backend's skills dir.
fn skills_check(name: &str, skills: &Result<PathBuf, CafleetError>, available: bool) -> Check {
    let check_name = format!("{name}.skills");
    if let Some(row) = unavailable(&check_name, skills, available) {
        return row;
    }
    let dir = skills
        .as_ref()
        .expect("an available backend has a skills dir");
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

fn preset_check(
    agent: CodingAgent,
    mode: &str,
    is_default: bool,
    paths: &Result<PathBuf, CafleetError>,
    available: bool,
) -> Check {
    let name = agent.name();
    let check_name = if is_default {
        format!("{name}.preset")
    } else {
        format!("{name}.preset.{mode}")
    };
    if let Some(row) = unavailable(&check_name, paths, available) {
        return row;
    }
    let preset = agent
        .required_preset(
            paths.as_ref().expect("an available backend has a base"),
            mode,
        )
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

fn opencode_extension_check(paths: &Result<PathBuf, CafleetError>, available: bool) -> Check {
    use crate::assets::{
        OPENCODE_EXECUTABLE_RECORD, OPENCODE_EXTENSION_PREFIX, embedded_extension,
        executable_record_problem, installed_file_problem, opencode_plugins_dir,
    };

    let name = "opencode.extension";
    if let Some(row) = unavailable(name, paths, available) {
        return row;
    }
    let dir = opencode_plugins_dir(paths.as_ref().expect("an available backend has a base"));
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
    use crate::cli::CliArgs;
    use crate::cli::Command;
    use crate::cli::setup::*;
    use crate::cli::test_support::assert_error;
    use crate::coding_agent::test_support::FakeProbe;
    use clap::Parser;
    use clap::error::ErrorKind;

    mod director_inventory {
        use super::*;
        use crate::broker::fleets::test_support::create_fleet_fixture;
        use crate::db::test_support::{initialized_memory_conn, trace_statements};

        #[test]
        fn director_inventory_checks_only_the_live_launch_sample_and_its_published_minimum() {
            use crate::runtime::{
                TerminalSize,
                director_session::{Sample, test_support::Launch},
            };
            let dir = tempfile::tempdir().unwrap();
            let mut conn = crate::db::test_support::initialized_file_conn(&dir);
            let launch = Launch::new(&conn);
            let bound = launch.bind(&mut conn);
            let message = crate::broker::send_message(
                &mut conn,
                bound.director_id,
                bound.director_id,
                "private",
            )
            .unwrap();
            let checks = |now| {
                director_panes(&conn)
                    .unwrap()
                    .pop()
                    .unwrap()
                    .checks(now, None)
            };
            let size = TerminalSize { rows: 9, cols: 80 };
            let publish = |state, reason, minimum, message_id| {
                launch
                    .session
                    .publish_sample(
                        &conn,
                        &bound,
                        Sample {
                            size,
                            minimum,
                            state,
                            reason,
                            message_id,
                            uncertain_message_id: message_id,
                        },
                    )
                    .unwrap()
            };

            let missing = checks(Timestamp::now());
            assert_eq!(missing[0].status, CheckStatus::Warn);
            assert_eq!(missing[1].status, CheckStatus::Info);
            publish("unavailable", "unverified_version", None, None);
            let unavailable = checks(Timestamp::now());
            assert_eq!(unavailable[0].status, CheckStatus::Warn);
            assert!(unavailable[0].detail.contains("unverified_version"));
            assert_eq!(unavailable[1].status, CheckStatus::Info);
            publish(
                "held",
                "waiting_for_clear",
                Some(TerminalSize { rows: 10, cols: 80 }),
                Some(message.message_id),
            );
            let held = checks(Timestamp::now());
            assert_eq!(held[0].status, CheckStatus::Info);
            assert_eq!(held[1].status, CheckStatus::Warn);
            publish("ready", "ready", Some(size), None);
            let now = Timestamp::now();
            let ready = checks(now);
            assert_eq!(ready[0].status, CheckStatus::Ok);
            assert!(
                ready[0]
                    .detail
                    .contains(&format!("last_uncertain={}", message.message_id))
            );
            assert!(!ready[0].detail.contains("private"));
            assert_eq!(ready[1].status, CheckStatus::Ok);
            let copy = dir.path().join("selected database.db");
            std::fs::copy(conn.path().unwrap(), &copy).unwrap();
            let settings = Settings::for_database(&copy);
            let (database_check, _, mut copied) = database(&settings);
            assert_eq!(database_check.status, CheckStatus::Ok);
            let copy_checks = copied
                .pop()
                .unwrap()
                .checks(now, Some(&settings.database_url));
            assert_eq!(copy_checks.len(), 1);
            assert_eq!(copy_checks[0].status, CheckStatus::Info);
            assert_eq!(
                copy_checks[0].detail,
                format!(
                    "director={0} manual poll: cafleet message poll {0} --json --database-url '{1}'",
                    bound.director_id, settings.database_url
                )
            );
            for seconds in [-6, 6] {
                let stale = checks(
                    now.checked_add(jiff::SignedDuration::from_secs(seconds))
                        .unwrap(),
                );
                assert_eq!(stale[0].status, CheckStatus::Warn);
                assert_eq!(stale[1].status, CheckStatus::Info);
            }
            conn.execute("UPDATE director_sessions SET native_started_at='stale'", [])
                .unwrap();
            let manual = checks(now);
            assert_eq!(manual.len(), 1);
            assert_eq!(manual[0].status, CheckStatus::Info);
            assert!(manual[0].detail.contains("manual poll"));
        }

        #[test]
        fn director_inventory_reads_one_statement_for_empty_and_mixed_fleets() {
            let mut conn = initialized_memory_conn();
            let (empty, statements) = trace_statements(&mut conn, director_panes);
            assert!(empty.unwrap().is_empty());
            assert_eq!(statements.len(), 1, "{statements:?}");

            let first = create_fleet_fixture(&mut conn, "first");
            let foreign = create_fleet_fixture(&mut conn, "cross-fleet reference");
            let inactive = create_fleet_fixture(&mut conn, "deregistered");
            let deleted = create_fleet_fixture(&mut conn, "deleted");
            let pending = create_fleet_fixture(&mut conn, "no pane");
            let missing = create_fleet_fixture(&mut conn, "no member");
            let uncovered = create_fleet_fixture(&mut conn, "uncovered multiplexer");
            let last = create_fleet_fixture(&mut conn, "last");
            conn.execute(
                "UPDATE fleets SET director_member_id=?1 WHERE fleet_id=?2",
                [last.1, foreign.0],
            )
            .unwrap();
            conn.execute(
                "UPDATE members SET status='deregistered' WHERE member_id=?1",
                [inactive.1],
            )
            .unwrap();
            conn.execute(
                "DELETE FROM member_placements WHERE member_id=?1",
                [inactive.1],
            )
            .unwrap();
            conn.execute(
                "UPDATE fleets SET deleted_at=created_at WHERE fleet_id=?1",
                [deleted.0],
            )
            .unwrap();
            conn.execute("UPDATE member_placements SET mux_pane_id=NULL, mux_window_id=NULL, mux_window_name=NULL, coding_agent='invalid' WHERE member_id=?1", [pending.1]).unwrap();
            conn.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
            conn.execute(
                "UPDATE fleets SET director_member_id=999999 WHERE fleet_id=?1",
                [missing.0],
            )
            .unwrap();
            conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
            conn.execute(
                "UPDATE member_placements SET backend='uncovered' WHERE member_id=?1",
                [uncovered.1],
            )
            .unwrap();
            conn.execute("UPDATE member_placements SET coding_agent='codex', mux_pane_id='%42' WHERE member_id=?1", [last.1]).unwrap();

            let (panes, statements) = trace_statements(&mut conn, director_panes);
            let panes = panes.unwrap();
            assert_eq!(
                panes
                    .iter()
                    .map(|pane| (pane.fleet_id, pane.director_member_id))
                    .collect::<Vec<_>>(),
                [first, uncovered, last]
            );
            assert_eq!(panes[2].placement.mux_pane_id.as_deref(), Some("%42"));
            for pane in panes {
                assert!(pane.session.is_none());
                let checks = pane.checks(Timestamp::now(), None);
                assert_eq!(checks.len(), 1);
                assert_eq!(checks[0].status, CheckStatus::Info);
                assert!(checks[0].detail.contains("manual poll"));
            }
            assert_eq!(statements.len(), 1, "{statements:?}");
        }

        #[test]
        fn director_inventory_checks_the_recorded_director_id_before_skipping_a_missing_member() {
            let mut conn = initialized_memory_conn();
            let (fleet, _) = create_fleet_fixture(&mut conn, "corrupt");
            conn.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
            conn.execute(
                "UPDATE fleets SET director_member_id='broken' WHERE fleet_id=?1",
                [fleet],
            )
            .unwrap();
            let error = director_panes(&conn)
                .err()
                .expect("malformed Director ID must fail");
            assert!(error.message().contains("director_member_id"), "{error}");
        }

        #[test]
        fn director_inventory_surfaces_invalid_stored_values_and_missing_active_placement() {
            for (name, corruption, field) in [
                (
                    "member status",
                    "UPDATE members SET status='broken' WHERE member_id=?1",
                    Some("members.status"),
                ),
                (
                    "column side",
                    "UPDATE member_placements SET column_side='broken' WHERE member_id=?1",
                    Some("member_placements.column_side"),
                ),
                (
                    "coding agent",
                    "UPDATE member_placements SET coding_agent='broken' WHERE member_id=?1",
                    Some("member_placements.coding_agent"),
                ),
                (
                    "missing placement",
                    "DELETE FROM member_placements WHERE member_id=?1",
                    None,
                ),
            ] {
                let mut conn = initialized_memory_conn();
                let (fleet, director) = create_fleet_fixture(&mut conn, "corrupt");
                conn.execute_batch("PRAGMA ignore_check_constraints=ON")
                    .unwrap();
                conn.execute(corruption, [director]).unwrap();
                let error = director_panes(&conn)
                    .err()
                    .expect("corrupt inventory must fail");
                if let Some(expected) = field {
                    assert!(
                        matches!(&error, CafleetError::InvalidStoredValue { field, value } if field == expected && value == "broken"),
                        "{name}: {error}"
                    );
                } else {
                    assert_eq!(
                        error.message(),
                        format!(
                            "fleet {fleet} has no recorded Director placement; re-create the fleet with 'cafleet fleet create'."
                        ),
                        "{name}"
                    );
                }
            }
        }
    }

    mod member_runtime_rows {
        use crate::broker::runtime::RunStatus;
        use crate::broker::runtime::test_support::Fixture;
        use crate::cli::member::ObservationProbe;
        use crate::cli::setup::tests::*;
        use crate::runtime::observation::GateReason;
        use crate::runtime::observation::InputEligibility;
        use crate::runtime::observation::ObservationHealth;
        use crate::runtime::observation::Visibility;

        const MEMBER: i64 = 7;
        const NOW: &str = "2026-11-21T12:05:00.000000+00:00";

        fn now() -> jiff::Timestamp {
            NOW.parse().unwrap()
        }

        fn ago(seconds: u64) -> String {
            crate::time::format_utc(now().checked_sub(Duration::from_secs(seconds)).unwrap())
        }

        fn running_run() -> RunRecord {
            let mut run = Fixture::new().run;
            run.status = RunStatus::Running;
            run
        }

        fn health(
            eligibility: InputEligibility,
            degraded: bool,
            gap_open_since: Option<String>,
        ) -> ObservationHealth {
            ObservationHealth {
                visibility: if degraded {
                    Visibility::Unknown
                } else {
                    Visibility::NotVisible
                },
                eligibility,
                pending_count: 0,
                gap_count: u64::from(degraded),
                degraded,
                diagnostic: degraded.then(|| "sink_unavailable".to_owned()),
                writer_diagnostic: None,
                gap_open_since,
                geometry: None,
            }
        }

        fn sized(rows: u16, columns: u16) -> ObservationHealth {
            ObservationHealth {
                geometry: Some(crate::runtime::observation::PaneGeometry {
                    rows,
                    columns,
                    min_rows: 9,
                    min_columns: 80,
                    below_minimum: rows < 9 || columns < 80,
                }),
                ..health(InputEligibility::ComposerEmpty, false, None)
            }
        }

        #[test]
        fn member_geometry_check_reports_the_live_pane_against_the_backend_minimum() {
            type Expect = fn(i64) -> String;
            let cases: Vec<(&str, ObservationProbe, CheckStatus, Expect)> = vec![
                (
                    "a run not probed",
                    ObservationProbe::Skipped,
                    CheckStatus::Info,
                    |run| format!("run={run} geometry=unavailable"),
                ),
                (
                    "a failed probe",
                    ObservationProbe::Failed("cannot connect to the runner".into()),
                    CheckStatus::Info,
                    |run| format!("run={run} geometry=unavailable"),
                ),
                (
                    "an answer before the child started",
                    ObservationProbe::Answered(None),
                    CheckStatus::Info,
                    |run| format!("run={run} geometry=unavailable"),
                ),
                (
                    "a profile without geometry",
                    ObservationProbe::Answered(Some(health(
                        InputEligibility::ComposerEmpty,
                        false,
                        None,
                    ))),
                    CheckStatus::Info,
                    |run| format!("run={run} geometry=unavailable"),
                ),
                (
                    "a pane below the minimum",
                    ObservationProbe::Answered(Some(sized(5, 40))),
                    CheckStatus::Warn,
                    |run| {
                        format!(
                            "run={run} rows=5 columns=40 below the codex minimum 9x80; previews shorten or hold until the pane grows"
                        )
                    },
                ),
                (
                    "a pane at the minimum",
                    ObservationProbe::Answered(Some(sized(9, 80))),
                    CheckStatus::Ok,
                    |run| format!("run={run} rows=9 columns=80"),
                ),
            ];
            let run = running_run();
            assert_eq!(run.backend, "codex", "the fixture run is a codex run");
            for (name, probe, expected_status, detail) in cases {
                let check = member_geometry_check(MEMBER, &run, &probe);
                assert_eq!(check.name, format!("member.{MEMBER}.geometry"), "{name}");
                assert_eq!(check.status, expected_status, "{name}");
                assert_eq!(check.detail, detail(run.run_id), "{name}");
            }
        }

        #[test]
        fn director_geometry_check_reports_the_sample_against_the_director_minimum() {
            const FLEET: i64 = 4;
            const DIRECTOR: i64 = 11;
            let minimum = crate::runtime::TerminalSize { rows: 9, cols: 80 };
            for (name, sample, expected_status, detail) in [
                (
                    "a sample with too few rows",
                    crate::runtime::TerminalSize { rows: 8, cols: 120 },
                    CheckStatus::Warn,
                    "director=11 rows=8 columns=120 below the claude minimum 9x80; Director previews shorten or hold until the pane grows",
                ),
                (
                    "a sample with too few columns",
                    crate::runtime::TerminalSize { rows: 40, cols: 79 },
                    CheckStatus::Warn,
                    "director=11 rows=40 columns=79 below the claude minimum 9x80; Director previews shorten or hold until the pane grows",
                ),
                (
                    "a sample at the minimum",
                    crate::runtime::TerminalSize { rows: 9, cols: 80 },
                    CheckStatus::Ok,
                    "director=11 rows=9 columns=80",
                ),
            ] {
                let check = director_geometry_check(FLEET, DIRECTOR, "claude", sample, minimum);
                assert_eq!(
                    check.name,
                    format!("fleet.{FLEET}.director.geometry"),
                    "{name}"
                );
                assert_eq!(check.status, expected_status, "{name}");
                assert_eq!(check.detail, detail, "{name}");
            }
        }

        fn hint(database: Option<&str>) -> String {
            let suffix = database.map_or(String::new(), |url| format!(" --database-url {url}"));
            format!(
                "inspect with `cafleet member show {MEMBER} --json{suffix}`; if it does not recover, run `cafleet member delete {MEMBER}{suffix}` and create a replacement member"
            )
        }

        #[test]
        fn doctor_recovery_commands_round_trip_the_explicit_database_as_one_shell_word() {
            let default_url = crate::config::default_database_url().unwrap();
            let run = running_run();
            let probe = ObservationProbe::Failed("probe unavailable".into());
            for (name, database) in [
                ("omitted", None),
                ("explicit default", Some(default_url.as_str())),
                ("space", Some("sqlite:////tmp/team A/fleet.db")),
                ("apostrophe", Some("sqlite:////tmp/O'Brien/fleet.db")),
            ] {
                let check = member_runtime_check(MEMBER, &run, &probe, now(), database);
                let parts: Vec<_> = check.detail.split('`').collect();
                assert_eq!(parts.len(), 5, "{name}: {}", check.detail);
                let id = MEMBER.to_string();
                for (command, mut expected) in [
                    (parts[1], vec!["cafleet", "member", "show", &id, "--json"]),
                    (parts[3], vec!["cafleet", "member", "delete", &id]),
                ] {
                    if let Some(url) = database {
                        expected.extend(["--database-url", url]);
                    }
                    let output = std::process::Command::new("sh")
                        .args(["-c", &format!(r#"set -- {command}; printf '%s\000' "$@""#)])
                        .output()
                        .unwrap();
                    assert!(
                        output.status.success(),
                        "{name}: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    let stdout = String::from_utf8(output.stdout).unwrap();
                    assert_eq!(
                        stdout.split_terminator('\0').collect::<Vec<_>>(),
                        expected,
                        "{name}: {command}"
                    );
                }
            }
        }

        #[test]
        fn doctor_gap_error_age_is_30_seconds() {
            assert_eq!(DOCTOR_GAP_ERROR_AGE, Duration::from_secs(30));
        }

        #[test]
        fn doctor_gap_age_preserves_nanoseconds_and_floors_future_starts() {
            let cases = [
                (
                    "exact threshold",
                    "2017-01-01T00:00:00Z",
                    "2017-01-01T00:00:30Z",
                    Duration::from_secs(30),
                    CheckStatus::Warn,
                ),
                (
                    "one nanosecond over",
                    "2017-01-01T00:00:00Z",
                    "2017-01-01T00:00:30.000000001Z",
                    Duration::new(30, 1),
                    CheckStatus::Error,
                ),
                (
                    "future start",
                    "2017-01-01T00:00:31Z",
                    "2017-01-01T00:00:30Z",
                    Duration::ZERO,
                    CheckStatus::Warn,
                ),
                (
                    "normalized leap second",
                    "2016-12-31T23:59:60Z",
                    "2017-01-01T00:00:30Z",
                    Duration::from_secs(31),
                    CheckStatus::Error,
                ),
            ];
            let run = running_run();
            for (name, since, sampled_at, age, status) in cases {
                let now = sampled_at.parse().unwrap();
                let health = health(
                    InputEligibility::Hold(GateReason::Gap),
                    true,
                    Some(since.into()),
                );
                health.validate().unwrap();
                assert_eq!(gap_age(since, now), age, "{name}");
                let probe = ObservationProbe::Answered(Some(health));
                let check = member_runtime_check(MEMBER, &run, &probe, now, None);
                assert_eq!(check.status, status, "{name}");
                assert_eq!(
                    check.detail.contains(&format!("gap_open_since={since}")),
                    status == CheckStatus::Error,
                    "{name}"
                );
            }
        }

        #[test]
        fn member_runtime_check_applies_the_first_matching_situation() {
            const GAP: InputEligibility = InputEligibility::Hold(GateReason::Gap);
            type Expect = fn(i64) -> String;
            let cases: Vec<(&str, RunStatus, ObservationProbe, CheckStatus, Expect)> = vec![
                (
                    "a starting run is not probed",
                    RunStatus::Starting,
                    ObservationProbe::Skipped,
                    CheckStatus::Info,
                    |run| format!("run={run} status=starting: not probed"),
                ),
                (
                    "a prepared run is not probed",
                    RunStatus::Prepared,
                    ObservationProbe::Skipped,
                    CheckStatus::Info,
                    |run| format!("run={run} status=prepared: not probed"),
                ),
                (
                    "a recovering run is not probed",
                    RunStatus::Recovering,
                    ObservationProbe::Skipped,
                    CheckStatus::Info,
                    |run| format!("run={run} status=recovering: not probed"),
                ),
                (
                    "a failed probe",
                    RunStatus::Running,
                    ObservationProbe::Failed("cannot connect to the runner".into()),
                    CheckStatus::Error,
                    |run| {
                        format!(
                            "run={run} health probe failed: cannot connect to the runner; {}",
                            hint(None)
                        )
                    },
                ),
                (
                    "an answer before the child started",
                    RunStatus::Running,
                    ObservationProbe::Answered(None),
                    CheckStatus::Info,
                    |run| format!("run={run} observation=pending"),
                ),
                (
                    "a gap open for more than 30 s",
                    RunStatus::Running,
                    ObservationProbe::Answered(Some(health(GAP, true, Some(ago(31))))),
                    CheckStatus::Error,
                    |run| {
                        format!(
                            "run={run} observation=hold:gap diagnostic=sink_unavailable gap_open_since={}; {}",
                            ago(31),
                            hint(None)
                        )
                    },
                ),
                (
                    "a gap open for exactly 30 s",
                    RunStatus::Degraded,
                    ObservationProbe::Answered(Some(health(GAP, true, Some(ago(30))))),
                    CheckStatus::Warn,
                    |run| format!("run={run} observation=hold:gap diagnostic=sink_unavailable"),
                ),
                (
                    "a younger gap",
                    RunStatus::Running,
                    ObservationProbe::Answered(Some(health(GAP, true, Some(ago(5))))),
                    CheckStatus::Warn,
                    |run| format!("run={run} observation=hold:gap diagnostic=sink_unavailable"),
                ),
                (
                    "a terminal-fenced gap with no gap start",
                    RunStatus::Running,
                    ObservationProbe::Answered(Some(health(GAP, true, None))),
                    CheckStatus::Warn,
                    |run| format!("run={run} observation=hold:gap diagnostic=sink_unavailable"),
                ),
                (
                    "an empty composer",
                    RunStatus::Running,
                    ObservationProbe::Answered(Some(health(
                        InputEligibility::ComposerEmpty,
                        false,
                        None,
                    ))),
                    CheckStatus::Ok,
                    |run| format!("run={run} observation=composer_empty"),
                ),
                (
                    "an undegraded hold",
                    RunStatus::Running,
                    ObservationProbe::Answered(Some(health(
                        InputEligibility::Hold(GateReason::Interaction),
                        false,
                        None,
                    ))),
                    CheckStatus::Ok,
                    |run| format!("run={run} observation=hold:interaction"),
                ),
            ];
            let mut run = Fixture::new().run;
            for (name, status, probe, expected_status, detail) in cases {
                run.status = status;
                let check = member_runtime_check(MEMBER, &run, &probe, now(), None);
                assert_eq!(check.name, format!("member.{MEMBER}.runtime"), "{name}");
                assert_eq!(check.status, expected_status, "{name}");
                assert_eq!(check.detail, detail(run.run_id), "{name}");
            }
        }

        #[test]
        fn member_runtime_check_names_a_non_default_database_in_every_hint_command() {
            const URL: &str = "sqlite:///tmp/cafleet-doctor/registry.db";
            let run = running_run();
            for probe in [
                ObservationProbe::Failed("cannot connect to the runner".into()),
                ObservationProbe::Answered(Some(health(
                    InputEligibility::Hold(GateReason::Gap),
                    true,
                    Some(ago(31)),
                ))),
            ] {
                let check = member_runtime_check(MEMBER, &run, &probe, now(), Some(URL));
                assert_eq!(check.status, CheckStatus::Error);
                assert!(
                    check.detail.ends_with(&format!("; {}", hint(Some(URL)))),
                    "{}",
                    check.detail
                );
            }
        }
    }

    fn install_for_probe(probe: &FakeProbe, agent: CodingAgent) {
        let home = probe.home_dir().unwrap();
        let paths = agent_paths(&|name| probe.env_var(name), &home, agent).unwrap();
        install_agent(agent, &paths, &mut std::io::sink()).unwrap();
    }

    fn settings(home: &Path) -> Settings {
        Settings::for_database(&home.join("registry.db"))
    }

    #[test]
    fn parser_uses_enum_choices_and_supports_repeated_multi_value_selection() {
        let Command::Setup(args) = CliArgs::try_parse_from([
            "cafleet",
            "setup",
            "--coding-agent",
            "opencode",
            "claude",
            "--coding-agent",
            "claude",
        ])
        .unwrap()
        .command
        else {
            panic!("setup command")
        };
        assert_eq!(
            args.coding_agent,
            [
                CodingAgent::Opencode,
                CodingAgent::Claude,
                CodingAgent::Claude
            ]
        );
    }

    #[test]
    fn setup_prepares_the_database_before_the_first_asset_failure() {
        let home = tempfile::tempdir().unwrap();
        let settings = settings(home.path());
        prepare_database(&settings).unwrap();
        let error = install_selected(
            &[],
            &|name| Ok((name == "CODEX_HOME").then(|| "relative".into())),
            home.path(),
        )
        .unwrap_err();
        assert!(error.message().contains("CODEX_HOME"));
        let conn = crate::db::connect(&settings.database_url).unwrap();
        crate::db::classify_selected_schema(&conn, &settings.database_url)
            .require_current()
            .unwrap();
        assert!(!home.path().join(".codex/skills").exists());
        assert!(!home.path().join(".config/opencode").exists());
    }

    #[test]
    fn selected_installation_ignores_unrelated_configuration_and_is_repeatable() {
        let home = tempfile::tempdir().unwrap();
        for _ in 0..2 {
            install_selected(
                &[CodingAgent::Claude, CodingAgent::Claude],
                &|name| Ok((name != "CLAUDE_CONFIG_DIR").then(|| "relative".into())),
                home.path(),
            )
            .unwrap();
            assert!(
                !home.path().join(".codex").exists(),
                "the unselected Codex installation stays absent"
            );
        }
    }

    #[test]
    fn default_setup_resolves_each_registered_backend_and_refreshes_installed_skills() {
        let home = tempfile::tempdir().unwrap();
        let shared = home.path().join("shared");
        let target = shared.join("skills/cafleet/SKILL.md");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"previous installed copy").unwrap();
        let observed = std::cell::RefCell::new(Vec::new());
        install_selected(
            &[],
            &|name| {
                observed.borrow_mut().push(name.to_owned());
                Ok((name == "CODEX_HOME").then(|| shared.to_str().unwrap().to_owned()))
            },
            home.path(),
        )
        .unwrap();
        let expected = CodingAgent::all()
            .iter()
            .map(|backend| backend.config_variable())
            .collect::<Vec<_>>();
        assert_eq!(observed.into_inner(), expected);
        for (path, bytes) in crate::assets::skill_files(&shared.join("skills")) {
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{}", path.display());
        }
    }

    #[test]
    fn setup_refuses_a_database_url_it_cannot_prepare_as_a_cafleet_file() {
        enum Url {
            Literal(&'static str),
            ForeignFile(&'static [u8]),
        }
        struct Case {
            name: &'static str,
            url: Url,
        }
        let cases = [
            Case {
                name: "an empty path",
                url: Url::Literal("sqlite:///"),
            },
            Case {
                name: "the special memory name",
                url: Url::Literal("sqlite:///:memory:"),
            },
            Case {
                name: "a file SQLite reports as not a database",
                url: Url::ForeignFile(b"not a sqlite database file\n"),
            },
        ];
        for case in cases {
            let name = case.name;
            let home = tempfile::tempdir().unwrap();
            let (settings, expected, foreign) = match case.url {
                Url::Literal(url) => (
                    Settings::new(Some(url.into())).unwrap(),
                    "database URL has no file path".to_owned(),
                    None,
                ),
                Url::ForeignFile(bytes) => {
                    let path = home.path().join("foreign.db");
                    std::fs::write(&path, bytes).unwrap();
                    (
                        Settings::for_database(&path),
                        format!(
                            "database format is incompatible at '{}'; choose an empty database path and run 'cafleet setup'.",
                            path.display()
                        ),
                        Some((path, bytes)),
                    )
                }
            };
            let error = prepare_database(&settings).expect_err(name);
            assert_eq!(error.message(), expected, "{name}");
            assert_eq!(error.exit_code(), 1, "{name}");
            if let Some((path, bytes)) = foreign {
                assert_eq!(
                    std::fs::read(path).unwrap(),
                    bytes,
                    "{name}: bytes unchanged"
                );
            }
        }
    }

    #[test]
    fn refused_wal_databases_and_sidecars_remain_byte_identical_with_a_held_reader() {
        for mutation in [
            "PRAGMA application_id=1128351297",
            "UPDATE cafleet_database SET cafleet_version='0.0.0'",
        ] {
            let home = tempfile::tempdir().unwrap();
            let settings = settings(home.path());
            prepare_database(&settings).unwrap();
            let conn = crate::db::connect(&settings.database_url).unwrap();
            let reader = crate::db::test_support::HeldWalReader::new(conn, mutation);
            let path = crate::db::database_path(&settings.database_url).unwrap();
            let error = run(
                &settings,
                SetupArgs {
                    coding_agent: vec![],
                },
            )
            .unwrap_err();
            assert_eq!(error.exit_code(), 1, "{mutation}");
            assert_eq!(
                error.message(),
                crate::db::incompatible_format(path).message(),
                "{mutation}"
            );
            reader.assert_unchanged(mutation);
            reader.rollback();
        }
    }
    #[test]
    fn setup_preserves_prior_version_wal_with_older_reader() {
        let fixture = crate::db::test_support::PriorVersionWal::new();
        let settings = Settings::for_database(&fixture.path);
        let home = fixture.path.parent().unwrap().to_str().unwrap();
        let mut environment = vec![("HOME", home), ("XDG_CONFIG_HOME", home)];
        environment.extend(
            CodingAgent::all()
                .iter()
                .map(|agent| (agent.config_variable(), home)),
        );
        let (output, _) =
            crate::cli::test_support::isolated_cli_with(&settings, &["setup"], &[], &environment);
        let expected = crate::db::incompatible_format(fixture.path.to_str().unwrap());
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!("Error: {expected}\n")
        );
        fixture.assert_unchanged();
    }

    #[test]
    fn setup_rejects_unknown_options_positionals_and_agent_values() {
        let cases: &[(&[&str], ErrorKind, &str)] = &[
            (&["setup", "extra"], ErrorKind::UnknownArgument, "extra"),
            (
                &["setup", "--unknown"],
                ErrorKind::UnknownArgument,
                "--unknown",
            ),
            (
                &["setup", "--coding-agent", "python"],
                ErrorKind::InvalidValue,
                "python",
            ),
            (
                &["setup", "--coding-agent", "claude", "extra"],
                ErrorKind::InvalidValue,
                "extra",
            ),
        ];
        for (args, kind, input) in cases {
            assert_error(args, *kind, input);
        }
    }

    /// Every backend on `PATH` or none, with `invalid` (when given) set to a relative path.
    fn probe(home: &Path, executable: bool, invalid: Option<&str>) -> FakeProbe {
        let mut probe = FakeProbe::installed(home);
        if !executable {
            probe.binaries.clear();
        }
        match invalid {
            Some(name) => probe.with_env(name, "relative"),
            None => probe,
        }
    }

    fn find<'a>(checks: &'a [Check], name: &str) -> &'a Check {
        checks
            .iter()
            .find(|check| check.name == name)
            .expect("every diagnostic has its stable name")
    }

    fn checks_for(probe: &dyn SpawnProbe) -> Vec<Check> {
        agent_checks(&resolve_backends(probe))
    }

    #[test]
    fn doctor_renders_every_status_in_text_and_json_and_fails_only_for_errors() {
        let cases = [
            (CheckStatus::Ok, "ok", false),
            (CheckStatus::Info, "info", false),
            (CheckStatus::Warn, "warn", false),
            (CheckStatus::Error, "error", true),
        ];
        for (status, name, fails) in cases {
            let report = Report {
                checks: vec![Check::new("probe", status, "detail")],
            };
            assert_eq!(report.has_errors(), fails, "{name}");
            assert_eq!(
                render(&report, Mode::Text),
                format!("{name} probe: detail"),
                "{name}"
            );
            assert_eq!(
                render(&report, Mode::Json),
                format!(r#"[{{"name":"probe","status":"{name}","detail":"detail"}}]"#),
                "{name}"
            );
        }
    }

    #[test]
    fn doctor_reads_home_once_and_discovers_executables_even_when_home_fails() {
        use std::cell::{Cell, RefCell};

        struct Reads {
            home: Result<PathBuf, CafleetError>,
            homes: Cell<usize>,
            variables: RefCell<Vec<String>>,
            binaries: RefCell<Vec<String>>,
        }

        impl SpawnProbe for Reads {
            fn home_dir(&self) -> Result<PathBuf, CafleetError> {
                self.homes.set(self.homes.get() + 1);
                self.home.clone()
            }

            fn env_var(&self, name: &str) -> Result<Option<String>, CafleetError> {
                self.variables.borrow_mut().push(name.into());
                Ok(None)
            }

            fn resolve_binary(&self, name: &str) -> Option<PathBuf> {
                self.binaries.borrow_mut().push(name.into());
                Some(Path::new("/fixture/bin").join(name))
            }
        }

        let home = tempfile::tempdir().unwrap();
        let cases = [
            ("available", Ok(home.path().to_path_buf())),
            ("missing", Err(CafleetError::App("HOME missing".into()))),
        ];
        for (case, result) in cases {
            let probe = Reads {
                home: result,
                homes: Cell::new(0),
                variables: RefCell::default(),
                binaries: RefCell::default(),
            };
            let checks = checks_for(&probe);
            assert_eq!(probe.homes.get(), 1, "{case}");
            let agents = CodingAgent::all();
            assert_eq!(
                probe.binaries.into_inner(),
                agents.iter().map(|agent| agent.name()).collect::<Vec<_>>(),
                "{case}"
            );
            let variables = probe.variables.into_inner();
            if probe.home.is_ok() {
                assert_eq!(
                    variables,
                    agents
                        .iter()
                        .map(|agent| agent.config_variable())
                        .collect::<Vec<_>>(),
                    "{case}"
                );
            } else {
                assert!(variables.is_empty(), "{case}");
                for agent in agents {
                    let name = agent.name();
                    for suffix in ["configuration", "executable", "skills"] {
                        find(&checks, &format!("{name}.{suffix}"));
                    }
                }
                for row in checks {
                    let (status, detail) = if row.name.ends_with(".configuration") {
                        (CheckStatus::Error, "HOME missing".to_owned())
                    } else if let Some(agent) = row.name.strip_suffix(".executable") {
                        (CheckStatus::Ok, format!("{agent} is on PATH"))
                    } else {
                        (
                            CheckStatus::Info,
                            "unavailable: configuration failed: HOME missing".to_owned(),
                        )
                    };
                    assert_eq!(row.status, status, "{case} {}", row.name);
                    assert_eq!(row.detail, detail, "{case} {}", row.name);
                }
            }
        }
    }

    #[test]
    fn doctor_checks_backends_in_registry_order() {
        let home = tempfile::tempdir().unwrap();
        let probe = probe(home.path(), false, None);
        let checks = checks_for(&probe);
        let agents = checks
            .iter()
            .filter_map(|check| check.name.strip_suffix(".configuration"))
            .collect::<Vec<_>>();
        let expected = CodingAgent::all()
            .iter()
            .map(|agent| agent.name())
            .collect::<Vec<_>>();
        assert_eq!(agents, expected);
    }

    #[test]
    fn doctor_reports_a_modified_installed_skill() {
        let home = tempfile::tempdir().unwrap();
        let probe = probe(home.path(), true, None);
        let skills = home.path().join(".claude/skills");
        let row = || {
            let checks = checks_for(&probe);
            let row = find(&checks, "claude.skills");
            (row.status, row.detail.clone())
        };
        assert_eq!(
            row(),
            (
                CheckStatus::Warn,
                format!(
                    "skills not installed at {}; run 'cafleet setup --coding-agent claude'",
                    skills.display()
                )
            )
        );
        install_for_probe(&probe, CodingAgent::Claude);
        assert_eq!(row(), (CheckStatus::Ok, skills.display().to_string()));
        let (relative, _) = crate::assets::SKILLS[0];
        let modified = skills.join(relative);
        std::fs::write(&modified, "modified").unwrap();
        assert_eq!(
            row(),
            (
                CheckStatus::Error,
                format!(
                    "{}: differs from the embedded copy; run 'cafleet setup --coding-agent claude'",
                    modified.display()
                )
            )
        );
    }

    #[test]
    fn independent_failures_keep_executable_discovery_and_mark_dependent_checks_unavailable() {
        let home = tempfile::tempdir().unwrap();
        let probe = probe(home.path(), false, Some("OPENCODE_CONFIG_DIR"));
        let checks = checks_for(&probe);
        let cause = "OPENCODE_CONFIG_DIR must be an absolute path (got 'relative')";
        let configuration = find(&checks, "opencode.configuration");
        assert_eq!(configuration.status, CheckStatus::Error);
        assert_eq!(configuration.detail, cause);
        let executable = find(&checks, "opencode.executable");
        assert_eq!(executable.status, CheckStatus::Info);
        assert_eq!(
            executable.detail,
            "opencode is optional and absent from PATH"
        );
        let cases = [
            "opencode.preset.cafleet",
            "opencode.preset",
            "opencode.extension",
            "opencode.skills",
        ];
        for name in cases {
            let check = find(&checks, name);
            assert_eq!(check.status, CheckStatus::Info, "{name}");
            assert_eq!(
                check.detail,
                format!("unavailable: configuration failed: {cause}"),
                "{name}"
            );
        }
        for name in ["claude.skills", "codex.skills"] {
            let check = find(&checks, name);
            assert_eq!(check.status, CheckStatus::Info, "{name}");
            assert_eq!(check.detail, "unavailable: executable is absent", "{name}");
        }
        assert_eq!(
            find(&checks, "claude.configuration").status,
            CheckStatus::Ok
        );
    }

    #[derive(Clone, Copy)]
    enum PresetDetail {
        Path,
        ReadError,
    }

    #[test]
    fn opencode_preset_checks_follow_catalog_order_and_report_each_preset_state() {
        use PresetDetail::*;
        const FILES: [&str; 2] = ["cafleet.md", "cafleet-ask.md"];
        for (installed, expected) in [
            ([true, false], [("ok", Path), ("error", ReadError)]),
            ([false, true], [("error", ReadError), ("ok", Path)]),
        ] {
            let context = format!("installed={installed:?}");
            let home = tempfile::tempdir().unwrap();
            let agents = home.path().join(".config/opencode/agents");
            std::fs::create_dir_all(&agents).unwrap();
            for (file, present) in FILES.iter().zip(installed) {
                if present {
                    std::fs::write(agents.join(file), "preset").unwrap();
                }
            }
            let probe = probe(home.path(), true, None);
            let checks = checks_for(&probe);
            let names = checks
                .iter()
                .map(|check| check.name.as_str())
                .collect::<Vec<_>>();
            let position = names
                .iter()
                .position(|name| *name == "opencode.executable")
                .unwrap();
            assert_eq!(
                names[position + 1..position + 5],
                [
                    "opencode.preset.cafleet",
                    "opencode.preset",
                    "opencode.extension",
                    "opencode.skills"
                ],
                "{context}"
            );
            for ((check, file), (status, detail)) in checks[position + 1..position + 3]
                .iter()
                .zip(FILES)
                .zip(expected)
            {
                assert_eq!(check.status.as_str(), status, "{context} {}", check.name);
                let path = agents.join(file).display().to_string();
                match detail {
                    Path => assert_eq!(check.detail, path, "{context}"),
                    ReadError => {
                        let cause = check
                            .detail
                            .strip_prefix(&format!("{path}: "))
                            .and_then(|rest| {
                                rest.strip_suffix("; run 'cafleet setup --coding-agent opencode'")
                            })
                            .unwrap_or_else(|| panic!("{context}: {}", check.detail));
                        assert!(!cause.is_empty(), "{context}");
                    }
                }
            }
        }
    }

    enum ExtensionState {
        Installed,
        Plugin(Option<&'static str>),
        Record,
    }

    fn assert_extension_check(
        check: &Check,
        state: &ExtensionState,
        agent: &str,
        plugin: &Path,
        record: &Path,
        context: &str,
    ) {
        let fix = format!("; run 'cafleet setup --coding-agent {agent}'");
        match state {
            ExtensionState::Installed => {
                assert_eq!(check.status, CheckStatus::Ok, "{context}: {}", check.detail);
                assert_eq!(check.detail, plugin.display().to_string(), "{context}");
            }
            ExtensionState::Plugin(expected) => {
                assert_eq!(
                    check.status,
                    CheckStatus::Error,
                    "{context}: {}",
                    check.detail
                );
                let cause = check
                    .detail
                    .strip_prefix(&format!("{}: ", plugin.display()))
                    .and_then(|rest| rest.strip_suffix(&fix))
                    .unwrap_or_else(|| panic!("{context}: {}", check.detail));
                match expected {
                    Some(expected) => assert_eq!(cause, *expected, "{context}"),
                    None => assert!(!cause.is_empty(), "{context}"),
                }
            }
            ExtensionState::Record => {
                assert_eq!(
                    check.status,
                    CheckStatus::Error,
                    "{context}: {}",
                    check.detail
                );
                let cause = check
                    .detail
                    .strip_prefix(&format!("{}: ", record.display()))
                    .and_then(|rest| rest.strip_suffix(&fix))
                    .unwrap_or_else(|| panic!("{context}: {}", check.detail));
                assert!(!cause.is_empty(), "{context}");
            }
        }
    }

    #[test]
    fn opencode_extension_check_reports_each_plugin_and_record_state() {
        type Mutation = fn(&Path, &Path);
        let cases: [(&str, Mutation, ExtensionState); 7] = [
            ("installed", |_, _| {}, ExtensionState::Installed),
            (
                "missing plugin",
                |plugin, _| std::fs::remove_file(plugin).unwrap(),
                ExtensionState::Plugin(None),
            ),
            (
                "tampered plugin",
                |plugin, _| std::fs::write(plugin, "tampered").unwrap(),
                ExtensionState::Plugin(Some("differs from the embedded copy")),
            ),
            (
                "missing record",
                |_, record| std::fs::remove_file(record).unwrap(),
                ExtensionState::Record,
            ),
            (
                "record names a missing file",
                |_, record| std::fs::write(record, "/nonexistent/cafleet\n").unwrap(),
                ExtensionState::Record,
            ),
            (
                "record names a file that is not executable",
                |_, record| {
                    let plain = record.with_file_name("not-executable");
                    std::fs::write(&plain, "plain").unwrap();
                    std::fs::write(record, format!("{}\n", plain.display())).unwrap();
                },
                ExtensionState::Record,
            ),
            (
                "empty record",
                |_, record| std::fs::write(record, "").unwrap(),
                ExtensionState::Record,
            ),
        ];
        for (context, mutate, state) in &cases {
            let home = tempfile::tempdir().unwrap();
            let probe = probe(home.path(), true, None);
            install_for_probe(&probe, CodingAgent::Opencode);
            let plugins = home.path().join(".config/opencode/plugins");
            let plugin = plugins.join("cafleet.ts");
            let record = plugins.join("cafleet.executable");
            mutate(&plugin, &record);
            let checks = checks_for(&probe);
            assert_extension_check(
                find(&checks, "opencode.extension"),
                state,
                "opencode",
                &plugin,
                &record,
                context,
            );
        }
    }

    #[test]
    fn opencode_extension_check_is_unavailable_without_the_executable_or_configuration() {
        let home = tempfile::tempdir().unwrap();
        let absent = probe(home.path(), false, None);
        install_for_probe(&absent, CodingAgent::Opencode);
        let check = find(&checks_for(&absent), "opencode.extension")
            .detail
            .clone();
        assert_eq!(check, "unavailable: executable is absent");
        let invalid = probe(home.path(), true, Some("OPENCODE_CONFIG_DIR"));
        let checks = checks_for(&invalid);
        let check = find(&checks, "opencode.extension");
        assert_eq!(check.status, CheckStatus::Info);
        assert!(
            check
                .detail
                .starts_with("unavailable: configuration failed: "),
            "{}",
            check.detail
        );
    }

    mod doctor_summary {
        use crate::broker::runtime::test_support::assert_key_order;
        use crate::cli::setup::tests::*;
        use crate::multiplexer::MuxBackend;
        use crate::multiplexer::caller::CallerMux;
        use crate::multiplexer::caller::CallerPane;
        use crate::multiplexer::caller::Refusal;
        use crate::multiplexer::caller::SharedServer;
        use crate::multiplexer::caller::shared_server_message;
        use crate::multiplexer::caller::unset_message;
        use crate::multiplexer::caller::unverified_message;
        use crate::runtime::test_support::FixtureProcessTable;
        use rusqlite::Connection;
        use serde_json::Value;
        use serde_json::json;

        const TMUX_SOCKET: &str = "/tmp/tmux-1000/default";

        fn main_pane() -> MultiplexerContext {
            MultiplexerContext {
                session: "main".into(),
                window_id: "@1".into(),
                pane_id: "%1".into(),
            }
        }

        fn verified_caller() -> CallerReading {
            CallerReading::Resolved {
                name: "tmux",
                server: TMUX_SOCKET.to_string(),
                pane: Ok(PaneReading::Verified {
                    variable: "TMUX_PANE",
                    context: main_pane(),
                }),
            }
        }

        fn codex_daemon() -> SharedServer {
            SharedServer {
                label: "codex app-server".to_string(),
                pid: 407596,
            }
        }

        fn unverified_detail() -> String {
            unverified_message(
                &CallerPane {
                    variable: "TMUX_PANE",
                    pane: "%3".to_string(),
                },
                &Refusal::PaneNotAncestor { pane_pid: 405228 },
                &CallerMux {
                    backend: MuxBackend::Tmux,
                    server: TMUX_SOCKET.to_string(),
                    mux: MuxBackend::Tmux.for_server(
                        TMUX_SOCKET,
                        crate::multiplexer::test_support::FakeRunner::without_binaries(),
                    ),
                },
            )
        }

        const NO_MULTIPLEXER: &str = "no supported multiplexer detected: neither HERDR_ENV nor TMUX is set; run cafleet inside a tmux or herdr session";
        const PANE_READ_FAILURE: &str = "tmux command failed: server exited unexpectedly";

        fn named_row<'a>(rows: &'a [String], name: &str) -> &'a str {
            let matching = rows
                .iter()
                .filter(|line| row_name(line) == name)
                .collect::<Vec<_>>();
            assert_eq!(matching.len(), 1, "{name}: {rows:?}");
            matching[0]
        }

        const CHILD_CONFIG: &str = "CAFLEET_TEST_DOCTOR";
        const CHILD_STDOUT_MARKER: &str = "cafleet-doctor-child-stdout-begins";
        const CHILD_ANCESTOR: i64 = 4242;

        struct Scenario {
            home: tempfile::TempDir,
            database: PathBuf,
            caller: fn() -> CallerReading,
            executables: Vec<&'static str>,
            environment: Vec<(&'static str, String)>,
        }

        impl Scenario {
            fn new() -> Self {
                let home = crate::runtime::test_support::short_tempdir();
                let database = home.path().join("absent.db");
                Self {
                    home,
                    database,
                    caller: verified_caller,
                    executables: Vec::new(),
                    environment: Vec::new(),
                }
            }

            fn path(&self, name: &str) -> PathBuf {
                self.home.path().join(name)
            }

            fn config(&self, agent: CodingAgent) -> String {
                self.path(agent.name()).display().to_string()
            }

            fn connect(&mut self) -> Connection {
                let conn = crate::db::test_support::initialized_file_conn(&self.home);
                self.database = PathBuf::from(conn.path().unwrap());
                conn
            }

            fn executable(&mut self, name: &'static str) {
                self.executables.push(name);
            }

            fn probe(&self) -> FakeProbe {
                let mut probe = FakeProbe::installed(self.home.path());
                probe.binaries = self
                    .executables
                    .iter()
                    .map(|name| (name.to_string(), self.path("bin").join(name)))
                    .collect();
                for agent in CodingAgent::all() {
                    probe = probe.with_env(agent.config_variable(), &self.config(*agent));
                }
                for (name, value) in &self.environment {
                    probe = probe.with_env(name, value);
                }
                probe
            }

            fn report(&self) -> Report {
                let settings = Settings::for_database(&self.database);
                let probe = self.probe();
                gather(&DoctorInputs {
                    caller: &self.caller,
                    settings: &settings,
                    probe: &probe,
                })
            }

            fn rows(&self, code: i32) -> Vec<String> {
                let views = self.views();
                views.assert_exit(code);
                views.text
            }

            fn views(&self) -> Views {
                let report = self.report();
                let views = Views {
                    code: if report.has_errors() { 1 } else { 0 },
                    text: render(&report, Mode::Text)
                        .lines()
                        .map(str::to_owned)
                        .collect(),
                    json: serde_json::from_str(&render(&report, Mode::Json)).unwrap(),
                };
                assert_views_agree(&views);
                views
            }
        }

        struct Views {
            code: i32,
            text: Vec<String>,
            json: Value,
        }

        impl Views {
            fn row(&self, prefix: &str) -> &str {
                let rows = self
                    .text
                    .iter()
                    .filter(|line| line.starts_with(prefix))
                    .collect::<Vec<_>>();
                assert_eq!(rows.len(), 1, "{prefix}: {:?}", self.text);
                rows[0]
            }

            fn assert_exit(&self, code: i32) {
                assert_eq!(self.code, code, "{:?}", self.text);
            }
        }

        fn row_name(line: &str) -> &str {
            line.split_once(' ')
                .and_then(|(_, rest)| rest.split_once(": "))
                .map(|(name, _)| name)
                .unwrap_or_else(|| panic!("STATUS NAME: DETAIL row: {line}"))
        }

        fn status_lines(entries: &[Value], name_key: &str) -> Vec<String> {
            entries
                .iter()
                .map(|entry| {
                    format!(
                        "{} {}: {}",
                        entry["status"].as_str().unwrap(),
                        entry[name_key].as_str().unwrap(),
                        entry["detail"]
                            .as_str()
                            .unwrap()
                            .replace('\n', "\\n")
                            .replace('\r', "\\r")
                    )
                })
                .collect()
        }

        fn assert_views_agree(views: &Views) {
            for line in &views.text {
                let name = row_name(line);
                assert!(
                    ["multiplexer", "database"].contains(&name)
                        || (name.contains('.') && !name.starts_with("member_runtime")),
                    "doctor prints only environment check rows: {line}"
                );
            }
            let checks = views.json.as_array().unwrap();
            for entry in checks {
                assert_key_order(entry, &["name", "status", "detail"]);
            }
            assert_eq!(
                status_lines(checks, "name"),
                views.text,
                "the JSON array holds exactly the text rows in check order"
            );
        }

        #[test]
        #[ignore = "owned doctor subprocess entry"]
        fn doctor_child() {
            let config: Value =
                serde_json::from_str(&std::env::var(CHILD_CONFIG).expect("explicit doctor child"))
                    .unwrap();
            let settings = Settings::for_database(Path::new(config["database"].as_str().unwrap()));
            let argv = std::iter::once("cafleet").chain(
                config["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|arg| arg.as_str().unwrap()),
            );
            let Command::Doctor(args) = CliArgs::try_parse_from(argv).unwrap().command else {
                panic!("doctor command");
            };
            let own = i64::from(std::process::id());
            let table = match config["ancestor"].as_array() {
                Some(ancestor) => {
                    let ancestor: Vec<&str> =
                        ancestor.iter().map(|arg| arg.as_str().unwrap()).collect();
                    FixtureProcessTable::new(own)
                        .process(own, CHILD_ANCESTOR, &["cafleet", "doctor"])
                        .process(CHILD_ANCESTOR, 1, &ancestor)
                }
                None => FixtureProcessTable::new(own).process(own, 1, &["cafleet", "doctor"]),
            };
            println!("{CHILD_STDOUT_MARKER}");
            match doctor_with(&settings, args, &table) {
                Ok(()) => std::process::exit(0),
                Err(error) => {
                    eprintln!("Error: {error}");
                    std::process::exit(error.exit_code());
                }
            }
        }

        /// The child's `TMUX_PANE` and the pid the tmux stub reports for pane `%1`.
        #[derive(Clone, Copy)]
        enum ChildPane {
            Own,
            Unset,
            Pid(i64),
        }

        struct Outcome {
            code: Option<i32>,
            stdout: String,
            stderr: String,
        }

        /// Runs `doctor_with` in a child whose `PATH` holds only `tmux` and the given stubs,
        /// with every backend's configuration under `home`. The child's process table records
        /// the child itself with parent 1, or with `ancestor`'s argv between the child and pid 1.
        fn doctor_process(
            home: &Path,
            database: &Path,
            stubs: &[(&str, String)],
            args: &[&str],
            ancestor: Option<&[&str]>,
            pane: ChildPane,
        ) -> Outcome {
            let bin = tempfile::tempdir().unwrap();
            // `$PPID` is the doctor child that runs the stub, so the child's own pid is the pane pid.
            let pane_pid = match pane {
                ChildPane::Pid(pid) => pid.to_string(),
                ChildPane::Own | ChildPane::Unset => "\"$PPID\"".to_owned(),
            };
            crate::coding_agent::test_support::executable_stub(
                bin.path(),
                "tmux",
                &format!(
                    "case \" $* \" in *'#{{pane_pid}}'*) printf '%%1|%s\\n' {pane_pid} ;; *' display-message '*) printf 'main|@1|%%1\\n' ;; esac"
                ),
            );
            for (name, body) in stubs {
                crate::coding_agent::test_support::executable_stub(bin.path(), name, body);
            }
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .env(
                    CHILD_CONFIG,
                    serde_json::json!({"database": database, "args": args, "ancestor": ancestor})
                        .to_string(),
                )
                .env("PATH", bin.path())
                .env("HOME", home)
                .env("TMUX", "cafleet-test,1,0")
                .env_remove("TMUX_PANE")
                .env_remove("HERDR_ENV");
            if !matches!(pane, ChildPane::Unset) {
                command.env("TMUX_PANE", "%1");
            }
            for agent in CodingAgent::all() {
                command.env(agent.config_variable(), home.join(agent.name()));
            }
            let child = crate::cli::test_support::run_test_child_with_timeout(
                &mut command,
                test_path!(doctor_child),
                Duration::from_secs(20),
            );
            let stderr = String::from_utf8(child.stderr).unwrap();
            let stdout = String::from_utf8(child.stdout).unwrap();
            let (_, output) = stdout
                .split_once(&format!("{CHILD_STDOUT_MARKER}\n"))
                .unwrap_or_else(|| panic!("{args:?}: child reached doctor: {stdout:?} {stderr}"));
            Outcome {
                code: child.status.code(),
                stdout: output.to_owned(),
                stderr,
            }
        }

        /// A home where every backend is ready, with its database and the backend stubs.
        fn healthy_home() -> (tempfile::TempDir, PathBuf, Vec<(&'static str, String)>) {
            let (scenario, _conn) = healthy_scenario();
            let stubs = scenario
                .executables
                .into_iter()
                .map(|name| (name, "exit 0".to_owned()))
                .collect();
            (scenario.home, scenario.database, stubs)
        }

        fn check_lines(stdout: &str) -> Vec<String> {
            let payload: Value = serde_json::from_str(stdout.trim_end()).unwrap();
            status_lines(payload.as_array().unwrap(), "name")
        }

        #[test]
        fn doctor_process_prints_the_json_array_rows_as_text_in_check_order() {
            let (home, database, stubs) = healthy_home();
            let run = |args: &[&str]| {
                let outcome =
                    doctor_process(home.path(), &database, &stubs, args, None, ChildPane::Own);
                assert_eq!(outcome.code, Some(0), "{}", outcome.stderr);
                assert!(outcome.stderr.is_empty(), "{}", outcome.stderr);
                outcome.stdout
            };
            let json = run(&["doctor", "--json"]);
            let text = run(&["doctor"]);
            let payload: Value = serde_json::from_str(json.trim_end()).unwrap();
            for entry in payload.as_array().unwrap() {
                assert_key_order(entry, &["name", "status", "detail"]);
            }
            let lines = check_lines(&json);
            assert!(
                lines.iter().all(|line| line.starts_with("ok ")),
                "{lines:?}"
            );
            assert_eq!(
                lines[..2],
                [
                    "ok multiplexer: tmux server=cafleet-test",
                    "ok multiplexer.caller_pane: TMUX_PANE=%1 session=main window=@1",
                ]
            );
            assert_eq!(text.lines().collect::<Vec<_>>(), lines);
        }

        #[test]
        fn doctor_process_under_a_codex_app_server_warns_on_the_caller_pane_and_exits_zero() {
            let (home, database, stubs) = healthy_home();
            let outcome = doctor_process(
                home.path(),
                &database,
                &stubs,
                &["doctor", "--json"],
                Some(&[
                    "/root/.codex/packages/app-server-daemon/releases/0.167.1-x86_64-unknown-linux-musl/bin/codex",
                    "app-server",
                    "--list",
                ]),
                ChildPane::Own,
            );
            assert_eq!(outcome.code, Some(0), "{}", outcome.stderr);
            assert_eq!(outcome.stderr, "");
            let detail = shared_server_message(&SharedServer {
                label: "codex app-server".to_string(),
                pid: CHILD_ANCESTOR,
            });
            assert_eq!(
                check_lines(&outcome.stdout)[..2],
                [
                    format!(
                        "info multiplexer: not checked: a shared codex app-server server (pid {CHILD_ANCESTOR}) supplies the caller environment"
                    ),
                    format!("warn multiplexer.caller_pane: {detail}"),
                ]
            );
        }

        fn assert_caller_pane_warning(outcome: &Outcome, detail: &str) {
            assert_eq!(outcome.code, Some(0), "{}", outcome.stderr);
            assert_eq!(outcome.stderr, "");
            assert_eq!(
                check_lines(&outcome.stdout)[..2],
                [
                    "ok multiplexer: tmux server=cafleet-test".to_owned(),
                    format!("warn multiplexer.caller_pane: {detail}"),
                ]
            );
        }

        #[test]
        fn doctor_process_with_tmux_pane_unset_warns_on_the_caller_pane_and_exits_zero() {
            let (home, database, stubs) = healthy_home();
            let outcome = doctor_process(
                home.path(),
                &database,
                &stubs,
                &["doctor", "--json"],
                None,
                ChildPane::Unset,
            );
            assert_caller_pane_warning(&outcome, &unset_message(MuxBackend::Tmux));
        }

        #[test]
        fn doctor_process_with_a_non_ancestor_pane_warns_unverified_and_exits_zero() {
            const STRANGER: i64 = 405228;
            let (home, database, stubs) = healthy_home();
            let outcome = doctor_process(
                home.path(),
                &database,
                &stubs,
                &["doctor", "--json"],
                None,
                ChildPane::Pid(STRANGER),
            );
            let detail = unverified_message(
                &CallerPane {
                    variable: "TMUX_PANE",
                    pane: "%1".to_string(),
                },
                &Refusal::PaneNotAncestor { pane_pid: STRANGER },
                &CallerMux {
                    backend: MuxBackend::Tmux,
                    server: "cafleet-test".to_string(),
                    mux: MuxBackend::Tmux.for_server(
                        "cafleet-test",
                        crate::multiplexer::test_support::FakeRunner::without_binaries(),
                    ),
                },
            );
            assert_caller_pane_warning(&outcome, &detail);
        }

        #[test]
        fn doctor_preserves_prior_version_wal_with_older_reader() {
            let fixture = crate::db::test_support::PriorVersionWal::new();
            let outcome = doctor_process(
                fixture.path.parent().unwrap(),
                &fixture.path,
                &[],
                &["doctor", "--json"],
                None,
                ChildPane::Own,
            );
            assert_eq!(outcome.code, Some(1), "{}", outcome.stderr);
            assert_eq!(outcome.stderr, "Error: doctor found errors\n");
            let lines = check_lines(&outcome.stdout);
            let expected = crate::db::incompatible_format(fixture.path.to_str().unwrap());
            assert_eq!(
                named_row(&lines, "database"),
                format!("error database: {expected}")
            );
            fixture.assert_unchanged();
        }

        #[test]
        fn doctor_process_without_a_database_prints_json_and_fails() {
            let home = crate::runtime::test_support::short_tempdir();
            let database = home.path().join("absent.db");
            let outcome = doctor_process(
                home.path(),
                &database,
                &[],
                &["doctor", "--json"],
                None,
                ChildPane::Own,
            );
            assert_eq!(outcome.code, Some(1));
            assert_eq!(outcome.stderr, "Error: doctor found errors\n");
            let lines = check_lines(&outcome.stdout);
            assert!(
                named_row(&lines, "database").starts_with("error database: "),
                "{lines:?}"
            );
            assert_eq!(
                named_row(&lines, "claude.executable"),
                "info claude.executable: claude is optional and absent from PATH"
            );
            assert!(!database.exists(), "doctor creates no database");
        }

        fn healthy_backends(scenario: &mut Scenario) {
            let probe = scenario.probe();
            for &agent in CodingAgent::all() {
                scenario.executable(agent.name());
                install_for_probe(&probe, agent);
            }
        }

        mod caller_pane_rows {
            use crate::cli::setup::tests::doctor_summary::*;

            fn views_with(caller: fn() -> CallerReading) -> Views {
                let mut scenario = Scenario::new();
                scenario.connect();
                scenario.caller = caller;
                scenario.views()
            }

            #[test]
            fn the_caller_reading_decides_the_multiplexer_and_caller_pane_rows_and_exit() {
                let tmux = format!("ok multiplexer: tmux server={TMUX_SOCKET}");
                type CallerCase = (&'static str, fn() -> CallerReading, [String; 2], i32);
                let cases: [CallerCase; 7] = [
                    (
                        "shared server",
                        || CallerReading::SharedServer {
                            label: codex_daemon().label,
                            pid: codex_daemon().pid,
                            message: shared_server_message(&codex_daemon()),
                        },
                        [
                            "info multiplexer: not checked: a shared codex app-server server (pid 407596) supplies the caller environment".into(),
                            format!(
                                "warn multiplexer.caller_pane: {}",
                                shared_server_message(&codex_daemon())
                            ),
                        ],
                        0,
                    ),
                    (
                        "unavailable multiplexer",
                        || CallerReading::Unavailable(CafleetError::App(NO_MULTIPLEXER.into())),
                        [
                            format!("error multiplexer: {NO_MULTIPLEXER}"),
                            "info multiplexer.caller_pane: unavailable: the multiplexer is unavailable".into(),
                        ],
                        1,
                    ),
                    (
                        "unset env pane",
                        || CallerReading::Resolved {
                            name: "tmux",
                            server: TMUX_SOCKET.to_string(),
                            pane: Ok(PaneReading::Unverified {
                                detail: unset_message(MuxBackend::Tmux),
                            }),
                        },
                        [
                            tmux.clone(),
                            format!(
                                "warn multiplexer.caller_pane: {}",
                                unset_message(MuxBackend::Tmux)
                            ),
                        ],
                        0,
                    ),
                    (
                        "refused env pane",
                        || CallerReading::Resolved {
                            name: "tmux",
                            server: TMUX_SOCKET.to_string(),
                            pane: Ok(PaneReading::Unverified {
                                detail: unverified_detail(),
                            }),
                        },
                        [
                            tmux.clone(),
                            format!("warn multiplexer.caller_pane: {}", unverified_detail()),
                        ],
                        0,
                    ),
                    (
                        "verified tmux pane",
                        verified_caller,
                        [
                            tmux.clone(),
                            "ok multiplexer.caller_pane: TMUX_PANE=%1 session=main window=@1".into(),
                        ],
                        0,
                    ),
                    (
                        "propagated pane error",
                        || CallerReading::Resolved {
                            name: "tmux",
                            server: TMUX_SOCKET.to_string(),
                            pane: Err(CafleetError::App(PANE_READ_FAILURE.into())),
                        },
                        [
                            tmux.clone(),
                            format!("error multiplexer.caller_pane: {PANE_READ_FAILURE}"),
                        ],
                        1,
                    ),
                    (
                        "verified herdr pane",
                        || CallerReading::Resolved {
                            name: "herdr",
                            server: "default".to_string(),
                            pane: Ok(PaneReading::Verified {
                                variable: "HERDR_PANE_ID",
                                context: MultiplexerContext {
                                    session: "w4".into(),
                                    window_id: "w4:t1".into(),
                                    pane_id: "w4:p3N".into(),
                                },
                            }),
                        },
                        [
                            "ok multiplexer: herdr server=default".into(),
                            "ok multiplexer.caller_pane: HERDR_PANE_ID=w4:p3N session=w4 window=w4:t1".into(),
                        ],
                        0,
                    ),
                ];
                for (name, caller, rows, code) in cases {
                    let views = views_with(caller);
                    assert_eq!(views.text[..2], rows, "{name}");
                    views.assert_exit(code);
                }
            }
        }

        /// Registers `name` with a run in `status`; each run gets its own nonce and path.
        fn member_with_run(
            conn: &mut Connection,
            fleet: i64,
            director: i64,
            name: &str,
            nonce: char,
            status: &str,
        ) -> (i64, i64) {
            let member =
                crate::broker::members::test_support::register(conn, fleet, name, Some("%5"));
            let mut spec =
                crate::broker::runtime::test_support::Fixture::spec(conn, fleet, director, member);
            spec.launch_nonce = nonce.to_string().repeat(64);
            spec.runtime_path = spec.runtime_path.replace("/fixture/", &format!("/{name}/"));
            let run = crate::broker::runtime::test_support::create_run(conn, &spec).unwrap();
            conn.execute(
                "UPDATE member_runs SET status=?1 WHERE run_id=?2",
                rusqlite::params![status, run.run_id],
            )
            .unwrap();
            (member, run.run_id)
        }

        #[test]
        fn doctor_adds_member_runtime_rows_after_the_database_row_and_fails_on_an_error_row() {
            let (scenario, mut conn) = healthy_scenario();
            let (fleet, director) =
                crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "doctor");
            let (prepared, prepared_run) =
                member_with_run(&mut conn, fleet, director, "prepared", 'a', "prepared");
            let (running, running_run) =
                member_with_run(&mut conn, fleet, director, "running", 'b', "running");
            let (exited, _) = member_with_run(&mut conn, fleet, director, "exited", 'c', "exited");
            let views = scenario.views();
            views.assert_exit(1);
            let row = |name: &str| {
                views
                    .text
                    .iter()
                    .position(|line| row_name(line) == name)
                    .unwrap_or_else(|| panic!("the {name} row: {:?}", views.text))
            };
            let database = row("database");
            let prepared_runtime = row(&format!("member.{prepared}.runtime"));
            let running_runtime = row(&format!("member.{running}.runtime"));
            assert!(
                database < prepared_runtime && prepared_runtime < running_runtime,
                "{:?}",
                views.text
            );
            for (member, runtime) in [(prepared, prepared_runtime), (running, running_runtime)] {
                assert_eq!(
                    row(&format!("member.{member}.geometry")),
                    runtime + 1,
                    "the geometry row follows the runtime row: {:?}",
                    views.text
                );
            }
            assert_eq!(
                views.text[prepared_runtime],
                format!(
                    "info member.{prepared}.runtime: run={prepared_run} status=prepared: not probed"
                ),
                "{:?}",
                views.text
            );
            let failed = &views.text[running_runtime];
            let url = Settings::for_database(&scenario.database).database_url;
            assert!(
                failed.starts_with(&format!(
                    "error member.{running}.runtime: run={running_run} health probe failed: "
                )),
                "{failed}"
            );
            assert!(
                failed.ends_with(&format!(
                    "; inspect with `cafleet member show {running} --json --database-url {url}`; if it does not recover, run `cafleet member delete {running} --database-url {url}` and create a replacement member"
                )),
                "{failed}"
            );
            assert!(
                !views
                    .text
                    .iter()
                    .any(|line| row_name(line) == format!("member.{exited}.runtime")),
                "a terminal run has no row: {:?}",
                views.text
            );
            assert!(
                !views
                    .text
                    .iter()
                    .any(|line| row_name(line) == format!("member.{director}.runtime")),
                "the Director has no row: {:?}",
                views.text
            );
        }

        #[test]
        fn doctor_keeps_member_order_when_parallel_probes_answer_in_reverse() {
            use crate::runtime::{
                CONTROL_PROTOCOL_VERSION, LifecycleRequest, RuntimePaths, encode_control_frame,
            };
            use nix::poll::{PollFd, PollFlags, poll};
            use std::io::{Read, Write};
            use std::os::fd::AsFd;
            use std::os::unix::fs::PermissionsExt;
            use std::os::unix::net::UnixListener;

            let mut scenario = Scenario::new();
            let mut conn = scenario.connect();
            let (fleet, director) =
                crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "doctor");
            let runs = [
                member_with_run(&mut conn, fleet, director, "first", 'a', "running"),
                member_with_run(&mut conn, fleet, director, "second", 'b', "degraded"),
            ];
            let listeners = runs.map(|(_, id)| {
                let run = crate::broker::runtime::get_run(&conn, id).unwrap();
                let paths = RuntimePaths::for_run(&run.database_identity_json, id).unwrap();
                std::fs::create_dir_all(paths.run_dir).unwrap();
                let socket = paths.control_socket;
                let listener = UnixListener::bind(&socket).unwrap();
                std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).unwrap();
                let health = encode_control_frame(&json!(LifecycleRequest::health(&run))).unwrap();
                (listener, health)
            });
            let replies = std::thread::spawn(move || {
                let requests = listeners.map(|(listener, health)| {
                    let mut ready = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
                    assert_eq!(poll(&mut ready, 2000u16).unwrap(), 1);
                    let (mut stream, _) = listener.accept().unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut request = vec![0; health.len()];
                    stream.read_exact(&mut request).unwrap();
                    assert_eq!(request, health);
                    stream
                });
                for ((member, _), mut stream) in runs.into_iter().zip(requests).rev() {
                    let reply = encode_control_frame(&json!({
                        "protocol_version": CONTROL_PROTOCOL_VERSION,
                        "error": format!("reply {member}"),
                    }))
                    .unwrap();
                    stream.write_all(&reply).unwrap();
                    assert_eq!(stream.read(&mut [0]).unwrap(), 0, "member {member}");
                }
            });
            let views = scenario.views();
            replies.join().unwrap();
            views.assert_exit(1);
            let rows = views
                .text
                .iter()
                .filter(|row| row_name(row).starts_with("member."))
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), runs.len() * 2, "{rows:?}");
            let (pairs, _) = rows.as_chunks::<2>();
            for ((member, run), pair) in runs.into_iter().zip(pairs) {
                assert!(
                    pair[0].starts_with(&format!(
                        "error member.{member}.runtime: run={run} health probe failed: runner control: reply {member};"
                    )),
                    "{pair:?}"
                );
                assert_eq!(
                    pair[1],
                    &format!("info member.{member}.geometry: run={run} geometry=unavailable"),
                    "member {member}"
                );
            }
        }

        #[test]
        fn doctor_prints_an_ok_member_row_from_a_live_runner_probe() {
            crate::runtime::service::test_support::input_service::with_input_service(
                |fixture, _| {
                    let mut scenario = Scenario::new();
                    healthy_backends(&mut scenario);
                    scenario.database = PathBuf::from(fixture.fixture.conn.path().unwrap());
                    let run = &fixture.fixture.run;
                    let views = scenario.views();
                    let name = format!("member.{}.runtime", run.member_id);
                    assert_eq!(
                        named_row(&views.text, &name),
                        format!("ok {name}: run={} observation=composer_empty", run.run_id)
                    );
                },
            );
        }

        #[test]
        fn doctor_with_only_warnings_prints_ready_backends_and_exits_zero() {
            let (scenario, _conn) = healthy_scenario();
            std::fs::remove_dir_all(scenario.path("codex/skills")).unwrap();
            let views = scenario.views();
            views.assert_exit(0);
            assert_eq!(
                named_row(&views.text, "opencode.extension"),
                format!(
                    "ok opencode.extension: {}",
                    scenario
                        .path("opencode")
                        .join("plugins/cafleet.ts")
                        .display()
                )
            );
            assert_eq!(
                named_row(&views.text, "opencode.skills"),
                format!(
                    "ok opencode.skills: {}",
                    scenario.path(".config/opencode/skills").display()
                )
            );
            assert_eq!(
                named_row(&views.text, "claude.skills"),
                format!(
                    "ok claude.skills: {}",
                    Path::new(&scenario.config(CodingAgent::Claude))
                        .join("skills")
                        .display()
                )
            );
            assert_eq!(
                views.row("warn codex.skills: "),
                format!(
                    "warn codex.skills: skills not installed at {}; run 'cafleet setup --coding-agent codex'",
                    Path::new(&scenario.config(CodingAgent::Codex))
                        .join("skills")
                        .display()
                )
            );
            assert!(
                views
                    .text
                    .iter()
                    .all(|line| !line.starts_with("warn ") || line.starts_with("warn codex.")),
                "{:?}",
                views.text
            );
        }

        #[test]
        fn doctor_reports_configuration_and_preset_errors_on_their_rows() {
            let mut scenario = Scenario::new();
            let _conn = scenario.connect();
            for name in ["claude", "opencode"] {
                scenario.executable(name);
            }
            scenario
                .environment
                .push(("CLAUDE_CONFIG_DIR", "relative".into()));
            install_for_probe(&scenario.probe(), CodingAgent::Opencode);
            std::fs::remove_dir_all(scenario.path("opencode/agents")).unwrap();
            let views = scenario.views();
            views.assert_exit(1);
            assert_eq!(
                named_row(&views.text, "claude.configuration"),
                "error claude.configuration: CLAUDE_CONFIG_DIR must be an absolute path (got 'relative')"
            );
            let agents = scenario.path("opencode").join("agents");
            for (name, preset) in [
                ("opencode.preset.cafleet", "cafleet.md"),
                ("opencode.preset", "cafleet-ask.md"),
            ] {
                assert_eq!(
                    named_row(&views.text, name),
                    format!(
                        "error {name}: {}: No such file or directory (os error 2); run 'cafleet setup --coding-agent opencode'",
                        agents.join(preset).display()
                    )
                );
            }
        }

        #[test]
        fn doctor_without_a_database_still_compares_the_installed_skills() {
            let mut scenario = Scenario::new();
            scenario.executable("claude");
            let skills = Path::new(&scenario.config(CodingAgent::Claude)).join("skills");
            install_for_probe(&scenario.probe(), CodingAgent::Claude);
            let views = scenario.views();
            views.assert_exit(1);
            assert!(
                named_row(&views.text, "database").starts_with("error database: "),
                "{:?}",
                views.text
            );
            assert_eq!(
                named_row(&views.text, "claude.skills"),
                format!("ok claude.skills: {}", skills.display())
            );
            assert!(!scenario.database.exists(), "doctor creates no database");
        }

        fn healthy_scenario() -> (Scenario, Connection) {
            let mut scenario = Scenario::new();
            let conn = scenario.connect();
            healthy_backends(&mut scenario);
            (scenario, conn)
        }

        #[test]
        fn doctor_reports_a_tampered_opencode_extension_on_its_row() {
            let (scenario, _conn) = healthy_scenario();
            let plugin = scenario.path("opencode/plugins/cafleet.ts");
            std::fs::write(&plugin, "tampered").unwrap();
            let rows = scenario.rows(1);
            assert_eq!(
                named_row(&rows, "opencode.extension"),
                format!(
                    "error opencode.extension: {}: differs from the embedded copy; run 'cafleet setup --coding-agent opencode'",
                    plugin.display()
                )
            );
        }

        #[test]
        fn doctor_prints_each_check_as_one_escaped_row_and_one_json_object() {
            let (mut scenario, _conn) = healthy_scenario();
            scenario
                .environment
                .push(("CLAUDE_CONFIG_DIR", "rel\nat\rive".into()));
            let views = scenario.views();
            views.assert_exit(1);
            let checks = views.json.as_array().unwrap();
            for (name, status, detail, row) in [
                (
                    "multiplexer",
                    "ok",
                    format!("tmux server={TMUX_SOCKET}"),
                    format!("ok multiplexer: tmux server={TMUX_SOCKET}"),
                ),
                (
                    "multiplexer.caller_pane",
                    "ok",
                    "TMUX_PANE=%1 session=main window=@1".to_owned(),
                    "ok multiplexer.caller_pane: TMUX_PANE=%1 session=main window=@1".to_owned(),
                ),
                (
                    "claude.configuration",
                    "error",
                    "CLAUDE_CONFIG_DIR must be an absolute path (got 'rel\nat\rive')".to_owned(),
                    r"error claude.configuration: CLAUDE_CONFIG_DIR must be an absolute path (got 'rel\nat\rive')".to_owned(),
                ),
                (
                    "codex.executable",
                    "ok",
                    "codex is on PATH".to_owned(),
                    "ok codex.executable: codex is on PATH".to_owned(),
                ),
            ] {
                assert_eq!(named_row(&views.text, name), row, "{name}");
                let entries = checks
                    .iter()
                    .filter(|entry| entry["name"] == name)
                    .collect::<Vec<_>>();
                assert_eq!(
                    entries,
                    [&json!({"name": name, "status": status, "detail": detail})],
                    "{name}"
                );
            }
        }
    }
}
