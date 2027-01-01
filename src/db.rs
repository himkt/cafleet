mod wal_preflight;

use crate::error::CafleetError;
use crate::time::Deadline;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use std::time::Duration;
use std::time::Instant;

pub(crate) fn column<T: rusqlite::types::FromSql>(
    row: &rusqlite::Row<'_>,
    index: impl rusqlite::RowIndex,
    field: &str,
) -> rusqlite::Result<T> {
    use rusqlite::{Error, types::Type};
    row.get(index).map_err(|error| {
        let (index, kind, value) = match &error {
            Error::Utf8Error(index, _) => (*index, Type::Text, "not valid UTF-8"),
            Error::InvalidColumnType(index, _, kind) => (*index, *kind, "unexpected SQLite value"),
            Error::FromSqlConversionFailure(index, kind, cause) if !cause.is::<CafleetError>() => {
                (*index, *kind, "unexpected SQLite value")
            }
            _ => return error,
        };
        invalid_column(index, kind, field, value.into())
    })
}

pub(crate) fn invalid_column(
    index: usize,
    kind: rusqlite::types::Type,
    field: &str,
    value: String,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        index,
        kind,
        Box::new(CafleetError::InvalidStoredValue {
            field: field.into(),
            value,
        }),
    )
}

const SCHEMA_SQL: &str = r"PRAGMA application_id = 1128351299;

CREATE TABLE members (
    member_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    fleet_id INTEGER NOT NULL REFERENCES fleets (fleet_id) ON DELETE RESTRICT,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    registered_at TEXT NOT NULL
);
CREATE INDEX idx_members_fleet_status ON members (fleet_id, status);

CREATE TABLE fleets (
    fleet_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    deleted_at TEXT,
    director_member_id INTEGER REFERENCES members (member_id) ON DELETE RESTRICT,
    last_window_ordinal INTEGER NOT NULL DEFAULT 0 CHECK(last_window_ordinal >= 0)
);

CREATE TABLE member_placements (
    member_id INTEGER NOT NULL PRIMARY KEY REFERENCES members (member_id) ON DELETE CASCADE,
    mux_session TEXT NOT NULL,
    mux_window_id TEXT,
    mux_window_name TEXT,
    window_ordinal INTEGER NOT NULL CHECK(window_ordinal >= 0),
    column_side TEXT NOT NULL CHECK(column_side IN ('left','right')),
    mux_pane_id TEXT,
    backend TEXT NOT NULL,
    mux_server TEXT NOT NULL,
    coding_agent TEXT NOT NULL,
    CHECK((mux_pane_id IS NULL) = (mux_window_id IS NULL)
          AND (mux_window_id IS NULL) = (mux_window_name IS NULL))
);

CREATE TABLE director_sessions (
    session_id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    runner_pid INTEGER NOT NULL CHECK(runner_pid > 0),
    runner_started_at TEXT NOT NULL CHECK(length(runner_started_at) > 0),
    executable_identity TEXT NOT NULL CHECK(length(executable_identity) > 0),
    native_pid INTEGER CHECK(native_pid > 0),
    native_started_at TEXT CHECK(length(native_started_at) > 0),
    database_identity TEXT NOT NULL CHECK(json_valid(database_identity)),
    coding_agent TEXT NOT NULL,
    mux_backend TEXT NOT NULL,
    mux_server TEXT NOT NULL,
    mux_session TEXT NOT NULL,
    mux_window_id TEXT NOT NULL,
    mux_pane_id TEXT NOT NULL,
    fleet_id INTEGER UNIQUE REFERENCES fleets(fleet_id) ON DELETE RESTRICT,
    observed_at TEXT,
    rows INTEGER CHECK(rows > 0),
    columns INTEGER CHECK(columns > 0),
    min_rows INTEGER CHECK(min_rows > 0),
    min_columns INTEGER CHECK(min_columns > 0),
    delivery_state TEXT CHECK(delivery_state IN ('ready','held','unavailable')),
    reason TEXT CHECK(reason IN (
        'ready','paste_disabled','waiting_for_clear','composer_busy',
        'composer_too_small','storage_unavailable','draining','pane_busy',
        'accounting_pending','fenced'
    )),
    message_id INTEGER REFERENCES messages(message_id),
    last_uncertain_at TEXT,
    last_uncertain_message_id INTEGER REFERENCES messages(message_id),
    UNIQUE(runner_pid, runner_started_at),
    CHECK((native_pid IS NULL) = (native_started_at IS NULL)),
    CHECK(fleet_id IS NULL OR native_pid IS NOT NULL),
    CHECK(observed_at IS NULL OR fleet_id IS NOT NULL),
    CHECK((last_uncertain_at IS NULL) = (last_uncertain_message_id IS NULL)),
    CHECK((rows IS NULL) = (columns IS NULL)),
    CHECK((min_rows IS NULL) = (min_columns IS NULL)),
    CHECK((observed_at IS NULL) = (delivery_state IS NULL)
          AND (observed_at IS NULL) = (reason IS NULL))
);

CREATE TABLE messages (
    message_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    from_member_id INTEGER NOT NULL REFERENCES members (member_id) ON DELETE RESTRICT,
    to_member_id INTEGER NOT NULL REFERENCES members (member_id) ON DELETE RESTRICT,
    created_at TEXT NOT NULL,
    status_state TEXT NOT NULL CHECK(status_state IN ('queued', 'sent', 'uncertain')),
    status_timestamp TEXT NOT NULL,
    text TEXT NOT NULL,
    preview_reserved_at TEXT,
    CHECK(preview_reserved_at IS NULL OR status_state = 'queued')
);
CREATE INDEX idx_messages_to_member_created_at ON messages (to_member_id, created_at);
CREATE INDEX idx_messages_from_member_created_at ON messages (from_member_id, created_at);
CREATE INDEX idx_messages_queued_head ON messages (to_member_id, message_id) WHERE status_state = 'queued';
CREATE UNIQUE INDEX idx_messages_preview_reservation ON messages (to_member_id) WHERE status_state = 'queued' AND preview_reserved_at IS NOT NULL;

CREATE TABLE runtime_database_identity (
    singleton_id INTEGER PRIMARY KEY CHECK(singleton_id = 1),
    instance_id TEXT NOT NULL CHECK(length(instance_id) = 32 AND instance_id NOT GLOB '*[^0-9a-f]*')
);
INSERT INTO runtime_database_identity VALUES(1, lower(hex(randomblob(16))));

CREATE TABLE cafleet_database (
    singleton_id INTEGER PRIMARY KEY CHECK(singleton_id = 1),
    cafleet_version TEXT NOT NULL CHECK(length(trim(cafleet_version)) > 0)
);

CREATE TABLE member_runs (
    run_id INTEGER PRIMARY KEY AUTOINCREMENT,
    member_id INTEGER NOT NULL REFERENCES members(member_id) ON DELETE RESTRICT,
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id) ON DELETE RESTRICT,
    director_member_id INTEGER NOT NULL REFERENCES members(member_id) ON DELETE RESTRICT,
    backend TEXT NOT NULL CHECK(backend IN ('claude','codex','opencode')),
    database_identity_json TEXT NOT NULL CHECK(json_valid(database_identity_json) AND json_type(database_identity_json) = 'object'),
    launch_nonce TEXT NOT NULL CHECK(length(launch_nonce) = 64 AND launch_nonce NOT GLOB '*[^0-9a-f]*'),
    runtime_path TEXT NOT NULL CHECK(length(trim(runtime_path)) > 0),
    requested_mode TEXT,
    resolved_mode TEXT NOT NULL CHECK(length(trim(resolved_mode)) > 0),
    status TEXT NOT NULL CHECK(status IN ('starting','prepared','running','degraded','recovering','exited','failed','lost')),
    native_version TEXT,
    owner_epoch INTEGER NOT NULL CHECK(owner_epoch > 0),
    owner_kind TEXT NOT NULL CHECK(owner_kind IN ('creator','runner','reconciler')),
    owner_pid INTEGER NOT NULL CHECK(owner_pid > 0),
    owner_start_identity TEXT NOT NULL CHECK(length(trim(owner_start_identity)) > 0),
    cleanup_state TEXT NOT NULL CHECK(cleanup_state IN ('complete','incomplete')),
    runtime_dir_identity_json TEXT CHECK(runtime_dir_identity_json IS NULL OR (json_valid(runtime_dir_identity_json) AND json_type(runtime_dir_identity_json) = 'object')),
    run_lock_identity_json TEXT CHECK(run_lock_identity_json IS NULL OR (json_valid(run_lock_identity_json) AND json_type(run_lock_identity_json) = 'object')),
    runner_pid INTEGER CHECK(runner_pid IS NULL OR runner_pid > 0),
    runner_start_identity TEXT,
    child_pid INTEGER CHECK(child_pid IS NULL OR child_pid > 0),
    child_start_identity TEXT,
    started_at TEXT,
    last_health_at TEXT,
    ended_at TEXT,
    exit_code INTEGER,
    cleanup_diagnostics_json TEXT CHECK(cleanup_diagnostics_json IS NULL OR (json_valid(cleanup_diagnostics_json) AND json_type(cleanup_diagnostics_json) = 'array')),
    recovery_origin_status TEXT CHECK(recovery_origin_status IS NULL OR recovery_origin_status IN ('starting','prepared','running','degraded','recovering','exited','failed','lost'))
);
CREATE UNIQUE INDEX idx_member_runs_active ON member_runs(member_id) WHERE status NOT IN ('exited','failed','lost');

