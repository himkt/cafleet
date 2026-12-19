use super::{Director, Relay};
use crate::broker::runtime::database_identity;
use crate::config::Settings;
use crate::db::{
    database_file_moved, database_path, invocation_connection, with_database_deadline,
};
use crate::error::{CafleetError, Result};
use crate::multiplexer::{self, DeadlineRunner, caller};
use crate::runtime::director_evidence::Native;
use crate::runtime::director_session::{Session, registration_chain};
use crate::runtime::registration::{self, Endpoint, Request};
use crate::runtime::{
    InputDrain, ProcessIdentity, ProcessTable, ScreenSnapshot, SystemProcessTable, SystemRunner,
    ensure, error, executable_identity, io_error,
};
use crate::time::Deadline;
use rusqlite::Connection;
use serde_json::Value;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

fn verify_database(conn: &Connection, settings: &Settings, expected: &Value) -> Result<()> {
    let selected = std::fs::canonicalize(database_path(&settings.database_url)?)
        .map_err(|cause| error(format!("cannot resolve Director database: {cause}")))?;
    let claimed = expected["canonical_path"]
        .as_str()
        .ok_or_else(|| error("missing registration database path"))?;
    if selected != std::path::Path::new(claimed)
        || database_file_moved(conn)?
        || database_identity(conn)? != *expected
    {
        return Err(error(format!(
            "Director database identity mismatch: launch selected {:?}, fleet create selected {claimed:?}",
            selected
        )));
    }
    Ok(())
}

fn verify_descendant(
    ancestry: &caller::Ancestry,
    table: &dyn ProcessTable,
    child: &ProcessIdentity,
    deadline: Deadline,
) -> Result<()> {
    let (runner, native_pid) = registration_chain(ancestry, table, deadline)?;
    ensure(
        runner == ProcessIdentity::current()?,
        "caller belongs to another cafleet launch",
    )?;
    ensure(
        native_pid == child.pid && child.is_alive()?,
        "caller is not descended from the live direct PTY child",
    )
}

struct Attempt {
    peer: ProcessIdentity,
    child: ProcessIdentity,
    deadline: Deadline,
    stopping: Arc<AtomicBool>,
}

impl Attempt {
    fn verify_caller(&self) -> Result<caller::Ancestry> {
        self.deadline.remaining()?;
        ensure(
            !self.stopping.load(Ordering::Acquire),
            "Director relay is shutting down",
        )?;
        let table = &SystemProcessTable;
        ensure(
            self.peer.is_alive()?
                && executable_identity(self.peer.pid)? == executable_identity(table.own_pid())?,
            "registration caller exited or changed its CAFleet executable",
        )?;
        let ancestry = caller::walk_from(table, self.peer.pid, Some(self.deadline));
        verify_descendant(&ancestry, table, &self.child, self.deadline)?;
        ensure(self.peer.is_alive()?, "registration caller exited")?;
        Ok(ancestry)
    }

