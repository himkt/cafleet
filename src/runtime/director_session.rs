use super::{
    ProcessIdentity, ProcessTable, SystemProcessTable, TerminalSize, ensure, ensure_same_database,
    error,
};
use crate::broker::{self, Placement};
use crate::coding_agent::CodingAgent;
use crate::error::Result;
use crate::multiplexer::{MultiplexerContext, caller};
use crate::runtime::system::SystemRunner;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Binding {
    pub(crate) fleet_id: i64,
    pub(crate) director_id: i64,
    pub(crate) placement: Placement,
}

pub(crate) struct Sample {
    pub(crate) size: TerminalSize,
    pub(crate) minimum: Option<TerminalSize>,
    pub(crate) state: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) message_id: Option<i64>,
    pub(crate) uncertain_message_id: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Session {
    id: String,
    database: Value,
    runner: ProcessIdentity,
    native: std::cell::OnceCell<ProcessIdentity>,
    agent: String,
    pub(crate) backend: String,
    pub(crate) server: String,
    pub(crate) context: MultiplexerContext,
}

fn executable_identity() -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    #[cfg(target_os = "linux")]
    let path = std::path::PathBuf::from("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let path = std::env::current_exe().map_err(super::io_error)?;
    let metadata = path.metadata().map_err(super::io_error)?;
    Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
}

impl Session {
    pub(crate) fn register(conn: &Connection, agent: CodingAgent) -> Result<Self> {
        let env = crate::multiplexer::caller_env()?;
        let ancestry = caller::walk(&SystemProcessTable);
        require_complete(&ancestry)?;
        ensure(
            wrapper(&ancestry, &SystemProcessTable)?.is_none(),
            "nested cafleet launch sessions are unsupported",
        )?;
        let (target, pane) = caller::verified_launch_pane(
            &env,
            Rc::new(SystemRunner),
            &SystemProcessTable,
            &ancestry,
        )?;
        let context = target
            .mux
            .pane_context(&pane)?
            .ok_or_else(|| error("Director pane disappeared during launch"))?;
        Self::insert(conn, agent, target.backend.name(), target.server, context)
    }

    fn insert(
        conn: &Connection,
        agent: CodingAgent,
        backend: &str,
        server: String,
        context: MultiplexerContext,
    ) -> Result<Self> {
        let database = broker::runtime::database_identity(conn)?;
        let runner = ProcessIdentity::current()?;
        let id = conn.query_row(
            "INSERT INTO director_sessions(runner_pid,runner_started_at,database_identity,coding_agent,mux_backend,mux_server,mux_session,mux_window_id,mux_pane_id,executable_identity)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) RETURNING session_id",
            params![runner.pid,runner.start_identity,database.to_string(),agent.name(),backend,server,context.session,context.window_id,context.pane_id,executable_identity()?],
            |row| row.get(0),
        )?;
        Ok(Self {
            id,
            database,
            runner,
            native: std::cell::OnceCell::new(),
            agent: agent.name().into(),
            backend: backend.into(),
            server,
            context,
        })
    }

    pub(crate) fn publish_child(&self, conn: &Connection, child: &ProcessIdentity) -> Result<()> {
        ensure_same_database(conn, &self.database)?;
        ensure(child.is_alive()?, "native Director exited during launch")?;
        let changed = conn.execute(
            "UPDATE director_sessions SET native_pid=?2,native_started_at=?3 WHERE session_id=?1 AND native_pid IS NULL",
            params![self.id, child.pid, child.start_identity],
        )?;
        ensure(changed == 1, "Director launch already published or missing")?;
        self.native
            .set(child.clone())
            .map_err(|_| error("native Director already published"))
    }

