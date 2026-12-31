use super::director_status::StatusIdentity;
use super::io_error;
use super::{ProcessIdentity, ProcessTable, TerminalSize, ensure, ensure_same_database, error};
use crate::broker::{self, Placement};
use crate::coding_agent::CodingAgent;
use crate::error::Result;
use crate::multiplexer::{MultiplexerContext, caller};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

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

#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub(super) fn record_operator(
        &self,
        conn: &Connection,
        operator: &ProcessIdentity,
    ) -> Result<()> {
        crate::agent::identity::register_launch_operator(conn, &self.id, operator)
    }

    pub(super) fn database_identity(&self) -> &Value {
        &self.database
    }

    pub(super) fn attach(
        conn: &mut Connection,
        agent: CodingAgent,
        backend: &str,
        server: String,
        context: MultiplexerContext,
        child: &ProcessIdentity,
    ) -> Result<Self> {
        let tx = conn.transaction()?;
        let session = Self::insert(&tx, agent, backend, server, context)?;
        session.publish_child(&tx, child)?;
        tx.commit()?;
        Ok(session)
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
        Ok(Some(self.resolve_binding(conn, fleet_id)?))
    }

    pub(crate) fn status_identity(&self, binding: &Binding) -> Result<StatusIdentity> {
        let native = self
            .native
            .get()
            .ok_or_else(|| error("missing native Director"))?;
        Ok(StatusIdentity {
            database_identity: self.database.clone(),
            session_id: self.id.clone(),
            runner_pid: self.runner.pid,
            runner_start_identity: self.runner.start_identity.clone(),
            native_pid: native.pid,
            native_start_identity: native.start_identity.clone(),
            fleet_id: binding.fleet_id,
            director_id: binding.director_id,
        })
    }

    fn resolve_binding(&self, conn: &Connection, fleet_id: i64) -> Result<Binding> {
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
        Ok(Binding {
            fleet_id,
            director_id,
            placement,
        })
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

    #[cfg(test)]
    pub(crate) fn remove(&self, conn: &Connection) -> Result<()> {
        self.remove_with_preview(conn, None)
    }

    pub(super) fn remove_with_preview(
        &self,
        conn: &Connection,
        evidence: Option<(&Binding, &broker::PreviewAttempt)>,
    ) -> Result<()> {
        ensure_same_database(conn, &self.database)?;
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM director_sessions WHERE session_id=?1)",
            [&self.id],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(());
        }
        let (session, fleet) = Self::read(&tx, &self.runner)?;
        ensure(self == &session, "Director session identity changed")?;
        let retired = match fleet {
            Some(fleet_id) => {
                let binding = self.resolve_binding(&tx, fleet_id)?;
                let attempt = evidence
                    .filter(|(owner, _)| **owner == binding)
                    .map(|(_, attempt)| attempt);
                broker::retire_preview(&tx, binding.director_id, attempt)?
            }
            None => None,
        };
        let changed = tx.execute(
            "DELETE FROM director_sessions WHERE session_id=?1",
            [&self.id],
        )?;
        ensure(changed == 1, "Director session changed during removal")?;
        tx.commit()?;
        if let Some(message_id) = retired {
            eprintln!(
                "Director message {message_id}: preview delivery uncertain after session removal"
            );
        }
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

fn request_name(runner: &ProcessIdentity) -> String {
    format!(
        "cafleet-{}-{}-{}",
        nix::unistd::geteuid(),
        runner.pid,
        runner.start_identity
    )
}

pub(super) fn request_attachment(
    runner: &ProcessIdentity,
    agent: CodingAgent,
    conn: &Connection,
) -> Result<()> {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::os::fd::AsFd;
    let dir = tempfile::Builder::new()
        .prefix(&request_name(runner))
        .rand_bytes(0)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .map_err(io_error)?;
    let listener = UnixListener::bind(dir.path().join("pty")).map_err(io_error)?;
    let deadline = crate::time::Deadline::new();
    super::process::signal_pid(runner.pid, nix::sys::signal::Signal::SIGURG)?;
    let mut sockets = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
    let timeout = PollTimeout::try_from(deadline.remaining()?).map_err(io_error)?;
    ensure(
        poll(&mut sockets, timeout).map_err(io_error)? > 0,
        "PTY did not answer the registration request",
    )?;
    let (stream, _) = listener.accept().map_err(io_error)?;
    stream
        .set_read_timeout(Some(deadline.remaining()?))
        .map_err(io_error)?;
    serde_json::to_writer(
        &stream,
        &(agent.name(), broker::runtime::database_identity(conn)?),
    )
    .map_err(io_error)?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .map_err(io_error)?;
    let mut reply = String::new();
    stream
        .take(8192)
        .read_to_string(&mut reply)
        .map_err(io_error)?;
    match reply.as_str() {
        "ok" => Ok(()),
        "" => Err(error("PTY closed during registration")),
        _ => Err(error(reply)),
    }
}