    fn register(
        &self,
        request: Request,
        database_url: Option<String>,
        snapshot: mpsc::Sender<SnapshotRequest>,
        attachment: &mut Option<Attachment>,
    ) -> Result<Vec<u8>> {
        let deadline = self.deadline;
        let ancestry = self.verify_caller()?;
        let runner = DeadlineRunner::wrap(Rc::new(SystemRunner), deadline);
        let outer = caller::walk_from(
            &SystemProcessTable,
            i64::from(std::process::id()),
            Some(deadline),
        );
        let (target, pane) = caller::verified_launch_pane(
            &multiplexer::caller_env()?,
            runner.clone(),
            &SystemProcessTable,
            &outer,
        )?;
        let mux = target.mux;
        let context = mux
            .pane_context(&pane)?
            .ok_or_else(|| error("Director pane disappeared during registration"))?;
        let verify_pane = |ancestry: &caller::Ancestry| {
            let result = caller::verify_pane(mux.as_ref(), &SystemProcessTable, ancestry, &pane)?;
            ensure(
                result == caller::Verification::Verified,
                "cannot verify Director pane ownership",
            )?;
            ensure(
                mux.pane_context(&pane)?.as_ref() == Some(&context),
                "Director pane context changed",
            )
        };
        verify_pane(&ancestry)?;
        let settings = Settings::new(database_url)?;
        let mut conn = invocation_connection(&settings.database_url, deadline)?;
        with_database_deadline(&mut conn, deadline.instant(), |conn| {
            verify_database(conn, &settings, &request.database_identity)
        })?;
        let native = Native::verify(&self.child, request.coding_agent, deadline)?;
        let (reply, screen) = mpsc::channel();
        snapshot
            .send(SnapshotRequest { deadline, reply })
            .map_err(|_| error("Director relay exited before frontend verification"))?;
        let screen = screen.recv_timeout(deadline.remaining()?).map_err(|_| {
            error("could not obtain a current Director screen before the deadline")
        })??;
        native.verify_screen(&screen)?;
        let session = with_database_deadline(&mut conn, deadline.instant(), |conn| {
            Session::new(
                conn,
                &self.child,
                native.agent,
                target.backend.name(),
                target.server,
                context.clone(),
            )
        })?;
        let result = crate::cli::fleet::register_director(
            &mut conn,
            &request.name,
            &session,
            runner,
            deadline,
            |tx| {
                let ancestry = self.verify_caller()?;
                verify_pane(&ancestry)?;
                verify_database(tx, &settings, &request.database_identity)?;
                native.recheck()?;
                deadline.remaining()?;
                Ok(())
            },
        );
        if let Err(crate::broker::fleets::RegistrationFailure::RolledBack(cause)) = result {
            return Err(cause);
        }
        *attachment = Some(Attachment {
            conn,
            session,
            settings,
            native,
            identity: request.database_identity,
            delivery: None,
            retry_at: None,
        });
        result.map_err(|failure| failure.into_error())
    }
}

struct SnapshotRequest {
    deadline: Deadline,
    reply: mpsc::Sender<Result<ScreenSnapshot>>,
}

impl SnapshotRequest {
    fn capture(
        &self,
        relay: &mut Relay<impl super::RelayTerminal, impl super::PtyIo>,
    ) -> Result<ScreenSnapshot> {
        let (mut input, mut output) = relay.terminal.endpoints()?;
        let drained = relay.transport.quiesce_for_input(
            &mut input,
            &mut relay.pty,
            &mut output,
            &mut relay.observer,
            self.deadline.instant(),
        )?;
        ensure(
            !relay.observer.failed,
            "Director terminal parser is degraded",
        )?;
        ensure(
            drained == InputDrain::Quiescent
                && !relay.resize.load(Ordering::Acquire)
                && relay.transport.preview_screen_current(),
            "Director terminal is still changing; retry fleet create in verified chat",
        )?;
        Ok(relay.transport.snapshot())
    }
}

fn reply(stream: &mut UnixStream, result: Result<Vec<u8>>, deadline: Deadline) -> Result<()> {
    match result {
        Ok(frame) => registration::send(stream, &frame, deadline),
        Err(refusal) => registration::send(stream, &registration::refusal(&refusal), deadline)
            .map_err(|cause| cause.with_diagnostic(refusal.message())),
    }
}

struct Worker {
    thread: JoinHandle<Option<Attachment>>,
    snapshots: mpsc::Receiver<SnapshotRequest>,
    socket: UnixStream,
}

impl Worker {
    fn start(
        mut stream: UnixStream,
        child: ProcessIdentity,
        database_url: Option<String>,
        stopping: Arc<AtomicBool>,
        refusal: Option<CafleetError>,
    ) -> Result<Self> {
        let initial = Deadline::new();
        let socket = stream.try_clone().map_err(io_error)?;
        let (snapshot, snapshots) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("director-registration".into())
            .spawn(move || {
                let mut attachment = None;
                let mut deadline = initial;
                let result = (|| {
                    let (request, peer) = registration::receive_until(&mut stream, initial)?;
                    deadline = request.deadline()?;
                    let attempt = Attempt {
                        peer,
                        child,
                        deadline,
                        stopping,
                    };
                    if let Some(cause) = refusal {
                        attempt.verify_caller()?;
                        return Err(cause);
                    }
                    attempt.register(request, database_url, snapshot, &mut attachment)
                })();
                if let Err(cause) = reply(&mut stream, result, deadline) {
                    eprintln!("Director registration reply failed: {cause}");
                }
                attachment
            })
            .map_err(io_error)?;
        Ok(Self {
            thread,
            snapshots,
            socket,
        })
    }