    fn read(conn: &Connection, runner: &ProcessIdentity) -> Result<(Self, Option<i64>)> {
        let (id, database, agent, backend, server, context, native, fleet_id, executable) = conn.query_row(
            "SELECT session_id,database_identity,coding_agent,mux_backend,mux_server,mux_session,mux_window_id,mux_pane_id,native_pid,native_started_at,fleet_id,executable_identity
             FROM director_sessions WHERE runner_pid=?1 AND runner_started_at=?2",
            params![runner.pid,runner.start_identity],
            |row| Ok((
                row.get(0)?, row.get::<_,String>(1)?, row.get(2)?, row.get(3)?, row.get(4)?,
                MultiplexerContext {session:row.get(5)?,window_id:row.get(6)?,pane_id:row.get(7)?},
                match row.get::<_, Option<i64>>(8)? {
                    Some(pid) => Some(ProcessIdentity {pid,start_identity:row.get(9)?}),
                    None => None,
                },
                row.get(10)?,row.get::<_,String>(11)?,
            )),
        ).optional()?.ok_or_else(|| error("Director launch not found; select the same database as cafleet launch"))?;
        if runner.pid != i64::from(std::process::id()) {
            ensure(
                executable_identity()? == executable,
                "Director launch executable changed",
            )?;
        }
        let database = serde_json::from_str(&database)
            .map_err(|cause| error(format!("invalid Director database identity: {cause}")))?;
        ensure_same_database(conn, &database)?;
        Ok((
            Self {
                id,
                database,
                runner: runner.clone(),
                native: match native {
                    Some(child) => std::cell::OnceCell::from(child),
                    None => std::cell::OnceCell::new(),
                },
                agent,
                backend,
                server,
                context,
            },
            fleet_id,
        ))
    }

    pub(crate) fn binding(&self, conn: &Connection) -> Result<Option<Binding>> {
        ensure(
            self.native
                .get()
                .ok_or_else(|| error("missing native Director"))?
                .is_alive()?,
            "native Director exited",
        )?;
        let (session, fleet) = Self::read(conn, &self.runner)?;
        ensure(self == &session, "Director session identity changed")?;
        let Some(fleet_id) = fleet else {
            return Ok(None);
        };
        let director_id = broker::require_live_fleet(conn, fleet_id)?.director_member_id;
        let placement = broker::director_placement(conn, fleet_id)?;
        ensure(
            placement.backend == self.backend
                && placement.mux_server == self.server
                && placement.coding_agent == self.agent
                && placement.mux_session == self.context.session
                && placement.mux_window_id.as_ref() == Some(&self.context.window_id)
                && placement.mux_pane_id.as_ref() == Some(&self.context.pane_id),
            "Director placement changed",
        )?;
        Ok(Some(Binding {
            fleet_id,
            director_id,
            placement,
        }))
    }

    pub(crate) fn publish_sample(
        &self,
        conn: &Connection,
        binding: &Binding,
        sample: Sample,
    ) -> Result<()> {
        ensure_same_database(conn, &self.database)?;
        let changed = conn.execute(
            "UPDATE director_sessions SET observed_at=?3,rows=?4,columns=?5,min_rows=?6,min_columns=?7,
             delivery_state=?8,reason=?9,message_id=?10,
             last_uncertain_at=CASE WHEN ?11 IS NOT NULL THEN ?3 ELSE last_uncertain_at END,
             last_uncertain_message_id=COALESCE(?11,last_uncertain_message_id)
             WHERE session_id=?1 AND fleet_id=?2",
            params![self.id,binding.fleet_id,crate::time::now_stamp(),sample.size.rows,sample.size.cols,
                sample.minimum.map(|s| s.rows),sample.minimum.map(|s| s.cols),sample.state,sample.reason,
                sample.message_id,sample.uncertain_message_id],
        )?;
        ensure(
            changed == 1,
            "Director binding changed before sample publication",
        )
    }

    pub(crate) fn remove(&self, conn: &Connection) -> Result<()> {
        ensure_same_database(conn, &self.database)?;
        conn.execute(
            "DELETE FROM director_sessions WHERE session_id=?1",
            [&self.id],
        )?;
        Ok(())
    }
}

