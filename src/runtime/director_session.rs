use super::{ProcessIdentity, ProcessTable, TerminalSize, ensure, ensure_same_database, error};
use crate::broker::{self, Placement};
use crate::coding_agent::CodingAgent;
use crate::error::Result;
use crate::multiplexer::{MultiplexerContext, caller};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Session {
    id: String,
    database: Value,
    runner: ProcessIdentity,
    executable: String,
    native: ProcessIdentity,
    native_executable: (u64, u64),
    pub(crate) agent: CodingAgent,
    pub(crate) backend: String,
    pub(crate) server: String,
    pub(crate) context: MultiplexerContext,
}

fn executable_identity(pid: i64) -> Result<String> {
    let (device, inode) = super::process::executable_identity(pid)?;
    Ok(format!("{device}:{inode}"))
}

impl Session {
    pub(crate) fn new(
        conn: &Connection,
        child: &ProcessIdentity,
        agent: CodingAgent,
        backend: &str,
        server: String,
        context: MultiplexerContext,
    ) -> Result<Self> {
        let database = broker::runtime::database_identity(conn)?;
        let runner = ProcessIdentity::current()?;
        let executable = executable_identity(runner.pid)?;
        let native_executable = super::process::executable_identity(child.pid)?;
        ensure(
            child.is_alive()?,
            "native Director exited during registration",
        )?;
        let id = conn.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        Ok(Self {
            id,
            database,
            runner,
            executable,
            native: child.clone(),
            native_executable,
            agent,
            backend: backend.into(),
            server,
            context,
        })
    }