    fn finish(self) -> Option<Attachment> {
        drop(self.snapshots);
        self.thread
            .join()
            .expect("Director registration worker panicked")
    }
}

struct Attachment {
    conn: Connection,
    session: Session,
    settings: Settings,
    native: Native,
    identity: Value,
    delivery: Option<Director>,
    retry_at: Option<Instant>,
}

impl Attachment {
    fn advance(&mut self, relay: &mut Relay, now: Instant) -> Result<bool> {
        if self.retry_at.is_some_and(|until| now < until) {
            return Ok(true);
        }
        if self.delivery.is_none() {
            self.conn.busy_timeout(Duration::ZERO)?;
            if !self.conn.is_autocommit() {
                self.conn.execute_batch("ROLLBACK")?;
            }
            verify_database(&self.conn, &self.settings, &self.identity)?;
            if !self.session.registered(&self.conn)? {
                return Ok(false);
            }
            let native = &self.native;
            native.recheck()?;
            let director = Director::new(
                &self.session,
                &self.settings,
                native.agent,
                &native.version,
                native.profile,
                now,
            );
            let plan = director
                .catalog
                .composer_plan(native.agent, crate::coding_agent::ComposerOperation::Prompt)
                .expect("validated Director prompt plan");
            relay.transport.set_preview_submit(plan.submit());
            self.delivery = Some(director);
        }
        let director = self
            .delivery
            .as_mut()
            .expect("initialized Director delivery");
        if relay.observer.failed {
            relay.marker.cancel();
            return Ok(self.session.binding(&self.conn)?.is_some());
        }
        director.advance(relay, &mut self.conn, now)?;
        Ok(!director.binding_available || director.binding.is_some())
    }

    fn refusal(&self) -> CafleetError {
        match self
            .delivery
            .as_ref()
            .and_then(|delivery| delivery.binding.as_ref())
        {
            Some(binding) => error(format!(
                "cafleet launch already bound to fleet {} director={}",
                binding.fleet_id, binding.director_id
            )),
            None => error(
                "Director registration is awaiting binding confirmation; inspect 'cafleet fleet list'",
            ),
        }
    }
}

pub(super) struct Registration {
    endpoint: Option<Endpoint>,
    database_url: Option<String>,
    worker: Option<Worker>,
    attachment: Option<Attachment>,
    stopping: Arc<AtomicBool>,
}

impl Registration {
    pub(super) fn listen(database_url: Option<String>) -> Self {
        let endpoint = match Endpoint::bind() {
            Ok(endpoint) => Some(endpoint),
            Err(cause) => {
                eprintln!("Director registration unavailable: {cause}");
                None
            }
        };
        Self {
            endpoint,
            database_url,
            worker: None,
            attachment: None,
            stopping: Arc::default(),
        }
    }

    pub(super) fn release(
        marker: &mut super::Marker,
        session: &Session,
        conn: &Connection,
    ) -> Result<()> {
        marker.detach();
        session.remove(conn)
    }

    fn join_worker(&mut self) {
        if let Some(attachment) = self.worker.take().expect("registration worker").finish() {
            assert!(self.attachment.is_none());
            self.attachment = Some(attachment);
        }
    }