fn wrapper(ancestry: &caller::Ancestry, table: &dyn ProcessTable) -> Result<Option<usize>> {
    let mut found = None;
    for (index, (pid, argv)) in ancestry.entries.iter().enumerate().skip(1) {
        if table.is_wrapper(*pid, argv)? {
            ensure(found.is_none(), "multiple cafleet launch ancestors")?;
            found = Some(index);
        }
    }
    Ok(found)
}

fn require_complete(ancestry: &caller::Ancestry) -> Result<()> {
    match &ancestry.end {
        caller::WalkEnd::Complete => Ok(()),
        caller::WalkEnd::Unreadable { cause } => {
            Err(error(format!("cannot identify Director launch: {cause}")))
        }
        caller::WalkEnd::Stopped { pid } => Err(error(format!(
            "cannot identify Director launch: ancestry stopped at pid {pid}"
        ))),
    }
}

pub(crate) struct Registration {
    pub(crate) session: Session,
}

impl Registration {
    pub(crate) fn discover(
        conn: &Connection,
        ancestry: &caller::Ancestry,
        table: &dyn ProcessTable,
        agent: CodingAgent,
    ) -> Result<Self> {
        require_complete(ancestry)?;
        let index = wrapper(ancestry, table)?.ok_or_else(|| {
            error("cafleet fleet create requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it.")
        })?;
        let pid = ancestry.entries[index].0;
        let runner =
            ProcessIdentity::read(pid)?.ok_or_else(|| error("cafleet launch ancestor exited"))?;
        let until = Instant::now() + Duration::from_secs(1);
        let session = loop {
            let (session, _) = Session::read(conn, &runner)?;
            if session.native.get().is_some() {
                break session;
            }
            ensure(
                Instant::now() < until,
                "cafleet launch is still starting; retry fleet create",
            )?;
            std::thread::sleep(Duration::from_millis(10));
        };
        ensure(
            session.agent == agent.name(),
            "coding agent does not match cafleet launch",
        )?;
        ensure(
            ancestry.entries[index - 1].0
                == session
                    .native
                    .get()
                    .expect("native generation published")
                    .pid,
            "caller is not descended from the native Director",
        )?;
        let outer = caller::Ancestry {
            entries: ancestry.entries[index..].to_vec(),
            end: caller::WalkEnd::Complete,
        };
        if let Some(shared) = caller::shared_server(&outer) {
            return Err(error(format!(
                "cafleet fleet create {}",
                caller::shared_server_message(&shared)
            )));
        }
        let result = Self { session };
        result.require_unbound(conn)?;
        Ok(result)
    }

    pub(crate) fn require_unbound(&self, conn: &Connection) -> Result<()> {
        let (actual, fleet) = Session::read(conn, &self.session.runner)?;
        ensure(
            actual == self.session
                && self.session.runner.is_alive()?
                && self
                    .session
                    .native
                    .get()
                    .expect("native generation published")
                    .is_alive()?,
            "Director launch identity changed",
        )?;
        if let Some(id) = fleet {
            let director = broker::require_live_fleet(conn, id)?.director_member_id;
            return Err(error(format!(
                "cafleet launch already bound to fleet {id} director={director}"
            )));
        }
        Ok(())
    }