CREATE TABLE member_interactions (
    interaction_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id) ON DELETE RESTRICT,
    episode_seq INTEGER NOT NULL CHECK(episode_seq > 0),
    classification TEXT NOT NULL CHECK(classification IN ('permission_request','question','unknown_interaction')),
    opened_at TEXT NOT NULL,
    closed_at TEXT,
    close_reason TEXT CHECK(close_reason IS NULL OR close_reason IN ('not_visible','superseded','process_exited','monitor_lost')),
    evidence_json TEXT NOT NULL CHECK(json_valid(evidence_json) AND json_type(evidence_json) = 'object'),
    UNIQUE(run_id, episode_seq),
    CHECK((closed_at IS NULL) = (close_reason IS NULL))
);
CREATE UNIQUE INDEX idx_member_interactions_open ON member_interactions(run_id) WHERE closed_at IS NULL;

CREATE TABLE member_runtime_events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id) ON DELETE RESTRICT,
    event_seq INTEGER NOT NULL CHECK(event_seq > 0),
    interaction_id INTEGER REFERENCES member_interactions(interaction_id) ON DELETE RESTRICT,
    kind TEXT NOT NULL CHECK(kind IN ('interaction_opened','interaction_closed','input_delivery_result','input_delivery_stalled','runner_degraded','runner_lost','runner_exited')),
    observed_at TEXT NOT NULL,
    payload_json TEXT NOT NULL CHECK(json_valid(payload_json) AND json_type(payload_json) = 'object'),
    message_id INTEGER UNIQUE REFERENCES messages(message_id) ON DELETE RESTRICT,
    archive_reason TEXT CHECK(archive_reason IS NULL OR archive_reason IN ('member_inactive','fleet_deleted','director_inactive','head_not_ready','duplicate_delivery')),
    UNIQUE(run_id, event_seq),
    CHECK((message_id IS NULL) <> (archive_reason IS NULL))
);

CREATE TABLE member_input_operations (
    input_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id) ON DELETE RESTRICT,
    operation_key TEXT NOT NULL CHECK(length(trim(operation_key)) > 0),
    kind TEXT NOT NULL CHECK(kind IN ('prompt','exec')),
    payload_digest TEXT NOT NULL CHECK(length(payload_digest) = 64 AND payload_digest NOT GLOB '*[^0-9a-f]*'),
    state TEXT NOT NULL CHECK(state IN ('ready','in_progress','accepted','uncertain','settled')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    disposition TEXT CHECK(disposition IS NULL OR disposition IN ('submitted','not_submitted','abandoned_uncertain')),
    evidence_ref TEXT,
    delivery_method TEXT CHECK(delivery_method IS NULL OR delivery_method = 'profile'),
    delivery_reason TEXT CHECK(delivery_reason IS NULL OR length(trim(delivery_reason)) > 0),
    deferred_at TEXT,
    defer_reason TEXT CHECK((deferred_at IS NULL AND defer_reason IS NULL)
        OR (deferred_at IS NOT NULL AND defer_reason IS NOT NULL
            AND kind IN ('prompt','exec'))),
    stop_cause TEXT CHECK(stop_cause IS NULL
        OR (stop_cause IN ('interaction_open','interaction_candidate','literal_mismatch',
                          'composer_clipped','composer_unreadable',
                          'submit_unconfirmed','deadline_expired','short_write','write_failed',
                          'runner_stopped')
            AND state IN ('uncertain','settled'))),
    UNIQUE(run_id, operation_key),
    CHECK((state = 'settled' AND disposition IS NOT NULL) OR (state != 'settled' AND disposition IS NULL))
);

CREATE TABLE member_runner_diagnostics (
    diagnostic_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id) ON DELETE RESTRICT,
    source TEXT NOT NULL CHECK(source IN ('event_writer','observation','deferred_input','queue_housekeeping','preview_sweep','input_result','permission_answer','shutdown')),
    message TEXT NOT NULL CHECK(length(trim(message)) > 0 AND length(CAST(message AS BLOB)) <= 512),
    first_at TEXT NOT NULL,
    last_at TEXT NOT NULL,
    count INTEGER NOT NULL CHECK(count > 0),
    UNIQUE(run_id, source, message)
);
CREATE INDEX idx_member_runner_diagnostics_recent ON member_runner_diagnostics(run_id, last_at);
";

/// The file path a `sqlite:///<path>` database URL names.
pub(crate) fn database_path(database_url: &str) -> Result<&str, CafleetError> {
    let path = database_url.strip_prefix("sqlite:///").ok_or_else(|| {
        CafleetError::App(format!(
            "database URL must use the sqlite scheme (sqlite:///<path>); got '{database_url}'"
        ))
    })?;
    if path.is_empty() || path == ":memory:" {
        return Err(CafleetError::App("database URL has no file path".into()));
    }
    Ok(path)
}

/// The bundled SQLite is built with URI filenames enabled globally, so a relative path starting
/// with `file:` would be parsed as a URI; prefixing `./` keeps every path a plain filename.
fn plain_filename(path: &str) -> std::borrow::Cow<'_, str> {
    if path.starts_with("file:") {
        std::borrow::Cow::Owned(format!("./{path}"))
    } else {
        std::borrow::Cow::Borrowed(path)
    }
}

pub(crate) fn connect(database_url: &str) -> Result<Connection, CafleetError> {
    connect_with_flags(database_url, rusqlite::OpenFlags::default())
}

