mod wal_preflight;

use crate::error::CafleetError;
use crate::time::Deadline;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use std::time::Duration;
use std::time::Instant;

const SCHEMA_SQL: &str = include_str!(concat!(env!("OUT_DIR"), "/schema.sql"));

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
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")
        .map_err(|e| CafleetError::App(format!("failed to apply connection PRAGMAs: {e}")))?;
    Ok(conn)
}

pub(crate) fn initialize(conn: &mut Connection, database_url: &str) -> Result<(), CafleetError> {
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
        Classification::Current => return Ok(()),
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
    tx.commit().map_err(failed)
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
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%')",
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
            |row| row.get(0),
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
    type BusyObserver = Option<Box<dyn FnOnce()>>;

    thread_local! {
        pub(crate) static DATABASE_BUSY: std::cell::RefCell<BusyObserver> =
            const { std::cell::RefCell::new(None) };
    }

    use std::path::Path;
    use std::path::PathBuf;

    use std::sync::Arc;
    use std::sync::Mutex;
    use std::time::Instant;

    use rusqlite::Connection;
    use rusqlite::hooks::AuthAction;
    use rusqlite::hooks::AuthContext;
    use rusqlite::hooks::Authorization;
    use rusqlite::types::Value;
    use tempfile::TempDir;

    /// The database URL in-memory test connections report in path-bearing messages.
    pub(crate) const IN_MEMORY_LABEL: &str = "sqlite:///in-memory-test.db";

    pub(crate) const SLOW_SUM: &str = "WITH RECURSIVE counter(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM counter WHERE x<1000000000) SELECT sum(x) FROM counter";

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

    pub(crate) fn trace_statements<T>(
        conn: &mut Connection,
        operation: impl FnOnce(&Connection) -> T,
    ) -> (T, Vec<String>) {
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        let statements = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&statements);
        conn.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |event: TraceEvent<'_>| {
                if let TraceEvent::Stmt(_, sql) = event {
                    observed.lock().unwrap().push(sql.to_string());
                }
            }),
        )
        .unwrap();
        let result = operation(conn);
        conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
            .unwrap();
        (
            result,
            Arc::try_unwrap(statements).unwrap().into_inner().unwrap(),
        )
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
        budgets: Arc<Mutex<Vec<Instant>>>,
    }

    pub(crate) fn record_read_budgets<'a>(
        conn: &'a mut Connection,
        table: &'static str,
    ) -> ReadBudgets<'a> {
        let budgets = Arc::new(Mutex::new(Vec::new()));
        let recorded = budgets.clone();
        conn.authorizer(Some(move |context: AuthContext<'_>| {
            if matches!(context.action, AuthAction::Read { table_name, .. } if table_name == table)
            {
                recorded
                    .lock()
                    .unwrap()
                    .push(crate::time::Deadline::inherited_or_new().instant());
            }
            Authorization::Allow
        }))
        .unwrap();
        ReadBudgets { conn, budgets }
    }

    impl ReadBudgets<'_> {
        pub(crate) fn take(&self) -> Vec<Instant> {
            std::mem::take(&mut *self.budgets.lock().unwrap())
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

    pub(crate) struct HeldWalReader {
        conn: Connection,
        before: [(PathBuf, Vec<u8>); 3],
    }

    impl HeldWalReader {
        pub(crate) fn new(mut conn: Connection, mutation: &str) -> Self {
            crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "old-fleet");
            conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
            conn.execute_batch(mutation).unwrap();
            conn.execute_batch("BEGIN; SELECT * FROM cafleet_database")
                .unwrap();
            let before = wal_snapshot(Path::new(conn.path().unwrap()));
            Self { conn, before }
        }

        pub(crate) fn assert_unchanged(&self, context: &str) {
            for (path, bytes) in &self.before {
                assert!(
                    std::fs::read(path).unwrap() == *bytes,
                    "{context}: {} changed while the reader was active",
                    path.display()
                );
            }
        }

        pub(crate) fn rollback(self) {
            self.conn.execute_batch("ROLLBACK").unwrap();
        }
    }

    fn wal_snapshot(database: &Path) -> [(PathBuf, Vec<u8>); 3] {
        ["", "-wal", "-shm"].map(|suffix| {
            let path = PathBuf::from(format!("{}{suffix}", database.display()));
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
    }

    pub(crate) struct PriorVersionWal {
        _reader: Connection,
        _writer: Connection,
        _dir: TempDir,
        pub(crate) path: PathBuf,
        pub(super) before: [(PathBuf, Vec<u8>); 3],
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
            let current_version = |conn: &Connection| {
                conn.query_row("SELECT cafleet_version FROM cafleet_database", [], |row| {
                    row.get::<_, String>(0)
                })
                .unwrap()
            };
            assert_eq!(current_version(&reader), crate::cli::VERSION);
            let previous_snapshot = wal_snapshot(&path);

            // The main file still records the current version while the WAL commits the prior version.
            writer
                .execute("UPDATE cafleet_database SET cafleet_version='0.0.0'", [])
                .unwrap();
            assert_eq!(current_version(&reader), crate::cli::VERSION);
            let before = wal_snapshot(&path);
            assert!(before[0].1 == previous_snapshot[0].1);
            assert!(before[1].1.len() > previous_snapshot[1].1.len());

            Self {
                _reader: reader,
                _writer: writer,
                _dir: dir,
                path,
                before,
            }
        }

        pub(crate) fn assert_unchanged(&self) {
            for (path, bytes) in &self.before {
                assert!(
                    std::fs::read(path).unwrap() == *bytes,
                    "{} changed while the earlier WAL snapshot was held",
                    path.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::db::test_support::IN_MEMORY_LABEL;
    use crate::db::test_support::initialized_memory_conn;
    use crate::db::test_support::memory_conn;
    use crate::db::test_support::table_rows as rows;
    use crate::db::test_support::table_snapshot;
    use crate::db::*;

    mod existing_file_opener {
        use crate::db::tests::Connection;
        use crate::db::tests::connect;
        use crate::db::tests::connect_read_only;

        fn file_with_probe() -> (tempfile::TempDir, String) {
            let dir = tempfile::tempdir().unwrap();
            let url = format!("sqlite:///{}", dir.path().join("existing.db").display());
            let conn = connect(&url).unwrap();
            conn.execute_batch(
                "CREATE TABLE probe(value INTEGER NOT NULL); INSERT INTO probe VALUES(7);",
            )
            .unwrap();
            drop(conn);
            (dir, url)
        }

        fn assert_connection_pragmas(conn: &Connection) {
            assert_eq!(
                conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                1
            );
            assert_eq!(
                conn.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                5000
            );
        }

        #[test]
        fn absent_files_return_none_and_remain_absent_in_both_modes() {
            let dir = tempfile::tempdir().unwrap();
            for read_only in [false, true] {
                let path = dir.path().join(format!("missing-{read_only}.db"));
                let url = format!("sqlite:///{}", path.display());
                assert!(!path.exists());
                let opened = crate::db::open_existing(&url, read_only).unwrap();
                assert!(opened.is_none(), "an absent file has no connection");
                assert!(!path.exists(), "opening an absent file preserves absence");
            }
        }

        #[test]
        fn an_existing_writable_connection_keeps_pragmas_and_persists_writes() {
            let (_dir, url) = file_with_probe();
            let conn = crate::db::open_existing(&url, false)
                .unwrap()
                .expect("the existing file has a connection");
            assert_connection_pragmas(&conn);
            assert_eq!(conn.execute("UPDATE probe SET value=11", []).unwrap(), 1);
            drop(conn);
            let reopened = connect_read_only(&url).unwrap();
            assert_eq!(
                reopened
                    .query_row("SELECT value FROM probe", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                11
            );
        }

        #[test]
        fn an_existing_read_only_connection_keeps_pragmas_and_refuses_writes() {
            let (_dir, url) = file_with_probe();
            let conn = crate::db::open_existing(&url, true)
                .unwrap()
                .expect("the existing file has a connection");
            assert_connection_pragmas(&conn);
            let failure = conn.execute("UPDATE probe SET value=11", []).unwrap_err();
            assert!(
                matches!(
                    &failure,
                    rusqlite::Error::SqliteFailure(code, _)
                        if code.code == rusqlite::ErrorCode::ReadOnly
                ),
                "a valid write is refused as read-only: {failure:?}"
            );
            assert_eq!(
                conn.query_row("SELECT value FROM probe", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                7
            );
        }
    }

    fn require_current(conn: &Connection) -> Result<(), CafleetError> {
        classify_selected_schema(conn, IN_MEMORY_LABEL).require_current()
    }

    #[test]
    fn repeated_initialization_preserves_all_application_rows() {
        let mut conn = initialized_memory_conn();
        conn.execute_batch(
                "INSERT INTO fleets(fleet_id, name, created_at) VALUES(1, 'preserved', 'created');
                 INSERT INTO members(member_id, fleet_id, name, description, status, registered_at) VALUES
                    (1, 1, 'Director', 'director assignment', 'active', 'registered'),
                    (2, 1, 'worker', 'worker assignment', 'active', 'registered'),
                    (3, 1, 'departed', 'finished assignment', 'deregistered', 'registered');
                 INSERT INTO member_placements(member_id, mux_session, mux_window_id, mux_window_name, window_ordinal, column_side, mux_pane_id, backend, mux_server, coding_agent, created_at) VALUES
                    (1, 'main', '@1', 'main', 0, 'left', '%0', 'tmux', '/tmp/tmux-0/default', 'claude', 'placed'),
                    (2, 'main', NULL, NULL, 1, 'right', NULL, 'tmux', '/tmp/tmux-0/default', 'codex', 'placed');
                 UPDATE fleets SET director_member_id=1 WHERE fleet_id=1;
                 INSERT INTO messages(message_id, from_member_id, to_member_id, created_at, status_state, status_timestamp, text) VALUES
                    (7, 1, 2, 'created-7', 'queued', 'created-7', 'pending unicode 世界'),
                    (8, 1, 2, 'created-8', 'sent', 'status-8', 'sent'),
                    (9, 2, 1, 'created-9', 'uncertain', 'status-9', 'uncertain'),
                    (10, 1, 1, 'created-10', 'queued', 'created-10', 'self-send');"
            ).unwrap();
        require_current(&conn).unwrap();
        let before = table_snapshot(&conn, |_| true);
        for _ in 0..2 {
            initialize(&mut conn, IN_MEMORY_LABEL).unwrap();
            assert_eq!(table_snapshot(&conn, |_| true), before);
            require_current(&conn).unwrap();
        }
    }

    #[test]
    fn initialization_records_the_identity_and_version() {
        assert_eq!(APPLICATION_ID, 1128351299);
        let conn = initialized_memory_conn();
        assert_eq!(
            conn.query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            APPLICATION_ID
        );
        assert_eq!(
            rows(
                &conn,
                "SELECT singleton_id, cafleet_version FROM cafleet_database"
            ),
            vec![vec![
                rusqlite::types::Value::Integer(1),
                rusqlite::types::Value::Text(crate::cli::VERSION.into())
            ]]
        );
    }

    #[test]
    fn message_indexes_support_received_activity_and_queued_order() {
        let conn = initialized_memory_conn();
        for (name, expected) in [
            (
                "idx_messages_to_member_created_at",
                &["to_member_id", "created_at"][..],
            ),
            (
                "idx_messages_queued_head",
                &["to_member_id", "created_at", "message_id"][..],
            ),
        ] {
            let mut stmt = conn
                .prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
                .unwrap();
            let columns = stmt
                .query_map([name], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(columns, expected, "{name}");
        }
    }

    #[test]
    fn incompatible_files_are_left_byte_identical() {
        for (name, damage) in [
            ("cafleet_v8.db", "PRAGMA application_id=1128351288"),
            ("same_version.db", "PRAGMA application_id=1128351298"),
            (
                "cafleet_0.0.0.db",
                "UPDATE cafleet_database SET cafleet_version='0.0.0'",
            ),
        ] {
            assert_incompatible_and_untouched(name, |conn| {
                conn.execute_batch(damage).unwrap();
            });
        }
    }

    struct PreparedFile {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        url: String,
        bytes: Vec<u8>,
    }

    impl PreparedFile {
        fn new(name: &str, prepare: impl FnOnce(&mut Connection, &str)) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(name);
            let url = format!("sqlite:///{}", path.display());
            {
                let mut conn = connect(&url).unwrap();
                prepare(&mut conn, &url);
            }
            let bytes = std::fs::read(&path).unwrap();
            Self {
                _dir: dir,
                path,
                url,
                bytes,
            }
        }

        fn incompatible_message(&self) -> String {
            format!(
                "database format is incompatible at '{}'; choose an empty database path and run 'cafleet setup'.",
                self.path.display()
            )
        }

        fn assert_unchanged(&self, case: &str) {
            assert_eq!(
                std::fs::read(&self.path).unwrap(),
                self.bytes,
                "{case}: the file bytes are unchanged"
            );
        }
    }

    fn assert_incompatible_and_untouched(name: &str, damage: impl FnOnce(&Connection)) {
        let file = PreparedFile::new(name, |conn, url| {
            initialize(conn, url).unwrap();
            damage(conn);
        });
        let conn = connect_read_only(&file.url).unwrap();
        let state = crate::db::classify_selected_schema(&conn, &file.url);
        assert!(
            matches!(&state, crate::db::SchemaState::Incompatible { path: shown } if shown == file.path.to_str().unwrap()),
            "{state:?}"
        );
        assert_eq!(
            state.require_current().unwrap_err().message(),
            file.incompatible_message()
        );
        drop(conn);
        file.assert_unchanged(name);
    }

    struct OtherFileCase {
        name: &'static str,
        initialized: bool,
        damage: &'static str,
    }

    const OTHER_FILE_CASES: [OtherFileCase; 5] = [
        OtherFileCase {
            name: "recorded-other-version",
            initialized: true,
            damage: "UPDATE cafleet_database SET cafleet_version='0.0.0'",
        },
        OtherFileCase {
            name: "identity-without-version-row",
            initialized: true,
            damage: "DELETE FROM cafleet_database",
        },
        OtherFileCase {
            name: "identity-without-version-table",
            initialized: true,
            damage: "DROP TABLE cafleet_database",
        },
        OtherFileCase {
            name: "unrelated-table-only",
            initialized: false,
            damage: "CREATE TABLE sqlite(value TEXT)",
        },
        OtherFileCase {
            name: "foreign-identity-without-tables",
            initialized: false,
            damage: "PRAGMA application_id=42",
        },
    ];

    #[test]
    fn initialization_refuses_every_other_file() {
        for case in OTHER_FILE_CASES {
            let file = PreparedFile::new(&format!("{}.db", case.name), |conn, url| {
                if case.initialized {
                    initialize(conn, url).unwrap();
                }
                conn.execute_batch(case.damage).unwrap();
            });
            let mut conn = connect(&file.url).unwrap();
            let failure = initialize(&mut conn, &file.url)
                .expect_err(&format!("{}: initialization refuses the file", case.name));
            assert_eq!(
                failure.message(),
                file.incompatible_message(),
                "{}: the refusal names the URL's path",
                case.name
            );
            drop(conn);
            file.assert_unchanged(case.name);
        }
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
                    barrier.wait();
                    initialize(&mut conn, &url)
                })
            });
            initializers.map(|initializer| initializer.join().unwrap())
        });
        for (initializer, result) in results.iter().enumerate() {
            assert!(result.is_ok(), "initializer {initializer}: {result:?}");
        }
        let conn = connect(&url).unwrap();
        assert_eq!(rows(&conn, "SELECT * FROM cafleet_database").len(), 1);
        require_current(&conn).unwrap();
    }

    #[test]
    fn connection_pragmas_and_foreign_keys_protect_real_writes() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::test_support::initialized_file_conn(&dir);
        assert!(conn.execute("INSERT INTO members(fleet_id, name, description, status, registered_at) VALUES(404, 'orphan', '', 'active', '')", []).is_err());
        conn.execute_batch("INSERT INTO fleets(fleet_id, name, created_at) VALUES(1, 'valid', 'created'); INSERT INTO members(member_id, fleet_id, name, description, status, registered_at) VALUES(1, 1, 'valid', '', 'active', 'registered');").unwrap();
        for (from, to) in [(404, 1), (1, 404)] {
            assert!(conn.execute("INSERT INTO messages(from_member_id, to_member_id, created_at, status_state, status_timestamp, text) VALUES(?1, ?2, '', 'queued', '', '')", rusqlite::params![from, to]).is_err());
        }
        for url in ["postgresql:///registry", "mysql://localhost/registry"] {
            assert!(connect(url).is_err());
        }
    }

    mod placement_shape {
        use crate::db::test_support::initialized_memory_conn;
        use rusqlite::Connection;
        use rusqlite::params;

        fn fleet_with_member() -> Connection {
            let conn = initialized_memory_conn();
            conn.execute_batch(
                "INSERT INTO fleets(fleet_id, name, created_at) VALUES(1, 'layout', 'created');
                 INSERT INTO members(member_id, fleet_id, name, description, status, registered_at)
                    VALUES(1, 1, 'worker', '', 'active', 'registered');",
            )
            .unwrap();
            conn
        }

        fn insert(
            conn: &Connection,
            window_id: Option<&str>,
            window_name: Option<&str>,
            pane_id: Option<&str>,
            ordinal: i64,
            side: &str,
        ) -> rusqlite::Result<usize> {
            conn.execute(
                "INSERT INTO member_placements(member_id, mux_session, mux_window_id, mux_window_name,
                    window_ordinal, column_side, mux_pane_id, backend, mux_server, coding_agent, created_at)
                 VALUES(1, 'main', ?1, ?2, ?3, ?4, ?5, 'tmux', '/tmp/tmux-0/default', 'claude', 'placed')",
                params![window_id, window_name, ordinal, side, pane_id],
            )
        }

        #[test]
        fn a_placement_records_its_pane_window_id_and_window_name_all_together_or_none() {
            for (window_id, window_name, pane_id) in [
                (None, None, None),
                (Some("@3"), Some("cafleet-1-1"), Some("%7")),
                (Some("@3"), Some(""), Some("%7")),
            ] {
                let conn = fleet_with_member();
                insert(&conn, window_id, window_name, pane_id, 1, "left").unwrap();
            }
            for (window_id, window_name, pane_id) in [
                (Some("@3"), None, None),
                (None, Some("cafleet-1-1"), None),
                (None, None, Some("%7")),
                (Some("@3"), Some("cafleet-1-1"), None),
                (Some("@3"), None, Some("%7")),
                (None, Some("cafleet-1-1"), Some("%7")),
            ] {
                let conn = fleet_with_member();
                assert!(
                    insert(&conn, window_id, window_name, pane_id, 1, "left").is_err(),
                    "{window_id:?} {window_name:?} {pane_id:?}"
                );
            }
        }

        #[test]
        fn publishing_a_pending_placement_requires_every_concrete_field_in_one_update() {
            let conn = fleet_with_member();
            insert(&conn, None, None, None, 2, "right").unwrap();
            assert!(
                conn.execute(
                    "UPDATE member_placements SET mux_pane_id='%7' WHERE member_id=1",
                    []
                )
                .is_err()
            );
            assert_eq!(
                conn.execute(
                    "UPDATE member_placements SET mux_pane_id='%7', mux_window_id='@3', mux_window_name='cafleet-1-2' WHERE member_id=1 AND mux_pane_id IS NULL",
                    []
                )
                .unwrap(),
                1
            );
        }

        #[test]
        fn window_ordinal_and_column_side_accept_only_their_domains() {
            for (ordinal, side) in [(0, "left"), (0, "right"), (5, "left")] {
                let conn = fleet_with_member();
                insert(&conn, None, None, None, ordinal, side).unwrap();
            }
            for (ordinal, side) in [(-1, "left"), (1, "middle"), (1, "Left"), (1, "")] {
                let conn = fleet_with_member();
                assert!(
                    insert(&conn, None, None, None, ordinal, side).is_err(),
                    "{ordinal} {side}"
                );
            }
        }

        #[test]
        fn a_fleet_starts_at_window_ordinal_zero_and_refuses_a_negative_ordinal() {
            let conn = fleet_with_member();
            assert_eq!(
                conn.query_row(
                    "SELECT last_window_ordinal FROM fleets WHERE fleet_id=1",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            assert!(
                conn.execute(
                    "UPDATE fleets SET last_window_ordinal=-1 WHERE fleet_id=1",
                    []
                )
                .is_err()
            );
            conn.execute(
                "UPDATE fleets SET last_window_ordinal=3 WHERE fleet_id=1",
                [],
            )
            .unwrap();
        }
    }

    #[test]
    fn failed_initialization_rolls_back_identity_and_tables() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA max_page_count=1").unwrap();
        assert!(initialize(&mut conn, IN_MEMORY_LABEL).is_err());
        assert!(conn.is_autocommit());
        assert_eq!(
            conn.query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert!(
            rows(
                &conn,
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"
            )
            .is_empty()
        );
    }

    mod preview_reservation {
        use crate::broker::fleets::test_support::create_fleet_fixture;
        use crate::broker::members::test_support::register;
        use crate::broker::send_message;
        use crate::db::test_support::initialized_memory_conn;
        use rusqlite::params;

        #[test]
        fn preview_reservation_schema_enforces_consistent_counters_and_timestamp() {
            let mut conn = initialized_memory_conn();
            let (_, director) = create_fleet_fixture(&mut conn, "reservation-schema");
            let head = send_message(&mut conn, director, director, "head").unwrap();
            let read = || {
                conn.query_row(
                    "SELECT preview_total,preview_written,preview_reserved_at FROM messages WHERE message_id=?1",
                    [head.message_id],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, Option<String>>(2)?)),
                )
                .unwrap()
            };
            assert_eq!(read(), (0, 0, None));
            let stamp = Some(head.created_at.as_str());
            for (case, total, written, reserved_at) in [
                ("missing total", None, Some(0), None),
                ("missing progress", Some(0), None, None),
                ("negative total", Some(-1), Some(0), stamp),
                ("negative progress", Some(2), Some(-1), stamp),
                ("progress exceeds total", Some(2), Some(3), stamp),
                ("missing timestamp", Some(2), Some(0), None),
                ("unexpected timestamp", Some(0), Some(0), stamp),
            ] {
                let error = conn.execute(
                    "UPDATE messages SET preview_total=?2,preview_written=?3,preview_reserved_at=?4 WHERE message_id=?1",
                    params![head.message_id, total, written, reserved_at],
                )
                .unwrap_err();
                assert_eq!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::ConstraintViolation),
                    "{case}"
                );
                assert_eq!(read(), (0, 0, None), "{case}");
            }
        }

        #[test]
        fn preview_reservation_schema_allows_one_queued_reservation_per_recipient() {
            let mut conn = initialized_memory_conn();
            let (fleet, director) = create_fleet_fixture(&mut conn, "reservation-uniqueness");
            let worker = register(&mut conn, fleet, "worker", Some("%2"));
            let first = send_message(&mut conn, director, director, "first").unwrap();
            let second = send_message(&mut conn, director, director, "second").unwrap();
            let separate = send_message(&mut conn, director, worker, "separate").unwrap();
            let reserve = |id| {
                conn.execute(
                    "UPDATE messages SET preview_total=2,preview_reserved_at=created_at WHERE message_id=?1",
                    [id],
                )
            };
            assert_eq!(reserve(first.message_id).unwrap(), 1);
            assert_eq!(reserve(separate.message_id).unwrap(), 1);
            let error = reserve(second.message_id).unwrap_err();
            assert_eq!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::ConstraintViolation)
            );
            assert_eq!(
                conn.execute(
                    "UPDATE messages SET preview_total=0,preview_reserved_at=NULL WHERE message_id=?1",
                    [first.message_id],
                )
                .unwrap(),
                1
            );
            assert_eq!(reserve(second.message_id).unwrap(), 1);
        }
    }

    mod runtime_tests {
        use rusqlite::Connection;
        use rusqlite::params;
        use serde_json::json;
        use tempfile::TempDir;

        use crate::broker::fleets::test_support::create_fleet_fixture;
        use crate::broker::members::test_support::register;
        use crate::db::test_support::initialized_file_conn;
        use crate::db::test_support::initialized_memory_conn;

        const NOW: &str = "2026-10-26T10:00:00.000000+00:00";

        struct Fixture {
            conn: Connection,
            fleet: i64,
            director: i64,
            member: i64,
        }

        impl Fixture {
            fn new() -> Self {
                let mut conn = initialized_memory_conn();
                let (fleet, director) = create_fleet_fixture(&mut conn, "runtime-schema");
                let member = register(&mut conn, fleet, "worker", Some("%2"));
                Self {
                    conn,
                    fleet,
                    director,
                    member,
                }
            }

            fn run(&self, status: &str) -> rusqlite::Result<i64> {
                self.backend_run("codex", status)
            }

            fn backend_run(&self, backend: &str, status: &str) -> rusqlite::Result<i64> {
                self.conn.execute(
            "INSERT INTO member_runs(member_id,fleet_id,director_member_id,backend,
             database_identity_json,launch_nonce,runtime_path,resolved_mode,mode_source,
             permission_argv_json,coverage,status,
             owner_epoch,owner_kind,owner_pid,owner_start_identity,
             cleanup_state)
             VALUES(?1,?2,?3,?7,?4,?5,'/isolated/runtime','never','default',
             '[\"--ask-for-approval\",\"never\",\"--sandbox\",\"workspace-write\"]',
             'unknown',?6,1,'creator',1234,'fixture-owner',
             'incomplete')",
            params![self.member,self.fleet,self.director,
                json!({"canonical_path": "/isolated/broker.db", "instance_id": "a".repeat(32), "device":1,"inode":2}).to_string(),
                "b".repeat(64),status,backend],
        )?;
                Ok(self.conn.last_insert_rowid())
            }

            fn interaction(&self, run: i64, seq: i64, class: &str) -> rusqlite::Result<i64> {
                self.conn.execute(
            "INSERT INTO member_interactions(run_id,episode_seq,classification,evidence_digest,opened_at,evidence_json)
             VALUES(?1,?2,?3,?4,?5,'{}')",
            params![run,seq,class,"c".repeat(64),NOW],
        )?;
                Ok(self.conn.last_insert_rowid())
            }

            fn archived_event(&self, run: i64, seq: i64) -> rusqlite::Result<i64> {
                self.conn.execute(
                    "INSERT INTO member_runtime_events(run_id,event_seq,kind,observed_at,
             payload_json,notification_state,archive_reason)
             VALUES(?1,?2,'coverage_unknown',?3,'{}',
             'archived','member_inactive')",
                    params![run, seq, NOW],
                )?;
                Ok(self.conn.last_insert_rowid())
            }

            fn input(&self, run: i64, key: &str) -> rusqlite::Result<i64> {
                self.conn.execute(
            "INSERT INTO member_input_operations(run_id,operation_key,kind,payload_digest,state,created_at,updated_at)
             VALUES(?1,?2,'prompt',?3,'in_progress',?4,?4)",
            params![run,key,"d".repeat(64),NOW],
        )?;
                Ok(self.conn.last_insert_rowid())
            }
        }

        fn count(conn: &Connection, table: &str) -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
        }

        #[test]
        fn database_instance_identity_is_singleton_stable_and_distinct() {
            let first_dir = TempDir::new().unwrap();
            let second_dir = TempDir::new().unwrap();
            let mut first = initialized_file_conn(&first_dir);
            let second = initialized_file_conn(&second_dir);
            let identity = |conn: &Connection| {
                conn.query_row(
                    "SELECT instance_id FROM runtime_database_identity WHERE singleton_id=1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap()
            };
            let original = identity(&first);
            assert_eq!(original.len(), 32);
            assert!(original.bytes().all(|byte| byte.is_ascii_hexdigit()));
            assert_ne!(original, identity(&second));
            let url = format!("sqlite:///{}", first.path().unwrap());
            crate::db::initialize(&mut first, &url).unwrap();
            assert_eq!(
                identity(&crate::db::tests::connect(&url).unwrap()),
                original
            );
            assert_eq!(count(&first, "runtime_database_identity"), 1);
            assert!(
                first
                    .execute(
                        "INSERT INTO runtime_database_identity(singleton_id,instance_id) VALUES(2,?1)",
                        ["e".repeat(32)]
                    )
                    .is_err()
            );
        }

        #[test]
        fn every_nonterminal_status_enforces_one_live_run_per_member() {
            let fixture = Fixture::new();
            for status in ["starting", "prepared", "running", "degraded", "recovering"] {
                let run = fixture.run(status).unwrap();
                assert!(fixture.run("starting").is_err(), "{status}");
                fixture
                    .conn
                    .execute(
                        "UPDATE member_runs SET status='exited' WHERE run_id=?1",
                        [run],
                    )
                    .unwrap();
                let next = fixture.run("starting").unwrap();
                assert!(next > run);
                fixture
                    .conn
                    .execute(
                        "UPDATE member_runs SET status='exited' WHERE run_id=?1",
                        [next],
                    )
                    .unwrap();
            }
        }

        #[test]
        fn terminal_run_history_allows_a_new_run_without_losing_the_old_one() {
            let fixture = Fixture::new();
            for (index, status) in ["exited", "failed", "lost"].into_iter().enumerate() {
                let old = fixture.run(status).unwrap();
                let new = fixture.run("starting").unwrap();
                assert!(new > old);
                assert_eq!(count(&fixture.conn, "member_runs"), 2 * (index as i64 + 1));
                fixture
                    .conn
                    .execute(
                        "UPDATE member_runs SET status='exited' WHERE run_id=?1",
                        [new],
                    )
                    .unwrap();
            }
        }

        #[test]
        fn run_sql_domains_and_json_shapes_reject_corrupt_values() {
            let fixture = Fixture::new();
            let run = fixture.run("starting").unwrap();
            for (field, value) in [
                ("status", "bogus"),
                ("mode_source", "inherited"),
                ("owner_kind", "member"),
                ("cleanup_state", "unknown"),
                ("coverage", "universal"),
                ("backend", "bogus"),
                ("database_identity_json", "[]"),
                ("permission_argv_json", "{}"),
                ("cleanup_diagnostics_json", "{}"),
                ("runtime_dir_identity_json", "[]"),
                ("run_lock_identity_json", "[]"),
            ] {
                assert!(
                    fixture
                        .conn
                        .execute(
                            &format!("UPDATE member_runs SET {field}=?1 WHERE run_id=?2"),
                            params![value, run]
                        )
                        .is_err(),
                    "{field}={value}"
                );
            }
            for field in ["owner_epoch", "owner_pid"] {
                assert!(
                    fixture
                        .conn
                        .execute(
                            &format!("UPDATE member_runs SET {field}=0 WHERE run_id=?1"),
                            [run]
                        )
                        .is_err(),
                    "{field}"
                );
            }
        }

        #[test]
        fn run_backend_check_matches_the_supported_registry() {
            let fixture = Fixture::new();
            let backends = crate::coding_agent::CodingAgent::all();
            let names = backends
                .iter()
                .map(|backend| backend.name())
                .collect::<Vec<_>>();
            let expected = names
                .iter()
                .map(|name| format!("'{name}'"))
                .collect::<Vec<_>>()
                .join(",");
            let schema: String = fixture
                .conn
                .query_row(
                    "SELECT sql FROM sqlite_schema WHERE type='table' AND name='member_runs'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                schema.contains(&format!("CHECK(backend IN ({expected}))")),
                "{schema}"
            );
            for name in names {
                fixture
                    .backend_run(name, "exited")
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
            }
            for name in ["gemini", "Codex"] {
                let error = fixture.backend_run(name, "exited").unwrap_err();
                let rusqlite::Error::SqliteFailure(failure, _) = error else {
                    panic!("{name}: expected a backend CHECK failure, got {error}");
                };
                assert_eq!(
                    failure.extended_code,
                    rusqlite::ffi::SQLITE_CONSTRAINT_CHECK,
                    "{name}"
                );
            }
        }

        #[test]
        fn interaction_identity_and_the_single_open_episode_are_enforced() {
            let fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            let first = fixture.interaction(run, 1, "permission_request").unwrap();
            assert!(fixture.interaction(run, 2, "question").is_err());
            fixture.conn.execute("UPDATE member_interactions SET closed_at=?1,close_reason='not_visible' WHERE interaction_id=?2",params![NOW,first]).unwrap();
            assert!(fixture.interaction(run, 1, "question").is_err());
            assert!(fixture.interaction(run, 2, "question").unwrap() > first);
        }

        #[test]
        fn interaction_classes_preserve_distinct_native_forms() {
            let fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            let mut seq = 0;
            for class in crate::broker::runtime::InteractionClass::VALUES {
                seq += 1;
                let interaction = fixture.interaction(run, seq, class).unwrap();
                fixture.conn.execute("UPDATE member_interactions SET closed_at=?1,close_reason='not_visible' WHERE interaction_id=?2",params![NOW,interaction]).unwrap();
            }
            for class in ["composer_empty", "unknown", "bogus"] {
                assert!(fixture.interaction(run, seq + 1, class).is_err(), "{class}");
            }
        }

        #[test]
        fn interaction_closure_fields_are_paired_and_reasons_are_typed() {
            let fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            let interaction = fixture.interaction(run, 1, "permission_request").unwrap();
            for assignment in [
                "closed_at='2026-10-26T10:00:00Z'",
                "close_reason='not_visible'",
                "closed_at='2026-10-26T10:00:00Z',close_reason='approved'",
                "evidence_json='[]'",
                "episode_seq=0",
            ] {
                assert!(
                fixture
                    .conn
                    .execute(
                        &format!(
                            "UPDATE member_interactions SET {assignment} WHERE interaction_id=?1"
                        ),
                        [interaction]
                    )
                    .is_err(),
                "{assignment}"
            );
            }
            for reason in crate::broker::runtime::InteractionCloseReason::VALUES {
                fixture.conn.execute("UPDATE member_interactions SET closed_at=?1,close_reason=?2 WHERE interaction_id=?3",params![NOW,reason,interaction]).unwrap();
            }
        }

        #[test]
        fn runtime_event_sequences_are_positive_and_unique_within_a_run() {
            let fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            fixture.archived_event(run, 1).unwrap();
            assert!(fixture.archived_event(run, 1).is_err());
            for seq in [0, -1] {
                assert!(fixture.archived_event(run, seq).is_err());
            }
            let old = fixture.run("exited").unwrap();
            fixture.archived_event(old, 1).unwrap();
        }

        #[test]
        fn notification_state_requires_exactly_its_message_or_archive_reason() {
            let mut fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            let event = fixture.archived_event(run, 1).unwrap();
            let message = crate::broker::send_message(
                &mut fixture.conn,
                fixture.member,
                fixture.director,
                "runtime",
            )
            .unwrap();
            for assignment in [
                "notification_state='inbox'",
                "archive_reason=NULL",
                "archive_reason='notified'",
                "notification_state='unknown'",
                "kind='approved'",
                "payload_json='[]'",
                "payload_json='broken'",
            ] {
                assert!(
                    fixture
                        .conn
                        .execute(
                            &format!(
                                "UPDATE member_runtime_events SET {assignment} WHERE event_id=?1"
                            ),
                            [event]
                        )
                        .is_err(),
                    "{assignment}"
                );
            }
            fixture.conn.execute("UPDATE member_runtime_events SET notification_state='inbox',archive_reason=NULL,message_id=?1 WHERE event_id=?2",params![message.message_id,event]).unwrap();
            for assignment in ["message_id=NULL", "archive_reason='member_inactive'"] {
                assert!(
                    fixture
                        .conn
                        .execute(
                            &format!(
                                "UPDATE member_runtime_events SET {assignment} WHERE event_id=?1"
                            ),
                            [event]
                        )
                        .is_err(),
                    "{assignment}"
                );
            }
        }

        #[test]
        fn archive_reasons_accept_the_specified_domain() {
            let fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            let event = fixture.archived_event(run, 1).unwrap();
            for reason in crate::broker::runtime::ArchiveReason::VALUES {
                fixture
                    .conn
                    .execute(
                        "UPDATE member_runtime_events SET archive_reason=?1 WHERE event_id=?2",
                        params![reason, event],
                    )
                    .unwrap();
            }
        }

        #[test]
        fn durable_input_keys_are_run_scoped_and_settlements_require_a_disposition() {
            let fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            let input = fixture.input(run, "prompt:one").unwrap();
            assert!(fixture.input(run, "prompt:one").is_err());
            let old = fixture.run("exited").unwrap();
            fixture.input(old, "prompt:one").unwrap();
            for assignment in [
                "state='settled'",
                "kind='preview'",
                "kind='approval'",
                "state='running'",
                "disposition='approved'",
            ] {
                assert!(
                    fixture
                        .conn
                        .execute(
                            &format!(
                                "UPDATE member_input_operations SET {assignment} WHERE input_id=?1"
                            ),
                            [input]
                        )
                        .is_err(),
                    "{assignment}"
                );
            }
            for disposition in crate::broker::runtime::InputDisposition::VALUES {
                fixture
                    .conn
                    .execute(
                        "UPDATE member_input_operations SET state='settled',disposition=?1 WHERE input_id=?2",
                        params![disposition, input],
                    )
                    .unwrap();
            }
        }

        #[test]
        fn runtime_event_schema_accepts_and_retains_an_input_delivery_stalled_kind() {
            let fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            let event = fixture.archived_event(run, 1).unwrap();
            fixture.conn.execute("UPDATE member_runtime_events SET kind='input_delivery_stalled' WHERE event_id=?1", [event]).unwrap();
            let kind: String = fixture
                .conn
                .query_row(
                    "SELECT kind FROM member_runtime_events WHERE event_id=?1",
                    [event],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(kind, "input_delivery_stalled");
        }

        #[test]
        fn input_stop_causes_accept_each_pre_submit_class_on_an_uncertain_input() {
            use crate::broker::runtime::StopCause;
            let fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            let input = fixture.input(run, "prompt:mismatch").unwrap();
            for (stored, cause) in [
                ("literal_mismatch", StopCause::LiteralMismatch),
                ("composer_clipped", StopCause::ComposerClipped),
                ("composer_unreadable", StopCause::ComposerUnreadable),
            ] {
                fixture
                    .conn
                    .execute(
                        "UPDATE member_input_operations SET state='uncertain',stop_cause=?2 WHERE input_id=?1",
                        rusqlite::params![input, stored],
                    )
                    .unwrap_or_else(|error| panic!("{stored}: {error}"));
                let read: StopCause = fixture
                    .conn
                    .query_row(
                        "SELECT stop_cause FROM member_input_operations WHERE input_id=?1",
                        [input],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(read, cause, "{stored}");
                assert_eq!(cause.as_str(), stored, "{stored}");
            }
            assert!(
                fixture
                    .conn
                    .execute(
                        "UPDATE member_input_operations SET stop_cause='literal_garbled' WHERE input_id=?1",
                        [input],
                    )
                    .is_err(),
                "an unknown stop cause is refused"
            );
        }

        #[test]
        fn runner_diagnostics_require_a_known_source() {
            let fixture = Fixture::new();
            let run = fixture.run("running").unwrap();
            let insert = |source: &str| {
                fixture.conn.execute(
                    "INSERT INTO member_runner_diagnostics(run_id,source,message,first_at,last_at,count)
                     VALUES(?1,?2,'preview held',?3,?3,1)",
                    params![run, source, NOW],
                )
            };
            insert("preview_sweep").unwrap();
            assert!(insert("unknown").is_err());
        }

        #[test]
        fn runtime_foreign_keys_retain_history_and_reject_orphans() {
            let fixture = Fixture::new();
            assert!(fixture.interaction(404, 1, "question").is_err());
            assert!(fixture.archived_event(404, 1).is_err());
            assert!(fixture.input(404, "orphan").is_err());
            let run = fixture.run("exited").unwrap();
            fixture.interaction(run, 1, "question").unwrap();
            fixture.archived_event(run, 1).unwrap();
            fixture.input(run, "retained").unwrap();
            assert!(
                fixture
                    .conn
                    .execute("DELETE FROM member_runs WHERE run_id=?1", [run])
                    .is_err()
            );
            assert!(
                fixture
                    .conn
                    .execute("DELETE FROM members WHERE member_id=?1", [fixture.member])
                    .is_err()
            );
            assert_eq!(count(&fixture.conn, "member_runs"), 1);
        }
    }

    #[test]
    fn current_wal_database_stays_compatible_during_sustained_commits() {
        use std::sync::mpsc::{self, RecvTimeoutError};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let settings = crate::config::Settings::for_database(&dir.path().join("ongoing.db"));
        let url = &settings.database_url;
        let mut writer = connect(url).unwrap();
        initialize(&mut writer, url).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE payload(bytes BLOB);
                 INSERT INTO payload VALUES(zeroblob(32 * 1024 * 1024));
                 CREATE TABLE progress(commits INTEGER);
                 INSERT INTO progress VALUES(0);
                 PRAGMA journal_mode=WAL;
                 PRAGMA synchronous=OFF;
                 PRAGMA wal_autocheckpoint=0;",
            )
            .unwrap();

        let (started, first_commit) = mpsc::sync_channel(0);
        let (stop, stopped) = mpsc::channel::<()>();
        let (state, commits) = std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                for commits in 1..=3 {
                    assert_eq!(
                        writer
                            .execute("UPDATE progress SET commits=?1", [commits])
                            .unwrap(),
                        1
                    );
                }
                started.send(()).unwrap();
                let mut commits = 3;
                while let Err(RecvTimeoutError::Timeout) =
                    stopped.recv_timeout(Duration::from_millis(1))
                {
                    writer
                        .execute("UPDATE progress SET commits=commits+1", [])
                        .unwrap();
                    commits += 1;
                }
                commits
            });
            first_commit.recv().unwrap();
            let state = classify_existing_schema(
                url,
                Deadline::until(Instant::now() + Duration::from_secs(1)),
            );
            stop.send(()).unwrap();
            (state, worker.join().unwrap())
        });
        assert!(
            matches!(state, SchemaState::Current),
            "{state:?} after {commits} commits"
        );
    }

    #[test]
    fn missing_shm_reads_the_wal_only_version_without_changing_the_source() {
        let fixture = test_support::PriorVersionWal::new();
        let [(_, main), (_, wal), _] = &fixture.before;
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
    fn a_foreign_application_id_preserves_the_malformed_schema_error() {
        let file = PreparedFile::new("damaged.db", |conn, _| {
            conn.execute_batch(
                "PRAGMA application_id=42;
                 CREATE TABLE broken(x);
                 PRAGMA writable_schema=ON;
                 UPDATE sqlite_schema SET sql='CREATE TABLE' WHERE name='broken';",
            )
            .unwrap();
        });
        let mut conn = connect(&file.url).unwrap();
        let error = initialize(&mut conn, &file.url).unwrap_err();
        assert!(
            error.message().contains("malformed database schema"),
            "{error}"
        );
        drop(conn);
        file.assert_unchanged("malformed foreign schema");
    }

    #[test]
    fn classification_distinguishes_missing_current_and_foreign_identity() {
        let mut conn = memory_conn();
        assert_eq!(classify_schema(&conn).unwrap(), Classification::Missing);
        conn.execute_batch("CREATE VIEW v AS SELECT 1; CREATE TABLE sqliteX(x)")
            .unwrap();
        crate::db::initialize(&mut conn, IN_MEMORY_LABEL).unwrap();
        assert_eq!(classify_schema(&conn).unwrap(), Classification::Current);
        conn.execute_batch("PRAGMA application_id=1").unwrap();
        assert_eq!(
            classify_schema(&conn).unwrap(),
            Classification::Incompatible
        );
        let identified = memory_conn();
        identified
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        assert_eq!(
            classify_schema(&identified).unwrap(),
            Classification::Incompatible,
            "CAFleet identity without a cafleet_database table"
        );
    }

    #[test]
    fn a_file_sqlite_reports_as_not_a_database_gets_the_incompatible_refusal_untouched() {
        struct Case {
            name: &'static str,
            bytes: Vec<u8>,
        }
        let cases = [
            Case {
                name: "text spanning several pages",
                bytes: b"not a sqlite database file\n".repeat(64),
            },
            Case {
                name: "a short text file",
                bytes: b"cafleet\n".to_vec(),
            },
            Case {
                name: "a binary page without the SQLite header",
                bytes: (0..4096u32).map(|i| (i * 37 % 251) as u8).collect(),
            },
        ];
        for case in cases {
            let name = case.name;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("foreign.db");
            std::fs::write(&path, &case.bytes).unwrap();
            let url = format!("sqlite:///{}", path.display());
            let expected = format!(
                "database format is incompatible at '{}'; choose an empty database path and run 'cafleet setup'.",
                path.display()
            );
            let reader = connect_read_only(&url).unwrap();
            let state = classify_selected_schema(&reader, &url);
            assert!(
                matches!(&state, SchemaState::Incompatible { path: shown } if shown == path.to_str().unwrap()),
                "{name}: {state:?}"
            );
            assert_eq!(
                state.require_current().unwrap_err().message(),
                expected,
                "{name}"
            );
            drop(reader);
            let mut writer = connect(&url).unwrap();
            let failure = initialize(&mut writer, &url).expect_err(name);
            assert_eq!(failure.message(), expected, "{name}");
            assert_eq!(failure.exit_code(), 1, "{name}");
            drop(writer);
            assert_eq!(
                std::fs::read(&path).unwrap(),
                case.bytes,
                "{name}: bytes unchanged"
            );
        }
    }

    mod plain_filename_opening {
        use crate::db::*;

        const URLS_ENV: &str = "CAFLEET_TEST_DATABASE_URLS";
        const OUTCOME_PREFIX: &str = "cafleet-database-open: ";

        #[test]
        #[ignore = "owned subprocess entry: opens each URL from the parent's temporary working directory"]
        fn open_from_working_directory_child() {
            let urls: Vec<String> =
                serde_json::from_str(&std::env::var(URLS_ENV).expect("explicit database URLs"))
                    .unwrap();
            for url in urls {
                let created = connect(&url).and_then(|mut conn| initialize(&mut conn, &url));
                let reopened = open_existing(&url, true).map(|conn| conn.is_some());
                println!(
                    "{OUTCOME_PREFIX}{}",
                    serde_json::json!({
                        "url": url,
                        "created": created.as_ref().err().map(|error| error.message().into_owned()),
                        "reopened": match &reopened {
                            Ok(found) => serde_json::json!(found),
                            Err(error) => serde_json::json!(error.message()),
                        },
                    })
                );
            }
        }

        enum Outcome {
            CreatesFile(&'static str),
            Refused(&'static str),
        }

        struct Case {
            name: &'static str,
            url: &'static str,
            outcome: Outcome,
        }

        const CASES: [Case; 4] = [
            Case {
                name: "a URI-shaped path asking for an in-memory database",
                url: "sqlite:///file:x?mode=memory",
                outcome: Outcome::CreatesFile("file:x?mode=memory"),
            },
            Case {
                name: "a URI-shaped path asking for read-only mode",
                url: "sqlite:///file:ro.db?mode=ro",
                outcome: Outcome::CreatesFile("file:ro.db?mode=ro"),
            },
            Case {
                name: "a URI-shaped path naming the memory database",
                url: "sqlite:///file::memory:",
                outcome: Outcome::CreatesFile("file::memory:"),
            },
            Case {
                name: "the special memory name",
                url: "sqlite:///:memory:",
                outcome: Outcome::Refused("database URL has no file path"),
            },
        ];

        #[test]
        fn database_paths_open_as_plain_filenames_and_the_memory_name_is_refused() {
            let dir = tempfile::tempdir().unwrap();
            let urls = CASES.iter().map(|case| case.url).collect::<Vec<_>>();
            let output = crate::cli::test_support::run_test_child(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .current_dir(dir.path())
                    .env(URLS_ENV, serde_json::json!(urls).to_string()),
                test_path!(open_from_working_directory_child),
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert!(
                output.status.success(),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let outcomes = stdout
                .lines()
                .filter_map(|line| line.strip_prefix(OUTCOME_PREFIX))
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(outcomes.len(), CASES.len(), "{stdout}");
            for (case, outcome) in CASES.iter().zip(&outcomes) {
                let name = case.name;
                assert_eq!(outcome["url"], case.url, "{name}");
                match case.outcome {
                    Outcome::CreatesFile(file_name) => {
                        assert_eq!(outcome["created"], serde_json::Value::Null, "{name}");
                        assert_eq!(outcome["reopened"], true, "{name}");
                        let path = dir.path().join(file_name);
                        let conn = rusqlite::Connection::open_with_flags(
                            &path,
                            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
                        )
                        .unwrap_or_else(|error| panic!("{name}: {}: {error}", path.display()));
                        classify_selected_schema(&conn, &format!("sqlite:///{}", path.display()))
                            .require_current()
                            .unwrap_or_else(|error| panic!("{name}: {error}"));
                    }
                    Outcome::Refused(message) => {
                        assert_eq!(outcome["created"], message, "{name}");
                        assert_eq!(outcome["reopened"], message, "{name}");
                    }
                }
            }
            let mut entries = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|entry| {
                    !entry.ends_with("-wal")
                        && !entry.ends_with("-shm")
                        && !entry.ends_with("-journal")
                })
                .collect::<Vec<_>>();
            entries.sort();
            let mut expected = CASES
                .iter()
                .filter_map(|case| match case.outcome {
                    Outcome::CreatesFile(file_name) => Some(file_name.to_owned()),
                    Outcome::Refused(_) => None,
                })
                .collect::<Vec<_>>();
            expected.sort();
            assert_eq!(entries, expected, "exactly the plain filenames exist");
        }
    }
    mod database_scope_tests {
        use crate::db::test_support::{SLOW_SUM, memory_conn};
        use crate::db::*;

        const COUNT_STEPS: &str = "WITH RECURSIVE steps(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM steps WHERE n<2048) SELECT count(*) FROM steps";

        fn count_steps(conn: &Connection) -> rusqlite::Result<i64> {
            conn.query_row(COUNT_STEPS, [], |row| row.get(0))
        }

        #[test]
        fn completion_boundary_commits_after_parent_cancellation() {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("finalized.db");
            let mut conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE finalized(steps INTEGER)")
                .unwrap();
            let parent = SharedDeadline::default();
            let outer = with_shared_database_deadline(
                &mut conn,
                Deadline::new().instant(),
                &parent,
                |conn| {
                    let expired = Instant::now();
                    *parent.lock().unwrap() = Some(expired);
                    complete_database_budget(conn, Deadline::until(expired), |conn| {
                        let tx = conn.transaction()?;
                        tx.execute(&format!("INSERT INTO finalized {COUNT_STEPS}"), [])?;
                        tx.commit()?;
                        Ok(())
                    })
                },
            );
            assert!(
                matches!(outer, Err(CafleetError::DeadlineExceeded)),
                "{outer:?}"
            );
            let reader = Connection::open(path).unwrap();
            let mut statement = reader.prepare("SELECT steps FROM finalized").unwrap();
            let committed = statement
                .query_map([], |row| row.get::<_, i64>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(committed, [2048]);
        }

        #[test]
        fn completion_boundary_restores_cancellation_on_return_and_unwind() {
            let mut conn = Connection::open_in_memory().unwrap();
            conn.busy_timeout(Duration::from_millis(137)).unwrap();
            for unwind in [false, true] {
                let parent = SharedDeadline::default();
                let until = Deadline::new().instant();
                let outer = with_shared_database_deadline(&mut conn, until, &parent, |conn| {
                    let exit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        complete_database_budget(conn, Deadline::until(until), |conn| {
                            let child = SharedDeadline::default();
                            let inner =
                                with_shared_database_deadline(conn, until, &child, |conn| {
                                    assert_eq!(count_steps(conn)?, 2048);
                                    let expired = Some(Instant::now());
                                    *child.lock().unwrap() = expired;
                                    let interrupted = count_steps(conn).unwrap_err();
                                    assert_eq!(
                                        interrupted.sqlite_error_code(),
                                        Some(rusqlite::ErrorCode::OperationInterrupted)
                                    );
                                    *parent.lock().unwrap() = expired;
                                    Err::<(), _>(interrupted.into())
                                });
                            assert!(
                                matches!(inner, Err(CafleetError::DeadlineExceeded)),
                                "{inner:?}"
                            );
                            assert_eq!(count_steps(conn)?, 2048);
                            if unwind {
                                panic!("unwind completion");
                            }
                            Ok(())
                        })
                    }));
                    if unwind {
                        let panic = exit.expect_err("completion unwinds");
                        assert_eq!(panic.downcast_ref::<&str>(), Some(&"unwind completion"));
                    } else {
                        exit.unwrap()
                            .expect("completion resumes after child cancellation");
                    }
                    let interrupted =
                        count_steps(conn).expect_err("parent cancellation is restored");
                    assert_eq!(
                        interrupted.sqlite_error_code(),
                        Some(rusqlite::ErrorCode::OperationInterrupted)
                    );
                    Err::<(), _>(interrupted.into())
                });
                assert!(
                    matches!(outer, Err(CafleetError::DeadlineExceeded)),
                    "{outer:?}"
                );
                assert_timeout(&conn, 137);
                assert_eq!(count_steps(&conn).unwrap(), 2048);
                let mut next = Connection::open_in_memory().unwrap();
                assert_eq!(
                    with_database_budget(&mut next, Deadline::new(), |conn| Ok(count_steps(conn)?))
                        .unwrap(),
                    2048
                );
            }
        }

        #[test]
        fn expired_completion_commits_uncontended_work() {
            let mut conn = Connection::open_in_memory().unwrap();
            conn.execute_batch("CREATE TABLE probe(value INTEGER);")
                .unwrap();
            let expired = Deadline::until(Instant::now() - Duration::from_millis(1));
            assert!(with_database_budget(&mut conn, expired, |_| Ok(())).is_err());
            complete_database_budget(&mut conn, expired, |conn| {
                conn.execute_batch("BEGIN IMMEDIATE; INSERT INTO probe VALUES(42); COMMIT;")
                    .map_err(crate::error::CafleetError::from)
            })
            .unwrap();
            assert_eq!(
                conn.query_row("SELECT value FROM probe", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                42
            );
        }

        #[test]
        fn completion_waits_for_a_reader_to_release_commit_after_input_expiry() {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("reader.db");
            let mut conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE probe(value INTEGER); INSERT INTO probe VALUES(1)")
                .unwrap();
            let reader = Connection::open(&path).unwrap();
            reader.execute_batch("BEGIN; SELECT * FROM probe").unwrap();
            let (release, released) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                released.recv().unwrap();
                std::thread::sleep(Duration::from_millis(100));
                reader.execute_batch("COMMIT").unwrap();
            });
            let deadline = Deadline::until(Instant::now() + Duration::from_millis(20));
            with_database_budget(&mut conn, deadline, |conn| {
                std::thread::sleep(Duration::from_millis(30));
                complete_database_budget(conn, deadline, |conn| {
                    let tx =
                        conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    tx.execute("UPDATE probe SET value=42", [])?;
                    release.send(()).unwrap();
                    tx.commit().map_err(crate::error::CafleetError::from)
                })?;
                assert!(with_database_budget(conn, deadline, |_| Ok(())).is_err());
                Ok(())
            })
            .unwrap();
            thread.join().unwrap();
            assert_eq!(
                conn.query_row("SELECT value FROM probe", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                42
            );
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

        fn assert_timeout(conn: &Connection, expected: u32) {
            assert_eq!(
                conn.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, u32>(0))
                    .unwrap(),
                expected
            );
        }

        const FAST_SUM: &str = "WITH RECURSIVE counter(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM counter WHERE x<10000) SELECT sum(x) FROM counter";

        fn sum(conn: &Connection, sql: &str) -> Result<i64, CafleetError> {
            Ok(conn.query_row(sql, [], |row| row.get(0))?)
        }

        #[test]
        fn database_deadline_bounds_a_locked_write_and_restores_the_busy_timeout() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("deadline.db");
            let mut conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE deadline_fixture(value INTEGER)")
                .unwrap();
            conn.busy_timeout(Duration::from_millis(137)).unwrap();
            let other = Connection::open(path).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            let start = Instant::now();
            let result =
                with_database_deadline(&mut conn, start + Duration::from_millis(80), |conn| {
                    Ok(conn.execute("INSERT INTO deadline_fixture VALUES(1)", [])?)
                });
            assert!(
                matches!(result, Err(CafleetError::DatabaseBusy(_))),
                "{result:?}"
            );
            assert!(start.elapsed() < Duration::from_millis(750));
            assert_timeout(&conn, 137);
            other.execute_batch("ROLLBACK").unwrap();
            conn.execute("INSERT INTO deadline_fixture VALUES(2)", [])
                .unwrap();
        }

        #[test]
        fn database_deadline_cancels_a_long_statement_and_removes_its_progress_handler() {
            let mut conn = memory_conn();
            let start = Instant::now();
            let result =
                with_database_deadline(&mut conn, start + Duration::from_millis(80), |conn| {
                    sum(conn, SLOW_SUM)
                });
            let error = result.expect_err("the deadline cancels the long statement");
            assert!(
                error.transient_storage(),
                "a statement cut off by its deadline is transient: {error:?}"
            );
            assert!(start.elapsed() < Duration::from_millis(750));
            assert_eq!(sum(&conn, FAST_SUM).unwrap(), 50_005_000);
            assert_timeout(&conn, 5000);
        }

        #[test]
        fn expired_database_deadline_skips_the_operation() {
            let mut conn = memory_conn();
            let mut invoked = false;
            let result =
                with_database_deadline(&mut conn, Instant::now() - Duration::from_secs(1), |_| {
                    invoked = true;
                    Ok(())
                });
            assert!(matches!(result, Err(CafleetError::DeadlineExceeded)));
            assert!(!invoked);
        }

        #[derive(Debug, PartialEq)]
        struct DeadlinePanic(u32);

        fn assert_deadline_unwind(conn: &mut Connection, until: Instant, code: u32, name: &str) {
            let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_database_deadline(conn, until, |_| -> Result<(), CafleetError> {
                    std::panic::panic_any(DeadlinePanic(code));
                })
            }));
            let payload = unwound.expect_err(name);
            assert_eq!(
                payload.downcast_ref::<DeadlinePanic>(),
                Some(&DeadlinePanic(code)),
                "{name}"
            );
        }

        #[test]
        fn database_deadline_unwind_preserves_the_panic_and_restores_connection_reuse() {
            let mut conn = memory_conn();
            conn.busy_timeout(Duration::from_millis(137)).unwrap();
            let until = Instant::now() + Duration::from_millis(40);
            assert_deadline_unwind(&mut conn, until, 194, "outer scope");
            std::thread::sleep(
                until.saturating_duration_since(Instant::now()) + Duration::from_millis(20),
            );
            assert_eq!(sum(&conn, FAST_SUM).unwrap(), 50_005_000);
            assert_timeout(&conn, 137);
        }

        #[test]
        fn database_deadline_preserves_operation_errors_and_restores_connection_reuse() {
            let mut conn = memory_conn();
            conn.busy_timeout(Duration::from_millis(173)).unwrap();
            let until = Instant::now() + Duration::from_millis(100);
            let started = Instant::now();
            let error = with_database_deadline(&mut conn, until, |_| -> Result<(), CafleetError> {
                Err(CafleetError::Usage(
                    "fixture deadline operation error".into(),
                ))
            })
            .unwrap_err();
            assert_eq!(error.exit_code(), 2);
            assert_eq!(error.message(), "fixture deadline operation error");
            assert!(started.elapsed() < Duration::from_millis(750));
            std::thread::sleep(
                until.saturating_duration_since(Instant::now()) + Duration::from_millis(20),
            );
            assert_eq!(sum(&conn, FAST_SUM).unwrap(), 50_005_000);
            assert_timeout(&conn, 173);
        }

        #[test]
        fn later_nested_database_deadline_keeps_the_earliest_outer_budget() {
            let mut conn = memory_conn();
            let started = Instant::now();
            let outer_until = started + Duration::from_millis(100);
            let result = with_database_deadline(&mut conn, outer_until, |conn| {
                with_database_deadline(conn, started + Duration::from_secs(1), |conn| {
                    sum(conn, SLOW_SUM)
                })
            });
            assert!(
                matches!(result, Err(CafleetError::DeadlineExceeded)),
                "{result:?}"
            );
            assert!(started.elapsed() >= Duration::from_millis(70));
            assert!(started.elapsed() < Duration::from_millis(750));
            assert_eq!(sum(&conn, FAST_SUM).unwrap(), 50_005_000);
        }

        #[derive(Clone, Copy)]
        enum InnerOutcome {
            Success,
            Panic,
        }

        const INNER_OUTCOMES: &[(&str, InnerOutcome)] = &[
            ("an inner scope that succeeds", InnerOutcome::Success),
            ("an inner scope that unwinds", InnerOutcome::Panic),
        ];

        #[test]
        fn retiring_an_inner_database_deadline_restores_the_live_outer_scope() {
            for &(name, outcome) in INNER_OUTCOMES {
                assert_retired_inner_scope_preserves_outer(name, outcome);
            }
        }

        fn assert_retired_inner_scope_preserves_outer(name: &str, outcome: InnerOutcome) {
            let mut conn = memory_conn();
            let started = Instant::now();
            let outer_until = started + Duration::from_millis(400);
            let result = with_database_deadline(&mut conn, outer_until, |conn| {
                let inner_until = Instant::now() + Duration::from_millis(40);
                match outcome {
                    InnerOutcome::Success => {
                        let inner = with_database_deadline(conn, inner_until, |_| Ok(7));
                        assert_eq!(inner.unwrap(), 7, "{name}");
                    }
                    InnerOutcome::Panic => assert_deadline_unwind(conn, inner_until, 195, name),
                }
                std::thread::sleep(
                    inner_until.saturating_duration_since(Instant::now())
                        + Duration::from_millis(20),
                );
                assert_eq!(sum(conn, FAST_SUM)?, 50_005_000, "{name}");
                sum(conn, SLOW_SUM)
            });
            assert!(
                matches!(result, Err(CafleetError::DeadlineExceeded)),
                "{name}: {result:?}"
            );
            assert!(
                started.elapsed() >= Duration::from_millis(350),
                "{name}: {result:?}"
            );
            assert!(started.elapsed() < Duration::from_millis(1250), "{name}");
            assert_eq!(sum(&conn, FAST_SUM).unwrap(), 50_005_000, "{name}");
        }

        #[test]
        fn scope_exit_restores_timeouts_and_allows_sequential_connections_and_threads() {
            let mut first = Connection::open_in_memory().unwrap();
            let mut second = Connection::open_in_memory().unwrap();
            for conn in [&mut first, &mut second] {
                conn.busy_timeout(Duration::from_millis(137)).unwrap();
                with_database_budget(conn, Deadline::new(), |_| Ok(())).unwrap();
                assert_timeout(conn, 137);
                assert!(
                    with_database_budget(conn, Deadline::new(), |_| Err::<(), _>(
                        CafleetError::App("expected".into())
                    ))
                    .is_err()
                );
                assert_timeout(conn, 137);
                let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = with_database_budget(
                        conn,
                        Deadline::new(),
                        |_| -> Result<(), CafleetError> { panic!("scope unwind") },
                    );
                }));
                assert!(panic.is_err());
                assert_timeout(conn, 137);
            }
            with_database_budget(&mut first, Deadline::new(), |_| {
                std::thread::spawn(|| {
                    let mut conn = Connection::open_in_memory().unwrap();
                    with_database_budget(&mut conn, Deadline::new(), |_| Ok(())).unwrap();
                })
                .join()
                .unwrap();
                Ok(())
            })
            .unwrap();
        }

        #[test]
        fn cross_connection_nesting_fails_before_changing_the_inner_timeout() {
            let mut outer = Connection::open_in_memory().unwrap();
            let mut inner = Connection::open_in_memory().unwrap();
            inner.busy_timeout(Duration::from_millis(137)).unwrap();
            with_database_budget(&mut outer, Deadline::new(), |_| {
                let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    with_database_budget(&mut inner, Deadline::new(), |_| Ok(()))
                }));
                assert!(panic.is_err());
                assert_timeout(&inner, 137);
                Ok(())
            })
            .unwrap();
        }

        #[test]
        fn nested_exit_restores_the_earliest_outer_deadline_on_every_exit() {
            for exit in [0, 2] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("nested.db");
                let writer = Connection::open(&path).unwrap();
                writer.execute_batch("CREATE TABLE probe(value INTEGER); INSERT INTO probe VALUES(42); BEGIN EXCLUSIVE").unwrap();
                let mut conn = Connection::open(&path).unwrap();
                conn.busy_timeout(Duration::from_millis(137)).unwrap();
                let started = Instant::now();
                let outer = Deadline::until(started + Duration::from_millis(160));
                let error = with_database_budget(&mut conn, outer, |conn| {
                    match exit {
                        0 => with_database_budget(conn, Deadline::new(), |_| Ok(())).unwrap(),
                        2 => assert!(
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                let _ = with_database_budget(
                                    conn,
                                    Deadline::new(),
                                    |_| -> Result<(), CafleetError> { panic!("nested unwind") },
                                );
                            }))
                            .is_err()
                        ),
                        _ => unreachable!(),
                    }
                    with_database_budget(conn, Deadline::new(), |conn| {
                        conn.query_row("SELECT value FROM probe", [], |row| row.get::<_, i64>(0))
                            .map_err(crate::error::CafleetError::from)
                    })
                })
                .unwrap_err();
                assert!(matches!(error, CafleetError::DatabaseBusy(_)));
                assert!(started.elapsed() >= Duration::from_millis(140));
                assert!(started.elapsed() < Duration::from_millis(700));
                assert_timeout(&conn, 137);
            }
        }

        #[test]
        fn consecutive_sql_waits_share_one_absolute_deadline() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("aggregate.db");
            let writer = Connection::open(&path).unwrap();
            writer
            .execute_batch(
                "CREATE TABLE probe(value INTEGER); INSERT INTO probe VALUES(42); BEGIN EXCLUSIVE",
            )
            .unwrap();
            let release = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(80));
                writer.execute_batch("ROLLBACK").unwrap();
            });
            let mut conn = Connection::open(&path).unwrap();
            let started = Instant::now();
            let deadline = Deadline::until(started + Duration::from_millis(200));
            let error = with_database_budget(&mut conn, deadline, |conn| {
                assert_eq!(
                    conn.query_row("SELECT value FROM probe", [], |row| row.get::<_, i64>(0))?,
                    42
                );
                release.join().unwrap();
                let writer = Connection::open(&path).unwrap();
                writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
                conn.query_row("SELECT value FROM probe", [], |row| row.get::<_, i64>(0))
                    .map_err(crate::error::CafleetError::from)
            })
            .unwrap_err();
            assert!(matches!(error, CafleetError::DatabaseBusy(_)));
            assert!(started.elapsed() >= Duration::from_millis(180));
            assert!(started.elapsed() < Duration::from_millis(700));
        }

        enum SharedDeadlineWait {
            LongStatement,
            BusyWait,
        }

        struct SharedDeadlineCase {
            name: &'static str,
            wait: SharedDeadlineWait,
        }

        const SHARED_DEADLINE_CASES: &[SharedDeadlineCase] = &[
            SharedDeadlineCase {
                name: "long statement",
                wait: SharedDeadlineWait::LongStatement,
            },
            SharedDeadlineCase {
                name: "busy wait",
                wait: SharedDeadlineWait::BusyWait,
            },
        ];

        #[test]
        fn shared_deadline_lowered_mid_scope_aborts_the_running_wait() {
            const LOWER_AFTER: Duration = Duration::from_millis(100);
            for case in SHARED_DEADLINE_CASES {
                let name = case.name;
                let directory = tempfile::tempdir().unwrap();
                let url = format!("sqlite:///{}", directory.path().join("shared.db").display());
                let mut conn = connect(&url).unwrap();
                conn.execute_batch("CREATE TABLE probe(value INTEGER)")
                    .unwrap();
                let holder = connect(&url).unwrap();
                if matches!(case.wait, SharedDeadlineWait::BusyWait) {
                    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
                }
                let shared: SharedDeadline = std::sync::Arc::new(std::sync::Mutex::new(None));
                let lowering = {
                    let shared = shared.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(LOWER_AFTER);
                        *shared.lock().unwrap() = Some(Instant::now());
                    })
                };
                let started = Instant::now();
                let result = with_shared_database_deadline(
                    &mut conn,
                    started + Duration::from_secs(30),
                    &shared,
                    |conn| match case.wait {
                        SharedDeadlineWait::LongStatement => conn
                            .query_row(SLOW_SUM, [], |row| row.get::<_, i64>(0))
                            .map(|_| ())
                            .map_err(CafleetError::from),
                        SharedDeadlineWait::BusyWait => conn
                            .execute("INSERT INTO probe VALUES(1)", [])
                            .map(|_| ())
                            .map_err(CafleetError::from),
                    },
                );
                let elapsed = started.elapsed();
                lowering.join().unwrap();
                let error = result.err().unwrap_or_else(|| {
                    panic!("{name}: the lowered shared deadline aborts the wait")
                });
                assert!(
                    error.transient_storage(),
                    "{name}: a wait cut off by the shared deadline is transient: {error:?}"
                );
                assert!(
                    elapsed >= LOWER_AFTER - Duration::from_millis(10),
                    "{name}: the wait runs until the shared deadline is lowered: {elapsed:?}"
                );
                assert!(
                    elapsed < Duration::from_secs(2),
                    "{name}: the abort follows the lowered shared deadline, not the 30 s frame: {elapsed:?}"
                );
                if matches!(case.wait, SharedDeadlineWait::BusyWait) {
                    holder.execute_batch("ROLLBACK").unwrap();
                }
                conn.execute("INSERT INTO probe VALUES(2)", [])
                    .unwrap_or_else(|cause| panic!("{name}: the connection is reusable: {cause}"));
            }
        }

        #[test]
        fn a_late_error_other_than_an_interrupt_keeps_its_cause() {
            struct LateCause {
                name: &'static str,
                cause: fn() -> CafleetError,
            }
            const CAUSES: &[LateCause] = &[
                LateCause {
                    name: "permanent",
                    cause: || CafleetError::App("permanent cause".into()),
                },
                LateCause {
                    name: "busy",
                    cause: || CafleetError::DatabaseBusy("busy cause".into()),
                },
            ];
            for shared in [false, true] {
                for case in CAUSES {
                    let cause = case.cause;
                    let name = format!("{}, shared={shared}", case.name);
                    let mut conn = Connection::open_in_memory().unwrap();
                    let until = Instant::now() + Duration::from_millis(50);
                    let late = |_: &mut Connection| -> Result<(), CafleetError> {
                        std::thread::sleep(Duration::from_millis(100));
                        Err(cause())
                    };
                    let error = if shared {
                        let deadline: SharedDeadline =
                            std::sync::Arc::new(std::sync::Mutex::new(None));
                        with_shared_database_deadline(&mut conn, until, &deadline, late)
                    } else {
                        with_database_deadline(&mut conn, until, late)
                    }
                    .err()
                    .unwrap_or_else(|| panic!("{name}: the operation's error is returned"));
                    assert_eq!(error.to_string(), cause().to_string(), "{name}");
                }
            }
        }

        #[test]
        fn shared_deadline_left_unset_bounds_the_scope_by_its_own_deadline_only() {
            let mut conn = Connection::open_in_memory().unwrap();
            let shared: SharedDeadline = std::sync::Arc::new(std::sync::Mutex::new(None));
            let value = with_shared_database_deadline(
                &mut conn,
                Instant::now() + Duration::from_secs(5),
                &shared,
                |conn| {
                    conn.query_row(
                        "WITH RECURSIVE counter(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM counter WHERE x<10000) SELECT sum(x) FROM counter",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .map_err(CafleetError::from)
                },
            )
            .unwrap();
            assert_eq!(value, 50005000);
        }
    }
}