    pub(crate) fn bind(&self, conn: &Connection, fleet_id: i64) -> Result<()> {
        self.require_unbound(conn)?;
        let changed = conn.execute(
            "UPDATE director_sessions SET fleet_id=?2 WHERE session_id=?1 AND fleet_id IS NULL",
            params![self.session.id, fleet_id],
        )?;
        ensure(
            changed == 1,
            "cafleet launch binding changed during registration",
        )
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::runtime::test_support::FixtureProcessTable;
    use std::cell::RefCell;
    use std::process::{Child, Command};

    pub(crate) struct Launch {
        pub(crate) session: Session,
        pub(crate) table: FixtureProcessTable,
        child: RefCell<Child>,
    }

    impl Launch {
        pub(crate) fn starting(conn: &Connection) -> Session {
            Session::insert(
                conn,
                CodingAgent::Codex,
                "tmux",
                "/tmp/test.sock".into(),
                MultiplexerContext {
                    session: "main".into(),
                    window_id: "@1".into(),
                    pane_id: "%5".into(),
                },
            )
            .unwrap()
        }
        pub(crate) fn new(conn: &Connection) -> Self {
            Self::published(conn, Self::starting(conn))
        }

        pub(crate) fn at(
            conn: &Connection,
            backend: &str,
            server: &str,
            context: MultiplexerContext,
        ) -> Self {
            let session =
                Session::insert(conn, CodingAgent::Codex, backend, server.into(), context).unwrap();
            Self::published(conn, session)
        }

        fn published(conn: &Connection, session: Session) -> Self {
            let child = Command::new("sleep").arg("60").spawn().unwrap();
            let native = ProcessIdentity::read(i64::from(child.id()))
                .unwrap()
                .unwrap();
            session.publish_child(conn, &native).unwrap();
            let table = FixtureProcessTable::new(2_000_000)
                .process(2_000_000, native.pid, &["cafleet", "fleet", "create"])
                .process(native.pid, session.runner.pid, &["codex", "app-server"])
                .process(
                    session.runner.pid,
                    1,
                    &[
                        "cafleet",
                        "launch",
                        "--database-url",
                        "sqlite:////tmp/selected database",
                        "--",
                        "codex",
                    ],
                );
            Self {
                session,
                table,
                child: RefCell::new(child),
            }
        }

        pub(crate) fn stop_native(&self) {
            let mut child = self.child.borrow_mut();
            if child.try_wait().unwrap().is_none() {
                child.kill().unwrap();
                child.wait().unwrap();
            }
        }

        pub(crate) fn bind(&self, conn: &mut Connection) -> Binding {
            let reg = Registration::discover(
                conn,
                &caller::walk(&self.table),
                &self.table,
                CodingAgent::Codex,
            )
            .unwrap();
            broker::register_fleet(conn, "bound", |tx, fleet_id| {
                reg.bind(tx, fleet_id)?;
                Ok(broker::NewPlacement::director(
                    "tmux".into(),
                    "main".into(),
                    "codex".into(),
                    self.session.server.clone(),
                    broker::PlacementPane {
                        mux_window_id: "@1".into(),
                        mux_pane_id: "%5".into(),
                        mux_window_name: "window".into(),
                    },
                ))
            })
            .unwrap();
            self.session.binding(conn).unwrap().unwrap()
        }
    }

    impl Drop for Launch {
        fn drop(&mut self) {
            self.stop_native();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::Launch;
    use super::*;
    use crate::db::test_support::initialized_file_conn;
    use crate::runtime::test_support::FixtureProcessTable;

    #[test]
    fn launch_ancestry_rejects_an_enclosing_relay_only_wrapper_and_incomplete_walks() {
        let ordinary = FixtureProcessTable::new(30)
            .process(30, 20, &["cafleet", "launch", "--", "tool"])
            .process(20, 1, &["/bin/sh"]);
        assert!(launch_ancestry(&ordinary).is_ok());
        for (name, table, expected) in [
            (
                "nested relay-only launch",
                FixtureProcessTable::new(30)
                    .process(30, 20, &["cafleet", "launch", "--", "tool"])
                    .process(20, 10, &["/bin/sh"])
                    .process(10, 1, &["cafleet", "launch", "--", "bash"]),
                "nested cafleet launch sessions are unsupported",
            ),
            (
                "unreadable",
                FixtureProcessTable::new(30)
                    .process(30, 20, &["cafleet", "launch", "--", "tool"])
                    .unreadable(20, "ancestry probe failed"),
                "cannot identify Director launch: ancestry probe failed",
            ),
        ] {
            let error = launch_ancestry(&table).expect_err("ancestry must be refused");
            assert_eq!(error.exit_code(), 1, "{name}: {error}");
            assert_eq!(error.message(), expected, "{name}");
        }
    }

    #[test]
    fn discovery_rejects_copied_and_replaced_files_even_with_the_same_instance() {
        let dir = tempfile::tempdir().unwrap();
        let conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let original = std::path::PathBuf::from(conn.path().unwrap());
        let copy = dir.path().join("copied.db");
        std::fs::copy(&original, &copy).unwrap();
        let prove_refusal = |db: &Connection| {
            assert!(
                Registration::discover(
                    db,
                    &caller::walk(&launch.table),
                    &launch.table,
                    CodingAgent::Codex
                )
                .is_err()
            );
            assert!(launch.session.binding(db).is_err());
        };
        prove_refusal(&Connection::open(&copy).unwrap());
        std::fs::rename(copy, &original).unwrap();
        prove_refusal(&conn);
        prove_refusal(&Connection::open(original).unwrap());
    }

    #[test]
    fn publication_fences_process_generations_and_detach_preserves_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        assert!(launch.session.binding(&conn).unwrap().is_none());
        let bound = launch.bind(&mut conn);
        let retained =
            broker::send_message(&mut conn, bound.director_id, bound.director_id, "retained")
                .unwrap();
        for change in [
            "PRAGMA application_id=1128351289",
            "UPDATE cafleet_database SET cafleet_version='different'",
        ] {
            let tx = conn.transaction().unwrap();
            tx.execute_batch(change).unwrap();
            assert!(launch.session.binding(&tx).is_err());
            tx.rollback().unwrap();
        }
        let tx = conn.transaction().unwrap();
        tx.execute(
            "UPDATE director_sessions SET native_started_at='another-generation'",
            [],
        )
        .unwrap();
        assert!(launch.session.binding(&tx).is_err());
        tx.rollback().unwrap();
        assert_eq!(launch.session.binding(&conn).unwrap(), Some(bound.clone()));
        launch.session.remove(&conn).unwrap();
        assert!(launch.session.binding(&conn).is_err());
        assert_eq!(
            broker::get_message(&conn, retained.message_id).unwrap(),
            retained
        );
        assert_eq!(
            broker::require_live_fleet(&conn, bound.fleet_id)
                .unwrap()
                .director_member_id,
            bound.director_id
        );
    }

    #[test]
    fn competing_registration_rechecks_the_binding_under_the_writer_lock() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let mut other = Connection::open(conn.path().unwrap()).unwrap();
        let contender = Registration::discover(
            &other,
            &caller::walk(&launch.table),
            &launch.table,
            CodingAgent::Codex,
        )
        .unwrap();
        let bound = launch.bind(&mut conn);
        let conflict = broker::register_fleet(&mut other, "contender", |tx, _| {
            contender.require_unbound(tx)?;
            panic!("another fleet cannot be named")
        })
        .unwrap_err();
        assert!(conflict.to_string().contains(&format!(
            "fleet {} director={}",
            bound.fleet_id, bound.director_id
        )));
        assert_eq!(broker::list_fleets(&other).unwrap().len(), 1);
        let tx = conn.transaction().unwrap();
        broker::delete_fleet_rows(&tx, bound.fleet_id).unwrap();
        assert!(launch.session.binding(&tx).unwrap().is_none());
        tx.rollback().unwrap();
        assert_eq!(launch.session.binding(&conn).unwrap(), Some(bound.clone()));
        let tx = conn.transaction().unwrap();
        broker::delete_fleet_rows(&tx, bound.fleet_id).unwrap();
        tx.commit().unwrap();
        assert!(launch.session.binding(&conn).unwrap().is_none());
        assert_ne!(launch.bind(&mut conn).fleet_id, bound.fleet_id);
    }
}