pub(crate) fn connect_read_only(database_url: &str) -> Result<Connection, CafleetError> {
    connect_with_flags(database_url, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
}

pub(crate) fn database_exists(database_url: &str) -> Result<bool, CafleetError> {
    let path = database_path(database_url)?;
    std::path::Path::new(path)
        .try_exists()
        .map_err(|cause| CafleetError::App(format!("cannot inspect database at '{path}': {cause}")))
}

pub(crate) fn invocation_connection(
    database_url: &str,
    deadline: Deadline,
) -> Result<Connection, CafleetError> {
    let missing_database = || CafleetError::App("no cafleet database; run 'cafleet setup'".into());
    classify_existing_schema(database_url, deadline).require_current()?;
    let mut conn = open_existing(database_url, false)?.ok_or_else(missing_database)?;
    with_database_budget(&mut conn, deadline, |conn| {
        classify_selected_schema(conn, database_url).require_current()
    })?;
    Ok(conn)
}

pub(crate) fn open_existing(
    database_url: &str,
    read_only: bool,
) -> Result<Option<Connection>, CafleetError> {
    if !database_exists(database_url)? {
        return Ok(None);
    }
    let conn = if read_only {
        connect_read_only(database_url)?
    } else {
        connect_with_flags(
            database_url,
            rusqlite::OpenFlags::default() & !rusqlite::OpenFlags::SQLITE_OPEN_CREATE,
        )?
    };
    Ok(Some(conn))
}

fn connect_with_flags(
    database_url: &str,
    flags: rusqlite::OpenFlags,
) -> Result<Connection, CafleetError> {
    let path = database_path(database_url)?;
    let conn = Connection::open_with_flags(&*plain_filename(path), flags)
        .map_err(|e| CafleetError::App(format!("failed to open database at '{path}': {e}")))?;
    #[cfg(test)]
    let conn = test_support::trace_cli_connection(conn);
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")
        .map_err(|e| CafleetError::App(format!("failed to apply connection PRAGMAs: {e}")))?;
    Ok(conn)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Initialization {
    Applied,
    AlreadyCurrent,
}

pub(crate) fn initialize(
    conn: &mut Connection,
    database_url: &str,
) -> Result<Initialization, CafleetError> {
    initialize_with(conn, database_url, |candidate| {
        classify_selected_schema(candidate, database_url).require_current()
    })
}

fn initialize_with(
    conn: &mut Connection,
    database_url: &str,
    validate: impl FnOnce(&Connection) -> Result<(), CafleetError>,
) -> Result<Initialization, CafleetError> {
    let failed =
        |e: rusqlite::Error| CafleetError::App(format!("database initialization failed: {e}"));
    let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(error) if is_not_a_database(&error) => {
            return Err(incompatible_format(database_path(database_url)?));
        }
        Err(error) => return Err(failed(error)),
    };
    match classify_schema(&tx)? {
        Classification::Current => {
            tx.rollback().map_err(failed)?;
            return Ok(Initialization::AlreadyCurrent);
        }
        Classification::Incompatible => {
            return Err(incompatible_format(database_path(database_url)?));
        }
        Classification::Missing => {}
    }
    tx.execute_batch(SCHEMA_SQL).map_err(failed)?;
    tx.execute(
        "INSERT INTO cafleet_database(singleton_id, cafleet_version) VALUES(1, ?1)",
        [crate::cli::VERSION],
    )
    .map_err(failed)?;
    validate(&tx)?;
    tx.commit().map_err(failed)?;
    Ok(Initialization::Applied)
}

pub(crate) const APPLICATION_ID: i64 = 1128351299;

#[derive(Debug)]
pub(crate) enum SchemaState {
    Missing,
    Current,
    Incompatible { path: String },
    Unreachable { cause: CafleetError },
}

impl SchemaState {
    pub(crate) fn require_current(&self) -> Result<(), CafleetError> {
        match self {
            SchemaState::Current => Ok(()),
            SchemaState::Incompatible { path } => Err(crate::db::incompatible_format(path)),
            SchemaState::Missing => Err(CafleetError::App(
                "no cafleet database; run 'cafleet setup'".into(),
            )),
            SchemaState::Unreachable { cause } => Err(cause.clone()),
        }
    }
}

fn application_id(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA application_id", [], |row| row.get(0))
}

fn has_user_tables(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND lower(substr(name, 1, 7)) <> 'sqlite_')",
        [],
        |row| row.get(0),
    )
}

fn records_running_version(conn: &Connection, identity: i64) -> Result<bool, CafleetError> {
    // Reading sqlite_master surfaces malformed schemas even for a foreign application ID.
    let has_version_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='cafleet_database')",
        [],
        |row| row.get(0),
    )?;
    if identity != APPLICATION_ID || !has_version_table {
        return Ok(false);
    }
    let recorded: Option<String> = conn
        .query_row(
            "SELECT cafleet_version FROM cafleet_database WHERE singleton_id=1",
            [],
            |row| column(row, 0, "cafleet_database.cafleet_version"),
        )
        .optional()?;
    Ok(recorded.as_deref() == Some(crate::cli::VERSION))
}

pub(crate) fn incompatible_format(path: &str) -> CafleetError {
    CafleetError::App(format!(
        "database format is incompatible at '{path}'; choose an empty database path and run 'cafleet setup'."
    ))
}

#[derive(Debug, PartialEq, Eq)]
enum Classification {
    Missing,
    Current,
    Incompatible,
}

fn is_not_a_database(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase)
}

fn classify_schema(conn: &Connection) -> Result<Classification, CafleetError> {
    match conn.query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0)) {
        Ok(_) => classify_readable_schema(conn),
        Err(error) if is_not_a_database(&error) => Ok(Classification::Incompatible),
        Err(error) => Err(error.into()),
    }
}

fn classify_readable_schema(conn: &Connection) -> Result<Classification, CafleetError> {
    let mut identity = application_id(conn)?;
    let live = conn.is_autocommit();
    if live || identity == 0 {
        let populated = has_user_tables(conn)?;
        if identity == 0 && !populated {
            return Ok(Classification::Missing);
        }
        if live {
            identity = application_id(conn)?;
        }
        if identity != APPLICATION_ID {
            return Ok(Classification::Incompatible);
        }
    }
    if !records_running_version(conn, identity)? {
        return Ok(Classification::Incompatible);
    }
    Ok(Classification::Current)
}

pub(crate) fn classify_existing_schema(database_url: &str, deadline: Deadline) -> SchemaState {
    let result = (|| {
        let Some(mut conn) = open_existing(database_url, true)? else {
            return Ok(Classification::Missing);
        };
        let path = database_path(database_url)?;
        if let Some(classification) = wal_preflight::classify(&conn, path, deadline)? {
            return Ok(classification);
        }
        with_database_budget(&mut conn, deadline, |conn| classify_schema(conn))
    })();
    selected_schema(result, database_url)
}

pub(crate) fn classify_selected_schema(conn: &Connection, database_url: &str) -> SchemaState {
    selected_schema(classify_schema(conn), database_url)
}

fn selected_schema(
    classification: Result<Classification, CafleetError>,
    database_url: &str,
) -> SchemaState {
    match classification {
        Ok(Classification::Missing) => SchemaState::Missing,
        Ok(Classification::Current) => SchemaState::Current,
        Ok(Classification::Incompatible) => match crate::db::database_path(database_url) {
            Ok(path) => SchemaState::Incompatible { path: path.into() },
            Err(cause) => SchemaState::Unreachable { cause },
        },
        Err(cause) => SchemaState::Unreachable { cause },
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    Wait,
    Completion,
    Cancellable,
}

/// A deadline another thread may lower while a database scope that reads it is running.
pub(crate) type SharedDeadline = std::sync::Arc<std::sync::Mutex<Option<Instant>>>;

fn shared_instant(shared: &SharedDeadline) -> Option<Instant> {
    *shared.lock().expect("shared database deadline")
}

struct DatabaseWait {
    deadline: Deadline,
    completion: bool,
    /// Statements abort through the progress handler once this passes.
    cancellation: Option<Instant>,
    shared: Option<SharedDeadline>,
}

impl DatabaseWait {
    fn lowered(&self, until: Instant) -> Instant {
        self.shared
            .as_ref()
            .and_then(shared_instant)
            .map_or(until, |shared| until.min(shared))
    }
}

#[derive(Default)]
struct DatabaseWaits {
    identity: Option<usize>,
    frames: Vec<DatabaseWait>,
}

impl DatabaseWaits {
    /// Mandatory finalization after an irreversible effect gets its own budget.
    fn active_frames(&self) -> &[DatabaseWait] {
        let start = self
            .frames
            .iter()
            .rposition(|frame| frame.completion)
            .unwrap_or(0);
        &self.frames[start..]
    }

    fn innermost_deadline(&self) -> Option<Deadline> {
        self.active_frames()
            .iter()
            .map(|frame| frame.deadline)
            .min_by_key(|deadline| deadline.instant())
    }

    fn cancellable(&self) -> bool {
        self.active_frames()
            .iter()
            .any(|frame| frame.cancellation.is_some())
    }
}

thread_local! {
    static DATABASE_WAITS: std::cell::RefCell<DatabaseWaits> = const {
        std::cell::RefCell::new(DatabaseWaits { identity: None, frames: Vec::new() })
    };
}

pub(crate) fn inherited_deadline() -> Option<Deadline> {
    DATABASE_WAITS.with(|waits| waits.borrow().innermost_deadline())
}

fn inherited_database_deadline(conn: &Connection) -> Option<Deadline> {
    DATABASE_WAITS.with(|waits| {
        let waits = waits.borrow();
        if waits.frames.is_empty() {
            assert!(
                waits.identity.is_none(),
                "an empty database scope has no owner"
            );
            return None;
        }
        assert_eq!(
            waits.identity,
            Some(std::ptr::from_ref(conn).addr()),
            "inherited database scopes use the same connection"
        );
        waits.innermost_deadline()
    })
}

pub(crate) fn bounded_by_inherited(conn: &Connection, until: Instant) -> Instant {
    inherited_database_deadline(conn).map_or(until, |inherited| until.min(inherited.instant()))
}

fn remaining_database_wait() -> Option<Duration> {
    DATABASE_WAITS.with(|waits| {
        let waits = waits.borrow();
        assert!(
            waits.identity.is_some() && !waits.frames.is_empty(),
            "a busy handler has an owning connection scope"
        );
        waits
            .active_frames()
            .iter()
            .try_fold(Duration::MAX, |remaining, wait| {
                Deadline::until(wait.lowered(wait.deadline.instant()))
                    .remaining()
                    .map(|left| remaining.min(left))
            })
            .ok()
    })
}

fn database_cancelled() -> bool {
    DATABASE_WAITS.with(|waits| {
        let waits = waits.borrow();
        let until = waits
            .active_frames()
            .iter()
            .filter_map(|frame| frame.cancellation.map(|until| frame.lowered(until)))
            .min();
        Instant::now() >= until.expect("a progress handler has an owning cancellable scope")
    })
}

fn wait_for_database_deadline(_: i32) -> bool {
    #[cfg(test)]
    if let Some(notify) = test_support::DATABASE_BUSY.with_borrow_mut(Option::take) {
        notify();
    }
    let Some(remaining) = remaining_database_wait() else {
        return false;
    };
    std::thread::sleep(remaining.min(Duration::from_millis(10)));
    remaining_database_wait().is_some()
}

fn set_cancellation_handler(conn: &mut Connection, enabled: bool) -> rusqlite::Result<()> {
    if enabled {
        conn.progress_handler(1000, Some(database_cancelled))
    } else {
        conn.progress_handler(0, None::<fn() -> bool>)
    }
}

struct DatabaseBudget<'a> {
    conn: &'a mut Connection,
    identity: usize,
    previous_timeout: Option<Duration>,
    cancellation_changed: bool,
    active: bool,
}

