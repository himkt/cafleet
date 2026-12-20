use super::director_session::{Binding, Sample, Session, launch_ancestry};
use super::marker::Marker;
use super::preview::{Continuation, Delivery, MessagePty, Preview, PreviewSchedule};
use super::service::SignalGuards;
use super::*;
use crate::coding_agent::detector::ComposerSource;
use crate::coding_agent::terminal::DirectorPty;
use crate::coding_agent::{CodingAgent, ComposerOperation, Detector};
use crate::config::Settings;
use crate::db::invocation_connection;
use crate::multiplexer::{MuxBackend, caller, caller_env};
use crate::time::{Clock, Deadline, SystemClock};
use cafleet_terminal::attached::{self, AttachedTerminal};
use rusqlite::Connection;
use std::os::unix::fs::MetadataExt;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

fn director_pty(agent: CodingAgent, version: &str) -> Result<&'static DirectorPty> {
    agent
        .director_pty(version)
        .ok_or_else(|| {
            error(format!(
                "Director delivery unavailable for {} {version}; select a frontend and version covered by the installed CAFleet release",
                agent.name()
            ))
        })
}

fn verify_registration_editor(
    agent: CodingAgent,
    version: &str,
    pty: &DirectorPty,
    screen: crate::runtime::ScreenSnapshot,
    observer_failed: bool,
    screen_current: bool,
) -> Result<()> {
    let detector = Detector::new(agent, Some(version));
    let preview = Preview::inspect(&detector, ComposerSource::Director(pty), screen, false)?;
    ensure(
        !observer_failed && screen_current && preview.chat_editor(),
        "fleet create requires an interactive chat editor",
    )
}

const SAMPLE: Duration = Duration::from_secs(1);

pub(crate) fn run(
    database_url: Option<String>,
    mut argv: Vec<String>,
    table: &dyn ProcessTable,
) -> Result<i32> {
    let Some(command) = argv.first().filter(|command| !command.is_empty()) else {
        return Err(CafleetError::Usage(
            "cafleet launch requires a command after --".into(),
        ));
    };
    ensure(
        attached::is_terminal(&std::io::stdin()) && attached::is_terminal(&std::io::stdout()),
        "cafleet launch requires interactive stdin and stdout",
    )?;
    MuxBackend::detect(&caller_env()?)?;
    let cwd = std::env::current_dir().map_err(io_error)?;
    let executable = system::resolve_launch_executable(command, &cwd)?;
    let executable_arg = executable
        .to_str()
        .ok_or_else(|| error("native executable path is not UTF-8"))?;
    argv[0] = executable_arg.into();

    let terminal = AttachedTerminal::new(&std::io::stdin()).map_err(io_error)?;
    let clock = Arc::new(SystemClock);
    let initial_size = terminal.size().map_err(io_error)?.into();
    let mut relay = Relay::prepare(initial_size, clock, terminal)?;
    let mut signals = SignalGuards::new(relay.terminate.clone(), relay.resize.clone())?;
    let requested = Arc::new(AtomicBool::new(false));
    signals.register(nix::libc::SIGURG, requested.clone())?;
    relay.terminal.enter_raw().map_err(io_error)?;
    let result = (|| {
        relay.resize.store(false, Ordering::Release);
        let size = relay.terminal.size().map_err(io_error)?.into();
        if size != initial_size {
            relay.transport.resize(&mut relay.pty, size)?;
        }
        let spec = SpawnSpec {
            argv,
            cwd,
            environment: Vec::new(),
            size,
        };
        let child = relay.pty.spawn_launch(&spec)?;
        relay.serve_pty(child, requested, database_url, table)
    })();
    CafleetError::merge_cleanup(result, relay.shutdown())
}

impl Relay {
    fn serve_pty(
        &mut self,
        child: ProcessIdentity,
        requested: Arc<AtomicBool>,
        database_url: Option<String>,
        table: &dyn ProcessTable,
    ) -> Result<i32> {
        let mut delivery = None;
        let result = self.serve(|io, now| {
            if requested.swap(false, Ordering::AcqRel) {
                let request = super::director_session::receive_request(|agent, database| {
                    io.attach(
                        &child,
                        table,
                        database_url.clone(),
                        agent,
                        database,
                        &mut delivery,
                    )
                });
                if let Err(cause) = request {
                    eprintln!("PTY request failed: {cause}");
                }
            }
            if !io.observer.failed
                && let Some((director, conn)) = &mut delivery
            {
                director.advance(io, conn, now)?;
            }
            Ok(())
        });
        if let Some((director, conn)) = delivery
            && let Err(cause) = director.session.remove(&conn)
        {
            eprintln!("Director session cleanup failed: {cause}");
        }
        result
    }

    fn attach(
        &mut self,
        child: &ProcessIdentity,
        table: &dyn ProcessTable,
        database_url: Option<String>,
        agent: CodingAgent,
        database: serde_json::Value,
        delivery: &mut Option<(Director, Connection)>,
    ) -> Result<()> {
        let executable = system::resolve_launch_executable(
            agent.name(),
            &std::env::current_dir().map_err(io_error)?,
        )?;
        let expected = executable.metadata().map_err(io_error)?;
        ensure(
            process::executable_identity(child.pid)? == (expected.dev(), expected.ino()),
            "PTY child does not match the requested coding agent",
        )?;
        let version =
            agent.probe_native_version(&executable, self.clock.now() + Duration::from_secs(3))?;
        self.attach_after_probe(
            child,
            table,
            database_url,
            (agent, &version),
            database,
            delivery,
        )
    }
}

impl<T: RelayTerminal, P: PtyIo> Relay<T, P> {
    fn attach_after_probe(
        &mut self,
        child: &ProcessIdentity,
        table: &dyn ProcessTable,
        database_url: Option<String>,
        (agent, version): (CodingAgent, &str),
        database: serde_json::Value,
        delivery: &mut Option<(Director, Connection)>,
    ) -> Result<()> {
        let pty_capability = director_pty(agent, version)?;
        self.drain(self.clock.now() + Duration::from_millis(200))?;
        verify_registration_editor(
            agent,
            version,
            pty_capability,
            self.transport.snapshot(),
            self.observer.failed,
            self.transport.preview_screen_current(),
        )?;
        if let Some((_, conn)) = delivery.as_ref() {
            return ensure_same_database(conn, &database);
        }
        let settings = Settings::new(database_url)?;
        let mut conn = invocation_connection(&settings.database_url, Deadline::new())?;
        ensure_same_database(&conn, &database)?;
        let ancestry = launch_ancestry(table)?;
        let env = caller_env()?;
        let (target, pane) =
            caller::verified_launch_pane(&env, Rc::new(system::SystemRunner), table, &ancestry)?;
        let context = target
            .mux
            .pane_context(&pane)?
            .ok_or_else(|| error("Director pane disappeared during registration"))?;
        conn.busy_timeout(Duration::ZERO)?;
        let tx = conn.transaction()?;
        let session = Session::insert(&tx, agent, target.backend.name(), target.server, context)?;
        session.publish_child(&tx, child)?;
        tx.commit()?;
        let director = Director::new(
            session,
            settings,
            agent,
            version,
            pty_capability,
            self.clock.now(),
        );
        let plan = agent
            .composer_plan(ComposerOperation::Prompt)
            .expect("validated Director prompt plan");
        self.transport.set_preview_submit(plan.submit());
        *delivery = Some((director, conn));
        Ok(())
    }
}

trait RelayTerminal {
    fn endpoints(&mut self) -> Result<(impl ByteInput + '_, impl Display + '_)>;
}

impl RelayTerminal for AttachedTerminal {
    fn endpoints(&mut self) -> Result<(impl ByteInput + '_, impl Display + '_)> {
        AttachedTerminal::endpoints(self).map_err(io_error)
    }
}

struct Relay<T = AttachedTerminal, P = PtySession> {
    terminal: T,
    pty: P,
    transport: Transport,
    clock: Arc<dyn Clock>,
    terminate: Arc<AtomicBool>,
    resize: Arc<AtomicBool>,
    observer: RelayObserver,
}

#[derive(Default)]
struct RelayObserver {
    failed: bool,
}

impl ScreenObserver for RelayObserver {
    fn observe(&mut self, _: &ScreenSnapshot) -> Result<()> {
        Ok(())
    }
    fn observe_step(&mut self, _: impl FnOnce() -> ScreenSnapshot) -> Result<()> {
        Ok(())
    }
    fn parser_failure(&mut self) -> Result<()> {
        self.failed = true;
        Ok(())
    }
    fn input_health(&self) -> ObservationHealth {
        ObservationHealth {
            visibility: Visibility::Unknown,
            eligibility: InputEligibility::Hold(GateReason::Unknown),
            degraded: self.failed,
            diagnostic: self.failed.then(|| "parser_failure".to_owned()),
            gap_count: 0,
            pending_count: 0,
            writer_diagnostic: None,
            gap_open_since: None,
            geometry: None,
        }
    }
}