pub(super) fn receive_request(attach: impl FnOnce(CodingAgent, Value) -> Result<()>) -> Result<()> {
    let dir = std::path::Path::new("/tmp").join(request_name(&ProcessIdentity::current()?));
    super::private_metadata(&dir, nix::unistd::geteuid().as_raw(), 0o700, true)?;
    let mut stream = UnixStream::connect(dir.join("pty")).map_err(io_error)?;
    stream
        .set_read_timeout(Some(Duration::from_millis(250)))
        .map_err(io_error)?;
    let (agent, database) = serde_json::from_reader((&stream).take(8192)).map_err(io_error)?;
    match attach(agent, database) {
        Ok(()) => stream.write_all(b"ok"),
        Err(cause) => stream.write_all(cause.to_string().as_bytes()),
    }
    .map_err(io_error)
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
        Self::discover_for(conn, ancestry, table, agent, "fleet create")
    }

    pub(crate) fn discover_for(
        conn: &Connection,
        ancestry: &caller::Ancestry,
        table: &dyn ProcessTable,
        agent: CodingAgent,
        command: &str,
    ) -> Result<Self> {
        require_complete(ancestry)?;
        let index = wrapper(ancestry, table)?.ok_or_else(|| {
            error(format!("cafleet {command} requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it."))
        })?;
        let pid = ancestry.entries[index].0;
        let runner =
            ProcessIdentity::read(pid)?.ok_or_else(|| error("cafleet launch ancestor exited"))?;
        if runner.pid != i64::from(std::process::id()) {
            request_attachment(&runner, agent, conn)?;
        }
        let (session, _) = Session::read(conn, &runner)?;
        let native = session
            .native
            .get()
            .ok_or_else(|| error(format!("cafleet launch is still starting; retry {command}")))?;
        ensure(
            session.agent == agent.name(),
            "coding agent does not match cafleet launch",
        )?;
        ensure(
            ancestry.entries[index - 1].0 == native.pid,
            "caller is not descended from the native Director",
        )?;
        let outer = caller::Ancestry {
            entries: ancestry.entries[index..].to_vec(),
            end: caller::WalkEnd::Complete,
        };
        if let Some(shared) = caller::shared_server(&outer) {
            return Err(error(format!(
                "cafleet {command} {}",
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

    pub(crate) fn unbound_session_id(self, conn: &Connection) -> Result<String> {
        self.require_unbound(conn)?;
        Ok(self.session.id)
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
        )?;
        crate::agent::identity::bind_operator(conn, &self.session.id, fleet_id)
    }
}

pub(crate) struct HandoverSessions {
    original: Session,
    successor: Session,
    pub(crate) placement: Placement,
}

impl HandoverSessions {
    fn load(conn: &Connection, runner: ProcessIdentity) -> Result<(Session, Option<i64>)> {
        let (session, fleet) = Session::read(conn, &runner)?;
        let child = session.native.get().ok_or_else(|| {
            crate::agent::fail(
                "conflict",
                "Director session has no registered native child",
            )
        })?;
        if !runner.is_alive()? || !child.is_alive()? || child.parent_pid()? != Some(runner.pid) {
            return Err(crate::agent::fail(
                "conflict",
                "Director session is no longer live",
            ));
        }
        Ok((session, fleet))
    }

    fn original(conn: &Connection, fleet_id: i64) -> Result<Session> {
        let runner = conn
            .query_row(
                "SELECT runner_pid,runner_started_at FROM director_sessions WHERE fleet_id=?1",
                [fleet_id],
                |row| {
                    Ok(ProcessIdentity {
                        pid: row.get(0)?,
                        start_identity: row.get(1)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| {
                crate::agent::fail("conflict", "fleet has no original Director session")
            })?;
        let (session, _) = Self::load(conn, runner)?;
        session.resolve_binding(conn, fleet_id)?;
        Ok(session)
    }

    pub(crate) fn verify_original(conn: &Connection, fleet_id: i64) -> Result<()> {
        Self::original(conn, fleet_id).map(|_| ())
    }

    pub(crate) fn verify(conn: &Connection, fleet_id: i64, successor_id: &str) -> Result<Self> {
        let (runner, attached) = conn.query_row(
            "SELECT runner_pid,runner_started_at,fleet_id FROM director_sessions WHERE session_id=?1",
            [successor_id],
            |row| Ok((ProcessIdentity {pid:row.get(0)?, start_identity:row.get(1)?},
                row.get::<_, Option<i64>>(2)?)),
        ).optional()?.ok_or_else(|| crate::agent::fail("not_found", "successor Director session is unknown"))?;
        if attached.is_some() {
            return Err(crate::agent::fail(
                "conflict",
                "successor Director is already attached",
            ));
        }
        let original = Self::original(conn, fleet_id)?;
        let (successor, _) = Self::load(conn, runner)?;
        if successor.backend != original.backend
            || successor.server != original.server
            || successor.context.session != original.context.session
            || successor.context.window_id != original.context.window_id
            || successor.context.pane_id == original.context.pane_id
        {
            return Err(crate::agent::fail(
                "conflict",
                "successor must use a distinct pane in the Director window",
            ));
        }
        let occupied: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM member_placements p JOIN members m USING(member_id)
                            WHERE m.status='active' AND p.backend=?1 AND p.mux_server=?2
                            AND p.mux_session=?3 AND p.mux_pane_id=?4)",
            params![
                successor.backend,
                successor.server,
                successor.context.session,
                successor.context.pane_id
            ],
            |row| row.get(0),
        )?;
        if occupied {
            return Err(crate::agent::fail(
                "conflict",
                "successor pane has an active member",
            ));
        }
        let mut placement = original.resolve_binding(conn, fleet_id)?.placement;
        placement.mux_pane_id = Some(successor.context.pane_id.clone());
        placement.coding_agent.clone_from(&successor.agent);
        Ok(Self {
            original,
            successor,
            placement,
        })
    }

    pub(crate) fn transfer(self, conn: &Connection, fleet_id: i64, director_id: i64) -> Result<()> {
        let verified = Self::verify(conn, fleet_id, &self.successor.id)?;
        if verified.original != self.original || verified.successor != self.successor {
            return Err(crate::agent::fail(
                "conflict",
                "Director sessions changed during handover",
            ));
        }
        let detached = conn.execute(
            "UPDATE director_sessions SET fleet_id=NULL,observed_at=NULL,rows=NULL,
               columns=NULL,min_rows=NULL,min_columns=NULL,delivery_state=NULL,reason=NULL,message_id=NULL
             WHERE session_id=?1 AND fleet_id=?2",
            params![self.original.id, fleet_id],
        )?;
        let attached = conn.execute(
            "UPDATE director_sessions SET fleet_id=?2 WHERE session_id=?1 AND fleet_id IS NULL",
            params![self.successor.id, fleet_id],
        )?;
        let placed = conn.execute(
            "UPDATE member_placements SET mux_pane_id=?2,coding_agent=?3 WHERE member_id=?1",
            params![
                director_id,
                self.placement.mux_pane_id,
                self.placement.coding_agent
            ],
        )?;
        if (detached, attached, placed) != (1, 1, 1) {
            return Err(crate::agent::fail(
                "conflict",
                "Director binding changed during handover",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::runtime::system::test_support::TestChild;
    use crate::runtime::test_support::FixtureProcessTable;
    use std::cell::RefCell;
    use std::process::Command;

    pub(crate) struct Launch {
        pub(crate) session: Session,
        pub(crate) table: FixtureProcessTable,
        child: RefCell<TestChild>,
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
            let child = TestChild::new(Command::new("sleep").arg("60").spawn().unwrap());
            let native = child.identity();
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

        pub(super) fn discover(&self, conn: &Connection) -> Result<Registration> {
            Registration::discover(
                conn,
                &caller::walk(&self.table),
                &self.table,
                CodingAgent::Codex,
            )
        }

        pub(crate) fn bind(&self, conn: &mut Connection) -> Binding {
            let reg = self.discover(conn).unwrap();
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
            assert!(launch.discover(db).is_err());
            assert!(launch.session.binding(db).is_err());
        };
        prove_refusal(&Connection::open(&copy).unwrap());
        std::fs::rename(copy, &original).unwrap();
        prove_refusal(&conn);
        prove_refusal(&Connection::open(original).unwrap());
    }

    #[test]
    fn preview_reservation_director_remove_retires_the_head_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let bound = launch.bind(&mut conn);
        let director = bound.director_id;
        let head = broker::send_message(&mut conn, director, director, "head").unwrap();
        let follow_up = broker::send_message(&mut conn, director, director, "follow-up").unwrap();
        let reserved_at = broker::MessageRecord::FIXTURE_STAMP;
        let reservation = broker::PreviewReservation {
            recipient: director,
            message_id: head.message_id,
        };
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        reservation.reserve(&tx, reserved_at).unwrap();
        tx.commit().unwrap();
        let reader = Connection::open(conn.path().unwrap()).unwrap();
        let durable = || crate::db::test_support::table_snapshot(&reader, |_| true);
        let before = durable();
        conn.execute_batch(
            "CREATE TRIGGER reject_session_remove BEFORE DELETE ON director_sessions
             BEGIN SELECT RAISE(ABORT, 'injected session removal failure'); END;",
        )
        .unwrap();
        let failure = launch.session.remove(&conn).unwrap_err();
        assert!(
            failure
                .message()
                .contains("injected session removal failure")
        );
        assert_eq!(durable(), before);
        assert_eq!(
            launch.session.binding(&reader).unwrap(),
            Some(bound.clone())
        );
        conn.execute_batch("DROP TRIGGER reject_session_remove")
            .unwrap();

        launch.stop_native();
        launch.session.remove(&conn).unwrap();
        let sessions: i64 = reader
            .query_row("SELECT count(*) FROM director_sessions", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(sessions, 0);
        let fleet = broker::require_live_fleet(&reader, bound.fleet_id).unwrap();
        assert_eq!(fleet.director_member_id, director);
        let settled = broker::get_message(&reader, head.message_id).unwrap();
        assert_eq!(settled.status, broker::MessageStatus::Uncertain);
        assert_eq!(settled.status_timestamp, reserved_at);
        assert_eq!(
            crate::runtime::preview::test_support::reservation(&reader, head.message_id),
            None
        );
        assert_eq!(
            broker::oldest_queued_message(&reader, director).unwrap(),
            Some(follow_up)
        );
    }

    #[test]
    fn competing_registration_rechecks_the_binding_under_the_writer_lock() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let mut other = Connection::open(conn.path().unwrap()).unwrap();
        let contender = launch.discover(&other).unwrap();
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
    }

    #[test]
    fn a_failed_child_publication_leaves_attachment_uncommitted() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        broker::fleets::test_support::create_fleet_fixture(&mut conn, "existing");
        let reader = Connection::open(conn.path().unwrap()).unwrap();
        let rows = || crate::db::test_support::table_snapshot(&reader, |_| true);
        let before = rows();
        let child = ProcessIdentity::current().unwrap();
        let attach = |conn: &mut Connection| {
            Session::attach(
                conn,
                CodingAgent::Codex,
                "tmux",
                "/tmp/test.sock".into(),
                MultiplexerContext {
                    session: "main".into(),
                    window_id: "@1".into(),
                    pane_id: "%5".into(),
                },
                &child,
            )
        };
        conn.execute_batch(
            "CREATE TEMP TRIGGER reject_publication BEFORE UPDATE OF native_pid ON director_sessions
             BEGIN SELECT RAISE(ABORT, 'injected child publication fault'); END",
        ).unwrap();
        let failure = attach(&mut conn).expect_err("publication must abort attachment");
        assert!(
            failure
                .message()
                .contains("injected child publication fault"),
            "{failure}"
        );
        assert_eq!(rows(), before);
        conn.execute_batch("DROP TRIGGER reject_publication")
            .unwrap();
        let attached = attach(&mut conn).unwrap();
        let (stored, fleet) = Session::read(&reader, &attached.runner).unwrap();
        assert_eq!(stored.id, attached.id);
        assert_eq!(stored.native.get(), Some(&child));
        assert_eq!(fleet, None);
    }
}