impl<'a> DatabaseBudget<'a> {
    fn new(
        conn: &'a mut Connection,
        deadline: Deadline,
        kind: ScopeKind,
        shared: Option<&SharedDeadline>,
    ) -> Result<Self, CafleetError> {
        let identity = std::ptr::from_ref(conn).addr();
        let nested = DATABASE_WAITS.with(|waits| {
            if let Some(owner) = waits.borrow().identity {
                assert_eq!(
                    owner, identity,
                    "nested database scopes use the same connection"
                );
                true
            } else {
                false
            }
        });
        let previous_timeout = if nested {
            None
        } else {
            let ms: u32 = conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
            Some(Duration::from_millis(u64::from(ms)))
        };
        conn.busy_handler(Some(wait_for_database_deadline))?;
        let (previous_cancellable, cancellable) = DATABASE_WAITS.with(|waits| {
            let mut waits = waits.borrow_mut();
            let previous_cancellable = waits.cancellable();
            waits.identity = Some(identity);
            let inherited = waits
                .innermost_deadline()
                .map(|inherited| inherited.instant());
            waits.frames.push(DatabaseWait {
                deadline,
                completion: kind == ScopeKind::Completion,
                cancellation: (kind == ScopeKind::Cancellable).then(|| {
                    inherited.map_or(deadline.instant(), |until| until.min(deadline.instant()))
                }),
                shared: shared.cloned(),
            });
            (previous_cancellable, waits.cancellable())
        });
        let budget = Self {
            conn,
            identity,
            previous_timeout,
            cancellation_changed: previous_cancellable != cancellable,
            active: true,
        };
        if budget.cancellation_changed {
            set_cancellation_handler(budget.conn, cancellable)?;
        }
        Ok(budget)
    }

    fn restore(&mut self) -> Result<(), CafleetError> {
        if !self.active {
            return Ok(());
        }
        let cancellable = DATABASE_WAITS.with(|waits| {
            let mut waits = waits.borrow_mut();
            assert_eq!(waits.identity, Some(self.identity));
            waits
                .frames
                .pop()
                .expect("an active database budget is registered");
            if waits.frames.is_empty() {
                waits.identity = None;
            }
            waits.cancellable()
        });
        self.active = false;
        let restored = match self.previous_timeout {
            Some(timeout) => self.conn.busy_timeout(timeout),
            None => self.conn.busy_handler(Some(wait_for_database_deadline)),
        };
        let handler = if self.cancellation_changed {
            set_cancellation_handler(self.conn, cancellable)
        } else {
            Ok(())
        };
        CafleetError::merge_cleanup(
            restored.map_err(CafleetError::from),
            handler.map_err(CafleetError::from),
        )
    }
}

impl Drop for DatabaseBudget<'_> {
    fn drop(&mut self) {
        self.restore()
            .expect("an open borrowed connection accepts busy-handler restoration");
    }
}

pub(crate) fn with_database_budget<T>(
    conn: &mut Connection,
    deadline: Deadline,
    operation: impl FnOnce(&mut Connection) -> Result<T, CafleetError>,
) -> Result<T, CafleetError> {
    deadline.remaining()?;
    scoped_database_budget(conn, deadline, ScopeKind::Wait, None, operation)
}

/// Like [`with_database_budget`] until `until`, and statements also abort once it passes. A
/// value or an interrupted statement that returns after `until` fails with `DeadlineExceeded`;
/// every other error returns unchanged.
pub(crate) fn with_database_deadline<T>(
    conn: &mut Connection,
    until: Instant,
    operation: impl FnOnce(&mut Connection) -> Result<T, CafleetError>,
) -> Result<T, CafleetError> {
    let deadline = Deadline::until(until);
    deadline.remaining()?;
    let result = scoped_database_budget(conn, deadline, ScopeKind::Cancellable, None, operation);
    past_deadline(result, || deadline)
}

/// Like [`with_database_deadline`], and the scope also ends once `shared`, which another thread
/// may lower mid-statement, passes.
pub(crate) fn with_shared_database_deadline<T>(
    conn: &mut Connection,
    until: Instant,
    shared: &SharedDeadline,
    operation: impl FnOnce(&mut Connection) -> Result<T, CafleetError>,
) -> Result<T, CafleetError> {
    let effective =
        || Deadline::until(shared_instant(shared).map_or(until, |lowered| until.min(lowered)));
    effective().remaining()?;
    let result = scoped_database_budget(
        conn,
        Deadline::until(until),
        ScopeKind::Cancellable,
        Some(shared),
        operation,
    );
    past_deadline(result, effective)
}

fn past_deadline<T>(
    result: Result<T, CafleetError>,
    deadline: impl Fn() -> Deadline,
) -> Result<T, CafleetError> {
    match result {
        Ok(value) => deadline().remaining().map(|_| value),
        Err(error) if error.interrupted() && deadline().remaining().is_err() => {
            Err(CafleetError::DeadlineExceeded)
        }
        Err(error) => Err(error),
    }
}

// Pane side effects are irreversible; mandatory storage finalization gets a
// bounded grace period independent of the input deadline.
const COMPLETION_GRACE: Duration = Duration::from_secs(1);

pub(crate) fn complete_database_budget<T>(
    conn: &mut Connection,
    deadline: Deadline,
    operation: impl FnOnce(&mut Connection) -> Result<T, CafleetError>,
) -> Result<T, CafleetError> {
    scoped_database_budget(
        conn,
        Deadline::until(deadline.instant().max(Instant::now() + COMPLETION_GRACE)),
        ScopeKind::Completion,
        None,
        operation,
    )
}