impl Relay {
    fn prepare(
        size: TerminalSize,
        clock: Arc<dyn Clock>,
        terminal: AttachedTerminal,
    ) -> Result<Self> {
        let pty = PtySession::prepare(size, clock.clone())?;
        let mut relay = Self::new(size, clock, terminal, pty)?;
        relay
            .terminal
            .configure_nonblocking(&std::io::stdout())
            .map_err(io_error)?;
        Ok(relay)
    }
    fn serve(&mut self, mut advance: impl FnMut(&mut Self, Instant) -> Result<()>) -> Result<i32> {
        let mut exit = None;
        let mut until = None;
        loop {
            if self.resize.swap(false, Ordering::AcqRel) && exit.is_none() {
                let size = self.terminal.size().map_err(io_error)?.into();
                self.transport.resize(&mut self.pty, size)?;
            }
            let progress = self.tick()?;
            let now = self.clock.now();
            if exit.is_none() {
                exit = self.pty.try_wait()?;
            }
            if exit.is_some() {
                if progress.child_eof
                    || now >= *until.get_or_insert(now + Duration::from_millis(250))
                {
                    break;
                }
            } else if self.stopping() || progress.outer_eof {
                break;
            } else if !progress.child_eof
                && let Err(cause) = advance(self, now)
            {
                if let Some(status) = self.pty.try_wait()? {
                    exit = Some(status);
                    continue;
                }
                return Err(cause);
            }
            if progress.forwarded_bytes == 0 && progress.human_bytes == 0 {
                self.clock.sleep(Duration::from_millis(2));
            }
        }
        Ok(match exit {
            Some(ChildExit::Code(code)) => code,
            Some(ChildExit::Signal(signal)) => 128 + signal,
            None => 1,
        })
    }

    fn shutdown(&mut self) -> Result<()> {
        let deadlines = ShutdownDeadlines::starting_now(self.clock.as_ref());
        let cleanup = self.pty.shutdown(deadlines);
        let result = (|| {
            let (_, mut output) = self.terminal.endpoints().map_err(io_error)?;
            while self.transport.pending_display_bytes() > 0
                && self.clock.now() < deadlines.storage_deadline()
            {
                self.transport.flush_display(&mut output)?;
                if self.transport.pending_display_bytes() > 0 {
                    nap_until(self.clock.as_ref(), deadlines.storage_deadline());
                }
            }
            ensure(
                cleanup.diagnostics.is_empty(),
                &cleanup.diagnostics.join(", "),
            )
        })();
        CafleetError::merge_cleanup(result, self.terminal.restore().map_err(io_error))
    }
}

impl<T: RelayTerminal, P: PtyIo> Relay<T, P> {
    fn new(size: TerminalSize, clock: Arc<dyn Clock>, terminal: T, pty: P) -> Result<Self> {
        let transport = Transport::new(
            size,
            TransportLimits {
                input_bytes: 65536,
                display_bytes: 262144,
                bytes_per_tick: 16384,
            },
            clock.clone(),
        )?;
        Ok(Self {
            pty,
            transport,
            clock,
            terminal,
            terminate: Arc::default(),
            resize: Arc::default(),
            observer: RelayObserver::default(),
        })
    }
    fn stopping(&self) -> bool {
        self.terminate.load(Ordering::Acquire)
    }
    fn tick(&mut self) -> Result<TransportProgress> {
        let (mut input, mut output) = self.terminal.endpoints()?;
        self.transport
            .tick(&mut input, &mut self.pty, &mut output, &mut self.observer)
    }
    fn drain(&mut self, deadline: Instant) -> Result<()> {
        let (mut input, mut output) = self.terminal.endpoints()?;
        self.transport.quiesce_for_input(
            &mut input,
            &mut self.pty,
            &mut output,
            &mut self.observer,
            deadline,
        )?;
        Ok(())
    }
}

struct Director {
    session: Session,
    settings: Settings,
    agent: CodingAgent,
    pty_capability: &'static DirectorPty,
    detector: Detector,
    binding: Option<Binding>,
    binding_available: bool,
    marker: Marker,
    preview_schedule: PreviewSchedule,
    next_sample: Instant,
    reason: &'static str,
    last_error: Option<i64>,
}

impl Director {
    fn new(
        session: Session,
        settings: Settings,
        agent: CodingAgent,
        version: &str,
        pty_capability: &'static DirectorPty,
        now: Instant,
    ) -> Self {
        Self {
            session,
            settings,
            agent,
            pty_capability,
            detector: Detector::new(agent, Some(version)),
            binding: None,
            binding_available: false,
            marker: Marker::new(),
            preview_schedule: PreviewSchedule::default(),
            next_sample: now,
            reason: "unbound",
            last_error: None,
        }
    }

    fn advance(&mut self, io: &mut Relay, conn: &mut Connection, now: Instant) -> Result<()> {
        if let Err(cause) = self.turn(io, conn, now) {
            if !cause.transient_storage() {
                return Err(cause);
            }
            self.reason = "storage_unavailable";
            self.marker.reset_quiet();
        }
        Ok(())
    }

    fn turn(
        &mut self,
        io: &mut Relay<impl RelayTerminal, impl PtyIo>,
        conn: &mut Connection,
        now: Instant,
    ) -> Result<()> {
        self.marker.track(&io.transport);
        if io.terminate.load(Ordering::Acquire) {
            self.marker.reset_quiet();
        }
        let staged = self.marker.occupied_part();
        let due = self.preview_schedule.due(now, staged.is_some());
        if due.inbox {
            self.binding_available = false;
            let tx = conn.transaction()?;
            let binding = self.session.binding(&tx)?;
            tx.commit()?;
            self.binding_available = true;
            if binding != self.binding {
                self.binding = binding;
                self.marker.lose_owner();
                self.last_error = None;
            }
        }
        let Some(binding) = self.binding.clone().filter(|_| self.binding_available) else {
            return Ok(());
        };
        if due.draft || (due.inbox && staged.is_none()) {
            let result = self.drive(io, conn, &binding, now, due.inbox || due.draft);
            if self.marker.occupied_part() != staged {
                self.preview_schedule.released();
            }
            result?;
        }
        if now >= self.next_sample {
            self.next_sample = now + SAMPLE;
            let screen = io.transport.snapshot();
            let state = match self.reason {
                "ready" => "ready",
                "storage_unavailable" => "unavailable",
                _ => "held",
            };
            if self
                .session
                .publish_sample(
                    conn,
                    &binding,
                    Sample {
                        size: TerminalSize {
                            rows: screen.rows,
                            cols: screen.cols,
                        },
                        minimum: self
                            .agent
                            .composer_minimum()
                            .map(|(rows, cols)| TerminalSize { rows, cols }),
                        state,
                        reason: self.reason,
                        message_id: self.marker.message_id(),
                        uncertain_message_id: self.last_error,
                    },
                )
                .is_ok()
            {
                self.last_error = None;
            }
        }
        Ok(())
    }

