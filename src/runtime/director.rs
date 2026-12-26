use super::director_session::{Binding, Sample, Session, launch_ancestry};
use super::director_status::{DirectorDelivery, DirectorDeliveryState, StatusEndpoint};
use super::marker::SubmissionController;
use super::preview::{
    Continuation, Delivery, DeliveryController, MessageDeliveryState, MessagePty, Preview,
    PreviewOwner, preview_database,
};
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
    agent.director_pty(version).ok_or_else(|| {
        error(format!(
            "Director delivery unavailable for {} {version}. Use version {} or later",
            agent.name(),
            agent.director_minimum_version()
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
            if let Some((director, conn)) = &mut delivery {
                director.advance(io, conn, now)?;
                director.service_status(io.clock.now());
            }
            Ok(())
        });
        if let Some((mut director, conn)) = delivery {
            drop(director.status.take());
            let evidence = director.delivery.director_retirement(&director.session);
            if let Err(cause) = director.session.remove_with_preview(&conn, evidence) {
                eprintln!("Director session cleanup failed: {cause}");
            }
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
        let exit = loop {
            if self.resize.swap(false, Ordering::AcqRel) {
                let size = self.terminal.size().map_err(io_error)?.into();
                self.transport.resize(&mut self.pty, size)?;
            }
            let progress = self.tick()?;
            let now = self.clock.now();
            if let Some(status) = self.pty.try_wait()? {
                break status;
            }
            if self.stopping() || progress.outer_eof {
                return Ok(1);
            }
            if !progress.child_eof
                && let Err(cause) = advance(self, now)
            {
                if let Some(status) = self.pty.try_wait()? {
                    break status;
                }
                return Err(cause);
            }
            if progress.forwarded_bytes == 0 && progress.human_bytes == 0 {
                self.clock.sleep(Duration::from_millis(2));
            }
        };
        self.drain_after_exit()?;
        Ok(match exit {
            ChildExit::Code(code) => code,
            ChildExit::Signal(signal) => 128 + signal,
        })
    }

    fn drain_after_exit(&mut self) -> Result<()> {
        let deadline = self.clock.now() + Duration::from_millis(250);
        let (_, mut output) = AttachedTerminal::endpoints(&mut self.terminal).map_err(io_error)?;
        while self.clock.now() < deadline {
            if self
                .transport
                .drain_exited_child(&mut self.pty, &mut output)?
            {
                return Ok(());
            }
            nap_until(self.clock.as_ref(), deadline);
        }
        self.transport.discard_display_tail();
        Ok(())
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
    session: Rc<Session>,
    settings: Settings,
    agent: CodingAgent,
    pty_capability: &'static DirectorPty,
    detector: Detector,
    binding: Option<Binding>,
    last_binding: Option<Binding>,
    binding_available: bool,
    status: Option<StatusEndpoint>,
    marker: SubmissionController,
    delivery: DeliveryController,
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
            session: Rc::new(session),
            settings,
            agent,
            pty_capability,
            detector: Detector::new(agent, Some(version)),
            binding: None,
            last_binding: None,
            binding_available: false,
            status: None,
            marker: SubmissionController::new(),
            delivery: DeliveryController::default(),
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

    fn delivery_sample(&self) -> (DirectorDeliveryState, &'static str, Option<i64>) {
        use DirectorDeliveryState::{Held, Ready, Unavailable};
        if let Some(delivery) = self.delivery.message_delivery() {
            let state = match delivery.state {
                MessageDeliveryState::AccountingPending => Held,
                MessageDeliveryState::Fenced => Unavailable,
            };
            return (state, delivery.state.as_str(), Some(delivery.message_id));
        }
        let state = match self.reason {
            "ready" => Ready,
            "storage_unavailable" => Unavailable,
            _ => Held,
        };
        (state, self.reason, self.marker.message_id())
    }

    fn service_status(&mut self, now: Instant) {
        let (delivery_state, reason, message_id) = self.delivery_sample();
        if let Some(status) = &mut self.status {
            status.service_with(now, || DirectorDelivery {
                delivery_state,
                reason: reason.into(),
                message_id,
            });
        }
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
        let occupied = self.marker.busy();
        let inbox_due = self.delivery.due(now);
        let draft_due = self.marker.due(now);
        if draft_due {
            self.marker.release_saved_clearance();
        }
        let retry_accounting = inbox_due && self.delivery.pending();
        let mut accounting_owner_loss = None;
        if inbox_due {
            self.binding_available = false;
            let deadline = Deadline::until(io.clock.now() + Duration::from_millis(200));
            let refresh = preview_database(conn, deadline, |conn| {
                let tx = conn.transaction()?;
                let binding = self.session.binding(&tx)?;
                tx.commit()?;
                Ok(binding)
            });
            match refresh {
                Ok(binding) => {
                    self.binding_available = true;
                    if binding != self.binding {
                        self.status = None;
                        if binding.is_some() {
                            self.last_binding.clone_from(&binding);
                        }
                        self.binding = binding;
                        if retry_accounting {
                            accounting_owner_loss =
                                Some(error("Director binding changed before message accounting"));
                        } else {
                            self.delivery.binding_changed(&mut self.marker);
                        }
                        self.last_error = None;
                        self.reason = "composer_busy";
                    }
                    if self.status.is_none()
                        && let Some(binding) = &self.binding
                    {
                        self.status =
                            StatusEndpoint::bind(self.session.status_identity(binding)?).ok();
                    }
                }
                Err(cause) if cause.transient_storage() => {
                    self.reason = "storage_unavailable";
                }
                Err(cause) if retry_accounting || self.delivery.fenced() => {
                    self.status = None;
                    self.binding = None;
                    self.reason = "storage_unavailable";
                    accounting_owner_loss = Some(cause);
                }
                Err(cause) => return Err(cause),
            }
        }
        if io.observer.failed {
            if self.binding_available {
                self.reason = "composer_busy";
            }
        } else if (draft_due || (inbox_due && !occupied && self.binding_available))
            && let Some(binding) = self.binding.clone().or_else(|| self.last_binding.clone())
        {
            let inspection = self.drive(io, conn, &binding, now);
            self.marker.track(&io.transport);
            if let Err(cause) = inspection {
                if !cause.transient_storage() {
                    return Err(cause);
                }
                self.marker.reset_quiet();
                self.reason = match cause {
                    CafleetError::DeadlineExceeded => "draining",
                    _ => "storage_unavailable",
                };
            }
        }
        if retry_accounting && !io.terminate.load(Ordering::Acquire) {
            if let Some(cause) = accounting_owner_loss {
                let id = self
                    .delivery
                    .message_delivery()
                    .expect("accounting owner loss requires pending message evidence")
                    .message_id;
                self.delivery.binding_changed(&mut self.marker);
                self.record_delivery_diagnostic(id, cause.message().as_ref());
            } else {
                let binding = self.binding.as_ref().expect(
                    "pending Director accounting requires a binding or recorded owner loss",
                );
                let owner = PreviewOwner::Director(self.session.clone(), binding.clone());
                let diagnostic = self.delivery.retry(
                    &mut self.marker,
                    conn,
                    &owner,
                    &self.settings.database_url,
                    io.clock.as_ref(),
                    |tx| Ok(self.session.binding(tx)?.as_ref() == Some(binding)),
                );
                if let Some((id, diagnostic)) = diagnostic {
                    self.record_delivery_diagnostic(id, &diagnostic);
                } else if !self.delivery.pending() && self.binding_available {
                    self.reason = "waiting_for_clear";
                }
            }
        }
        if self.binding_available
            && now >= self.next_sample
            && let Some(binding) = &self.binding
        {
            self.next_sample = now + SAMPLE;
            let screen = io.transport.snapshot();
            let (state, reason, message_id) = self.delivery_sample();
            let deadline = Deadline::until(io.clock.now() + Duration::from_millis(200));
            if preview_database(conn, deadline, |conn| {
                self.session.publish_sample(
                    conn,
                    binding,
                    Sample {
                        size: TerminalSize {
                            rows: screen.rows,
                            cols: screen.cols,
                        },
                        minimum: self
                            .agent
                            .composer_minimum()
                            .map(|(rows, cols)| TerminalSize { rows, cols }),
                        state: state.as_str(),
                        reason,
                        message_id,
                        uncertain_message_id: self.last_error,
                    },
                )
            })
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
        let owner = PreviewOwner::Director(session.clone(), binding.clone());
        let can_write = self.binding.as_ref() == Some(binding);
        let report = Delivery {
            recipient: binding.director_id,
            owner: &owner,
            pane: Some((&self.settings.database_url, &binding.placement)),
            plan: &plan,
            framing: self.pty_capability.literal_framing(),
            allow_enter: can_write && !self.delivery.fenced(),
            allow_stage: can_write,
            deadline,
            resize_pending: &|| resize.load(Ordering::Acquire),
        }
        .drive(
            &mut self.delivery,
            &mut self.marker,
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
            self.status = None;
            self.delivery.binding_changed(&mut self.marker);
            self.binding_available = false;
        }
        let report = report?;
        self.reason = match report.reason {
            _ if !self.binding_available => "storage_unavailable",
            "ready" | "composer_busy" if self.marker.busy() => "waiting_for_clear",
            "planning" => "ready",
            reason => reason,
        };
        if let Some((id, diagnostic)) = report.diagnostic {
            self.record_delivery_diagnostic(id, &diagnostic);
        }
        Ok(())
    }

    fn record_delivery_diagnostic(&mut self, id: i64, diagnostic: &str) {
        eprintln!("Director message {id}: {diagnostic}");
        self.last_error = Some(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::members::test_support::{placement, register_member};
    use crate::broker::{self, MessageRecord, MessageStatus::Sent};
    use crate::coding_agent::test_support::executable_stub;
    use crate::db::test_support::initialized_file_conn;
    use crate::runtime::director_session::test_support::Launch;
    use crate::runtime::preview::test_support::ReconciliationTrace;
    use crate::runtime::service::test_support::scenario::codex_composer_frame;
    use crate::runtime::service::test_support::terminal_state;
    use crate::runtime::test_support::FixtureProcessTable;
    use crate::runtime::test_support::virtual_clock;
    use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty};
    use serde_json::{Value, json};
    use std::fs;
    use std::path::Path;

    const VERSION: &str = "0.177.4";
    const TMUX: &str = "/tmp/cafleet-launch-test.sock,1,0";

    #[test]
    fn director_registration_requires_a_live_verified_editor_at_the_supported_version() {
        let agent = CodingAgent::Codex;
        let pty = director_pty(agent, VERSION).unwrap();
        let mut terminal = TerminalState::new(SIZE).unwrap();
        terminal.feed(&codex_composer_frame(SIZE, "")).unwrap();
        let verify = |failed, current| {
            verify_registration_editor(agent, VERSION, pty, terminal.snapshot(), failed, current)
        };
        verify(false, true).unwrap();
        for (name, failed, current) in [("stale", false, false), ("failed observer", true, true)] {
            assert_eq!(
                verify(failed, current).unwrap_err().message(),
                "fleet create requires an interactive chat editor",
                "{name}"
            );
        }
    }

    #[test]
    #[ignore = "owned launch subprocess entry"]
    fn launch_test_child() {
        let args: Vec<String> =
            serde_json::from_str(&std::env::var("CAFLEET_TEST_LAUNCH_ARGV").unwrap()).unwrap();
        if args == ["director-exit-fixture"] {
            std::process::exit(exit_relay_fixture());
        }
        let (database, argv) = crate::cli::test_support::parse_launch(&args);
        let pid = i64::from(std::process::id());
        let table =
            FixtureProcessTable::new(pid).process(pid, 1, &["cafleet", "launch", "--", "fixture"]);
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let before = attached::is_terminal(&stdin)
            .then(|| (terminal_state(&stdin), terminal_state(&stdout)));
        let result = run(database, argv, &table);
        if let Some(states) = before {
            assert_eq!((terminal_state(&stdin), terminal_state(&stdout)), states);
            println!("outer terminal restored");
        }
        std::process::exit(result.unwrap_or_else(|cause| {
            eprintln!("{cause}");
            cause.exit_code()
        }));
    }

    fn exit_relay_fixture() -> i32 {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let before = (terminal_state(&stdin), terminal_state(&stdout));
        let terminal = AttachedTerminal::new(&stdin).unwrap();
        let mut relay = Relay::prepare(SIZE, Arc::new(SystemClock), terminal).unwrap();
        relay.terminal.enter_raw().unwrap();
        let script = "trap '' HUP; /bin/sleep 5 & : > child-ready; /bin/sleep 5; exit 23";
        let native = relay
            .pty
            .spawn_launch(&SpawnSpec {
                argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
                size: SIZE,
                environment: Vec::new(),
                cwd: std::env::current_dir().unwrap(),
            })
            .unwrap();
        let status = relay
            .serve(|io, _| {
                let deadline = Instant::now() + Duration::from_secs(3);
                while !Path::new("child-ready").exists() {
                    assert!(Instant::now() < deadline, "native child was not ready");
                    std::thread::sleep(Duration::from_millis(2));
                }
                signal_pid(native.pid, nix::sys::signal::Signal::SIGTERM).unwrap();
                while io.pty.try_wait().unwrap().is_none() {
                    assert!(Instant::now() < deadline, "native child did not exit");
                    std::thread::sleep(Duration::from_millis(2));
                }
                println!("native child exited");
                while !Path::new("keys-ready").exists() {
                    assert!(Instant::now() < deadline, "late keys were not sent");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error("preview advancement failed after native exit"))
            })
            .unwrap();

        let mut keys = [0; 32];
        let count = {
            let (mut input, _) = RelayTerminal::endpoints(&mut relay.terminal).unwrap();
            input
                .try_read(&mut keys)
                .expect("late outer keys remain unread")
        };
        assert_eq!(&keys[..count], b"late keys");
        relay.shutdown().unwrap();
        assert_eq!((terminal_state(&stdin), terminal_state(&stdout)), before);
        println!("outer terminal restored");
        status
    }

    struct RunningLaunch {
        runner: ProcessIdentity,
        outer: PtySession,
        output: Vec<u8>,
    }

    fn launch(dir: &Path, args: &[&str], tmux: &str, herdr: &str) -> RunningLaunch {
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
                    ("CAFLEET_TEST_LAUNCH_VALUE".into(), "inherited value".into()),
                    ("HOME".into(), dir.to_str().unwrap().into()),
                    ("PATH".into(), "denied::/usr/bin:/bin".into()),
                    ("TMUX".into(), tmux.into()),
                    ("TMUX_PANE".into(), "%1".into()),
                    ("HERDR_ENV".into(), herdr.into()),
                ],
                cwd: dir.into(),
            })
            .unwrap();
        RunningLaunch {
            runner,
            outer,
            output: Vec::new(),
        }
    }

    impl RunningLaunch {
        fn poll(&mut self, deadline: Instant) -> Option<ChildExit> {
            assert!(
                Instant::now() < deadline,
                "launch timed out: {}",
                String::from_utf8_lossy(&self.output)
            );
            let status = self.outer.try_wait().unwrap();
            let mut bytes = [0; 4096];
            match self.outer.try_read(&mut bytes) {
                Ok(0) => return status,
                Ok(count) => self.output.extend_from_slice(&bytes[..count]),
                Err(cause) if cause.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                    return status;
                }
                Err(cause) => panic!("reading the launch PTY: {cause}"),
            }
            None
        }

        fn finish(mut self, expected: i32) -> String {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if let Some(status) = self.poll(deadline) {
                    let output = String::from_utf8(self.output).unwrap();
                    assert_eq!(status, ChildExit::Code(expected), "{output}");
                    assert!(output.contains("outer terminal restored"), "{output}");
                    return output;
                }
            }
        }
    }

    #[test]
    fn launch_requires_one_multiplexer_before_spawning_the_command() {
        for (name, tmux, herdr, refusal) in [
            ("outside", "", "", "no supported multiplexer detected"),
            ("ambiguous", TMUX, "1", "ambiguous multiplexer environment"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let args = ["launch", "--", "touch", "spawned"];
            let output = launch(dir.path(), &args, tmux, herdr).finish(1);
            assert!(output.contains(refusal), "{name}: {output}");
            assert!(!dir.path().join("spawned").exists(), "{name}");
        }
    }

    #[test]
    fn relay_drains_child_output_without_consuming_keys_after_observed_exit() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = launch(dir.path(), &["director-exit-fixture"], "", "1");
        let deadline = Instant::now() + Duration::from_secs(4);
        while !String::from_utf8_lossy(&child.output).contains("native child exited") {
            let status = child.poll(deadline);
            assert_eq!(status, None, "{}", String::from_utf8_lossy(&child.output));
        }
        let keys = b"late keys";
        assert_eq!(child.outer.try_write(keys).unwrap(), keys.len());
        fs::write(dir.path().join("keys-ready"), []).unwrap();
        child.finish(143);
    }

    #[test]
    fn launch_returns_the_conventional_signal_status_and_restores_the_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let args = ["launch", "--", "/bin/sh", "-c", "kill -TERM $$"];
        launch(dir.path(), &args, "", "1").finish(143);
    }

    #[test]
    fn launch_requires_interactive_stdin_and_stdout_before_running_a_command() {
        let dir = tempfile::tempdir().unwrap();
        let output = crate::cli::test_support::run_test_child(
            std::process::Command::new(std::env::current_exe().unwrap())
                .current_dir(dir.path())
                .env(
                    "CAFLEET_TEST_LAUNCH_ARGV",
                    serde_json::json!(["launch", "--", "touch", "spawned"]).to_string(),
                ),
            test_path!(launch_test_child),
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("requires interactive stdin and stdout"),
            "{stderr}"
        );
        assert!(!dir.path().join("spawned").exists());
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
        let table = FixtureProcessTable::new(child.pid);
        let frame = b"\x1b[?1049h\x1b[2J\x1b[1;1HStarting Codex";
        let mut relay = TestRelay::new(
            SIZE,
            virtual_clock(),
            FakeInput::default(),
            FakePty::new(frame, frame.len()),
        )
        .unwrap();
        let mut delivery = None;
        let cause = relay
            .attach_after_probe(
                &child,
                &table,
                Some(database_url),
                (CodingAgent::Codex, VERSION),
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
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let conn = initialized_file_conn(&dir);
        let database = format!("sqlite:///{}", conn.path().unwrap());
        fs::create_dir(cwd.join("denied")).unwrap();
        fs::write(cwd.join("denied/claude"), "inaccessible").unwrap();
        executable_stub(
            cwd,
            "claude",
            r#"
printf '%s\000' "$@" > argv
pwd -P > cwd
printf 'ready <%s>\n' "$CAFLEET_TEST_LAUNCH_VALUE"
IFS= read -r input
printf 'received <%s>\n' "$input"
while [ "$(stty size)" != '32 101' ]; do sleep 0.02; done
printf 'resized stderr\n' >&2
exit 23"#,
        );
        let literal = [
            "--resume",
            "",
            "a b",
            "--",
            "--database-url",
            "$x; * | & \"quoted\"",
            "🦀",
        ];
        let mut args = vec!["launch", "--database-url", &database, "--", "claude"];
        args.extend(literal);
        let mut child = launch(cwd, &args, TMUX, "");
        let deadline = Instant::now() + Duration::from_secs(8);
        while !String::from_utf8_lossy(&child.output).contains("ready <inherited value>") {
            assert!(
                child.poll(deadline).is_none(),
                "{}",
                String::from_utf8_lossy(&child.output)
            );
        }
        let exact: Vec<_> = literal
            .iter()
            .flat_map(|arg| arg.bytes().chain([0]))
            .collect();
        assert_eq!(fs::read(cwd.join("argv")).unwrap(), exact);
        assert_eq!(
            fs::read_to_string(cwd.join("cwd")).unwrap().trim_end(),
            cwd.canonicalize().unwrap().to_str().unwrap()
        );
        assert_eq!(director_session_count(&conn), 0);
        let cause = crate::runtime::director_session::request_attachment(
            &child.runner,
            CodingAgent::Claude,
            &conn,
        )
        .unwrap_err();
        assert!(
            cause.message().contains("PTY child does not match"),
            "{cause}"
        );
        assert_eq!(director_session_count(&conn), 0);
        child
            .outer
            .resize(TerminalSize {
                rows: 32,
                cols: 101,
            })
            .unwrap();
        let input = b"continue\n";
        assert_eq!(child.outer.try_write(input).unwrap(), input.len());
        let output = child.finish(23);
        assert!(output.contains("received <continue>"), "{output}");
        assert!(output.contains("resized stderr"), "{output}");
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

    impl RelayTerminal for FakeInput {
        fn endpoints(&mut self) -> Result<(impl ByteInput + '_, impl Display + '_)> {
            Ok((self, FakeDisplay::default()))
        }
    }

    type TestRelay = Relay<FakeInput, FakePty>;

    struct DeliveryFixture {
        conn: Connection,
        io: TestRelay,
        clock: Arc<crate::time::test_support::TestClock>,
        from: i64,
        to: i64,
        trace: Option<ReconciliationTrace>,
        trace_turns: Vec<Value>,
    }

    impl DeliveryFixture {
        fn start_trace(&mut self, scenario: &'static str, message: &MessageRecord) {
            self.trace = ReconciliationTrace::new(
                "director",
                scenario,
                self.clock.clone(),
                &mut self.conn,
                message,
            );
            if let Some(trace) = &self.trace {
                self.io.pty.busy_tape = Some(trace.tape());
            }
        }

        fn observe(&mut self, name: &str, value: Value) {
            if let Some(trace) = &mut self.trace {
                trace.observe(name, value);
            }
        }

        fn finish_trace_as(&self, scenario: &str, fields: &[&str]) {
            if let Some(trace) = &self.trace {
                trace.finish_as(scenario, fields, &self.conn, &self.io.pty.written);
            }
        }

        fn trace_transaction_phases(&self) -> Value {
            self.trace
                .as_ref()
                .map(ReconciliationTrace::transaction_phases)
                .unwrap_or(Value::Null)
        }

        fn trace_snapshot(&self, director: &Director) -> Value {
            let now = self.clock.now();
            let screen = self.io.transport.snapshot();
            let (state, reason, message) = director.delivery_sample();
            json!({
                "now": self.clock.wall_stamp(), "inbox_due_in_ms": director.delivery.wake(now).saturating_duration_since(now).as_millis() as u64,
                "draft_due_in_ms": director.marker.wake(now).map(|wake| wake.saturating_duration_since(now).as_millis() as u64),
                "screen_seq":screen.screen_seq, "rows":screen.rows, "cols":screen.cols,
                "editor":screen.view().contents(), "screen_current":self.io.transport.preview_screen_current(),
                "verified_submit":self.io.transport.verified_manual_submit(),
                "delivery_state":state.as_str(),"reason":reason,"message_id":message,
                "binding":director.binding.as_ref().map(|bound| json!({
                    "fleet_id":bound.fleet_id,"director_id":bound.director_id,"pane":bound.placement.mux_pane_id,
                })),
                "child_bytes":self.io.pty.written.len(),
            })
        }

        fn step(&mut self, director: &mut Director, text: Option<&str>, millis: u64) -> Result<()> {
            self.clock.advance(Duration::from_millis(millis));
            if let Some(text) = text {
                self.io
                    .pty
                    .output
                    .chunks
                    .push_back(codex_composer_frame(SIZE, text));
            }
            let traced = self.trace.is_some();
            let before = traced.then(|| self.trace_snapshot(director));
            if let (Some(trace), Some(snapshot)) = (&self.trace, &before) {
                trace.request("director_turn", json!({"before":snapshot}));
            }
            self.io.tick()?;
            let result = director.turn(&mut self.io, &mut self.conn, self.clock.now());
            if let Some(before) = before {
                self.trace_turns.push(json!({
                    "before":before,"after":self.trace_snapshot(director),
                    "error":result.as_ref().err().map(|error| error.message()),
                }));
            }
            result
        }

        fn send(&mut self, body: &str) -> MessageRecord {
            broker::send_message(&mut self.conn, self.from, self.to, body).unwrap()
        }

        fn read(&self, message: &MessageRecord) -> MessageRecord {
            broker::get_message(&self.conn, message.message_id).unwrap()
        }

        fn literal(&self, message: &MessageRecord) -> String {
            format!(
                "[cafleet #{} from #{}] resume your work if something was running | body: {}",
                message.message_id, self.from, message.text,
            )
        }

        fn hold_reader_at_paste(&mut self, id: i64) -> Rc<Connection> {
            self.hold_traced_reader_at_paste(id, None)
        }

        fn hold_traced_reader_at_paste(
            &mut self,
            id: i64,
            tape: Option<crate::runtime::preview::test_support::BusyTape>,
        ) -> Rc<Connection> {
            let mode: String = self
                .conn
                .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
                .unwrap();
            assert_eq!(mode, "delete");
            let reader = Rc::new(Connection::open(self.conn.path().unwrap()).unwrap());
            reader.busy_timeout(Duration::ZERO).unwrap();
            let locked = Rc::clone(&reader);
            self.io.pty.max_write = 40;
            let clock = self.clock.clone();
            self.io.pty.after_next_write = Some(Box::new(move || {
                locked.execute_batch("BEGIN").unwrap();
                let (total, written, stamp) = reservation(&locked, id);
                assert!(total >= 1);
                assert_eq!(written, 0);
                assert!(stamp.is_some());
                if let Some(tape) = tape {
                    tape.reader_locked();
                    clock.advance_wall(Duration::from_secs(1));
                }
                clock.advance(Duration::from_millis(10));
            }));
            reader
        }

        fn detach_binding(&self, fleet_id: i64) {
            let detached = self
                .conn
                .execute(
                    "UPDATE director_sessions SET fleet_id=NULL, observed_at=NULL, rows=NULL,
                     columns=NULL, min_rows=NULL, min_columns=NULL, delivery_state=NULL,
                     reason=NULL, message_id=NULL WHERE fleet_id=?1",
                    [fleet_id],
                )
                .unwrap();
            assert_eq!(detached, 1);
        }
    }

    fn reservation(conn: &Connection, id: i64) -> (i64, i64, Option<String>) {
        conn.query_row(
            "SELECT preview_total,preview_written,preview_reserved_at FROM messages WHERE message_id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    }

    mod event_references {
        use super::*;
        use crate::broker::runtime::test_support::{Fixture, create_run, metadata, opening};
        use crate::broker::runtime::{self as storage, PersistenceMode, RuntimeEventRecord};
        use crate::runtime::preview::test_support::multipart_payload;
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

        const NARROW: TerminalSize = TerminalSize { rows: 7, cols: 40 };
        const MULTIPART: TerminalSize = TerminalSize { rows: 7, cols: 80 };

        fn queue_event(fixture: &mut DeliveryFixture, director: &Director) -> RuntimeEventRecord {
            let binding = director.session.binding(&fixture.conn).unwrap().unwrap();
            let spec = Fixture::spec(&fixture.conn, binding.fleet_id, fixture.to, fixture.from);
            let run = create_run(&mut fixture.conn, &spec).unwrap();
            fixture.conn.execute(
                "UPDATE member_runs SET status='running',owner_kind='runner',owner_epoch=2 WHERE run_id=?1",
                [run.run_id],
            ).unwrap();
            fixture
                .conn
                .execute(
                    "INSERT INTO sqlite_sequence(name,seq) VALUES('member_runtime_events',?1)",
                    [i64::MAX - 1],
                )
                .unwrap();
            let run = storage::get_run(&fixture.conn, run.run_id).unwrap();
            let transition = opening(run.run_id, 1, 1, metadata());
            storage::persist_transition(
                &mut fixture.conn,
                &run.owner(),
                &transition,
                PersistenceMode::Live,
            )
            .unwrap()
            .0
        }

        fn repaint(fixture: &mut DeliveryFixture, size: TerminalSize, text: &str) {
            fixture
                .io
                .pty
                .output
                .chunks
                .push_back(codex_composer_frame(size, text));
        }

        #[test]
        fn a_bound_event_waits_for_one_literal_while_identical_ordinary_bytes_split() {
            with_delivery(|fixture, director| {
                let event = queue_event(fixture, director);
                assert_eq!(event.event_id, i64::MAX);
                let id = event.message_id.unwrap();
                let bound = broker::get_message(&fixture.conn, id).unwrap();
                let body = &bound.text;
                assert_eq!(*body, event.payload_json.to_string());
                let ordinary = fixture.send(body);
                assert_eq!(ordinary.text, *body);

                let io = &mut fixture.io;
                io.transport.resize(&mut io.pty, NARROW).unwrap();
                repaint(fixture, NARROW, "");
                fixture.step(director, None, 0).unwrap();
                let preview = Preview::inspect(
                    &director.detector,
                    ComposerSource::Director(director.pty_capability),
                    fixture.io.transport.snapshot(),
                    false,
                )
                .unwrap();
                assert!(preview.verified_empty());
                assert!(preview.inspection.notification().unwrap().admission);
                assert!(fixture.io.pty.written.is_empty());
                assert_eq!(fixture.read(&bound), bound);
                assert_eq!(fixture.read(&ordinary), ordinary);
                assert_eq!(reservation(&fixture.conn, id), (0, 0, None));

                let io = &mut fixture.io;
                io.transport.resize(&mut io.pty, SIZE).unwrap();
                fixture.step(director, Some(""), 250).unwrap();
                let literal = format!(
                    "[cafleet #{id} from #{}] resume your work if something was running | body: \
                    {{\"event_id\":{},\"run_id\":{},\"member_id\":{},\"fleet_id\":{},\"director_member_id\":{},\"kind\":\"interaction_opened\"}}",
                    fixture.from,
                    event.event_id,
                    event.run_id,
                    fixture.from,
                    event.payload_json["fleet_id"],
                    fixture.to,
                );
                assert_eq!(
                    fixture.io.pty.written,
                    format!("\x1b[200~{literal}\x1b[201~").as_bytes()
                );
                assert_eq!(fixture.read(&bound).status, Sent);
                assert_eq!(fixture.read(&bound).text, *body);
                assert_eq!(
                    storage::get_event(&fixture.conn, event.event_id)
                        .unwrap()
                        .event,
                    event
                );

                let io = &mut fixture.io;
                io.transport.resize(&mut io.pty, MULTIPART).unwrap();
                let mut consumed = io.pty.written.len();
                let mut reassembled = String::new();
                let mut total = None;
                for index in 1..=body.len() {
                    repaint(fixture, MULTIPART, "reviewed");
                    fixture.step(director, None, 50).unwrap();
                    fixture.io.terminal.chunks.push_back(b"\r".to_vec());
                    fixture.step(director, None, 50).unwrap();
                    assert_eq!(&fixture.io.pty.written[consumed..], b"\r");
                    consumed += 1;

                    repaint(fixture, MULTIPART, "");
                    for _ in 0..8 {
                        fixture.step(director, None, 250).unwrap();
                        if fixture.io.pty.written.len() > consumed {
                            break;
                        }
                    }
                    let part = std::str::from_utf8(&fixture.io.pty.written[consumed..]).unwrap();
                    let part = part
                        .strip_prefix("\x1b[200~")
                        .unwrap()
                        .strip_suffix("\x1b[201~")
                        .unwrap();
                    let (payload, ordinal, count) = multipart_payload(part, &ordinary);
                    assert_eq!(ordinal, index);
                    assert_eq!(*total.get_or_insert(count), count);
                    reassembled.push_str(payload);
                    consumed = fixture.io.pty.written.len();
                    if ordinal == count {
                        let wide = TerminalSize {
                            cols: 560,
                            ..MULTIPART
                        };
                        let frame = codex_composer_frame(wide, part);
                        let io = &mut fixture.io;
                        io.transport.resize(&mut io.pty, wide).unwrap();
                        io.pty.output.chunks.push_back(frame);
                        fixture.step(director, None, 50).unwrap();
                        assert_eq!(&fixture.io.pty.written[consumed..], b"\r");
                        break;
                    }
                }
                assert_eq!(reassembled, *body);
                assert_eq!(fixture.read(&ordinary).status, Sent);
            });
        }

        #[test]
        fn failed_or_invalid_association_holds_the_head_without_reservation_or_writes() {
            for failure in [
                "read denied",
                "stored bytes differ",
                "different database instance",
            ] {
                with_delivery(|fixture, director| {
                    let event = queue_event(fixture, director);
                    let id = event.message_id.unwrap();
                    if failure == "stored bytes differ" {
                        fixture
                            .conn
                            .execute(
                                "UPDATE messages SET text=text || ' ' WHERE message_id=?1",
                                [id],
                            )
                            .unwrap();
                    }
                    if failure == "different database instance" {
                        let selected = storage::database_identity(&fixture.conn).unwrap();
                        let instance_id = "0".repeat(32);
                        let instance_id = if selected["instance_id"] == instance_id {
                            "1".repeat(32)
                        } else {
                            instance_id
                        };
                        assert_eq!(
                            fixture.conn.execute(
                                "UPDATE member_runs SET database_identity_json=json_set(database_identity_json, '$.instance_id', ?1) WHERE run_id=?2",
                                rusqlite::params![instance_id, event.run_id],
                            ).unwrap(),
                            1
                        );
                        let historical = storage::get_event(&fixture.conn, event.event_id).unwrap();
                        assert_eq!(historical.event, event);
                    }
                    let head = broker::get_message(&fixture.conn, id).unwrap();
                    let next = fixture.send("following notification");
                    if failure == "read denied" {
                        fixture
                            .conn
                            .authorizer(Some(|context: AuthContext<'_>| match context.action {
                                AuthAction::Read {
                                    table_name: "member_runtime_events",
                                    ..
                                } => Authorization::Deny,
                                _ => Authorization::Allow,
                            }))
                            .unwrap();
                    }
                    fixture.step(director, Some(""), 0).unwrap();
                    fixture.step(director, Some(""), 250).unwrap();
                    if failure == "read denied" {
                        fixture
                            .conn
                            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
                            .unwrap();
                    }
                    assert!(fixture.io.pty.written.is_empty(), "{failure}");
                    assert_eq!(fixture.read(&head), head, "{failure}");
                    assert_eq!(fixture.read(&next), next, "{failure}");
                    for message_id in [id, next.message_id] {
                        assert_eq!(
                            reservation(&fixture.conn, message_id),
                            (0, 0, None),
                            "{failure}"
                        );
                    }
                });
            }
        }
    }

    fn with_delivery(test: impl FnOnce(&mut DeliveryFixture, &mut Director)) {
        with_bound_director(|fixture, mut director| {
            let binding = director.session.binding(&fixture.conn).unwrap().unwrap();
            fixture.from = register_member(
                &mut fixture.conn,
                binding.fleet_id,
                "worker",
                "assignment",
                &placement(None),
            )
            .unwrap()
            .member_id;
            test(fixture, &mut director);
        });
    }

    fn with_bound_director(test: impl FnOnce(&mut DeliveryFixture, Director)) {
        let dir = crate::runtime::test_support::short_tempdir();
        let mut conn = initialized_file_conn(&dir);
        let settings = Settings::new(Some(format!("sqlite:///{}", conn.path().unwrap()))).unwrap();
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        conn.busy_timeout(Duration::ZERO).unwrap();
        let clock = virtual_clock();
        let mut io = Relay::new(
            SIZE,
            clock.clone(),
            FakeInput::default(),
            FakePty::new(b"\x1b[?2004h", 32),
        )
        .unwrap();
        io.transport.set_preview_submit(b"\r");
        let agent = CodingAgent::Codex;
        let pty_capability = director_pty(agent, VERSION).unwrap();
        let director = Director::new(
            launch.session.clone(),
            settings,
            agent,
            VERSION,
            pty_capability,
            clock.now(),
        );
        let mut fixture = DeliveryFixture {
            conn,
            io,
            clock,
            from: binding.director_id,
            to: binding.director_id,
            trace: None,
            trace_turns: Vec::new(),
        };
        test(&mut fixture, director);
    }

    fn append_lifecycle_exchange(record: Value) {
        use std::io::Write;

        let directory =
            std::env::var_os("CAFLEET_DIAGNOSTIC_EVIDENCE").expect("diagnostic evidence directory");
        let mut file = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(Path::new(&directory).join("exchange.jsonl"))
            .unwrap();
        file.write_all(format!("{record}\n").as_bytes()).unwrap();
    }

    #[test]
    #[ignore = "writes observed Director namespace exchanges for Lean replay"]
    fn diagnostic_lifecycle_namespaces() {
        use crate::broker::runtime::test_support::{Fixture as RunFixture, create_run};
        use crate::db::test_support::{diagnostic_row, table_snapshot};
        use crate::runtime::artifacts::RunArtifacts;
        use crate::runtime::control::test_support::independent_frame;
        use crate::runtime::director_status::socket_path;
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;

        with_bound_director(|fixture, mut director| {
            let binding = director.session.binding(&fixture.conn).unwrap().unwrap();
            let identity = director.session.status_identity(&binding).unwrap();
            let socket = socket_path(&identity).unwrap();
            let manifest = socket.with_file_name("identity.json");
            assert!(!manifest.exists());
            let reader = Connection::open(fixture.conn.path().unwrap()).unwrap();
            let count_members = || {
                reader
                    .query_row(
                        "SELECT count(*) FROM members WHERE fleet_id=?1 AND member_id!=?2",
                        rusqlite::params![binding.fleet_id, binding.director_id],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap()
            };
            fixture.step(&mut director, Some(""), 0).unwrap();
            assert!(socket.exists());
            let initial_manifest = fs::read(&manifest).unwrap();
            let namespace_identity: Value = serde_json::from_slice(&initial_manifest).unwrap();
            assert_eq!(namespace_identity, identity.database_identity);

            for (scenario, create_member) in [
                ("director_before_members", false),
                ("first_member_same_namespace", true),
            ] {
                let ordinary_members_before = count_members();
                let member_run = if create_member {
                    let member = register_member(
                        &mut fixture.conn,
                        binding.fleet_id,
                        "first",
                        "assignment",
                        &placement(Some("%6")),
                    )
                    .unwrap()
                    .member_id;
                    let spec = RunFixture::spec(
                        &fixture.conn,
                        binding.fleet_id,
                        binding.director_id,
                        member,
                    );
                    let run = create_run(&mut fixture.conn, &spec).unwrap();
                    let artifacts = RunArtifacts::create(&mut fixture.conn, run.run_id).unwrap();
                    assert_eq!(artifacts.paths.namespace_dir, socket.parent().unwrap());
                    assert_eq!(
                        fs::read(&artifacts.paths.namespace_manifest).unwrap(),
                        initial_manifest
                    );
                    diagnostic_row(&reader, "member_runs", "run_id", run.run_id)
                } else {
                    Value::Null
                };
                let ordinary_members_after = count_members();
                let before_probe = table_snapshot(&reader, |_| true);
                let mut peer = UnixStream::connect(&socket).unwrap();
                peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                let request = independent_frame(
                    &serde_json::to_vec(&json!({
                        "op":"message_delivery_status", "identity":identity,
                    }))
                    .unwrap(),
                );
                let started = fixture.clock.now();
                peer.write_all(&request).unwrap();
                for _ in 0..3 {
                    fixture.clock.advance(Duration::from_millis(1));
                    director.service_status(fixture.clock.now());
                }
                let mut header = [0; 4];
                peer.read_exact(&mut header).unwrap();
                let length = u32::from_be_bytes(header) as usize;
                assert!((1..=8192).contains(&length));
                let mut body = vec![0; length];
                peer.read_exact(&mut body).unwrap();
                let reply = [header.as_slice(), body.as_slice()].concat();
                assert_eq!(
                    serde_json::from_slice::<Value>(&reply[4..]).unwrap()["identity"],
                    json!(identity)
                );
                assert_eq!(table_snapshot(&reader, |_| true), before_probe);
                assert_eq!(ordinary_members_before, 0);
                assert_eq!(ordinary_members_after, i64::from(create_member));
                append_lifecycle_exchange(json!({
                    "scenario": scenario, "platform": std::env::consts::OS,
                    "fleet": diagnostic_row(&reader, "fleets", "fleet_id", binding.fleet_id),
                    "director_session": diagnostic_row(&reader, "director_sessions", "fleet_id", binding.fleet_id),
                    "socket_path": socket, "namespace_identity":namespace_identity,
                    "ordinary_members_before": ordinary_members_before, "ordinary_members_after": ordinary_members_after,
                    "member_run": member_run,
                    "request": {"request_hex":crate::digest::hex(&request),"reply_hex":crate::digest::hex(&reply),
                        "elapsed_ms":fixture.clock.now().duration_since(started).as_millis()},
                }));
            }
        });
    }

    #[test]
    #[ignore = "writes an occupied Director turn with a real stalled socket for Lean replay"]
    fn diagnostic_lifecycle_stalled_client() {
        use crate::runtime::director_status::socket_path;
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;

        with_delivery(|fixture, director| {
            let message = fixture.send("stalled client");
            let literal = fixture.literal(&message);
            let frame = codex_composer_frame(SIZE, &literal);
            fixture.step(director, Some(""), 0).unwrap();
            fixture.step(director, None, 2).unwrap();
            fixture.io.pty.output.chunks.push_back(frame.clone());
            fixture.io.tick().unwrap();
            let binding = director.binding.as_ref().unwrap();
            let socket = socket_path(&director.session.status_identity(binding).unwrap()).unwrap();
            let started = fixture.clock.now() - fixture.clock.elapsed();
            let millis = |instant: Instant| instant.duration_since(started).as_millis() as u64;
            let snapshot = |fixture: &DeliveryFixture, director: &Director| {
                let mut snapshot = fixture.trace_snapshot(director);
                snapshot["matching_header"] = json!(
                    snapshot["editor"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("[cafleet #{}", message.message_id))
                );
                snapshot
            };
            let before_turn = snapshot(fixture, director);
            let occupied_due = millis(director.marker.wake(fixture.clock.now()).unwrap());
            let regular_due = millis(director.delivery.wake(fixture.clock.now()));
            assert!(occupied_due < regular_due);
            let mut timeline = Vec::new();
            let mut peer = UnixStream::connect(&socket).unwrap();
            let connected = millis(fixture.clock.now());
            timeline.push(json!({"operation":"connect", "at_ms":connected}));
            peer.set_nonblocking(true).unwrap();
            let partial = [0, 0];
            peer.write_all(&partial).unwrap();
            timeline.push(json!({"operation":"send", "at_ms":connected, "bytes_hex":crate::digest::hex(&partial)}));
            director.service_status(fixture.clock.now());
            assert_eq!(
                peer.read(&mut [0]).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            timeline.push(json!({"operation":"would_block", "at_ms":connected}));

            let before_bytes = fixture.io.pty.written.clone();
            assert_eq!(
                before_bytes,
                format!("\x1b[200~{literal}\x1b[201~").as_bytes()
            );
            fixture
                .step(director, None, occupied_due - connected)
                .unwrap();
            director.service_status(fixture.clock.now());
            let turn_at = millis(fixture.clock.now());
            let after_turn = snapshot(fixture, director);
            assert_eq!(turn_at, occupied_due);
            assert_eq!(
                fixture.io.pty.written.strip_prefix(before_bytes.as_slice()),
                Some(&b"\r"[..]),
                "{before_turn} -> {after_turn}"
            );
            timeline.push(json!({"operation":"regular_turn", "at_ms":turn_at}));
            assert_eq!(
                peer.read(&mut [0]).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            timeline.push(json!({"operation":"would_block", "at_ms":turn_at}));
            fixture
                .clock
                .set_elapsed(Duration::from_millis(connected + 100));
            director.service_status(fixture.clock.now());
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
            timeline.push(json!({"operation":"eof", "at_ms":millis(fixture.clock.now())}));
            append_lifecycle_exchange(json!({
                "scenario":"stalled_client_through_occupied_deadline", "platform":std::env::consts::OS,
                "timeline":timeline, "regular_deadline_ms":regular_due,"occupied_deadline_ms":occupied_due,
                "editor_frame_hex":crate::digest::hex(&frame), "editor_before":before_turn, "editor_after":after_turn,
                "child_bytes_before":crate::digest::hex(&before_bytes),
                "child_bytes_after":crate::digest::hex(&fixture.io.pty.written),
            }));
        });
    }

    #[test]
    #[ignore = "writes unchanged Director attachment observations for Lean replay"]
    fn diagnostic_lifecycle_unchanged_attachment() {
        use crate::db::test_support::diagnostic_row;
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        use std::sync::Mutex;

        with_bound_director(|fixture, director| {
            let binding = director.session.binding(&fixture.conn).unwrap().unwrap();
            let identity = director.session.status_identity(&binding).unwrap();
            let native = ProcessIdentity {
                pid: identity.native_pid,
                start_identity: identity.native_start_identity,
            };
            let selected = director.settings.database_url.clone();
            let reader = Connection::open(fixture.conn.path().unwrap()).unwrap();
            let database = crate::broker::runtime::database_identity(&reader).unwrap();
            let attachment = || {
                json!({
                    "director_session":diagnostic_row(&reader, "director_sessions", "fleet_id", binding.fleet_id),
                    "placement":diagnostic_row(&reader, "member_placements", "member_id", binding.director_id),
                    "fleet":diagnostic_row(&reader, "fleets", "fleet_id", binding.fleet_id),
                })
            };
            let before = attachment();
            let mut conn = crate::db::connect(&selected).unwrap();
            let observed = Arc::new(Mutex::new(Vec::new()));
            let statements = observed.clone();
            conn.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(statement, _) = event {
                        statements
                            .lock()
                            .unwrap()
                            .push(statement.expanded_sql().unwrap());
                    }
                }),
            )
            .unwrap();
            let mut delivery = Some((director, conn));
            let mut requests = Vec::new();
            for _ in 0..2 {
                fixture
                    .io
                    .pty
                    .output
                    .chunks
                    .push_back(codex_composer_frame(SIZE, ""));
                fixture
                    .io
                    .attach_after_probe(
                        &native,
                        &FixtureProcessTable::new(std::process::id().into()),
                        Some(selected.clone()),
                        (CodingAgent::Codex, VERSION),
                        database.clone(),
                        &mut delivery,
                    )
                    .unwrap();
                let phase = std::mem::take(&mut *observed.lock().unwrap());
                assert!(!phase.is_empty());
                assert!(
                    phase.iter().all(|sql| {
                        matches!(
                            sql.trim(),
                            "PRAGMA schema_version" | "PRAGMA application_id"
                        ) || sql.trim_start().starts_with("SELECT")
                    }),
                    "{phase:?}"
                );
                requests.push(phase);
            }
            let after = attachment();
            assert_eq!(requests[0], requests[1]);
            assert_eq!(before, after);
            assert!(fixture.io.pty.written.is_empty());
            append_lifecycle_exchange(json!({
                "scenario":"unchanged_attachment", "platform":std::env::consts::OS,
                "selected_database":database, "attachment_before":before, "attachment_after":after,
                "requests":requests.into_iter().flatten().collect::<Vec<_>>(),
            }));
        });
    }

    #[test]
    fn director_admits_on_release_and_preserves_the_regular_inbox_deadline() {
        with_delivery(|fixture, director| {
            let first = fixture.send("first");
            let second = fixture.send("second");
            fixture.start_trace("draft_release", &first);
            let a = fixture.literal(&first);
            let b = fixture.literal(&second);
            let staged = format!("\x1b[200~{a}\x1b[201~");
            fixture.step(director, Some(""), 0).unwrap();
            let sent = fixture.read(&first);
            assert_eq!(sent.status, Sent);
            assert_eq!(sent.status_timestamp, fixture.clock.wall_stamp());
            assert_eq!(fixture.read(&second), second);
            assert_eq!(fixture.io.pty.written, staged.as_bytes());

            fixture.io.resize.store(true, Ordering::Release);
            fixture.step(director, Some(&a), 2).unwrap();
            assert_eq!(fixture.io.pty.written, staged.as_bytes());
            fixture.io.resize.store(false, Ordering::Release);
            fixture.step(director, None, 50).unwrap();
            assert_eq!(fixture.io.pty.written, format!("{staged}\r").as_bytes());
            fixture.step(director, Some(""), 50).unwrap();
            let both = format!("{staged}\r\x1b[200~{b}\x1b[201~");
            assert_eq!(fixture.io.pty.written, both.as_bytes());
            assert_eq!(fixture.read(&first), sent);
            assert_eq!(fixture.read(&second).status, Sent);

            fixture.step(director, Some(&b), 50).unwrap();
            fixture.step(director, Some(""), 50).unwrap();
            let third = fixture.send("third");
            fixture.step(director, None, 47).unwrap();
            assert_eq!(fixture.read(&third), third);
            assert_eq!(fixture.io.pty.written, format!("{both}\r").as_bytes());
            fixture.step(director, None, 1).unwrap();
            let c = fixture.literal(&third);
            assert_eq!(
                fixture.io.pty.written,
                format!("{both}\r\x1b[200~{c}\x1b[201~").as_bytes()
            );
            assert_eq!(fixture.read(&third).status, Sent);
            let turns = fixture.trace_turns.clone();
            fixture.observe("turn_deadlines", json!(turns));
            fixture.observe(
                "editor_frame",
                json!(turns.iter().map(|turn| &turn["after"]).collect::<Vec<_>>()),
            );
            fixture.observe("later_row_identity", json!({
                "second":fixture.read(&second).message_id, "third":fixture.read(&third).message_id,
                "original_second":second.message_id,"original_third":third.message_id,
            }));
            for scenario in [
                "draft_release",
                "empty_queue_release",
                "first_occupied_inspection",
            ] {
                fixture.finish_trace_as(scenario, &["turn_deadlines", "editor_frame"]);
            }
            fixture.finish_trace_as("later_queued_rows", &["later_row_identity"]);
        });
    }

    #[test]
    fn director_paired_busy_reconciliation_records_the_native_boundary() {
        use crate::runtime::preview::test_support::{
            BusyTrace, advance_wall_on_next_commit, multipart_payload, retained_busy_account,
        };

        for (branch, multipart) in [("untouched_draft", false), ("submitted_intermediate", true)] {
            with_delivery(|fixture, director| {
                let body = if multipart {
                    "word ".repeat(800)
                } else {
                    "first".into()
                };
                let head = fixture.send(&body);
                let id = head.message_id;
                let mut trace = BusyTrace::new(
                    "director",
                    branch,
                    fixture.clock.clone(),
                    &mut fixture.conn,
                    &head,
                );
                fixture.io.pty.busy_tape = Some(trace.tape());
                let reader = fixture.hold_traced_reader_at_paste(id, Some(trace.tape()));
                advance_wall_on_next_commit(&mut fixture.conn, fixture.clock.clone());
                let tick = |fixture: &mut DeliveryFixture,
                            director: &mut Director,
                            trace: &mut BusyTrace,
                            text: Option<&str>,
                            millis| {
                    let now = fixture.clock.now() + Duration::from_millis(millis);
                    let regular = director.delivery.wake(now);
                    let before = director.delivery.pending();
                    let start = trace.begin_turn(now);
                    fixture.step(director, text, millis).unwrap();
                    let after = director.delivery.pending();
                    if let Some(account) = retained_busy_account(&director.delivery) {
                        trace.retain(account);
                    }
                    let empty = Preview::inspect(
                        &director.detector,
                        ComposerSource::Director(director.pty_capability),
                        fixture.io.transport.snapshot(),
                        director.marker.busy(),
                    )
                    .unwrap()
                    .verified_empty();
                    trace.observe_turn(
                        start,
                        now,
                        regular,
                        (&fixture.io.transport, empty),
                        (before, after),
                        &fixture.conn,
                    );
                };
                for attempt in 0..6 {
                    tick(
                        fixture,
                        director,
                        &mut trace,
                        Some(""),
                        if attempt == 0 { 0 } else { 250 },
                    );
                    if director.delivery.pending() {
                        break;
                    }
                }
                assert!(director.delivery.pending(), "{branch}");
                fixture.conn.commit_hook(None::<fn() -> bool>).unwrap();
                let framed = String::from_utf8(fixture.io.pty.written.clone()).unwrap();
                let literal = framed
                    .strip_prefix("\x1b[200~")
                    .unwrap()
                    .strip_suffix("\x1b[201~")
                    .unwrap();
                if multipart {
                    assert_eq!(multipart_payload(literal, &head).1, 1);
                } else {
                    assert_eq!(literal, fixture.literal(&head));
                }
                tick(fixture, director, &mut trace, Some(literal), 40);
                if multipart {
                    fixture.io.pty.trace_human_enter = true;
                    fixture.io.terminal.chunks.push_back(b"\r".to_vec());
                    tick(fixture, director, &mut trace, None, 50);
                    tick(fixture, director, &mut trace, Some(literal), 0);
                    let header =
                        crate::runtime::marker::notification_header(id, head.from_member_id);
                    assert!(
                        fixture
                            .io
                            .transport
                            .snapshot()
                            .view()
                            .contents()
                            .contains(&header)
                    );
                    let (_, watermark) = fixture.io.transport.verified_manual_submit().unwrap();
                    tick(fixture, director, &mut trace, Some(""), 50);
                    assert!(fixture.io.transport.screen_seq() > watermark);
                    assert!(
                        !fixture
                            .io
                            .transport
                            .snapshot()
                            .view()
                            .contents()
                            .contains(&header)
                    );
                } else {
                    tick(fixture, director, &mut trace, None, 100);
                }
                let pending_bytes = fixture.io.pty.written.clone();
                let expected = if multipart {
                    format!("{framed}\r")
                } else {
                    framed
                };
                assert_eq!(pending_bytes, expected.as_bytes(), "{branch}");
                tick(fixture, director, &mut trace, None, 250);
                tick(fixture, director, &mut trace, None, 250);
                assert!(director.delivery.pending(), "{branch}");
                assert_eq!(fixture.read(&head), head);
                assert_eq!(fixture.io.pty.written, pending_bytes, "{branch}");
                trace.before_release(&reader);
                tick(fixture, director, &mut trace, None, 250);
                assert!(!director.delivery.pending(), "{branch}");
                assert_eq!(fixture.io.pty.written, pending_bytes, "{branch}");
                trace.after_settlement(&fixture.conn);
                if multipart {
                    assert_eq!(reservation(&fixture.conn, id).1, 1);
                    for _ in 0..5 {
                        tick(fixture, director, &mut trace, None, 50);
                        if fixture.io.pty.written.len() > pending_bytes.len() {
                            break;
                        }
                    }
                    let continuation =
                        std::str::from_utf8(&fixture.io.pty.written[pending_bytes.len()..])
                            .unwrap();
                    let literal = continuation
                        .strip_prefix("\x1b[200~")
                        .unwrap()
                        .strip_suffix("\x1b[201~")
                        .unwrap();
                    assert_eq!(multipart_payload(literal, &head).1, 2);
                } else {
                    assert_eq!(fixture.read(&head).status, Sent);
                }
                trace.finish(&fixture.io.pty.written);
            });
        }
    }

    #[test]
    fn director_reconciles_a_complete_paste_without_resubmitting_the_manual_enter() {
        with_delivery(|fixture, director| {
            let first = fixture.send("first");
            let next = fixture.send("next");
            fixture.start_trace("visible_header_after_manual_enter", &first);
            let literal = fixture.literal(&first);
            let frame = format!("\x1b[200~{literal}\x1b[201~");
            let id = first.message_id;
            let reader = fixture.hold_reader_at_paste(id);

            fixture.step(director, Some(""), 0).unwrap();
            let completed_at = fixture.clock.wall_stamp();
            assert_eq!(fixture.io.pty.written, frame.as_bytes());
            assert_eq!(fixture.read(&first), first);
            let reserved = reservation(&reader, id);
            assert_eq!(reservation(&fixture.conn, id), reserved);
            assert_ne!(reserved.2.as_deref(), Some(completed_at.as_str()));

            fixture.step(director, Some(&literal), 40).unwrap();
            fixture.io.pty.trace_human_enter = fixture.trace.is_some();
            fixture.io.terminal.chunks.push_back(b"\r".to_vec());
            fixture.step(director, None, 50).unwrap();
            let submitted = format!("{frame}\r");
            assert_eq!(fixture.io.pty.written, submitted.as_bytes());
            fixture.step(director, Some(&literal), 150).unwrap();
            assert_eq!(fixture.io.pty.written, submitted.as_bytes());
            assert_eq!(fixture.read(&first), first);
            assert_eq!(fixture.read(&next), next);
            assert_eq!(reservation(&fixture.conn, id), reserved);

            reader.execute_batch("ROLLBACK").unwrap();
            fixture.step(director, None, 250).unwrap();
            let mut sent = first;
            sent.status = Sent;
            sent.status_timestamp = completed_at;
            assert_eq!(fixture.read(&sent), sent);
            assert_eq!(reservation(&fixture.conn, id), (0, 0, None));
            assert_eq!(fixture.io.pty.written, submitted.as_bytes());
            fixture.step(director, Some(&literal), 50).unwrap();
            assert_eq!(fixture.io.pty.written, submitted.as_bytes());
            fixture.step(director, Some(""), 50).unwrap();
            let successor = fixture.literal(&next);
            assert_eq!(
                fixture.io.pty.written,
                format!("{submitted}\x1b[200~{successor}\x1b[201~").as_bytes()
            );
            assert_eq!(fixture.read(&next).status, Sent);
            fixture.observe("manual_submission", json!(fixture.trace_turns));
            fixture.observe(
                "editor_frame",
                json!(
                    fixture
                        .trace_turns
                        .iter()
                        .map(|turn| &turn["after"])
                        .collect::<Vec<_>>()
                ),
            );
            fixture.finish_trace_as(
                "visible_header_after_manual_enter",
                &["manual_submission", "editor_frame"],
            );
        });
    }

    #[test]
    fn director_resolves_accounting_when_the_coincident_occupied_drain_times_out() {
        for (name, detach) in [("recover the reservation", false), ("lose the owner", true)] {
            with_delivery(|fixture, director| {
                let first = fixture.send("first");
                let next = fixture.send("next");
                fixture.start_trace(
                    if detach {
                        "owner_mismatch"
                    } else {
                        "coincident_deadlines"
                    },
                    &first,
                );
                let literal = fixture.literal(&first);
                let frame = format!("\x1b[200~{literal}\x1b[201~");
                let id = first.message_id;
                let reader = fixture.hold_reader_at_paste(id);
                fixture.step(director, Some(""), 0).unwrap();
                let completed_at = fixture.clock.wall_stamp();
                let reserved = reservation(&reader, id);
                assert_eq!(fixture.read(&first), first, "{name}");
                assert_eq!(fixture.io.pty.written, frame.as_bytes(), "{name}");
                assert_eq!(director.delivery_sample().1, "accounting_pending", "{name}");
                reader.execute_batch("ROLLBACK").unwrap();
                let binding = director.binding.clone().unwrap();
                if detach {
                    fixture.detach_binding(binding.fleet_id);
                }

                fixture.clock.advance(Duration::from_millis(240));
                let now = fixture.clock.now();
                fixture
                    .io
                    .pty
                    .output
                    .chunks
                    .push_back(codex_composer_frame(SIZE, &literal));
                let clock = fixture.clock.clone();
                fixture.io.pty.output.after_read = Some(Box::new(move || {
                    clock.advance(Duration::from_millis(200));
                }));
                let result = director.turn(&mut fixture.io, &mut fixture.conn, now);
                if let Some(trace) = &fixture.trace {
                    trace.request(
                        "director_turn",
                        json!({"after":fixture.trace_snapshot(director)}),
                    );
                }
                assert_eq!(
                    fixture.clock.now() - now,
                    Duration::from_millis(200),
                    "{name}"
                );
                assert_eq!(fixture.io.pty.written, frame.as_bytes(), "{name}");
                assert_eq!(fixture.read(&next), next, "{name}");
                if detach {
                    assert_eq!(director.delivery_sample().1, "fenced", "{name}");
                    assert_eq!(director.delivery_sample().2, Some(id), "{name}");
                    assert_eq!(fixture.read(&first), first, "{name}");
                    assert_eq!(reservation(&fixture.conn, id), reserved, "{name}");
                    result.unwrap();
                    fixture
                        .conn
                        .execute(
                            "UPDATE director_sessions SET fleet_id=?1 WHERE fleet_id IS NULL",
                            [binding.fleet_id],
                        )
                        .unwrap();
                    fixture.step(director, Some(&literal), 50).unwrap();
                    assert_eq!(director.delivery_sample().1, "fenced", "{name}");
                    assert_eq!(fixture.io.pty.written, frame.as_bytes(), "{name}");
                    assert_eq!(fixture.read(&first), first, "{name}");
                    assert_eq!(fixture.read(&next), next, "{name}");
                    fixture.observe("original_binding", json!({
                        "fleet_id":binding.fleet_id,"director_id":binding.director_id,
                        "pane":binding.placement.mux_pane_id,"fenced":director.delivery.fenced(),
                    }));
                    fixture.observe("transaction_phases", json!({
                        "reserved_before":reserved,
                        "retained_after":reservation(&fixture.conn, id),"autocommit":fixture.conn.is_autocommit(),
                        "sql":fixture.trace_transaction_phases(),
                    }));
                    fixture.finish_trace_as(
                        "owner_mismatch",
                        &["original_binding", "transaction_phases"],
                    );
                } else {
                    let mut sent = first;
                    sent.status = Sent;
                    sent.status_timestamp = completed_at;
                    assert_eq!(fixture.read(&sent), sent, "{name}");
                    assert_eq!(reservation(&fixture.conn, id), (0, 0, None), "{name}");
                    result.unwrap();
                    fixture.observe(
                        "turn_deadlines",
                        json!({
                            "entry_to_return_ms":(fixture.clock.now()-now).as_millis() as u64,
                            "turns":fixture.trace_turns,
                        }),
                    );
                    fixture.observe("editor_frame", fixture.trace_snapshot(director));
                    fixture.finish_trace_as(
                        "coincident_deadlines",
                        &["turn_deadlines", "editor_frame"],
                    );
                }
            });
        }
    }

    #[test]
    fn director_closes_an_interrupted_paste_before_forwarding_late_manual_input() {
        use crate::broker::MessageStatus::Uncertain;
        use std::cell::Cell;

        for (name, written_closer) in [("open literal", 0), ("partial closer", 2)] {
            with_delivery(|fixture, director| {
                let message = fixture.send("interrupted by the operator");
                let literal = fixture.literal(&message);
                let frame = format!("\x1b[200~{literal}\x1b[201~");
                let (accepted, suffix): (usize, &[u8]) = if written_closer == 0 {
                    (20, b"\x1b[201~")
                } else {
                    (frame.len() - 4, b"201~")
                };
                let manual = b"manual input";
                let ready = Rc::new(Cell::new(false));
                fixture.io.terminal.read_gate = Some(ready.clone());
                fixture.io.terminal.chunks.push_back(manual.to_vec());
                fixture.io.pty.after_next_write = Some(Box::new(move || ready.set(true)));
                fixture.io.pty.max_write = accepted;

                fixture.step(director, Some(""), 0).unwrap();
                let closed = [&frame.as_bytes()[..accepted], suffix].concat();
                assert!(fixture.io.pty.written.starts_with(&closed), "{name}");
                assert_eq!(fixture.read(&message).status, Uncertain, "{name}");

                fixture.step(director, None, 50).unwrap();
                fixture.step(director, Some(&literal), 600_001).unwrap();
                assert_eq!(
                    fixture.io.pty.written,
                    [closed.as_slice(), manual].concat(),
                    "{name}"
                );
            });
        }
    }

    #[test]
    fn director_binding_loss_disarms_enter_after_binding_restoration_and_resize() {
        for (name, elapsed) in [("inbox check", 250), ("draft transaction", 50)] {
            with_delivery(|fixture, director| {
                let first = fixture.send("first");
                let next = fixture.send("next");
                if elapsed == 250 {
                    fixture.start_trace("resize_invalidation", &first);
                }
                let literal = fixture.literal(&first);
                fixture.step(director, Some(""), 0).unwrap();
                let sent = fixture.read(&first);
                let bytes = format!("\x1b[200~{literal}\x1b[201~");
                assert_eq!(sent.status, Sent, "{name}");
                let binding = director.binding.clone().unwrap();
                fixture.detach_binding(binding.fleet_id);
                fixture.step(director, Some(&literal), elapsed).unwrap();
                assert_eq!(fixture.io.pty.written, bytes.as_bytes(), "{name}");
                assert_eq!(director.binding_available, elapsed == 250, "{name}");

                fixture
                    .conn
                    .execute(
                        "UPDATE director_sessions SET fleet_id=?1 WHERE fleet_id IS NULL",
                        [binding.fleet_id],
                    )
                    .unwrap();
                let size = TerminalSize { cols: 115, ..SIZE };
                let io = &mut fixture.io;
                io.transport.resize(&mut io.pty, size).unwrap();
                io.pty
                    .output
                    .chunks
                    .push_back(codex_composer_frame(size, &literal));
                fixture.step(director, None, 250).unwrap();
                assert_eq!(director.binding, Some(binding), "{name}");
                assert!(director.binding_available, "{name}");
                fixture.step(director, None, 1050).unwrap();
                assert_eq!(fixture.io.pty.written, bytes.as_bytes(), "{name}");
                assert_eq!(fixture.read(&first), sent, "{name}");
                assert_eq!(fixture.read(&next), next, "{name}");
                if elapsed == 250 {
                    fixture.observe("pane_resize", json!({
                        "before":[SIZE.rows,SIZE.cols],
                        "observed":fixture.io.pty.sizes.iter().map(|size| [size.rows,size.cols]).collect::<Vec<_>>(),
                    }));
                    fixture.observe(
                        "editor_frame",
                        json!(
                            fixture
                                .trace_turns
                                .iter()
                                .map(|turn| &turn["after"])
                                .collect::<Vec<_>>()
                        ),
                    );
                    fixture
                        .finish_trace_as("resize_invalidation", &["pane_resize", "editor_frame"]);

                    let io = &mut fixture.io;
                    io.transport.resize(&mut io.pty, SIZE).unwrap();
                    fixture.step(director, Some(""), 50).unwrap();
                    assert_eq!(fixture.io.pty.written, bytes.as_bytes());
                    assert_eq!(fixture.read(&next), next);
                    let recovery = "Identify the missing CAFleet message";
                    fixture
                        .io
                        .terminal
                        .chunks
                        .push_back(recovery.as_bytes().to_vec());
                    fixture.step(director, None, 50).unwrap();
                    fixture.step(director, Some(recovery), 50).unwrap();
                    fixture.io.terminal.chunks.push_back(b"\r".to_vec());
                    fixture.step(director, None, 50).unwrap();
                    assert_eq!(fixture.read(&next), next);
                    fixture.step(director, Some(""), 50).unwrap();
                    let next_literal = fixture.literal(&next);
                    assert_eq!(
                        fixture.io.pty.written,
                        format!("{bytes}{recovery}\r\x1b[200~{next_literal}\x1b[201~").as_bytes()
                    );
                    assert_eq!(fixture.read(&next).status, Sent);
                }
            });
        }
    }

    #[test]
    fn director_nonbusy_reconciliation_records_failed_accounting_authority() {
        for scenario in [
            "permanent_accounting_failure",
            "reservation_mismatch",
            "failed_zero_byte_release",
        ] {
            with_delivery(|fixture, director| {
                let head = fixture.send("head");
                let next = fixture.send("next");
                let id = head.message_id;
                fixture.start_trace(scenario, &head);
                if scenario == "failed_zero_byte_release" {
                    fixture
                        .conn
                        .execute_batch(
                            "CREATE TRIGGER reject_preview_release BEFORE UPDATE ON messages
                         WHEN OLD.preview_total>0 AND NEW.preview_total=0
                         BEGIN SELECT RAISE(ABORT,'fixture rejected release'); END",
                        )
                        .unwrap();
                    fixture.io.pty.blocked = true;
                    fixture.step(director, Some(""), 0).unwrap();
                    fixture.io.pty.blocked = false;
                    assert!(fixture.io.pty.written.is_empty());
                } else {
                    let reader = fixture.hold_reader_at_paste(id);
                    fixture.step(director, Some(""), 0).unwrap();
                    assert!(director.delivery.pending());
                    reader.execute_batch("ROLLBACK").unwrap();
                    if scenario == "reservation_mismatch" {
                        fixture.conn.execute(
                            "UPDATE messages SET preview_reserved_at='2000-01-01T00:00:00Z' WHERE message_id=?1",
                            [id],
                        ).unwrap();
                    } else {
                        fixture
                            .conn
                            .execute_batch(
                                "CREATE TRIGGER reject_preview_accounting BEFORE UPDATE ON messages
                             WHEN NEW.status_state='sent'
                             BEGIN SELECT RAISE(ABORT,'fixture rejected accounting'); END",
                            )
                            .unwrap();
                    }
                    fixture.step(director, None, 250).unwrap();
                    let expected = format!("\x1b[200~{}\x1b[201~", fixture.literal(&head));
                    assert_eq!(fixture.io.pty.written, expected.as_bytes(), "{scenario}");
                }
                assert!(director.delivery.fenced(), "{scenario}");
                assert_eq!(fixture.read(&head), head, "{scenario}");
                assert_eq!(fixture.read(&next), next, "{scenario}");
                let pinned = reservation(&fixture.conn, id);
                assert_eq!((pinned.0, pinned.1), (1, 0), "{scenario}");
                assert!(pinned.2.is_some(), "{scenario}");
                fixture.observe("transaction_phases", json!({
                    "retained":pinned, "autocommit":fixture.conn.is_autocommit(), "turns":fixture.trace_turns,
                    "sql":fixture.trace_transaction_phases(),
                }));
                fixture.observe(
                    "original_binding",
                    fixture.trace_snapshot(director)["binding"].clone(),
                );
                let fields = if scenario == "reservation_mismatch" {
                    &["original_binding", "transaction_phases"][..]
                } else {
                    &["transaction_phases"][..]
                };
                fixture.finish_trace_as(scenario, fields);
            });
        }
    }

    #[test]
    fn director_nonbusy_reconciliation_forwards_outer_input_before_preview() {
        with_delivery(|fixture, director| {
            let head = fixture.send("first");
            let literal = fixture.literal(&head);
            fixture.start_trace("observation_invalidation", &head);
            fixture.io.pty.trace_human_enter = fixture.trace.is_some();
            fixture.io.terminal.chunks.push_back(b"\r".to_vec());
            fixture.step(director, None, 0).unwrap();
            assert_eq!(fixture.io.pty.written, b"\r");
            assert_eq!(fixture.read(&head), head);
            for _ in 0..3 {
                fixture.step(director, Some(""), 250).unwrap();
                if fixture.read(&head).status == Sent {
                    break;
                }
            }
            assert_eq!(fixture.read(&head).status, Sent);
            assert_eq!(
                fixture.io.pty.written,
                format!("\r\x1b[200~{literal}\x1b[201~").as_bytes()
            );
            fixture.observe("turn_deadlines", json!(fixture.trace_turns));
            fixture.observe(
                "observation_health",
                json!(
                    fixture
                        .trace_turns
                        .iter()
                        .map(|turn| &turn["after"]["screen_current"])
                        .collect::<Vec<_>>()
                ),
            );
            fixture.observe(
                "editor_frame",
                json!(
                    fixture
                        .trace_turns
                        .iter()
                        .map(|turn| &turn["after"])
                        .collect::<Vec<_>>()
                ),
            );
            fixture.finish_trace_as(
                "observation_invalidation",
                &["observation_health", "editor_frame"],
            );
            fixture.finish_trace_as("earlier_explicit_priority", &["turn_deadlines"]);
        });
    }

    #[test]
    fn director_nonbusy_reconciliation_records_status_and_retirement() {
        use crate::broker::MessageStatus::Uncertain;
        use crate::runtime::control::test_support::{independent_frame, read_fixture_frame};
        use crate::runtime::director_status::socket_path;
        use crate::runtime::preview::test_support::advance_wall_on_next_commit;
        use std::io::Write;
        use std::os::unix::net::UnixStream;

        for removes_session in [true, false] {
            with_delivery(|fixture, director| {
                let head = fixture.send("head");
                let next = fixture.send("next");
                fixture.start_trace(
                    if removes_session {
                        "live_retirement"
                    } else {
                        "recovery_retirement"
                    },
                    &head,
                );
                let id = head.message_id;
                let reader = fixture.hold_reader_at_paste(id);
                advance_wall_on_next_commit(&mut fixture.conn, fixture.clock.clone());
                let lock_at_write = fixture.io.pty.after_next_write.take().unwrap();
                let write_clock = fixture.clock.clone();
                let attempted_at = Rc::new(std::cell::OnceCell::new());
                let observed_attempt = Rc::clone(&attempted_at);
                fixture.io.pty.after_next_write = Some(Box::new(move || {
                    observed_attempt.set(write_clock.wall_stamp()).unwrap();
                    lock_at_write();
                }));
                fixture.step(director, Some(""), 0).unwrap();
                fixture.conn.commit_hook(None::<fn() -> bool>).unwrap();
                assert!(director.delivery.pending());
                let binding = director.binding.clone().unwrap();
                if removes_session {
                    let identity = director.session.status_identity(&binding).unwrap();
                    if director.status.is_none() {
                        director.status = Some(StatusEndpoint::bind(identity.clone()).unwrap());
                    }
                    let request_body = json!({"identity":identity,"op":"message_delivery_status"});
                    let request_frame =
                        independent_frame(&serde_json::to_vec(&request_body).unwrap());
                    let mut peer = UnixStream::connect(socket_path(&identity).unwrap()).unwrap();
                    peer.write_all(&request_frame).unwrap();
                    let request: Value = serde_json::from_slice(&request_frame[4..]).unwrap();
                    if let Some(trace) = &fixture.trace {
                        trace.request("message_delivery_status", request.clone());
                    }
                    let reply_frame = std::thread::scope(|scope| {
                        let client = scope.spawn(move || read_fixture_frame(&mut peer));
                        while !client.is_finished() {
                            director.service_status(fixture.clock.now());
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        client.join().unwrap()
                    });
                    let reply: Value = serde_json::from_slice(&reply_frame[4..]).unwrap();
                    assert_eq!(
                        reply,
                        json!({
                            "op":"message_delivery_status",
                            "identity":identity,
                            "delivery_state":"held",
                            "reason":"accounting_pending",
                            "message_id":id,
                        })
                    );
                    fixture.observe(
                        "probe_request_and_reply",
                        json!({"request":request,"reply":reply}),
                    );
                    fixture.observe("observation_health", fixture.trace_snapshot(director));
                    fixture.finish_trace_as(
                        "live_probes_while_pending",
                        &["probe_request_and_reply", "observation_health"],
                    );
                }
                reader.execute_batch("ROLLBACK").unwrap();
                let reserved = reservation(&fixture.conn, id);
                let reserved_at = reserved.2.as_deref().unwrap();
                let attempted_at = attempted_at.get().unwrap().as_str();
                assert!(reserved_at < attempted_at);
                let rows_at_retirement = ReconciliationTrace::rows(&fixture.conn);
                if removes_session {
                    let attempt = director.delivery.director_retirement(&director.session);
                    assert_eq!(attempt.unwrap().1.attempted_at, attempted_at);
                    director
                        .session
                        .remove_with_preview(&fixture.conn, attempt)
                        .unwrap();
                } else {
                    crate::cli::fleet::delete_fleet(
                        &mut fixture.conn,
                        &director.settings,
                        binding.fleet_id,
                        Deadline::new(),
                    )
                    .unwrap();
                }
                let retired = fixture.read(&head);
                assert_eq!(retired.status, Uncertain);
                assert_eq!(
                    retired.status_timestamp,
                    if removes_session {
                        attempted_at
                    } else {
                        reserved_at
                    }
                );
                assert_eq!(fixture.read(&next), next);
                assert_eq!(reservation(&fixture.conn, id), (0, 0, None));
                fixture.observe("original_binding", json!({
                    "fleet_id":binding.fleet_id,"director_id":binding.director_id,"pane":binding.placement.mux_pane_id,
                }));
                fixture.observe("retirement_timestamps", json!({
                    "reserved_at":reserved_at, "attempted_at":removes_session.then_some(attempted_at),
                    "status_timestamp":retired.status_timestamp, "rows_at_retirement":rows_at_retirement,
                }));
                fixture.finish_trace_as(
                    if removes_session {
                        "live_retirement"
                    } else {
                        "recovery_retirement"
                    },
                    &["original_binding", "retirement_timestamps"],
                );
            });
        }
    }

    #[test]
    fn director_nonbusy_reconciliation_keeps_frozen_parts_across_manual_clearance() {
        use crate::runtime::preview::test_support::{multipart_payload, retained_busy_account};

        with_delivery(|fixture, director| {
            let head = fixture.send(&"word ".repeat(800));
            fixture.start_trace("frozen_multipart", &head);
            let reader = fixture.hold_reader_at_paste(head.message_id);
            fixture.step(director, Some(""), 0).unwrap();
            let first = String::from_utf8(fixture.io.pty.written.clone()).unwrap();
            let literal = first
                .strip_prefix("\x1b[200~")
                .unwrap()
                .strip_suffix("\x1b[201~")
                .unwrap();
            assert_eq!(multipart_payload(literal, &head).1, 1);
            let frozen = retained_busy_account(&director.delivery)
                .and_then(|(_, _, next)| next)
                .expect("pending multipart retains the next part");
            fixture.step(director, Some(literal), 40).unwrap();
            fixture.io.pty.trace_human_enter = fixture.trace.is_some();
            fixture.io.terminal.chunks.push_back(b"\r".to_vec());
            fixture.step(director, None, 50).unwrap();
            assert_eq!(fixture.io.pty.written, format!("{first}\r").as_bytes());
            assert!(fixture.io.transport.verified_manual_submit().is_some());
            fixture.step(director, Some("draft"), 50).unwrap();
            let redraw = fixture.trace_snapshot(director);
            fixture.step(director, Some(""), 50).unwrap();
            reader.execute_batch("ROLLBACK").unwrap();
            fixture.step(director, None, 250).unwrap();
            for _ in 0..4 {
                if fixture.io.pty.written.len() > first.len() + 1 {
                    break;
                }
                fixture.step(director, None, 50).unwrap();
            }
            let output = std::str::from_utf8(&fixture.io.pty.written).unwrap();
            let continuation = output.strip_prefix(&format!("{first}\r")).unwrap();
            let part = continuation
                .strip_prefix("\x1b[200~")
                .unwrap()
                .strip_suffix("\x1b[201~")
                .unwrap();
            assert_eq!(
                crate::digest::hex(part.strip_prefix(' ').unwrap_or(part).as_bytes()),
                frozen
            );
            fixture.observe(
                "frozen_parts",
                json!({"first":literal,"next":frozen,"accepted_next":continuation}),
            );
            fixture.observe(
                "editor_frame",
                json!({"redraw":redraw,"turns":fixture.trace_turns}),
            );
            fixture.observe("manual_submission", json!(fixture.trace_turns));
            fixture.finish_trace_as("frozen_multipart", &["frozen_parts", "editor_frame"]);
            fixture.finish_trace_as(
                "manual_clearance_with_draft_redraw",
                &["manual_submission", "editor_frame"],
            );
        });
    }
}