    pub(super) fn advance(
        &mut self,
        relay: &mut Relay,
        child: &ProcessIdentity,
        now: Instant,
    ) -> Result<()> {
        if let Some(worker) = &self.worker {
            if let Ok(request) = worker.snapshots.try_recv() {
                let _ = request.reply.send(request.capture(relay));
            }
            if worker.thread.is_finished() {
                self.join_worker();
            }
        }
        if let Some(attachment) = self.attachment.as_mut() {
            let result = attachment.advance(relay, now).and_then(|active| {
                if !active {
                    Self::release(&mut relay.marker, &attachment.session, &attachment.conn)?;
                }
                Ok(active)
            });
            match result {
                Ok(true) => {
                    if attachment.retry_at.is_some_and(|until| now >= until) {
                        attachment.retry_at = None;
                    }
                }
                Ok(false) => self.attachment = None,
                Err(cause) => {
                    if attachment.retry_at.is_none() {
                        eprintln!("Director delivery held: {cause}");
                    }
                    if let Some(director) = &mut attachment.delivery {
                        relay.marker.reset_quiet();
                        director.binding_available = false;
                    }
                    attachment.retry_at = Some(now + Duration::from_millis(250));
                }
            }
        }
        let Some(endpoint) = &self.endpoint else {
            return Ok(());
        };
        let stream = match endpoint.accept() {
            Ok(Some(stream)) => stream,
            Ok(None) => return Ok(()),
            Err(cause) => {
                eprintln!("Director registration unavailable: {cause}");
                self.endpoint = None;
                return Ok(());
            }
        };
        if self.worker.is_some() {
            let mut stream = stream;
            let reply = registration::refusal(&error("Director registration already in progress"));
            if let Err(cause) = registration::send(
                &mut stream,
                &reply,
                Deadline::until(now + Duration::from_millis(2)),
            ) {
                eprintln!("Director registration busy reply failed: {cause}");
            }
        } else {
            match Worker::start(
                stream,
                child.clone(),
                self.database_url.clone(),
                self.stopping.clone(),
                self.attachment.as_ref().map(Attachment::refusal),
            ) {
                Ok(worker) => self.worker = Some(worker),
                Err(cause) => eprintln!("Director registration worker unavailable: {cause}"),
            }
        }
        Ok(())
    }