fn scoped_database_budget<T>(
    conn: &mut Connection,
    deadline: Deadline,
    kind: ScopeKind,
    shared: Option<&SharedDeadline>,
    operation: impl FnOnce(&mut Connection) -> Result<T, CafleetError>,
) -> Result<T, CafleetError> {
    let mut budget = DatabaseBudget::new(conn, deadline, kind, shared)?;
    let result = operation(budget.conn);
    let restored = budget.restore().map_err(|error| {
        CafleetError::App(format!(
            "restoring database wait failed: {}",
            error.message()
        ))
    });
    CafleetError::merge_cleanup(result, restored)
}

#[cfg(test)]
pub(crate) mod test_support {
    pub(super) fn trace_cli_connection(mut conn: rusqlite::Connection) -> rusqlite::Connection {
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        use std::io::Write;

        if let Some(path) = std::env::var_os("CAFLEET_TEST_SQL_TRACE") {
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            conn.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(stmt, _) = event {
                        let sql = stmt.expanded_sql().expect("expanded SQL");
                        writeln!(file, "{sql}").unwrap();
                    }
                }),
            )
            .unwrap();
        }
        conn
    }

    type BusyObserver = Option<Box<dyn FnOnce()>>;

    thread_local! {
        pub(crate) static DATABASE_BUSY: std::cell::RefCell<BusyObserver> =
            const { std::cell::RefCell::new(None) };
    }

    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Instant;

    use rusqlite::Connection;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use rusqlite::types::Value;
    use tempfile::TempDir;

    /// The database URL in-memory test connections report in path-bearing messages.
    pub(super) const IN_MEMORY_LABEL: &str = "sqlite:///in-memory-test.db";

    /// A private in-memory database carrying the PRAGMAs every `connect` applies.
    pub(crate) fn memory_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")
            .unwrap();
        conn
    }

    pub(crate) fn initialized_memory_conn() -> Connection {
        let mut conn = memory_conn();
        crate::db::initialize(&mut conn, IN_MEMORY_LABEL).unwrap();
        conn
    }

    pub(crate) fn initialized_file_conn(dir: &TempDir) -> Connection {
        let url = format!("sqlite:///{}", dir.path().join("broker.db").display());
        let mut conn = crate::db::connect(&url).unwrap();
        crate::db::initialize(&mut conn, &url).unwrap();
        conn
    }

    pub(crate) fn table_rows(conn: &Connection, sql: &str) -> Vec<Vec<Value>> {
        let mut statement = conn.prepare(sql).unwrap();
        let width = statement.column_count();
        statement
            .query_map([], |row| (0..width).map(|column| row.get(column)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[derive(Debug, PartialEq)]
    pub(crate) struct TableSnapshot {
        pub(crate) name: String,
        pub(crate) rows: Vec<Vec<Value>>,
    }

    pub(crate) fn table_snapshot(
        conn: &Connection,
        include: impl Fn(&str) -> bool,
    ) -> Vec<TableSnapshot> {
        let names = conn
            .prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        names
            .into_iter()
            .filter(|name| include(name))
            .map(|name| {
                let quoted = name.replace('"', "\"\"");
                let rows = table_rows(conn, &format!("SELECT * FROM \"{quoted}\" ORDER BY rowid"));
                TableSnapshot { name, rows }
            })
            .collect()
    }

    /// Records the inherited database budget of every read of `table` on the wrapped
    /// connection, clearing the authorizer on drop.
    pub(crate) struct ReadBudgets<'a> {
        conn: &'a mut Connection,
        budgets: mpsc::Receiver<Instant>,
    }

    pub(crate) fn record_read_budgets<'a>(
        conn: &'a mut Connection,
        table: &'static str,
    ) -> ReadBudgets<'a> {
        let (recorded, budgets) = mpsc::channel();
        conn.authorizer(Some(move |context: AuthContext<'_>| {
            if matches!(context.action, AuthAction::Read { table_name, .. } if table_name == table)
            {
                let until = crate::time::Deadline::inherited_or_new().instant();
                recorded.send(until).unwrap();
            }
            Authorization::Allow
        }))
        .unwrap();
        ReadBudgets { conn, budgets }
    }

    impl ReadBudgets<'_> {
        pub(crate) fn take(&self) -> Vec<Instant> {
            self.budgets.try_iter().collect()
        }
    }

    impl std::ops::Deref for ReadBudgets<'_> {
        type Target = Connection;
        fn deref(&self) -> &Connection {
            self.conn
        }
    }

    impl std::ops::DerefMut for ReadBudgets<'_> {
        fn deref_mut(&mut self) -> &mut Connection {
            self.conn
        }
    }

    impl Drop for ReadBudgets<'_> {
        fn drop(&mut self) {
            self.conn
                .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
                .unwrap();
        }
    }

    /// A storage fault a test arms and clears. `Abort` installs a trigger in the database file,
    /// so every connection's matching statement fails with `message`; `RefuseCommit` turns each
    /// commit on the arming connection into a rollback.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum FaultPlan {
        Abort {
            trigger: &'static str,
            on: &'static str,
            message: &'static str,
        },
        RefuseCommit,
    }

    impl FaultPlan {
        pub(crate) fn arm(self, conn: &mut Connection) {
            match self {
                Self::Abort {
                    trigger,
                    on,
                    message,
                } => conn
                    .execute_batch(&format!(
                        "CREATE TRIGGER {trigger} {on} BEGIN SELECT RAISE(ABORT,'{message}'); END"
                    ))
                    .unwrap(),
                Self::RefuseCommit => conn.commit_hook(Some(|| true)).unwrap(),
            }
        }

        pub(crate) fn clear(self, conn: &mut Connection) {
            match self {
                Self::Abort { trigger, .. } => conn
                    .execute_batch(&format!("DROP TRIGGER {trigger}"))
                    .unwrap(),
                Self::RefuseCommit => conn.commit_hook(None::<fn() -> bool>).unwrap(),
            }
        }
    }

    pub(super) fn text(conn: &Connection, sql: &str) -> String {
        conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn wal_snapshot(database: &Path) -> [Vec<u8>; 3] {
        ["", "-wal", "-shm"]
            .map(|suffix| std::fs::read(format!("{}{suffix}", database.display())).unwrap())
    }

    pub(crate) struct PriorVersionWal {
        _reader: Connection,
        _writer: Connection,
        _dir: TempDir,
        pub(crate) path: PathBuf,
        pub(super) before: [Vec<u8>; 3],
    }

    impl PriorVersionWal {
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("prior %23 #?.db");
            let settings = crate::config::Settings::for_database(&path);
            let url = &settings.database_url;
            let mut writer = crate::db::connect(url).unwrap();
            crate::db::initialize(&mut writer, url).unwrap();
            writer
                .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0")
                .unwrap();
            crate::broker::fleets::test_support::create_fleet_fixture(&mut writer, "prior-fleet");
            let reader = crate::db::connect_read_only(url).unwrap();
            reader.execute_batch("BEGIN").unwrap();
            let version = "SELECT cafleet_version FROM cafleet_database";
            assert_eq!(text(&reader, version), crate::cli::VERSION);
            let previous_snapshot = wal_snapshot(&path);

            // The main file still records the current version while the WAL commits the prior version.
            writer
                .execute("UPDATE cafleet_database SET cafleet_version='0.44.0'", [])
                .unwrap();
            assert_eq!(text(&reader, version), crate::cli::VERSION);
            let before = wal_snapshot(&path);
            assert!(before[0] == previous_snapshot[0]);
            assert!(before[1].len() > previous_snapshot[1].len());

            Self {
                _reader: reader,
                _writer: writer,
                _dir: dir,
                path,
                before,
            }
        }

        pub(crate) fn assert_unchanged(&self) {
            assert!(wal_snapshot(&self.path) == self.before);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::broker::members::test_support::register;
    use crate::broker::runtime::InputKind;
    use crate::broker::runtime::test_support::{Fixture, create_run};
    use crate::db::test_support::{
        IN_MEMORY_LABEL, memory_conn, table_rows as rows, table_snapshot, text,
    };
    use crate::db::*;
    use rusqlite::ErrorCode;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    fn integer(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    #[test]
    #[ignore = "explicit baseline export requires CAFLEET_RUST_OBSERVATION"]
    fn go_port_observation() {
        use crate::assets::{EXTENSIONS, PRESETS, SKILLS};
        use std::collections::BTreeMap;
        use std::fs::File;
        use std::os::unix::fs::OpenOptionsExt;

        fn asset_text(files: &'static [(&str, &[u8])]) -> BTreeMap<&'static str, &'static str> {
            files
                .iter()
                .map(|&(path, bytes)| {
                    let text = std::str::from_utf8(bytes).unwrap_or_else(|error| {
                        panic!("embedded asset {path} is not UTF-8: {error}")
                    });
                    (path, text)
                })
                .collect()
        }

        let path = std::env::var_os("CAFLEET_RUST_OBSERVATION")
            .expect("CAFLEET_RUST_OBSERVATION names a new output file in private scratch");
        let observation = serde_json::json!({
            "Version": crate::cli::VERSION,
            "SchemaSQL": SCHEMA_SQL,
            "Skills": asset_text(SKILLS),
            "Presets": asset_text(PRESETS),
            "Extensions": asset_text(EXTENSIONS),
        });
        let file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap_or_else(|error| panic!("cannot create observation at {path:?}: {error}"));
        serde_json::to_writer(file, &observation).expect("write the baseline observation");
    }

    #[test]
    fn member_schema_has_only_registration_columns() {
        let conn = test_support::initialized_memory_conn();
        let columns = conn
            .prepare("SELECT name FROM pragma_table_info('members') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            columns,
            [
                "member_id",
                "fleet_id",
                "name",
                "description",
                "status",
                "registered_at"
            ]
        );
    }

    #[test]
    fn existing_file_modes_keep_pragmas_and_enforce_read_only_access() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.db");
        let url = format!("sqlite:///{}", path.display());
        for read_only in [true, false] {
            let opened = open_existing(&url, read_only).unwrap();
            assert!(opened.is_none(), "{read_only}");
            assert!(!path.try_exists().unwrap(), "{read_only}");
        }
        let conn = connect(&url).unwrap();
        conn.execute_batch("CREATE TABLE probe(x)").unwrap();
        let writable = open_existing(&url, false).unwrap().unwrap();
        writable.execute("INSERT INTO probe VALUES(7)", []).unwrap();
        let reader = open_existing(&url, true).unwrap().unwrap();
        for (name, conn) in [("writable", &writable), ("reader", &reader)] {
            assert_eq!(integer(conn, "PRAGMA foreign_keys"), 1, "{name}");
            assert_eq!(integer(conn, "PRAGMA busy_timeout"), 5000, "{name}");
        }
        let error = reader.execute("UPDATE probe SET x=9", []).unwrap_err();
        assert_eq!(error.sqlite_error_code(), Some(ErrorCode::ReadOnly));
        assert_eq!(integer(&reader, "SELECT x FROM probe"), 7);
    }

    #[test]
    fn preflight_and_initialization_preserve_foreign_files_and_error_causes() {
        let cases = [
            ("foreign", true, "PRAGMA application_id=42"),
            ("sqlite", false, "CREATE TABLE sqlite(x)"),
            ("sqlitebackup", false, "CREATE TABLE sqlitebackup(x)"),
            ("SQLITEbackup", false, "CREATE TABLE SQLITEbackup(x)"),
            ("table", true, "DROP TABLE cafleet_database"),
            ("row", true, "DELETE FROM cafleet_database"),
            (
                "version",
                true,
                "UPDATE cafleet_database SET cafleet_version='0.0.0'",
            ),
            (
                "blob version",
                true,
                "UPDATE cafleet_database SET cafleet_version=X'3030'",
            ),
            (
                "malformed",
                false,
                "PRAGMA application_id=42; CREATE TABLE broken(x);
                PRAGMA writable_schema=ON; UPDATE sqlite_schema SET sql='CREATE TABLE'",
            ),
            ("text", false, "not a database"),
        ];
        for (name, current, contents) in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(name);
            let url = format!("sqlite:///{}", path.display());
            if name == "text" {
                std::fs::write(&path, contents).unwrap();
            } else {
                let mut conn = connect(&url).unwrap();
                if current {
                    initialize(&mut conn, &url).unwrap();
                }
                conn.execute_batch(contents).unwrap();
            }
            let bytes = || std::fs::read(&path).unwrap();
            let before = bytes();
            let state = classify_existing_schema(&url, Deadline::new());
            assert!(bytes() == before, "{name}: preflight");
            let error = initialize(&mut connect(&url).unwrap(), &url).expect_err(name);
            assert!(bytes() == before, "{name}: initialization");
            for failure in [state.require_current().unwrap_err(), error] {
                if name == "malformed" {
                    assert!(
                        failure.message().contains("malformed database schema"),
                        "{name}: {failure}"
                    );
                } else if name == "blob version" {
                    assert!(
                        matches!(
                            failure,
                            CafleetError::InvalidStoredValue { field, value }
                                if field == "cafleet_database.cafleet_version" && value == "unexpected SQLite value"
                        ),
                        "{name}"
                    );
                } else {
                    let expected = format!(
                        "database format is incompatible at '{}'; choose an empty database path and run 'cafleet setup'.",
                        path.display()
                    );
                    assert_eq!(failure.message(), expected, "{name}");
                }
            }
        }
    }

    #[test]
    fn initialization_accepts_unmarked_schema_with_only_sqlite_sequence() {
        let mut conn = memory_conn();
        conn.execute_batch(
            "CREATE TABLE temporary_user_table(id INTEGER PRIMARY KEY AUTOINCREMENT);
             DROP TABLE temporary_user_table;",
        )
        .unwrap();
        assert_eq!(
            rows(&conn, "SELECT name FROM sqlite_schema ORDER BY name"),
            vec![vec![rusqlite::types::Value::Text("sqlite_sequence".into())]]
        );
        assert_eq!(classify_schema(&conn).unwrap(), Classification::Missing);
        initialize(&mut conn, IN_MEMORY_LABEL).unwrap();
        assert_eq!(classify_schema(&conn).unwrap(), Classification::Current);
    }

    #[test]
    fn conflicting_view_passes_preflight_and_rolls_back_initialization() {
        let mut conn = memory_conn();
        conn.execute_batch("CREATE VIEW cafleet_database AS SELECT 1")
            .unwrap();
        assert_eq!(classify_schema(&conn).unwrap(), Classification::Missing);
        let catalog = "SELECT type, name, sql FROM sqlite_schema ORDER BY name";
        let before = rows(&conn, catalog);
        let error = initialize(&mut conn, IN_MEMORY_LABEL).unwrap_err();
        assert!(
            error
                .message()
                .contains("view cafleet_database already exists"),
            "{error}"
        );
        assert!(conn.is_autocommit());
        assert_eq!(integer(&conn, "PRAGMA application_id"), 0);
        assert_eq!(rows(&conn, catalog), before);
    }

    #[test]
    fn concurrent_initialization_of_one_fresh_file_applies_the_schema_once() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:///{}", dir.path().join("fresh.db").display());
        let barrier = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let initializers = [0, 1].map(|_| {
                scope.spawn(|| {
                    let mut conn = connect(&url).unwrap();
                    assert_eq!(classify_schema(&conn).unwrap(), Classification::Missing);
                    barrier.wait();
                    initialize(&mut conn, &url).unwrap()
                })
            });
            initializers.map(|initializer| initializer.join().unwrap())
        });
        assert!(matches!(
            results,
            [Initialization::Applied, Initialization::AlreadyCurrent]
                | [Initialization::AlreadyCurrent, Initialization::Applied]
        ));
        let conn = connect(&url).unwrap();
        assert_eq!(rows(&conn, "SELECT * FROM cafleet_database").len(), 1);
        classify_selected_schema(&conn, &url)
            .require_current()
            .unwrap();
    }

    #[test]
    fn invalid_candidate_rolls_back_identity_schema_and_version_before_retry() {
        let mut conn = memory_conn();
        let catalog = "SELECT type, name, sql FROM sqlite_schema ORDER BY name";
        let before = rows(&conn, catalog);
        let rejected = initialize_with(&mut conn, IN_MEMORY_LABEL, |candidate| {
            assert!(!candidate.is_autocommit());
            assert_eq!(integer(candidate, "PRAGMA application_id"), APPLICATION_ID);
            assert_eq!(
                integer(candidate, "SELECT count(*) FROM cafleet_database"),
                1
            );
            Err(CafleetError::App("invalid setup candidate".into()))
        })
        .unwrap_err();
        assert_eq!(rejected.message(), "invalid setup candidate");
        assert!(conn.is_autocommit());
        assert_eq!(integer(&conn, "PRAGMA application_id"), 0);
        assert_eq!(rows(&conn, catalog), before);
        assert!(matches!(
            initialize(&mut conn, IN_MEMORY_LABEL).unwrap(),
            Initialization::Applied
        ));
        assert_eq!(integer(&conn, "SELECT count(*) FROM cafleet_database"), 1);
    }

    #[test]
    fn failed_initialization_rolls_back_identity_and_tables() {
        let mut conn = memory_conn();
        conn.execute_batch("CREATE VIEW v AS SELECT 1").unwrap();
        assert_eq!(classify_schema(&conn).unwrap(), Classification::Missing);
        let before = table_snapshot(&conn, |_| true);
        conn.execute_batch("PRAGMA max_page_count=1").unwrap();
        let error = initialize(&mut conn, IN_MEMORY_LABEL).unwrap_err();
        assert!(
            error.message().contains("database or disk is full"),
            "{error}"
        );
        assert!(conn.is_autocommit());
        assert_eq!(integer(&conn, "PRAGMA application_id"), 0);
        assert_eq!(table_snapshot(&conn, |_| true), before);
    }

    fn constraint(conn: &Connection, sql: &str) {
        let error = conn.execute(sql, []).expect_err(sql);
        assert_eq!(
            error.sqlite_error_code(),
            Some(ErrorCode::ConstraintViolation),
            "{sql}"
        );
    }

    #[test]
    fn reinitialization_preserves_populated_rows_and_distinct_database_identity() {
        let mut fixture = Fixture::new();
        let conn = &mut fixture.conn;
        let url = format!("sqlite:///{}", conn.path().unwrap());
        assert_eq!(integer(conn, "PRAGMA application_id"), 1128351299);
        let version = "SELECT cafleet_version FROM cafleet_database WHERE singleton_id=1";
        assert_eq!(text(conn, version), crate::cli::VERSION);
        let id = "SELECT instance_id FROM runtime_database_identity WHERE singleton_id=1";
        let instance = text(conn, id);
        assert_eq!(instance.len(), 32);
        assert!(instance.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(instance, text(&test_support::initialized_memory_conn(), id));
        constraint(
            conn,
            "INSERT INTO runtime_database_identity SELECT 2,instance_id FROM runtime_database_identity",
        );
        let before = table_snapshot(conn, |_| true);
        initialize(conn, &url).unwrap();
        assert_eq!(table_snapshot(&connect(&url).unwrap(), |_| true), before);
    }

    #[test]
    fn publishing_a_pending_placement_requires_all_pane_fields() {
        let mut fixture = Fixture::new();
        register(&mut fixture.conn, fixture.fleet, "pending", None);
        constraint(
            &fixture.conn,
            "UPDATE member_placements SET mux_pane_id='%7' WHERE mux_pane_id IS NULL",
        );
        let published = fixture.conn.execute(
            "UPDATE member_placements SET mux_pane_id='%7', mux_window_id='@3', mux_window_name='worker'
             WHERE mux_pane_id IS NULL", []
        ).unwrap();
        assert_eq!(published, 1);
    }

    #[test]
    fn queued_reservations_are_exclusive_per_recipient() {
        let mut fixture = Fixture::new();
        let ids = [fixture.director, fixture.member, fixture.director].map(|to| {
            crate::broker::send_message(&mut fixture.conn, fixture.director, to, "queued")
                .unwrap()
                .message_id
        });
        let hold = "UPDATE messages SET preview_reserved_at=created_at WHERE message_id=?1";
        let release = "UPDATE messages SET preview_reserved_at=NULL WHERE message_id=?1";
        let reserve = |id| fixture.conn.execute(hold, [id]);
        let [first, separate, second] = ids;
        assert_eq!(reserve(first).unwrap(), 1);
        assert_eq!(reserve(separate).unwrap(), 1);
        let error = reserve(second).unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(ErrorCode::ConstraintViolation)
        );
        assert_eq!(fixture.conn.execute(release, [first]).unwrap(), 1);
        assert_eq!(reserve(second).unwrap(), 1);
        let terminal = fixture.conn.execute(
            "UPDATE messages SET status_state='sent' WHERE message_id=?1",
            [second],
        );
        assert_eq!(
            terminal.unwrap_err().sqlite_error_code(),
            Some(ErrorCode::ConstraintViolation)
        );
    }

    #[test]
    fn evidence_storage_uses_only_the_interaction_json_digest() {
        let fixture = Fixture::new();
        let duplicate_columns: i64 = fixture
            .conn
            .query_row(
                "SELECT (SELECT count(*) FROM pragma_table_info('member_interactions') WHERE name='evidence_digest')
                      + (SELECT count(*) FROM pragma_table_info('member_runs') WHERE name='permission_argv_json')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(duplicate_columns, 0);
    }

    #[test]
    fn interaction_closure_and_inbox_notification_require_paired_fields() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        fixture.open(&owner);
        let conn = &fixture.conn;
        let next = "INSERT INTO member_interactions
            (run_id,episode_seq,classification,opened_at,evidence_json)
            SELECT run_id,2,classification,opened_at,evidence_json FROM member_interactions";
        for violation in [
            "UPDATE member_interactions SET closed_at=opened_at",
            "UPDATE member_runtime_events SET message_id=NULL",
            "DELETE FROM messages",
            next,
        ] {
            constraint(conn, violation);
        }
        let close =
            "UPDATE member_interactions SET closed_at=opened_at, close_reason='not_visible'";
        assert_eq!(conn.execute(close, []).unwrap(), 1);
        assert_eq!(conn.execute(next, []).unwrap(), 1);
    }

    #[test]
    fn terminal_history_allows_a_successor_with_its_own_events_and_input_keys() {
        let mut fixture = Fixture::new();
        let populate = |f: &mut Fixture| {
            let owner = f.activate();
            f.input(&owner, "prompt:one", InputKind::Prompt);
            f.open(&owner).message_id.unwrap()
        };
        let first = populate(&mut fixture);
        let conn = &mut fixture.conn;
        conn.execute("UPDATE member_runs SET status='exited'", [])
            .unwrap();
        let spec = Fixture::spec(conn, fixture.fleet, fixture.director, fixture.member);
        fixture.run = create_run(conn, &spec).unwrap();
        assert_ne!(first, populate(&mut fixture));
        let conn = &fixture.conn;
        for violation in [
            "UPDATE member_runs SET status='running' WHERE status='exited'",
            "UPDATE member_runtime_events SET run_id=(SELECT max(run_id) FROM member_runs)",
            "UPDATE member_input_operations SET run_id=(SELECT max(run_id) FROM member_runs)",
            "UPDATE member_input_operations SET state='settled'",
            "DELETE FROM member_runs WHERE status='exited'",
        ] {
            constraint(conn, violation);
        }
        assert_eq!(integer(conn, "SELECT count(*) FROM member_runs"), 2);
    }

    #[test]
    fn current_wal_database_stays_compatible_during_sustained_commits() {
        use std::sync::mpsc::{self, RecvTimeoutError};

        let dir = tempfile::tempdir().unwrap();
        let writer = test_support::initialized_file_conn(&dir);
        let url = format!("sqlite:///{}", writer.path().unwrap());
        writer
            .execute_batch(
                "CREATE TABLE payload(bytes BLOB);
             INSERT INTO payload VALUES(zeroblob(32 * 1024 * 1024));
             PRAGMA journal_mode=WAL; PRAGMA synchronous=OFF; PRAGMA wal_autocheckpoint=0;",
            )
            .unwrap();
        let (start, started) = mpsc::sync_channel(0);
        let (stop, stopped) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            writer
                .execute_batch("CREATE TABLE progress(n); INSERT INTO progress VALUES(0)")
                .unwrap();
            start.send(()).unwrap();
            while let Err(RecvTimeoutError::Timeout) =
                stopped.recv_timeout(Duration::from_millis(1))
            {
                writer.execute("UPDATE progress SET n=n+1", []).unwrap();
            }
        });
        started.recv().unwrap();
        let deadline = Deadline::until(Instant::now() + Duration::from_secs(1));
        let state = classify_existing_schema(&url, deadline);
        stop.send(()).unwrap();
        worker.join().unwrap();
        assert!(matches!(state, SchemaState::Current), "{state:?}");
    }

    #[test]
    fn missing_shm_reads_the_wal_only_version_without_changing_the_source() {
        let fixture = test_support::PriorVersionWal::new();
        let [main, wal, _] = &fixture.before;
        let path = fixture.path.with_file_name("copy.db");
        let wal_path = path.with_extension("db-wal");
        std::fs::write(&path, main).unwrap();
        std::fs::write(&wal_path, wal).unwrap();
        let url = crate::config::Settings::for_database(&path).database_url;
        let state = classify_existing_schema(&url, Deadline::inherited_or_new());
        assert!(
            matches!(state, SchemaState::Incompatible { .. }),
            "{state:?}"
        );
        assert!(!path.with_extension("db-shm").try_exists().unwrap());
        assert!(std::fs::read(path).unwrap() == *main);
        assert!(std::fs::read(wal_path).unwrap() == *wal);
    }

    #[test]
    #[ignore = "owned subprocess entry for relative database paths"]
    fn open_from_working_directory_child() {
        let url = std::env::var("CAFLEET_TEST_DATABASE_URL").unwrap();
        initialize(&mut connect(&url).unwrap(), &url).unwrap();
        let reader = open_existing(&url, true).unwrap().unwrap();
        classify_selected_schema(&reader, &url)
            .require_current()
            .unwrap();
    }

    #[test]
    fn uri_like_database_paths_are_literal_filenames() {
        let dir = tempfile::tempdir().unwrap();
        let output = crate::cli::test_support::run_test_child(
            std::process::Command::new(std::env::current_exe().unwrap())
                .current_dir(dir.path())
                .env("CAFLEET_TEST_DATABASE_URL", "sqlite:///file:x?mode=memory"),
            test_path!(open_from_working_directory_child),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = dir.path().join("file:x?mode=memory");
        let conn =
            Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(classify_schema(&conn).unwrap(), Classification::Current);
    }

    const COUNT_STEPS: &str = "WITH RECURSIVE steps(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM steps WHERE n<2048) SELECT count(*) FROM steps";

    fn count_steps(conn: &Connection) -> rusqlite::Result<i64> {
        conn.query_row(COUNT_STEPS, [], |row| row.get(0))
    }

    fn after_parent_expiry(
        conn: &mut Connection,
        operation: impl FnOnce(&mut Connection, Deadline) -> Result<(), CafleetError>,
    ) -> CafleetError {
        let shared = SharedDeadline::default();
        with_shared_database_deadline(conn, Deadline::new().instant(), &shared, |conn| {
            let expired = Instant::now();
            *shared.lock().unwrap() = Some(expired);
            operation(conn, Deadline::until(expired))
        })
        .unwrap_err()
    }

    #[test]
    fn cancelled_parent_allows_a_contended_completion_to_commit() {
        let mut fixture = Fixture::new();
        let reader = fixture.reopen();
        reader.execute_batch("BEGIN; SELECT * FROM fleets").unwrap();
        let error = after_parent_expiry(&mut fixture.conn, |conn, expired| {
            complete_database_budget(conn, expired, |conn| {
                let tx = conn.transaction()?;
                tx.execute(&format!("CREATE TABLE finalized AS {COUNT_STEPS}"), [])?;
                test_support::DATABASE_BUSY.set(Some(Box::new(move || drop(reader))));
                tx.commit()?;
                Ok(())
            })
        });
        assert!(matches!(error, CafleetError::DeadlineExceeded), "{error}");
        assert!(test_support::DATABASE_BUSY.take().is_none());
        assert_eq!(integer(&fixture.reopen(), "SELECT * FROM finalized"), 2048);
    }

    #[test]
    fn completion_restores_parent_cancellation_on_return_and_unwind() {
        let mut conn = memory_conn();
        for unwind in [false, true] {
            let error = after_parent_expiry(&mut conn, |conn, expired| {
                let exit = catch_unwind(AssertUnwindSafe(|| {
                    complete_database_budget(conn, expired, |conn| {
                        let steps = count_steps(conn)?;
                        if unwind {
                            panic!("unwind completion");
                        }
                        Ok(steps)
                    })
                }));
                assert_eq!(exit.is_err(), unwind, "unwind={unwind}");
                if let Ok(steps) = exit {
                    assert_eq!(steps.unwrap(), 2048);
                }
                let error = count_steps(conn).unwrap_err();
                assert_eq!(
                    error.sqlite_error_code(),
                    Some(ErrorCode::OperationInterrupted),
                    "unwind={unwind}"
                );
                Err::<(), _>(error.into())
            });
            assert!(
                matches!(error, CafleetError::DeadlineExceeded),
                "unwind={unwind}"
            );
            assert_eq!(count_steps(&conn).unwrap(), 2048, "unwind={unwind}");
        }
    }

    #[test]
    fn expired_completion_reports_contention_after_bounded_grace() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("completion.db");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("CREATE TABLE probe(value INTEGER); BEGIN IMMEDIATE;")
            .unwrap();
        let mut conn = Connection::open(&path).unwrap();
        let started = Instant::now();
        let expired = Deadline::until(started - Duration::from_millis(1));
        let error = complete_database_budget(&mut conn, expired, |conn| {
            conn.execute("INSERT INTO probe VALUES(42)", [])
                .map_err(crate::error::CafleetError::from)
        })
        .unwrap_err();
        assert!(error.message().contains("database is locked"));
        assert!(started.elapsed() >= COMPLETION_GRACE * 9 / 10);
        assert!(started.elapsed() < COMPLETION_GRACE * 2);
    }

    #[test]
    fn later_nested_database_deadline_keeps_the_earliest_outer_budget() {
        const SLOW_SUM: &str = "WITH RECURSIVE counter(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM counter WHERE x<1000000000) SELECT sum(x) FROM counter";
        let mut conn = memory_conn();
        let started = Instant::now();
        let outer_until = started + Duration::from_millis(100);
        let result = with_database_deadline(&mut conn, outer_until, |conn| {
            with_database_deadline(conn, started + Duration::from_secs(1), |conn| {
                Ok(conn.query_row(SLOW_SUM, [], |row| row.get::<_, i64>(0))?)
            })
        });
        assert!(
            matches!(result, Err(CafleetError::DeadlineExceeded)),
            "{result:?}"
        );
        assert!(started.elapsed() >= Duration::from_millis(70));
        assert!(started.elapsed() < Duration::from_millis(750));
        assert_eq!(count_steps(&conn).unwrap(), 2048);
    }

    #[test]
    fn nested_lock_wait_uses_the_outer_deadline_and_restores_the_busy_timeout() {
        let fixture = Fixture::new();
        fixture.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut conn = fixture.reopen();
        conn.busy_timeout(Duration::from_millis(137)).unwrap();
        let start = Instant::now();
        let outer = Deadline::until(start + Duration::from_millis(160));
        let error = with_database_budget(&mut conn, outer, |conn| {
            with_database_budget(conn, Deadline::new(), |_| Ok(()))?;
            with_database_budget(conn, Deadline::new(), |conn| {
                Ok(conn.execute("UPDATE fleets SET name='changed'", [])?)
            })
        })
        .unwrap_err();
        assert!(matches!(error, CafleetError::DatabaseBusy(_)), "{error}");
        assert!(
            (Duration::from_millis(140)..Duration::from_millis(750)).contains(&start.elapsed())
        );
        assert_eq!(integer(&conn, "PRAGMA busy_timeout"), 137);
    }

    #[test]
    fn lowering_a_shared_deadline_preserves_a_late_permanent_error() {
        let error = after_parent_expiry(&mut memory_conn(), |_, _| {
            Err(CafleetError::App("permanent".into()))
        });
        assert!(matches!(error, CafleetError::App(message) if message == "permanent"));
    }
}