    pub(crate) fn insert_bound(&self, conn: &Connection, fleet_id: i64) -> Result<()> {
        ensure(
            !conn.is_autocommit(),
            "Director registration requires a transaction",
        )?;
        ensure_same_database(conn, &self.database)?;
        let changed = conn.execute(
            "INSERT INTO director_sessions(session_id,runner_pid,runner_started_at,executable_identity,native_pid,native_started_at,
             database_identity,coding_agent,mux_backend,mux_server,mux_session,mux_window_id,mux_pane_id,fleet_id)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                self.id, self.runner.pid, self.runner.start_identity, self.executable,
                self.native.pid, self.native.start_identity, self.database.to_string(),
                self.agent.name(), self.backend, self.server, self.context.session,
                self.context.window_id, self.context.pane_id, fleet_id,
            ],
        )?;
        ensure(
            changed == 1,
            "Director session must be inserted with the fleet",
        )
    }

    pub(crate) fn registered(&self, conn: &Connection) -> Result<bool> {
        ensure(
            conn.is_autocommit(),
            "Director registration outcome is unconfirmed: transaction still open",
        )?;
        ensure_same_database(conn, &self.database)?;
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM director_sessions
             WHERE session_id=?1 AND runner_pid=?2 AND runner_started_at=?3)",
            params![self.id, self.runner.pid, self.runner.start_identity],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn binding(&self, conn: &Connection) -> Result<Option<Binding>> {
        ensure_same_database(conn, &self.database)?;
        ensure(self.native.is_alive()?, "native Director exited")?;
        ensure(
            super::process::executable_identity(self.native.pid)? == self.native_executable,
            "native Director executable changed",
        )?;
        ensure(
            self.runner.is_alive()? && executable_identity(self.runner.pid)? == self.executable,
            "Director launch identity changed",
        )?;
        let stored: Option<(Option<i64>, bool)> = conn.query_row(
            "SELECT fleet_id,
                    session_id=?3 AND executable_identity=?4 AND native_pid IS ?5 AND native_started_at IS ?6
                    AND database_identity=?7 AND coding_agent=?8 AND mux_backend=?9 AND mux_server=?10
                    AND mux_session=?11 AND mux_window_id=?12 AND mux_pane_id=?13
             FROM director_sessions WHERE runner_pid=?1 AND runner_started_at=?2",
            params![
                self.runner.pid, self.runner.start_identity, self.id, self.executable,
                self.native.pid, self.native.start_identity, self.database.to_string(),
                self.agent.name(), self.backend, self.server, self.context.session,
                self.context.window_id, self.context.pane_id,
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let Some((fleet, matches)) = stored else {
            return Ok(None);
        };
        ensure(matches, "Director session identity changed")?;
        let Some(fleet_id) = fleet else {
            return Ok(None);
        };
        let director_id = broker::require_live_fleet(conn, fleet_id)?.director_member_id;
        let placement = broker::director_placement(conn, fleet_id)?;
        ensure(
            placement.backend == self.backend
                && placement.mux_server == self.server
                && placement.coding_agent == self.agent.name()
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
            "DELETE FROM director_sessions WHERE session_id=?1 AND runner_pid=?2 AND runner_started_at=?3",
            params![self.id, self.runner.pid, self.runner.start_identity],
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

pub(super) fn launch_ancestry(table: &dyn ProcessTable) -> Result<caller::Ancestry> {
    let ancestry = caller::walk(table);
    require_complete(&ancestry)?;
    ensure(
        wrapper(&ancestry, table)?.is_none(),
        "nested cafleet launch sessions are unsupported",
    )?;
    Ok(ancestry)
}

pub(crate) fn launch_parent(
    table: &dyn ProcessTable,
    deadline: crate::time::Deadline,
) -> Result<ProcessIdentity> {
    let ancestry = caller::walk_from(table, table.own_pid(), Some(deadline));
    let (runner, _) = registration_chain(&ancestry, table, deadline)?;
    Ok(runner)
}

pub(super) fn registration_chain(
    ancestry: &caller::Ancestry,
    table: &dyn ProcessTable,
    deadline: crate::time::Deadline,
) -> Result<(ProcessIdentity, i64)> {
    require_complete(ancestry)?;
    deadline.remaining()?;
    let launch = wrapper(ancestry, table)?;
    let outside = caller::Ancestry {
        entries: ancestry.entries[launch.unwrap_or(0)..].to_vec(),
        end: caller::WalkEnd::Complete,
    };
    if let Some(shared) = caller::shared_server(&outside) {
        return Err(error(format!(
            "cafleet fleet create {}",
            caller::shared_server_message(&shared)
        )));
    }
    let index = launch.ok_or_else(|| error("cafleet fleet create requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it."))?;
    deadline.remaining()?;
    let runner = ProcessIdentity::read(ancestry.entries[index].0)?
        .ok_or_else(|| error("cafleet launch ancestor exited"))?;
    Ok((runner, ancestry.entries[index - 1].0))
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::broker::fleets::test_support::register_fleet_fixture;
    use std::cell::RefCell;
    use std::process::{Child, Command};

    pub(crate) struct Launch {
        pub(crate) session: Session,
        child: RefCell<Child>,
    }

    impl Launch {
        pub(crate) fn new(conn: &Connection) -> Self {
            Self::at(
                conn,
                "tmux",
                "/tmp/test.sock",
                MultiplexerContext {
                    session: "main".into(),
                    window_id: "@1".into(),
                    pane_id: "%5".into(),
                },
            )
        }

        pub(crate) fn at(
            conn: &Connection,
            backend: &str,
            server: &str,
            context: MultiplexerContext,
        ) -> Self {
            let mut child = Command::new("sleep").arg("60").spawn().unwrap();
            let session = (|| {
                let native = ProcessIdentity::read(i64::from(child.id()))?
                    .expect("the test child is running");
                Session::new(
                    conn,
                    &native,
                    CodingAgent::Codex,
                    backend,
                    server.into(),
                    context,
                )
            })();
            if session.is_err() {
                child.kill().unwrap();
                child.wait().unwrap();
            }
            Self {
                session: session.unwrap(),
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
            register_fleet_fixture(conn, "bound", |tx, fleet_id| {
                self.session.insert_bound(tx, fleet_id)?;
                Ok(broker::NewPlacement::director(
                    self.session.backend.clone(),
                    self.session.context.session.clone(),
                    "codex".into(),
                    self.session.server.clone(),
                    broker::PlacementPane {
                        mux_window_id: self.session.context.window_id.clone(),
                        mux_pane_id: self.session.context.pane_id.clone(),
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
    use crate::broker::fleets::test_support::register_fleet_fixture;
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
    fn session_rejects_copied_and_replaced_files_even_with_the_same_instance() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        launch.bind(&mut conn);
        let original = std::path::PathBuf::from(conn.path().unwrap());
        let copy = dir.path().join("copied.db");
        std::fs::copy(&original, &copy).unwrap();
        let prove_refusal = |db: &Connection| {
            assert!(launch.session.registered(db).is_err());
            assert!(launch.session.binding(db).is_err());
        };
        prove_refusal(&Connection::open(&copy).unwrap());
        std::fs::rename(copy, &original).unwrap();
        prove_refusal(&conn);
        prove_refusal(&Connection::open(original).unwrap());
    }

    #[test]
    fn binding_rechecks_process_executable_database_and_placement_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        assert!(!launch.session.registered(&conn).unwrap());
        let bound = launch.bind(&mut conn);
        assert!(launch.session.registered(&conn).unwrap());
        let session = launch.session.clone();
        for change in [
            "PRAGMA application_id=1128351289",
            "UPDATE cafleet_database SET cafleet_version='different'",
            "UPDATE director_sessions SET native_started_at='another-generation'",
            "UPDATE director_sessions SET executable_identity='another-image'",
            "UPDATE member_placements SET mux_pane_id='%6'",
        ] {
            let tx = conn.transaction().unwrap();
            tx.execute_batch(change).unwrap();
            assert!(session.binding(&tx).is_err(), "{change}");
            tx.rollback().unwrap();
        }
        assert_eq!(session.binding(&conn).unwrap(), Some(bound));
        launch.stop_native();
        assert!(session.binding(&conn).is_err());
        assert!(session.registered(&conn).unwrap());
    }

    #[test]
    fn a_second_session_for_the_same_runner_cannot_publish_another_binding() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let contender = Launch::new(&conn);
        let bound = launch.bind(&mut conn);
        let mut observer = Connection::open(conn.path().unwrap()).unwrap();
        let failure = register_fleet_fixture(&mut observer, "contender", |tx, fleet_id| {
            contender.session.insert_bound(tx, fleet_id)?;
            panic!("the runner already has a bound session");
        });
        assert!(failure.is_err());
        assert!(observer.is_autocommit());
        assert!(!contender.session.registered(&observer).unwrap());
        assert_eq!(launch.session.binding(&observer).unwrap(), Some(bound));
        assert_eq!(broker::list_fleets(&observer).unwrap().len(), 1);
    }

    #[test]
    fn deletion_and_generation_matched_cleanup_release_the_relay_and_preserve_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let bound = launch.bind(&mut conn);
        let retained =
            broker::send_message(&mut conn, bound.director_id, bound.director_id, "retained")
                .unwrap();
        let tx = conn.transaction().unwrap();
        broker::delete_fleet_rows(&tx, bound.fleet_id).unwrap();
        assert!(launch.session.binding(&tx).unwrap().is_none());
        tx.rollback().unwrap();
        assert_eq!(launch.session.binding(&conn).unwrap(), Some(bound.clone()));

        let tx = conn.transaction().unwrap();
        broker::delete_fleet_rows(&tx, bound.fleet_id).unwrap();
        tx.commit().unwrap();
        assert!(launch.session.binding(&conn).unwrap().is_none());
        assert!(launch.session.registered(&conn).unwrap());
        launch.session.remove(&conn).unwrap();
        assert!(!launch.session.registered(&conn).unwrap());

        let replacement = Launch::new(&conn);
        let rebound = replacement.bind(&mut conn);
        assert_ne!(rebound.fleet_id, bound.fleet_id);
        launch.session.remove(&conn).unwrap();
        assert!(!launch.session.registered(&conn).unwrap());
        assert_eq!(replacement.session.binding(&conn).unwrap(), Some(rebound));
        assert_eq!(
            broker::get_message(&conn, retained.message_id).unwrap(),
            retained
        );
    }
}