    fn drive(
        &mut self,
        io: &mut Relay<impl RelayTerminal, impl PtyIo>,
        conn: &mut Connection,
        binding: &Binding,
        now: Instant,
        allow_stage: bool,
    ) -> Result<()> {
        let deadline = now + Duration::from_millis(200);
        io.drain(deadline)?;
        let preview = Preview::inspect(
            &self.detector,
            ComposerSource::Director(self.pty_capability),
            io.transport.snapshot(),
            self.marker.busy(),
        )?;
        let plan = self
            .agent
            .composer_plan(ComposerOperation::Prompt)
            .expect("validated Director prompt plan");
        let session = &self.session;
        let terminate = &io.terminate;
        let resize = &io.resize;
        let mut binding_lost = false;
        let (mut input, mut output) = io.terminal.endpoints()?;
        let observer = &mut io.observer;
        let source = ComposerSource::Director(self.pty_capability);
        let report = Delivery {
            recipient: binding.director_id,
            pane: Some((&self.settings.database_url, &binding.placement)),
            marker: &mut self.marker,
            plan: &plan,
            framing: self.pty_capability.literal_framing(),
            allow_enter: true,
            allow_stage,
            deadline,
            resize_pending: &|| resize.load(Ordering::Acquire),
        }
        .drive(
            conn,
            MessagePty {
                transport: &mut io.transport,
                outer: &mut input,
                pty: &mut io.pty,
                clock: io.clock.as_ref(),
            },
            &preview,
            |literal| self.pty_capability.plain_literal_allowed(literal),
            |tx| {
                binding_lost = session.binding(tx)?.as_ref() != Some(binding);
                Ok(!binding_lost)
            },
            || terminate.load(Ordering::Acquire),
            |io, deadline, previous_seq| {
                let drain = io.transport.quiesce_for_preview_continuation(
                    io.outer,
                    io.pty,
                    &mut output,
                    observer,
                    deadline,
                )?;
                Continuation::observe(drain, &self.detector, source, io.transport, previous_seq)
            },
        );
        if binding_lost {
            self.marker.lose_owner();
            self.binding_available = false;
        }
        let report = report?;
        self.reason = match report.reason {
            "ready" | "composer_busy" if self.marker.busy() => "waiting_for_clear",
            "planning" => "ready",
            reason => reason,
        };
        if let Some((id, diagnostic)) = report.diagnostic {
            eprintln!("Director message {id}: {diagnostic}");
            self.last_error = Some(id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn director_registration_requires_a_live_verified_editor_at_the_supported_version() {
        let agent = CodingAgent::Codex;
        let version = "0.177.3";
        let pty = agent
            .director_pty(version)
            .expect("supported Director version");
        let verified_editor = codex_composer_frame(SIZE, "");
        let unsupported_screen = b"\x1b[?1049h\x1b[2J\x1b[1;1HStarting Codex";
        for (name, bytes, observer_failed, current, allowed) in [
            (
                "current chat editor",
                verified_editor.as_slice(),
                false,
                true,
                true,
            ),
            (
                "unrecognized screen",
                unsupported_screen.as_slice(),
                false,
                true,
                false,
            ),
            (
                "stale chat editor",
                verified_editor.as_slice(),
                false,
                false,
                false,
            ),
            (
                "failed observer",
                verified_editor.as_slice(),
                true,
                true,
                false,
            ),
        ] {
            let mut terminal = crate::runtime::TerminalState::new(SIZE).unwrap();
            terminal.feed(bytes).unwrap();
            let result = verify_registration_editor(
                agent,
                version,
                pty,
                terminal.snapshot(),
                observer_failed,
                current,
            );
            if allowed {
                result.unwrap_or_else(|cause| panic!("{name}: {cause}"));
            } else {
                assert_eq!(
                    result.unwrap_err().message(),
                    "fleet create requires an interactive chat editor",
                    "{name}",
                );
            }
        }
    }

    use super::*;
    use crate::broker;
    use crate::broker::members::test_support::{placement, register_member};
    use crate::db::test_support::initialized_file_conn;
    use crate::runtime::director_session::test_support::Launch;
    use crate::runtime::service::test_support::scenario::{codex_composer_frame, screen_bytes};
    use crate::runtime::test_support::virtual_clock;
    use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty};

    #[test]
    fn director_inserts_a_self_send_at_the_native_caret() {
        use crate::broker::MessageStatus::{Queued, Sent};

        for (name, left, right, quiet_ms) in [
            ("start", "", "draft text", 0),
            ("middle", "draft", "text", 600_000),
            ("end", "draft text", "", 600_000),
        ] {
            with_delivery(|fixture, director| {
                fixture.from = fixture.to;
                let message = fixture.send("self-addressed");
                let next = fixture.send("wait for release");
                assert_eq!(message.status, Queued, "{name}");
                let draft = format!("{left}{right}");
                let mut frame = codex_composer_frame(SIZE, &draft);
                let position = format!("\x1b[{};{}H", SIZE.rows - 2, left.len() + 3);
                frame.extend_from_slice(position.as_bytes());
                fixture.io.pty.output.chunks.push_back(frame);
                fixture.step(director, None, 0).unwrap();

                let literal = fixture.literal(&message, "body: self-addressed");
                let before = if left.is_empty() { "" } else { " " };
                let after = if right.is_empty() { "" } else { " " };
                let inserted = format!("{before}{literal}{after}");
                let staged = format!("\x1b[200~{inserted}\x1b[201~");
                assert_eq!(fixture.io.pty.written, staged.as_bytes(), "{name}");
                let sent = fixture.read(&message);
                assert_eq!(sent.status, Sent, "{name}");
                assert_eq!(sent.status_timestamp, fixture.clock.wall_stamp(), "{name}");
                assert_eq!(fixture.read(&next), next, "{name}");
                let sample = fixture
                    .conn
                    .query_row(
                        "SELECT delivery_state,reason,message_id FROM director_sessions",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, i64>(2)?,
                            ))
                        },
                    )
                    .unwrap();
                assert_eq!(
                    sample,
                    (
                        "held".to_owned(),
                        "waiting_for_clear".to_owned(),
                        message.message_id
                    ),
                    "{name}"
                );
                let combined = format!("{left}{inserted}{right}");
                fixture.step(director, Some(&combined), 50).unwrap();
                if quiet_ms > 0 {
                    fixture.step(director, None, quiet_ms - 50).unwrap();
                    assert_eq!(fixture.io.pty.written, staged.as_bytes(), "{name}");
                    fixture.step(director, None, 50).unwrap();
                }
                assert_eq!(
                    fixture.io.pty.written,
                    [staged.as_bytes(), b"\r"].concat(),
                    "{name}"
                );
                assert_eq!(fixture.read(&message), sent, "{name}");
                assert_eq!(fixture.read(&next), next, "{name}");
            });
        }
    }

    #[test]
    fn director_publishes_a_ready_sample_while_a_large_message_is_still_planning() {
        with_delivery(|fixture, director| {
            let body = "word ".repeat(14_000);
            let message = fixture.send(&body);
            fixture.step(director, Some(""), 0).unwrap();

            assert!(fixture.io.pty.written.is_empty());
            assert_eq!(fixture.read(&message), message);
            let (state, reason, message_id, observed): (Option<String>, Option<String>, Option<i64>, bool) = fixture.conn.query_row(
                "SELECT delivery_state, reason, message_id, observed_at IS NOT NULL FROM director_sessions",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            ).unwrap();
            assert_eq!(
                (state.as_deref(), reason.as_deref(), message_id, observed),
                (Some("ready"), Some("ready"), None, true)
            );
        });
    }

    #[test]
    fn director_sample_keeps_the_occupied_message_id_with_a_higher_priority_reason() {
        for (reason, child_output, stopping) in [
            ("paste_disabled", b"\x1b[?2004l".as_slice(), false),
            ("draining", b"".as_slice(), true),
        ] {
            with_delivery(|fixture, director| {
                let message = fixture.send("notification awaiting Enter");
                let literal = fixture.literal(&message, "body: notification awaiting Enter");
                fixture.step(director, Some(""), 0).unwrap();
                assert_eq!(
                    fixture.read(&message).status,
                    broker::MessageStatus::Sent,
                    "{reason}"
                );
                let staged = fixture.io.pty.written.clone();
                assert_eq!(
                    staged,
                    format!("\x1b[200~{literal}\x1b[201~").as_bytes(),
                    "{reason}"
                );

                fixture.io.terminate.store(stopping, Ordering::Release);
                if !child_output.is_empty() {
                    fixture
                        .io
                        .pty
                        .output
                        .chunks
                        .push_back(child_output.to_vec());
                }
                fixture.step(director, Some(&literal), 1000).unwrap();

                let (state, reported, id): (String, String, i64) = fixture
                    .conn
                    .query_row(
                        "SELECT delivery_state,reason,message_id FROM director_sessions",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .unwrap();
                assert_eq!(
                    (state.as_str(), reported.as_str(), id),
                    ("held", reason, message.message_id),
                    "{reason}"
                );
                assert_eq!(fixture.io.pty.written, staged, "{reason}");
            });
        }
    }

    #[test]
    fn director_queue_hint_blocks_admission_and_allows_pending_enter() {
        with_delivery(|fixture, director| {
            let first = fixture.send("wait for chat");
            let next = fixture.send("stay queued");
            let literal = fixture.literal(&first, "body: wait for chat");
            let mut frame = codex_composer_frame(SIZE, &literal);
            let hint = format!(
                "\x1b[{};1H  \x1b[1mtab\x1b[0m to queue message\x1b[{};{}H",
                SIZE.rows,
                SIZE.rows - 2,
                literal.len() + 3
            );
            frame.extend_from_slice(hint.as_bytes());
            fixture.io.pty.output.chunks.push_back(frame.clone());
            fixture.step(director, None, 0).unwrap();
            fixture.step(director, None, 1500).unwrap();
            assert!(fixture.io.pty.written.is_empty());
            assert_eq!(fixture.read(&first), first);

            fixture.step(director, Some(""), 250).unwrap();
            let staged = format!("\x1b[200~{literal}\x1b[201~");
            assert_eq!(fixture.io.pty.written, staged.as_bytes());
            let sent = fixture.read(&first);
            fixture.io.pty.output.chunks.push_back(frame);
            fixture.step(director, None, 50).unwrap();
            let submitted = [staged.as_bytes(), b"\r"].concat();
            assert_eq!(fixture.io.pty.written, submitted);
            fixture.step(director, None, 1000).unwrap();
            assert_eq!(fixture.io.pty.written, submitted);
            assert_eq!(fixture.read(&first), sent);
            assert_eq!(fixture.read(&next), next);
        });
    }

    #[test]
    fn director_startup_selects_only_the_exact_native_version() {
        let agent = CodingAgent::Codex;
        for (version, supported) in [
            ("0.177.3", true),
            ("0.177.2", false),
            ("0.177.3-beta.1", false),
            ("invalid", false),
        ] {
            assert_eq!(director_pty(agent, version).is_ok(), supported, "{version}");
        }
    }

    #[test]
    #[ignore = "owned launch subprocess entry"]
    fn launch_test_child() {
        let args: Vec<String> = serde_json::from_str(
            &std::env::var("CAFLEET_TEST_LAUNCH_ARGV").expect("isolated launch arguments"),
        )
        .unwrap();
        let cli_entry = std::env::var("CAFLEET_TEST_LAUNCH_ENTRY").unwrap() == "cli";
        let (database_url, argv) = if cli_entry {
            crate::cli::test_support::parse_launch(&args)
        } else {
            let database_url = std::env::var("CAFLEET_TEST_LAUNCH_DATABASE").unwrap();
            (Some(database_url), args)
        };
        let pid = i64::from(std::process::id());
        let table = crate::runtime::test_support::FixtureProcessTable::new(pid).process(
            pid,
            1,
            &["cafleet", "launch", "--", "fixture"],
        );
        use crate::runtime::service::test_support::terminal_state;

        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let before = (!cli_entry).then(|| {
            let input = terminal_state(&stdin);
            assert_eq!(
                terminal_state(&stdout),
                input,
                "the launch fixture shares terminal settings"
            );
            input
        });
        let result = run(database_url, argv, &table);
        if let Some(before) = before {
            assert_eq!(
                terminal_state(&stdin),
                before,
                "Director restores attached stdin"
            );
            assert_eq!(
                terminal_state(&stdout),
                before,
                "Director restores attached stdout"
            );
            println!("outer terminal restored");
        }
        match result {
            Ok(code) => std::process::exit(code),
            Err(cause) => {
                eprintln!("{cause}");
                std::process::exit(cause.exit_code());
            }
        }
    }

    struct LaunchHarness {
        dir: tempfile::TempDir,
        path: String,
        tmux: &'static str,
        herdr_env: &'static str,
    }

    impl LaunchHarness {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = format!("{}:/usr/bin:/bin", dir.path().display());
            Self {
                dir,
                path,
                tmux: "/tmp/cafleet-launch-test.sock,1,0",
                herdr_env: "",
            }
        }

        fn stub(&self, name: &str, body: &str) -> std::path::PathBuf {
            crate::coding_agent::test_support::executable_stub(self.dir.path(), name, body)
        }

        fn stub_tmux(&self, pane_pid: &str) {
            self.stub(
                "tmux",
                &format!(
                    "printf 'mux\\n' >> attempts\ncase \"$7\" in\n  '#{{pane_id}}|#{{pane_pid}}') printf '%%1|%s\\n' \"{pane_pid}\" ;;\n  '#{{session_name}}|#{{window_id}}|#{{pane_id}}') printf 'main|@1|%%1\\n' ;;\n  *) exit 64 ;;\nesac"
                ),
            );
        }

        fn cli(&self, args: &[&str]) -> RunningLaunch {
            self.spawn("cli", "", args)
        }

        fn runtime(&self, database_url: &str, args: &[&str]) -> RunningLaunch {
            self.spawn("runtime", database_url, args)
        }

        fn spawn(&self, entry: &str, database_url: &str, args: &[&str]) -> RunningLaunch {
            let mut outer = PtySession::prepare(SIZE, Arc::new(SystemClock)).unwrap();
            let runner = outer
                .spawn(&SpawnSpec {
                    argv: vec![
                        std::env::current_exe().unwrap().to_str().unwrap().into(),
                        "--ignored".into(),
                        "--nocapture".into(),
                        "--exact".into(),
                        test_path!(launch_test_child).into(),
                    ],
                    size: SIZE,
                    environment: vec![
                        (
                            "CAFLEET_TEST_LAUNCH_ARGV".into(),
                            serde_json::to_string(args).unwrap(),
                        ),
                        ("CAFLEET_TEST_LAUNCH_DATABASE".into(), database_url.into()),
                        ("CAFLEET_TEST_LAUNCH_ENTRY".into(), entry.into()),
                        ("CAFLEET_TEST_LAUNCH_VALUE".into(), "inherited value".into()),
                        ("HOME".into(), self.dir.path().to_str().unwrap().into()),
                        ("PATH".into(), self.path.clone()),
                        ("TMUX".into(), self.tmux.into()),
                        ("TMUX_PANE".into(), "%1".into()),
                        ("HERDR_ENV".into(), self.herdr_env.into()),
                    ],
                    cwd: self.dir.path().into(),
                })
                .unwrap();
            RunningLaunch {
                runner,
                outer,
                output: Vec::new(),
            }
        }

        fn read(&self, name: &str) -> Vec<u8> {
            std::fs::read(self.dir.path().join(name)).unwrap()
        }
    }

    struct RunningLaunch {
        runner: ProcessIdentity,
        outer: PtySession,
        output: Vec<u8>,
    }

    impl RunningLaunch {
        fn read(&mut self) -> usize {
            let mut bytes = [0; 4096];
            match self.outer.try_read(&mut bytes) {
                Ok(count) => {
                    self.output.extend_from_slice(&bytes[..count]);
                    count
                }
                Err(cause) if cause.kind() == std::io::ErrorKind::WouldBlock => 0,
                Err(cause) => panic!("reading the launch PTY: {cause}"),
            }
        }

        fn wait_for(&mut self, expected: &str) {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                self.read();
                let observed = String::from_utf8_lossy(&self.output);
                if observed.contains(expected) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "waiting for {expected:?}: {observed}"
                );
                assert!(
                    self.outer.try_wait().unwrap().is_none(),
                    "waiting for {expected:?}: {observed}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn finish(mut self, expected: i32) -> String {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let status = self.outer.try_wait().unwrap();
                if self.read() == 0
                    && let Some(status) = status
                {
                    let output = String::from_utf8(self.output).unwrap();
                    assert_eq!(status, ChildExit::Code(expected), "{output}");
                    return output;
                }
                assert!(
                    Instant::now() < deadline,
                    "launch timed out: {}",
                    String::from_utf8_lossy(&self.output)
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn launch_requires_one_multiplexer_before_spawning_the_command() {
        let cases = [
            ("outside", "", "", Some("no supported multiplexer detected")),
            (
                "ambiguous",
                "/tmp/mux,1,0",
                "1",
                Some("ambiguous multiplexer environment"),
            ),
            ("tmux", "/tmp/mux,1,0", "", None),
            ("herdr", "", "1", None),
        ];
        for (name, tmux, herdr_env, refusal) in cases {
            let mut harness = LaunchHarness::new();
            harness.tmux = tmux;
            harness.herdr_env = herdr_env;
            harness.stub("command", "touch spawned");
            let launch = harness.cli(&["launch", "--", "command"]);
            if let Some(message) = refusal {
                let output = launch.finish(1);
                assert!(output.contains(message), "{name}: {output}");
            } else {
                launch.finish(0);
            }
            assert_eq!(
                harness.dir.path().join("spawned").exists(),
                refusal.is_none(),
                "{name}"
            );
        }
    }

    #[test]
    fn launch_preserves_exact_argv_working_directory_and_environment() {
        let harness = LaunchHarness::new();
        harness.stub_tmux("2147483647");
        let body = "printf '%s\\000' \"$@\" > argv\npwd -P > cwd\nprintf '%s' \"$CAFLEET_TEST_LAUNCH_VALUE\" > environment\nstty -icanon -echo min 0 time 1\ndd bs=1 count=1 of=unexpected-input 2>/dev/null";
        let path = harness.stub("wrapper space", body);
        harness.stub("codex", body);
        harness.stub("claude", body);
        let literal = [
            "",
            "a b",
            "--",
            "--database-url",
            "$x; * | & \"quoted\"",
            "日本語",
        ];
        for (name, command, prefix) in [
            ("relative executable path", "./wrapper space", &[][..]),
            ("absolute executable path", path.to_str().unwrap(), &[][..]),
            ("Codex session picker", "codex", &["resume"][..]),
            ("Claude resume", "claude", &["--resume"][..]),
            ("Claude print", "claude", &["-p"][..]),
        ] {
            let mut cli = vec![
                "launch",
                "--database-url",
                "not-a-database-url",
                "--",
                command,
            ];
            cli.extend(prefix);
            cli.extend(literal);
            cli.push(name);
            harness.cli(&cli).finish(0);
            let exact = prefix
                .iter()
                .chain(&literal)
                .chain([&name])
                .flat_map(|arg| arg.bytes().chain([0]))
                .collect::<Vec<_>>();
            assert_eq!(harness.read("argv"), exact, "{name}");
            assert_eq!(
                String::from_utf8(harness.read("cwd")).unwrap().trim_end(),
                harness.dir.path().canonicalize().unwrap().to_str().unwrap(),
                "{name}"
            );
            assert_eq!(harness.read("environment"), b"inherited value", "{name}");
            assert!(harness.read("unexpected-input").is_empty(), "{name}");
            assert!(!harness.dir.path().join("attempts").exists(), "{name}");
        }
    }

    #[test]
    fn launch_resolves_relative_and_empty_path_entries_against_its_working_directory() {
        let mut harness = LaunchHarness::new();
        std::fs::create_dir(harness.dir.path().join("relative bin")).unwrap();
        harness.stub("relative bin/from-relative", "printf 'relative command\n'");
        harness.stub("from-current", "printf 'current directory command\n'");
        harness.path = "relative bin::/usr/bin:/bin".into();
        for (command, expected) in [
            ("from-relative", "relative command"),
            ("from-current", "current directory command"),
        ] {
            let output = harness.cli(&["launch", "--", command]).finish(0);
            assert!(output.contains(expected), "{command}: {output}");
        }
    }

    #[test]
    fn launch_forwards_input_resize_and_both_output_streams_then_restores_the_terminal() {
        let harness = LaunchHarness::new();
        harness.stub(
            "relay",
            "printf 'ready-for-human\\n'\nIFS= read -r input\nprintf 'input=<%s>\\n' \"$input\"\nwhile [ \"$(stty size)\" != '32 101' ]; do sleep 0.02; done\nprintf 'size=32 101\\n'\nprintf 'native stderr\\n' >&2\nexit 37",
        );
        let mut launch = harness.runtime("not-a-database-url", &["relay"]);
        launch.wait_for("ready-for-human");
        launch
            .outer
            .resize(TerminalSize {
                rows: 32,
                cols: 101,
            })
            .unwrap();
        let input = b"human input\n";
        assert_eq!(launch.outer.try_write(input).unwrap(), input.len());
        let output = launch.finish(37);
        for expected in [
            "input=<human input>",
            "size=32 101",
            "native stderr",
            "outer terminal restored",
        ] {
            assert!(output.contains(expected), "{output}");
        }
    }

    #[test]
    fn launch_returns_the_conventional_signal_status_and_restores_the_terminal() {
        let harness = LaunchHarness::new();
        harness.stub("signals", "kill -TERM $$");
        let output = harness
            .runtime("not-a-database-url", &["signals"])
            .finish(143);
        assert!(output.contains("outer terminal restored"), "{output}");
    }

    #[test]
    fn launch_distinguishes_empty_syntax_and_an_unresolvable_executable() {
        let harness = LaunchHarness::new();
        for (argv, code, expected) in [
            (&["launch", "--", ""][..], 2, "command"),
            (
                &["launch", "--", "./absent launch command"][..],
                1,
                "absent launch command",
            ),
        ] {
            let output = harness.cli(argv).finish(code);
            assert!(output.contains(expected), "{argv:?}: {output}");
        }
    }

    #[test]
    fn launch_requires_interactive_stdin_and_stdout_before_running_a_command() {
        let harness = LaunchHarness::new();
        let stub = harness.stub("noninteractive", "printf 'spawned' > spawned");
        let output = crate::cli::test_support::run_test_child(
            std::process::Command::new(std::env::current_exe().unwrap())
                .current_dir(harness.dir.path())
                .env("CAFLEET_TEST_LAUNCH_ENTRY", "cli")
                .env(
                    "CAFLEET_TEST_LAUNCH_ARGV",
                    serde_json::json!(["launch", "--", stub.to_str().unwrap()]).to_string(),
                ),
            test_path!(launch_test_child),
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("requires interactive stdin and stdout"),
            "{stderr}"
        );
        assert!(!harness.dir.path().join("spawned").exists());
    }

    fn director_session_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM director_sessions", [], |row| {
            row.get(0)
        })
        .unwrap()
    }

    #[test]
    fn registration_with_a_supported_version_leaves_delivery_unbound_for_a_bad_editor() {
        let dir = tempfile::tempdir().unwrap();
        let conn = initialized_file_conn(&dir);
        let database_url = format!("sqlite:///{}", conn.path().unwrap());
        let database = crate::broker::runtime::database_identity(&conn).unwrap();
        let child = ProcessIdentity::current().unwrap();
        let table = crate::runtime::test_support::FixtureProcessTable::new(child.pid);
        let frame = b"\x1b[?1049h\x1b[2J\x1b[1;1HStarting Codex";
        let mut relay = TestRelay::new(
            SIZE,
            virtual_clock(),
            (FakeInput::default(), FakeDisplay::default()),
            FakePty::new(frame, frame.len()),
        )
        .unwrap();
        let mut delivery = None;
        let cause = relay
            .attach_after_probe(
                &child,
                &table,
                Some(database_url),
                (CodingAgent::Codex, "0.177.3"),
                database,
                &mut delivery,
            )
            .unwrap_err();
        assert_eq!(
            cause.message(),
            "fleet create requires an interactive chat editor"
        );
        assert!(relay.transport.preview_screen_current());
        assert!(delivery.is_none());
        assert_eq!(director_session_count(&conn), 0);
        assert!(relay.pty.written.is_empty());
    }

    #[test]
    fn launch_waits_for_registration_and_keeps_relaying_after_refusal() {
        let harness = LaunchHarness::new();
        harness.stub_tmux("$PPID");
        let conn = initialized_file_conn(&harness.dir);
        let database_url = format!("sqlite:///{}", conn.path().unwrap());
        harness.stub("claude", "printf 'native %s\\n' \"$1\"\nIFS= read -r input\nprintf 'received <%s>\\n' \"$input\"\nexit 23");
        for args in [&["claude"][..], &["claude", "--resume"]] {
            let mut launch = harness.runtime(&database_url, args);
            launch.wait_for(if args.len() == 1 {
                "native "
            } else {
                "native --resume"
            });
            assert_eq!(director_session_count(&conn), 0);
            let cause = crate::runtime::director_session::request_attachment(
                &launch.runner,
                CodingAgent::Claude,
                &conn,
            )
            .unwrap_err();
            assert!(
                cause.message().contains("PTY child does not match"),
                "{cause}"
            );
            assert_eq!(director_session_count(&conn), 0);
            assert!(!harness.dir.path().join("attempts").exists());
            let input = b"continue\n";
            assert_eq!(launch.outer.try_write(input).unwrap(), input.len());
            assert!(launch.finish(23).contains("received <continue>"));
        }
    }

    const SIZE: TerminalSize = TerminalSize {
        rows: 40,
        cols: 120,
    };
    impl ByteInput for &mut FakeInput {
        fn try_read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            (**self).try_read(bytes)
        }
    }

    impl Display for &mut FakeDisplay {
        fn try_write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            (**self).try_write(bytes)
        }

        fn try_flush(&mut self) -> std::io::Result<()> {
            (**self).try_flush()
        }
    }

    impl RelayTerminal for (FakeInput, FakeDisplay) {
        fn endpoints(&mut self) -> Result<(impl ByteInput + '_, impl Display + '_)> {
            Ok((&mut self.0, &mut self.1))
        }
    }

    type TestRelay = Relay<(FakeInput, FakeDisplay), FakePty>;

    struct DeliveryFixture {
        conn: Connection,
        io: TestRelay,
        clock: Arc<crate::time::test_support::TestClock>,
        from: i64,
        to: i64,
    }

    impl DeliveryFixture {
        fn step(&mut self, director: &mut Director, text: Option<&str>, millis: u64) -> Result<()> {
            self.clock.advance(Duration::from_millis(millis));
            if let Some(text) = text {
                self.io
                    .pty
                    .output
                    .chunks
                    .push_back(codex_composer_frame(SIZE, text));
            }
            self.io.tick()?;
            director.turn(&mut self.io, &mut self.conn, self.clock.now())
        }

        fn send(&mut self, body: &str) -> crate::broker::MessageRecord {
            broker::send_message(&mut self.conn, self.from, self.to, body).unwrap()
        }

        fn read(&self, message: &crate::broker::MessageRecord) -> crate::broker::MessageRecord {
            broker::get_message(&self.conn, message.message_id).unwrap()
        }

        fn literal(&self, message: &crate::broker::MessageRecord, kind_and_body: &str) -> String {
            format!(
                "[cafleet #{} from #{}] resume your work if something was running | {kind_and_body}",
                message.message_id, self.from,
            )
        }
    }

    fn with_delivery(test: impl FnOnce(&mut DeliveryFixture, &mut Director)) {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let settings = Settings::new(Some(format!("sqlite:///{}", conn.path().unwrap()))).unwrap();
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        conn.busy_timeout(Duration::ZERO).unwrap();
        let from = register_member(
            &mut conn,
            binding.fleet_id,
            "worker",
            "assignment",
            &placement(None),
        )
        .unwrap()
        .member_id;
        let clock = virtual_clock();
        let mut io = Relay::new(
            SIZE,
            clock.clone(),
            (FakeInput::default(), FakeDisplay::default()),
            FakePty::new(b"\x1b[?2004h", 32),
        )
        .unwrap();
        io.transport.set_preview_submit(b"\r");
        let agent = CodingAgent::Codex;
        let version = "0.177.3";
        let pty_capability = director_pty(agent, version).unwrap();
        let mut director = Director::new(
            launch.session.clone(),
            settings,
            agent,
            version,
            pty_capability,
            clock.now(),
        );
        let mut fixture = DeliveryFixture {
            conn,
            io,
            clock,
            from,
            to: binding.director_id,
        };
        test(&mut fixture, &mut director);
    }

    #[test]
    fn director_marks_the_literal_sent_before_enter_and_preserves_fifo_during_delayed_render() {
        use crate::broker::MessageStatus::{Queued, Sent};

        with_delivery(|fixture, director| {
            let first = fixture.send("first message");
            let next = fixture.send("next message");
            let literal = fixture.literal(&first, "body: first message");
            let mut written = format!("\x1b[200~{literal}\x1b[201~").into_bytes();
            fixture.step(director, Some(""), 0).unwrap();
            assert_eq!(fixture.io.pty.written, written);
            let staged = fixture.read(&first);
            assert_eq!(staged.status, Sent);
            assert_eq!(staged.status_timestamp, fixture.clock.wall_stamp());
            assert_eq!(fixture.read(&next).status, Queued);
            fixture.step(director, Some(""), 2000).unwrap();
            assert_eq!(fixture.io.pty.written, written);
            fixture.step(director, Some(&literal), 100).unwrap();
            written.push(b'\r');
            assert_eq!(fixture.io.pty.written, written);
            assert_eq!(fixture.read(&first), staged);
            fixture.step(director, Some(""), 300).unwrap();
            let second_literal = fixture.literal(&next, "body: next message");
            written.extend_from_slice(format!("\x1b[200~{second_literal}\x1b[201~").as_bytes());
            assert_eq!(fixture.io.pty.written, written);
            assert_eq!(fixture.read(&next).status, Sent);
            assert!(
                broker::messaging::oldest_queued_message(&fixture.conn, fixture.to)
                    .unwrap()
                    .is_none()
            );
        });
    }

    #[test]
    fn director_admits_on_release_and_preserves_the_regular_inbox_deadline() {
        use crate::broker::MessageStatus::Sent;
        use crate::runtime::preview::test_support::{Counts, take_counts};

        for (name, release_at, queued_before_release) in [
            ("B queued on release", 102, true),
            ("B queued after release", 102, false),
            ("coincident release", 250, true),
            ("late coincident release", 300, true),
        ] {
            with_delivery(|fixture, director| {
                let first = fixture.send("first message");
                let mut next = queued_before_release.then(|| fixture.send("next message"));
                let literal = fixture.literal(&first, "body: first message");
                let staged = format!("\x1b[200~{literal}\x1b[201~");
                let submitted = format!("{staged}\r");
                take_counts();
                let mut previous = 0;
                let mut step =
                    |fixture: &mut DeliveryFixture, text, elapsed: u64, inspections, head_reads| {
                        fixture.step(director, text, elapsed - previous).unwrap();
                        previous = elapsed;
                        assert_eq!(
                            take_counts(),
                            Counts {
                                inspections,
                                head_reads
                            },
                            "{name}: at {elapsed} ms"
                        );
                    };
                step(fixture, Some(""), 0, 1, 1);
                let sent = fixture.read(&first);
                assert_eq!(sent.status, Sent, "{name}");
                assert_eq!(sent.status_timestamp, fixture.clock.wall_stamp(), "{name}");
                step(fixture, None, 2, 1, 0);
                assert_eq!(fixture.io.pty.written, staged.as_bytes(), "{name}");
                step(fixture, Some(&literal), 52, 1, 0);
                assert_eq!(fixture.io.pty.written, submitted.as_bytes(), "{name}");
                step(fixture, None, 101, 0, 0);
                step(fixture, Some(""), release_at, 1, 1);
                if !queued_before_release {
                    assert_eq!(fixture.io.pty.written, submitted.as_bytes(), "{name}");
                    step(fixture, None, 103, 0, 0);
                    next = Some(fixture.send("next message"));
                    step(fixture, None, 150, 0, 0);
                    step(fixture, None, 249, 0, 0);
                    let queued = next.as_ref().unwrap();
                    assert_eq!(fixture.read(queued), *queued, "{name}");
                    assert_eq!(fixture.io.pty.written, submitted.as_bytes(), "{name}");
                    step(fixture, None, 250, 1, 1);
                }
                let next = next.expect("the trace queues a second message");
                assert_eq!(fixture.read(&first), sent, "{name}");
                let next_sent = fixture.read(&next);
                assert_eq!(next_sent.status, Sent, "{name}");
                assert_eq!(
                    next_sent.status_timestamp,
                    fixture.clock.wall_stamp(),
                    "{name}"
                );
                let next_literal = fixture.literal(&next, "body: next message");
                let staged_b = format!("{submitted}\x1b[200~{next_literal}\x1b[201~");
                assert_eq!(fixture.io.pty.written, staged_b.as_bytes(), "{name}");
                let stage_at = if queued_before_release {
                    release_at
                } else {
                    250
                };
                step(fixture, Some(&next_literal), stage_at + 2, 1, 0);
                let submitted_b = format!("{staged_b}\r");
                assert_eq!(fixture.io.pty.written, submitted_b.as_bytes(), "{name}");
                step(fixture, Some(&literal), stage_at + 600_002, 1, 0);
                assert_eq!(fixture.io.pty.written, submitted_b.as_bytes(), "{name}");
                assert_eq!(fixture.read(&next), next_sent, "{name}");
            });
        }
    }

    #[test]
    fn director_forwards_pending_human_input_before_admitting_on_release() {
        use crate::broker::MessageStatus::Sent;
        use crate::runtime::preview::test_support::{Counts, take_counts};

        with_delivery(|fixture, director| {
            let first = fixture.send("first message");
            let next = fixture.send("next message");
            let literal = fixture.literal(&first, "body: first message");
            let submitted = format!("\x1b[200~{literal}\x1b[201~\r");
            fixture.step(director, Some(""), 0).unwrap();
            fixture.step(director, None, 2).unwrap();
            fixture.step(director, Some(&literal), 50).unwrap();
            assert_eq!(fixture.io.pty.written, submitted.as_bytes());

            fixture.io.pty.blocked = true;
            fixture.io.terminal.0.chunks.push_back(b"x".to_vec());
            take_counts();
            fixture.step(director, Some(""), 50).unwrap();
            assert_eq!(take_counts().head_reads, 0);
            assert_eq!(director.marker.message_id(), Some(first.message_id));
            assert_eq!(fixture.read(&next), next);
            assert_eq!(fixture.io.pty.written, submitted.as_bytes());

            fixture.io.pty.blocked = false;
            fixture.step(director, None, 2).unwrap();
            assert_eq!(fixture.io.pty.written, format!("{submitted}x").as_bytes());
            assert_eq!(take_counts(), Counts::default());
            fixture.step(director, Some(""), 48).unwrap();
            assert_eq!(
                take_counts(),
                Counts {
                    inspections: 1,
                    head_reads: 1
                }
            );
            let next_literal = fixture.literal(&next, "body: next message");
            assert_eq!(
                fixture.io.pty.written,
                format!("{submitted}x\x1b[200~{next_literal}\x1b[201~").as_bytes()
            );
            assert_eq!(fixture.read(&next).status, Sent);
        });
    }

    #[test]
    fn director_retries_zero_byte_writes_without_changing_the_queued_timestamp() {
        use crate::broker::MessageStatus::Sent;

        with_delivery(|fixture, director| {
            let message = fixture.send("try again");
            fixture.io.pty.blocked = true;
            fixture.step(director, Some(""), 0).unwrap();
            assert!(fixture.io.pty.written.is_empty());
            assert_eq!(fixture.read(&message), message);
            fixture.io.pty.blocked = false;
            fixture.step(director, None, 2000).unwrap();
            let literal = fixture.literal(&message, "body: try again");
            assert_eq!(
                fixture.io.pty.written,
                format!("\x1b[200~{literal}\x1b[201~").as_bytes()
            );
            let sent = fixture.read(&message);
            assert_eq!(sent.status, Sent);
            assert_eq!(sent.created_at, message.created_at);
            assert_eq!(sent.status_timestamp, fixture.clock.wall_stamp());
        });
    }

    #[test]
    fn director_resumes_short_writes_with_fresh_readiness_at_the_exact_offset() {
        use crate::broker::MessageStatus::Sent;
        use std::io::ErrorKind;

        with_delivery(|fixture, director| {
            let message = fixture.send("recover 🦀 intact");
            let next = fixture.send("follows the continued literal");
            let literal = fixture.literal(&message, "body: recover 🦀 intact");
            let framed = format!("\x1b[200~{literal}\x1b[201~");
            let inside_scalar = framed.find('🦀').unwrap() + 1;
            let inside_close = framed.len() - 2;
            fixture.io.pty.write_steps.extend([
                Ok(2),
                Ok(4),
                Ok(inside_scalar - 6),
                Err(ErrorKind::WouldBlock.into()),
                Err(ErrorKind::Interrupted.into()),
                Ok(0),
                Ok(inside_close - inside_scalar),
                Ok(2),
            ]);
            fixture.step(director, Some(""), 0).unwrap();
            assert_eq!(fixture.io.pty.written, framed.as_bytes());
            let offsets = [
                0,
                2,
                6,
                inside_scalar,
                inside_scalar,
                inside_scalar,
                inside_scalar,
                inside_close,
            ];
            let offers = offsets.map(|offset| &framed.as_bytes()[offset..]);
            assert_eq!(fixture.io.pty.offers, offers);
            let reads = &fixture.io.pty.scripted_offer_reads;
            let waits = &fixture.io.pty.writable_waits;
            assert_eq!(waits.len(), 3);
            for (i, &(deadline, read_count)) in waits.iter().enumerate() {
                assert_eq!(deadline, waits[0].0);
                assert!(reads[i + 3] <= read_count && read_count < reads[i + 4]);
            }
            assert_eq!(fixture.read(&message).status, Sent);
            assert_eq!(fixture.read(&next), next);
            fixture.step(director, Some(&literal), 50).unwrap();
            let submitted = format!("{framed}\r");
            assert_eq!(fixture.io.pty.written, submitted.as_bytes());
            fixture.step(director, Some(""), 50).unwrap();
            let next_literal = fixture.literal(&next, "body: follows the continued literal");
            assert_eq!(
                fixture.io.pty.written,
                format!("{submitted}\x1b[200~{next_literal}\x1b[201~").as_bytes()
            );
            assert_eq!(fixture.read(&next).status, Sent);
        });
    }

    #[test]
    fn director_closes_an_interrupted_paste_before_forwarding_late_manual_input() {
        use crate::broker::MessageStatus::Uncertain;
        use std::cell::Cell;

        with_delivery(|fixture, director| {
            let message = fixture.send("interrupted by the operator");
            let literal = fixture.literal(&message, "body: interrupted by the operator");
            let frame = format!("\x1b[200~{literal}\x1b[201~");
            let accepted = 20;
            let manual = b"manual input";
            let ready = Rc::new(Cell::new(false));
            fixture.io.terminal.0.read_gate = Some(ready.clone());
            fixture.io.terminal.0.chunks.push_back(manual.to_vec());
            fixture.io.pty.after_next_write = Some(Box::new(move || ready.set(true)));
            fixture.io.pty.max_write = accepted;

            fixture.step(director, Some(""), 0).unwrap();
            let closed = [&frame.as_bytes()[..accepted], b"\x1b[201~"].concat();
            assert!(fixture.io.pty.written.starts_with(&closed));
            assert_eq!(fixture.read(&message).status, Uncertain);

            fixture.step(director, None, 50).unwrap();
            fixture.step(director, Some(&literal), 600_001).unwrap();
            assert_eq!(fixture.io.pty.written, [closed.as_slice(), manual].concat());
        });
    }

    #[test]
    fn director_waits_for_an_unchanged_continuation_part_to_fit_after_shrinkage() {
        use crate::broker::MessageStatus::{Queued, Sent};
        use crate::runtime::preview::test_support::multipart_payload;

        with_delivery(|fixture, director| {
            let body = "word ".repeat(160) + "end";
            let message = fixture.send(&body);
            let next = fixture.send("behind both parts");
            fixture.step(director, Some(""), 0).unwrap();
            let literal = std::str::from_utf8(&fixture.io.pty.written)
                .unwrap()
                .strip_prefix("\x1b[200~")
                .and_then(|text| text.strip_suffix("\x1b[201~"))
                .expect("the first part is pasted")
                .to_owned();
            let (prefix, index, total) = multipart_payload(&literal, &message);
            assert_eq!((index, total), (1, 2));
            assert_eq!(fixture.read(&message).status, Queued);
            fixture.step(director, Some(&literal), 50).unwrap();
            let first_submission = format!("\x1b[200~{literal}\x1b[201~\r");
            assert_eq!(fixture.io.pty.written, first_submission.as_bytes());

            let narrow = TerminalSize { rows: 10, cols: 35 };
            fixture
                .io
                .transport
                .resize(&mut fixture.io.pty, narrow)
                .unwrap();
            fixture
                .io
                .pty
                .output
                .chunks
                .push_back(codex_composer_frame(narrow, ""));
            fixture.step(director, None, 50).unwrap();
            fixture.step(director, None, 500).unwrap();
            assert_eq!(fixture.io.pty.written, first_submission.as_bytes());
            assert_eq!(fixture.read(&message).status, Queued);
            assert_eq!(fixture.read(&next), next);

            fixture
                .io
                .transport
                .resize(&mut fixture.io.pty, SIZE)
                .unwrap();
            fixture.step(director, Some(""), 250).unwrap();
            let second =
                fixture.literal(&message, &format!("part: {} [2/2]", &body[prefix.len()..]));
            assert_eq!(
                fixture.io.pty.written,
                format!("{first_submission}\x1b[200~{second}\x1b[201~").as_bytes()
            );
            let sent = fixture.read(&message);
            assert_eq!(sent.status, Sent);
            assert_eq!(sent.text, body);
            assert_eq!(fixture.read(&next), next);
            fixture.step(director, Some(&second), 2).unwrap();
            assert_eq!(
                fixture.io.pty.written,
                format!("{first_submission}\x1b[200~{second}\x1b[201~\r").as_bytes()
            );
        });
    }

    #[test]
    fn director_requires_fresh_child_output_after_keyboard_activity() {
        use crate::broker::MessageStatus::{Queued, Sent};
        use crate::runtime::preview::test_support::take_counts;

        with_delivery(|fixture, director| {
            let first = fixture.send("editable message");
            let next = fixture.send("waits behind the edit");
            let literal = fixture.literal(&first, "body: editable message");
            fixture.step(director, Some(""), 0).unwrap();
            let before = fixture.io.pty.written.clone();
            fixture.step(director, Some(""), 100).unwrap();
            take_counts();
            fixture.io.terminal.0.chunks.push_back(b"x".to_vec());
            fixture.step(director, None, 10).unwrap();
            assert_eq!(take_counts().inspections, 0);
            assert_eq!(fixture.io.pty.written, [before.as_slice(), b"x"].concat());
            fixture.step(director, None, 1000).unwrap();
            assert_eq!(fixture.io.pty.written, [before.as_slice(), b"x"].concat());
            fixture.step(director, Some(&literal), 1100).unwrap();
            assert_eq!(fixture.io.pty.written, [before.as_slice(), b"x\r"].concat());
            assert_eq!(fixture.read(&first).status, Sent);
            assert_eq!(fixture.read(&next).status, Queued);
        });
    }

    #[test]
    fn director_waits_for_a_submit_before_releasing_a_permanent_blank() {
        use crate::broker::MessageStatus::Sent;

        with_delivery(|fixture, director| {
            let first = fixture.send("first message");
            let next = fixture.send("next message");
            fixture.step(director, Some(""), 0).unwrap();
            let sent = fixture.read(&first);
            let initial_bytes = fixture.io.pty.written.clone();
            fixture.step(director, Some(""), 50).unwrap();
            let resized = TerminalSize {
                rows: SIZE.rows,
                cols: SIZE.cols - 5,
            };
            fixture
                .io
                .transport
                .resize(&mut fixture.io.pty, resized)
                .unwrap();
            fixture
                .io
                .pty
                .output
                .chunks
                .push_back(codex_composer_frame(resized, ""));
            fixture.step(director, None, 50).unwrap();
            fixture.step(director, None, 600_000).unwrap();
            assert!(director.marker.busy());
            assert_eq!(fixture.read(&next), next);
            assert_eq!(fixture.io.pty.written, initial_bytes);

            fixture.io.terminal.0.chunks.push_back(b"\r".to_vec());
            fixture.step(director, None, 50).unwrap();
            fixture.step(director, None, 2000).unwrap();
            let submitted = [initial_bytes.as_slice(), b"\r"].concat();
            assert_eq!(fixture.io.pty.written, submitted);
            assert!(director.marker.busy());
            fixture
                .io
                .pty
                .output
                .chunks
                .push_back(codex_composer_frame(resized, ""));
            fixture.step(director, None, 250).unwrap();
            let next_sent = fixture.read(&next);
            assert_eq!(next_sent.status, Sent);
            let next_literal = fixture.literal(&next, "body: next message");
            let next_bytes = format!("\x1b[200~{next_literal}\x1b[201~");
            let expected = [submitted.as_slice(), next_bytes.as_bytes()].concat();
            assert_eq!(fixture.io.pty.written, expected);
            assert_eq!(fixture.read(&first), sent);
            assert_eq!(fixture.read(&next), next_sent);
        });
    }

    #[test]
    fn director_submits_on_the_first_inspection_after_a_pending_duplicate_resize() {
        with_delivery(|fixture, director| {
            let message = fixture.send("resize while due");
            let literal = fixture.literal(&message, "body: resize while due");
            fixture.step(director, Some(""), 0).unwrap();
            let staged = fixture.io.pty.written.clone();
            let sent = fixture.read(&message);
            fixture.io.resize.store(true, Ordering::Release);
            fixture.step(director, Some(&literal), 50).unwrap();
            assert_eq!(fixture.io.pty.written, staged);
            let sequence = fixture.io.transport.screen_seq();
            fixture.io.resize.store(false, Ordering::Release);
            fixture
                .io
                .transport
                .resize(&mut fixture.io.pty, SIZE)
                .unwrap();
            assert_eq!(fixture.io.transport.screen_seq(), sequence);
            fixture.step(director, None, 50).unwrap();
            let submitted = [staged.as_slice(), b"\r"].concat();
            assert_eq!(fixture.io.pty.written, submitted);
            fixture.step(director, None, 2500).unwrap();
            assert_eq!(fixture.io.pty.written, submitted);
            assert_eq!(fixture.read(&message), sent);
        });
    }

    #[test]
    fn director_keeps_the_new_slots_accounting_when_a_released_message_reappears() {
        use crate::broker::MessageStatus::Sent;

        for (name, before_second_write) in [("before staging", true), ("after staging", false)] {
            with_delivery(|fixture, director| {
                let first = fixture.send("A");
                let first_literal = fixture.literal(&first, "body: A");
                fixture.step(director, Some(""), 0).unwrap();
                let first_sent = fixture.read(&first);
                fixture.step(director, Some(&first_literal), 50).unwrap();
                let submitted_a = format!("\x1b[200~{first_literal}\x1b[201~\r");
                assert_eq!(fixture.io.pty.written, submitted_a.as_bytes(), "{name}");
                fixture.step(director, Some(""), 250).unwrap();
                assert_eq!(director.marker.message_id(), None, "{name}");

                let second = fixture.send("B");
                let second_literal = fixture.literal(&second, "body: B");
                let head_frame = if before_second_write {
                    first_literal.as_str()
                } else {
                    ""
                };
                fixture.step(director, Some(head_frame), 250).unwrap();
                let space = if before_second_write { " " } else { "" };
                let staged = format!("{submitted_a}\x1b[200~{space}{second_literal}\x1b[201~");
                assert_eq!(fixture.io.pty.written, staged.as_bytes(), "{name}");
                let second_sent = fixture.read(&second);
                assert_eq!(second_sent.status, Sent, "{name}");

                let shown = if before_second_write {
                    format!("{first_literal} {second_literal}")
                } else {
                    first_literal.clone()
                };
                fixture.step(director, Some(&shown), 50).unwrap();
                fixture.step(director, None, 599_999).unwrap();
                assert_eq!(fixture.io.pty.written, staged.as_bytes(), "{name}");
                fixture.step(director, None, 50).unwrap();
                let submitted_b = format!("{staged}\r");
                assert_eq!(fixture.io.pty.written, submitted_b.as_bytes(), "{name}");
                fixture
                    .step(director, Some(&first_literal), 600_000)
                    .unwrap();
                assert_eq!(fixture.io.pty.written, submitted_b.as_bytes(), "{name}");
                assert_eq!(fixture.read(&first), first_sent, "{name}");
                assert_eq!(fixture.read(&second), second_sent, "{name}");
            });
        }
    }

    #[test]
    fn director_binding_loss_disarms_enter_after_binding_restoration_and_resize() {
        use crate::broker::MessageStatus::{Queued, Sent};
        use crate::runtime::preview::test_support::{Counts, take_counts};

        for (name, draft_only) in [
            ("inbox binding check", false),
            ("draft-only transaction", true),
        ] {
            with_delivery(|fixture, director| {
                let first = fixture.send("first message");
                let next = fixture.send("next message");
                let literal = fixture.literal(&first, "body: first message");
                fixture.step(director, Some(""), 0).unwrap();
                let sent = fixture.read(&first);
                let staged_bytes = fixture.io.pty.written.clone();
                assert_eq!(sent.status, Sent, "{name}");
                assert_eq!(next.status, Queued, "{name}");
                assert_eq!(
                    staged_bytes,
                    format!("\x1b[200~{literal}\x1b[201~").as_bytes(),
                    "{name}"
                );
                let binding = director
                    .binding
                    .clone()
                    .expect("the first turn verifies the binding");
                if draft_only {
                    fixture.step(director, None, 250).unwrap();
                }
                assert_eq!(fixture.io.pty.written, staged_bytes, "{name}");

                let detached = fixture
                    .conn
                    .execute(
                        "UPDATE director_sessions SET fleet_id=NULL, observed_at=NULL, rows=NULL,
                     columns=NULL, min_rows=NULL, min_columns=NULL, delivery_state=NULL,
                     reason=NULL, message_id=NULL WHERE fleet_id=?1",
                        [binding.fleet_id],
                    )
                    .unwrap();
                assert_eq!(detached, 1, "{name}");
                assert_eq!(
                    director.session.binding(&fixture.conn).unwrap(),
                    None,
                    "{name}"
                );
                take_counts();
                fixture
                    .step(director, Some(&literal), if draft_only { 50 } else { 250 })
                    .unwrap();
                assert_eq!(
                    take_counts(),
                    Counts {
                        inspections: usize::from(draft_only),
                        head_reads: 0
                    },
                    "{name}"
                );
                assert_eq!(
                    director.binding.as_ref(),
                    draft_only.then_some(&binding),
                    "{name}"
                );
                assert_eq!(director.binding_available, !draft_only, "{name}");
                assert_eq!(fixture.io.pty.written, staged_bytes, "{name}");
                assert_eq!(
                    director.marker.message_id(),
                    Some(first.message_id),
                    "{name}"
                );

                let restored = fixture
                    .conn
                    .execute(
                        "UPDATE director_sessions SET fleet_id=?1 WHERE fleet_id IS NULL",
                        [binding.fleet_id],
                    )
                    .unwrap();
                assert_eq!(restored, 1, "{name}");
                let resized = TerminalSize {
                    rows: SIZE.rows,
                    cols: 115,
                };
                fixture
                    .io
                    .transport
                    .resize(&mut fixture.io.pty, resized)
                    .unwrap();
                fixture
                    .io
                    .pty
                    .output
                    .chunks
                    .push_back(codex_composer_frame(resized, &literal));
                fixture
                    .step(director, None, if draft_only { 200 } else { 250 })
                    .unwrap();
                assert_eq!(director.binding.as_ref(), Some(&binding), "{name}");
                assert!(director.binding_available, "{name}");
                fixture.step(director, None, 999).unwrap();
                fixture.step(director, None, 50).unwrap();

                assert_eq!(fixture.io.pty.written, staged_bytes, "{name}");
                assert_eq!(
                    director.marker.message_id(),
                    Some(first.message_id),
                    "{name}"
                );
                assert_eq!(fixture.read(&first), sent, "{name}");
                assert_eq!(fixture.read(&next), next, "{name}");
            });
        }
    }

    #[test]
    fn director_reports_storage_unavailable_while_a_writer_holds_the_inbox() {
        use crate::broker::MessageStatus::{Queued, Sent};

        with_delivery(|fixture, director| {
            let message = fixture.send("wait for database writer");
            let writer = Connection::open(fixture.conn.path().unwrap()).unwrap();
            writer.execute_batch("BEGIN IMMEDIATE").unwrap();
            fixture.step(director, Some(""), 0).unwrap();
            assert_eq!(fixture.read(&message).status, Queued);
            assert!(fixture.io.pty.written.is_empty());
            assert_eq!(director.reason, "storage_unavailable");

            writer.execute_batch("COMMIT").unwrap();
            fixture.step(director, None, 300).unwrap();
            assert_eq!(fixture.read(&message).status, Sent);
            let literal = fixture.literal(&message, "body: wait for database writer");
            assert_eq!(
                fixture.io.pty.written,
                format!("\x1b[200~{literal}\x1b[201~").as_bytes()
            );
        });
    }

    #[test]
    fn director_submits_a_visible_draft_containing_literal_paste_placeholder_text() {
        with_delivery(|fixture, director| {
            let message = fixture.send("Read [Pasted text #1: 2 lines]");
            let literal = fixture.literal(&message, "body: Read [Pasted text #1: 2 lines]");
            let staged = format!("\x1b[200~{literal}\x1b[201~").into_bytes();
            fixture.step(director, Some(""), 0).unwrap();
            assert_eq!(fixture.io.pty.written, staged);

            fixture.step(director, Some(&literal), 100).unwrap();
            assert_eq!(fixture.io.pty.written, [staged.as_slice(), b"\r"].concat());
        });
    }

    #[test]
    fn director_submits_the_exact_draft_on_the_first_verified_frame_after_a_dialog() {
        use crate::broker::MessageStatus::Sent;

        with_delivery(|fixture, director| {
            let message = fixture.send("wait through the dialog");
            let literal = fixture.literal(&message, "body: wait through the dialog");
            fixture.step(director, Some(""), 0).unwrap();
            let staged = fixture.io.pty.written.clone();
            assert_eq!(staged, format!("\x1b[200~{literal}\x1b[201~").as_bytes());
            fixture
                .io
                .pty
                .output
                .chunks
                .push_back(screen_bytes("codex-0.167.0-allow-pre-stage-tmux-120-1"));
            fixture.step(director, None, 100).unwrap();
            fixture.step(director, None, 2000).unwrap();
            assert_eq!(fixture.io.pty.written, staged);
            assert_eq!(fixture.read(&message).status, Sent);

            fixture.step(director, Some(&literal), 100).unwrap();
            assert_eq!(fixture.io.pty.written, [staged.as_slice(), b"\r"].concat());
        });
    }
}