    pub(super) fn stop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.endpoint = None;
        if let Some(worker) = &self.worker {
            let _ = worker.socket.shutdown(Shutdown::Both);
            self.join_worker();
        }
    }

    pub(super) fn cleanup(&mut self) {
        if let Some(attachment) = self.attachment.take()
            && let Err(cause) = attachment.session.remove(&attachment.conn)
        {
            eprintln!("Director session cleanup failed: {cause}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{verify_database, verify_descendant};
    use crate::broker::runtime::database_identity;
    use crate::config::Settings;
    use crate::db::test_support::initialized_file_conn;
    use crate::multiplexer::caller;
    use crate::runtime::{ProcessIdentity, test_support::FixtureProcessTable};
    use crate::time::Deadline;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::time::Instant;

    #[test]
    fn snapshot_capture_refuses_a_degraded_parser_and_keeps_forwarding_output() {
        use super::{Relay, SnapshotRequest};
        use crate::runtime::TerminalSize;
        use crate::runtime::test_support::virtual_clock;
        use crate::runtime::transport::ScreenObserver;
        use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty};
        use crate::time::Clock;
        use std::sync::mpsc;
        use std::time::Duration;

        let clock = virtual_clock();
        let mut relay = Relay::new(
            TerminalSize {
                rows: 40,
                cols: 120,
            },
            clock.clone(),
            (FakeInput::default(), FakeDisplay::default()),
            FakePty::new(b"native output", 32),
        )
        .unwrap();
        let (reply, _response) = mpsc::channel();
        let request = SnapshotRequest {
            deadline: Deadline::until(clock.now() + Duration::from_secs(1)),
            reply,
        };

        let healthy = request.capture(&mut relay).unwrap();
        assert!(healthy.view().contents().contains("native output"));
        relay.observer.parser_failure().unwrap();
        relay.pty.output.chunks.push_back(b" continues".to_vec());

        let refusal = request.capture(&mut relay).unwrap_err();
        assert_eq!(refusal.message(), "Director terminal parser is degraded");
        assert_eq!(relay.terminal.1.bytes, b"native output continues");
        assert!(relay.pty.written.is_empty());
    }

    #[test]
    fn snapshot_capture_waits_for_fresh_child_output_after_manual_input_or_resize() {
        use super::{Relay, SnapshotRequest};
        use crate::runtime::TerminalSize;
        use crate::runtime::service::test_support::scenario::codex_composer_frame;
        use crate::runtime::test_support::virtual_clock;
        use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty};
        use crate::time::Clock;
        use std::sync::mpsc;
        use std::time::Duration;

        let initial_size = TerminalSize {
            rows: 40,
            cols: 120,
        };
        let resized = TerminalSize {
            cols: 128,
            ..initial_size
        };
        for (name, manual_key, size) in [
            ("forwarded manual key", Some(b"/"), initial_size),
            ("applied resize", None, resized),
        ] {
            let clock = virtual_clock();
            let initial = codex_composer_frame(initial_size, "");
            let mut relay = Relay::new(
                initial_size,
                clock.clone(),
                (FakeInput::default(), FakeDisplay::default()),
                FakePty::new(&initial, 128),
            )
            .unwrap();
            let (reply, _response) = mpsc::channel();
            let request = SnapshotRequest {
                deadline: Deadline::until(clock.now() + Duration::from_secs(1)),
                reply,
            };

            let original = request.capture(&mut relay).unwrap();
            assert!(original.view().contents().contains("Ask Codex"), "{name}");
            if let Some(key) = manual_key {
                relay.terminal.0.chunks.push_back(key.to_vec());
            } else {
                relay.transport.resize(&mut relay.pty, size).unwrap();
            }

            let stale = request.capture(&mut relay);
            if let Some(key) = manual_key {
                assert_eq!(relay.pty.written, key, "{name}");
            } else {
                assert_eq!(relay.pty.sizes, [size], "{name}");
            }
            assert!(
                stale.is_err(),
                "{name}: the previous composer still qualified before the child repainted"
            );

            let fresh = codex_composer_frame(size, "fresh editor text");
            relay.pty.output.chunks.push_back(fresh);
            let current = request.capture(&mut relay).unwrap();
            assert_eq!(current.cols, size.cols, "{name}");
            assert!(
                current.view().contents().contains("fresh editor text"),
                "{name}"
            );
        }
    }

    #[test]
    fn database_verification_accepts_the_open_file_and_its_canonical_alias() {
        let dir = tempfile::tempdir().unwrap();
        let conn = initialized_file_conn(&dir);
        let path = Path::new(conn.path().unwrap());
        let alias = dir.path().join("alias.db");
        std::os::unix::fs::symlink(path, &alias).unwrap();
        let identity = database_identity(&conn).unwrap();

        for (name, selection) in [("original", path), ("alias", alias.as_path())] {
            let result = verify_database(&conn, &Settings::for_database(selection), &identity);
            assert!(result.is_ok(), "{name}: {result:?}");
        }
    }

    #[test]
    fn database_verification_refuses_different_selections_and_reports_both_paths() {
        let relay_dir = tempfile::tempdir().unwrap();
        let caller_dir = tempfile::tempdir().unwrap();
        let relay = initialized_file_conn(&relay_dir);
        let caller = initialized_file_conn(&caller_dir);
        let path = Path::new(relay.path().unwrap());
        let relay_path = path.canonicalize().unwrap();
        let copy_path = relay_dir.path().join("copy.db");
        relay.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
        std::fs::copy(path, &copy_path).unwrap();
        let copy = rusqlite::Connection::open(&copy_path).unwrap();
        let settings = Settings::for_database(path);

        let original = database_identity(&relay).unwrap();
        let copied = database_identity(&copy).unwrap();
        assert_eq!(original["instance_id"], copied["instance_id"]);
        assert_ne!(original["inode"], copied["inode"]);
        let cases = [
            ("different database", database_identity(&caller).unwrap()),
            ("copy with the same instance ID", copied),
        ];
        for (name, selected) in cases {
            let error = verify_database(&relay, &settings, &selected)
                .expect_err("the caller and relay must select the same database");
            let message = error.message();
            for expected in [
                relay_path.to_str().unwrap(),
                selected["canonical_path"].as_str().unwrap(),
            ] {
                assert!(message.contains(expected), "{name}: {message}");
            }
        }
    }

    #[test]
    fn database_verification_refuses_an_open_connection_after_its_path_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let conn = initialized_file_conn(&dir);
        conn.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
        let path = PathBuf::from(conn.path().unwrap());
        let settings = Settings::for_database(&path);
        let original = database_identity(&conn).unwrap();
        let copy = dir.path().join("replacement.db");
        std::fs::copy(&path, &copy).unwrap();
        std::fs::rename(&copy, &path).unwrap();

        let reopened = rusqlite::Connection::open(&path).unwrap();
        let current = database_identity(&reopened).unwrap();
        assert_eq!(original["canonical_path"], current["canonical_path"]);
        assert_eq!(original["instance_id"], current["instance_id"]);
        assert_ne!(original["inode"], current["inode"]);

        for (name, identity) in [
            ("caller opened before replacement", &original),
            ("caller opened after replacement", &current),
        ] {
            let error = verify_database(&conn, &settings, identity)
                .expect_err("the relay connection must still refer to the selected file");
            let message = error.message();
            assert!(
                message.contains(identity["canonical_path"].as_str().unwrap()),
                "{name}: {message}"
            );
        }
    }

    struct SleepingChild(Child);

    impl SleepingChild {
        fn spawn() -> Self {
            Self(Command::new("sleep").arg("30").spawn().unwrap())
        }

        fn identity(&self) -> ProcessIdentity {
            ProcessIdentity::read(i64::from(self.0.id()))
                .unwrap()
                .expect("the spawned child has a live generation")
        }
    }

    impl Drop for SleepingChild {
        fn drop(&mut self) {
            self.0.kill().unwrap();
            self.0.wait().unwrap();
        }
    }

    #[test]
    fn descendant_verification_requires_the_current_relay_and_live_direct_child() {
        let sleeper = SleepingChild::spawn();
        let native = sleeper.identity();
        let relay = ProcessIdentity::current().unwrap();
        let caller_pid = 2_000_000_001;
        let worker_pid = 2_000_000_002;
        let outside_pid = 2_000_000_003;
        let wrong_child_pid = 2_000_000_004;
        let launch = &["cafleet", "launch", "--", "codex", "--no-daemon"];
        let worker = &["codex", "app-server"];
        let table = |worker_parent| {
            FixtureProcessTable::new(caller_pid)
                .process(caller_pid, worker_pid, &["cafleet", "fleet", "create"])
                .process(worker_pid, worker_parent, worker)
        };
        let local = |relay_parent: i64, relay_argv: &[&str]| {
            table(native.pid)
                .process(native.pid, relay.pid, &["codex", "--no-daemon"])
                .process(relay.pid, relay_parent, relay_argv)
        };
        let mut stale = native.clone();
        stale.start_identity.push_str("-previous");
        let cases = [
            (
                "session-local Codex app-server",
                local(1, launch),
                &native,
                Deadline::new(),
                true,
            ),
            (
                "no launch ancestor",
                local(1, &["sh"]),
                &native,
                Deadline::new(),
                false,
            ),
            (
                "caller belongs to another child under the same relay",
                table(wrong_child_pid)
                    .process(wrong_child_pid, relay.pid, &["codex"])
                    .process(relay.pid, 1, launch),
                &native,
                Deadline::new(),
                false,
            ),
            (
                "unowned shared server outside the direct child's subtree",
                local(outside_pid, launch).process(outside_pid, 1, worker),
                &native,
                Deadline::new(),
                false,
            ),
            (
                "ancestry stops above the relay",
                local(outside_pid, launch),
                &native,
                Deadline::new(),
                false,
            ),
            (
                "recorded child generation has changed",
                local(1, launch),
                &stale,
                Deadline::new(),
                false,
            ),
            (
                "registration budget has expired",
                local(1, launch),
                &native,
                Deadline::until(Instant::now()),
                false,
            ),
        ];
        for (name, table, child, deadline, accepted) in cases {
            let result = verify_descendant(&caller::walk(&table), &table, child, deadline);
            assert_eq!(result.is_ok(), accepted, "{name}: {result:?}");
        }
    }

    #[test]
    fn expired_worker_reply_retains_the_naming_attempt_diagnostic() {
        let (mut worker, _caller) = std::os::unix::net::UnixStream::pair().unwrap();
        let diagnostic = "fleet create naming attempt: fleet_id=7 backend=tmux window_id=\"@4\"; the terminal name may have changed. Inspect 'cafleet fleet list'.";
        let result = Err(crate::error::CafleetError::DeadlineExceeded.with_diagnostic(diagnostic));
        let error = super::reply(&mut worker, result, Deadline::until(Instant::now()))
            .expect_err("an expired worker reply must report the undelivered refusal");
        let message = error.message();
        assert!(message.contains(diagnostic), "{message}");
    }
}
