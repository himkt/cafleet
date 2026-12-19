use super::director_session::{Binding, Sample, Session, launch_ancestry};
use super::marker::Marker;
use super::preview::{Delivery, MessagePty, Preview, PreviewSchedule};
use super::service::SignalGuards;
use super::*;
use crate::coding_agent::catalog::DirectorPty;
use crate::coding_agent::detector::ComposerSource;
use crate::coding_agent::{CodingAgent, ComposerOperation, Detector, ProfileCatalog};
use crate::config::{Settings, process_env};
use crate::db::{database_exists, invocation_connection};
use crate::multiplexer::{MuxBackend, caller};
use crate::pane_lock::PaneLock;
use crate::time::{Clock, Deadline, SystemClock};
use cafleet_terminal::attached::{self, AttachedTerminal};
use rusqlite::Connection;
use std::path::Path;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

fn director_candidate(argv: &[String]) -> Option<CodingAgent> {
    match argv {
        [command] if command == "claude" => Some(CodingAgent::Claude),
        [command, mode, ..] if command == "codex" && mode == "--no-daemon" => {
            Some(CodingAgent::Codex)
        }
        [command, frontend, mode, ..]
            if command == "opencode" && frontend == "mini" && mode == "--standalone" =>
        {
            Some(CodingAgent::Opencode)
        }
        _ => None,
    }
}

fn director_profile(agent: CodingAgent, version: &str) -> Result<&'static DirectorPty> {
    ProfileCatalog::bundled()
        .director_pty(agent, version)
        .ok_or_else(|| {
            error(format!(
                "Director delivery unavailable for {} {version}; select a frontend and version covered by the installed CAFleet release",
                agent.name()
            ))
        })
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
    let cwd = std::env::current_dir().map_err(io_error)?;
    let executable = system::resolve_launch_executable(command, &cwd)?;
    let executable_arg = executable
        .to_str()
        .ok_or_else(|| error("native executable path is not UTF-8"))?;
    let ancestry = launch_ancestry(table)?;
    let candidate = director_candidate(&argv);
    argv[0] = executable_arg.into();

    let terminal = AttachedTerminal::new(&std::io::stdin()).map_err(io_error)?;
    let clock = Arc::new(SystemClock);
    let mut attachment = match candidate {
        Some(agent) => DirectorAttachment::prepare(
            database_url,
            &executable,
            &ancestry,
            table,
            agent,
            clock.as_ref(),
        )?,
        None => None,
    };
    let result = (|| {
        let initial_size = terminal.size().map_err(io_error)?.into();
        let mut relay = Relay::prepare(initial_size, clock, terminal)?;
        let _signals = SignalGuards::new(relay.terminate.clone(), relay.resize.clone())?;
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
            match &mut attachment {
                Some(attachment) => attachment.serve(&mut relay, &child),
                None => relay.serve(|_, _| Ok(())),
            }
        })();
        CafleetError::merge_cleanup(result, relay.shutdown())
    })();
    if let Some(attachment) = attachment
        && let Err(cause) = attachment.session.remove(&attachment.conn)
    {
        eprintln!("Director session cleanup failed: {cause}");
    }
    result
}

struct DirectorAttachment {
    session: Session,
    conn: Connection,
    settings: Settings,
    agent: CodingAgent,
    version: String,
    profile: &'static DirectorPty,
}

impl DirectorAttachment {
    fn prepare(
        database_url: Option<String>,
        executable: &Path,
        ancestry: &caller::Ancestry,
        table: &dyn ProcessTable,
        agent: CodingAgent,
        clock: &dyn Clock,
    ) -> Result<Option<Self>> {
        let tmux = process_env("TMUX")?.filter(|value| !value.is_empty());
        let herdr = process_env("HERDR_ENV")?.filter(|value| !value.is_empty());
        if tmux.is_none() && herdr.is_none() {
            eprintln!(
                "Director attachment unavailable outside a multiplexer; running terminal relay only."
            );
            return Ok(None);
        }
        MuxBackend::detect(|name| match name {
            "TMUX" => tmux.clone(),
            "HERDR_ENV" => herdr.clone(),
            _ => unreachable!("multiplexer detection reads its own markers"),
        })?;

        let settings = Settings::new(database_url)?;
        if !settings.database_url_explicit && !database_exists(&settings.database_url)? {
            eprintln!(
                "Director attachment unavailable because the default database is absent; run 'cafleet setup'. Running terminal relay only."
            );
            return Ok(None);
        }
        let conn = invocation_connection(&settings.database_url, Deadline::new())?;
        let env = crate::multiplexer::caller_env()?;
        let (target, pane) =
            caller::verified_launch_pane(&env, Rc::new(system::SystemRunner), table, ancestry)?;
        let context = target
            .mux
            .pane_context(&pane)?
            .ok_or_else(|| error("Director pane disappeared during launch"))?;

        let version =
            agent.probe_native_version(executable, clock.now() + Duration::from_secs(3))?;
        let profile = director_profile(agent, &version)?;
        let session = Session::insert(&conn, agent, target.backend.name(), target.server, context)?;
        Ok(Some(Self {
            session,
            conn,
            settings,
            agent,
            version,
            profile,
        }))
    }

    fn serve(&mut self, relay: &mut Relay, child: &ProcessIdentity) -> Result<i32> {
        if let Err(cause) = self.session.publish_child(&self.conn, child) {
            return match relay.pty.try_wait() {
                Ok(Some(_)) => relay.serve(|_, _| Ok(())),
                Ok(None) => Err(cause),
                Err(probe) => Err(cause.with_diagnostic(format!("checking native exit: {probe}"))),
            };
        }
        self.conn.busy_timeout(Duration::ZERO)?;
        let mut director = Director::new(
            &self.session,
            &self.settings,
            self.agent,
            &self.version,
            self.profile,
            relay.clock.now(),
        );
        let plan = director
            .catalog
            .composer_plan(self.agent, ComposerOperation::Prompt)
            .expect("validated Director prompt plan");
        relay.transport.set_preview_submit(plan.submit());
        relay.serve(|io, now| director.advance(io, &mut self.conn, now))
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
                && !self.observer.failed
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

struct Director<'a> {
    session: &'a Session,
    settings: &'a Settings,
    agent: CodingAgent,
    catalog: &'a ProfileCatalog,
    profile: &'a DirectorPty,
    detector: Detector,
    binding: Option<Binding>,
    binding_available: bool,
    marker: Marker,
    preview_schedule: PreviewSchedule,
    next_sample: Instant,
    reason: &'static str,
    last_error: Option<i64>,
}

impl<'a> Director<'a> {
    fn new(
        session: &'a Session,
        settings: &'a Settings,
        agent: CodingAgent,
        version: &str,
        profile: &'a DirectorPty,
        now: Instant,
    ) -> Self {
        let catalog = ProfileCatalog::bundled();
        Self {
            session,
            settings,
            agent,
            catalog,
            profile,
            detector: Detector::new(catalog, agent, Some(version)),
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
        let staged = self.marker.message_id();
        let due = self.preview_schedule.due(now, staged.is_some());
        if due.inbox {
            self.binding_available = false;
            let tx = conn.transaction()?;
            let binding = self.session.binding(&tx)?;
            tx.commit()?;
            self.binding_available = true;
            if binding != self.binding {
                self.binding = binding;
                self.marker.cancel();
                self.last_error = None;
            }
        }
        let Some(binding) = self.binding.clone().filter(|_| self.binding_available) else {
            return Ok(());
        };
        if due.draft || (due.inbox && staged.is_none()) {
            self.drive(io, conn, &binding, now, due.inbox)?;
            if self.marker.message_id() != staged {
                self.preview_schedule.released();
            }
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
                            .catalog
                            .composer_minimum(self.agent)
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
        let Some(pane) = PaneLock::try_acquire(&self.settings.database_url, &binding.placement)?
        else {
            self.marker.reset_quiet();
            self.reason = "pane_busy";
            return Ok(());
        };
        let deadline = now + Duration::from_millis(200);
        io.drain(deadline)?;
        let preview = Preview::inspect(
            &self.detector,
            ComposerSource::Director(self.profile),
            io.transport.snapshot(),
            self.marker.busy(),
        )?;
        let plan = self
            .catalog
            .composer_plan(self.agent, ComposerOperation::Prompt)
            .expect("validated Director prompt plan");
        let session = self.session;
        let terminate = &io.terminate;
        let resize = &io.resize;
        let mut binding_lost = false;
        let (mut input, _) = io.terminal.endpoints()?;
        let report = Delivery {
            recipient: binding.director_id,
            marker: &mut self.marker,
            plan: &plan,
            framing: self.profile.literal_framing(),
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
            |literal| self.profile.plain_literal_allowed(literal),
            |tx| {
                binding_lost = session.binding(tx)?.as_ref() != Some(binding);
                Ok(!binding_lost)
            },
            || terminate.load(Ordering::Acquire),
        );
        if binding_lost {
            self.marker.cancel();
            self.binding_available = false;
        }
        let report = report?;
        pane.release()?;
        self.reason = match report.reason {
            "ready" | "composer_busy" if self.marker.busy() => "waiting_for_clear",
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
    use super::*;
    use crate::broker;
    use crate::broker::members::test_support::{placement, register_member};
    use crate::db::test_support::initialized_file_conn;
    use crate::runtime::director_session::test_support::Launch;
    use crate::runtime::service::test_support::scenario::{codex_composer_frame, screen_bytes};
    use crate::runtime::test_support::virtual_clock;
    use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty};

    #[test]
    fn director_candidate_selects_only_the_explicit_frontends() {
        use CodingAgent::*;

        for (argv, expected) in [
            (&["claude"][..], Some(Claude)),
            (&["codex", "--no-daemon", "resume", "--last"], Some(Codex)),
            (
                &["opencode", "mini", "--standalone", "--model", "go/luna"],
                Some(Opencode),
            ),
            (&["codex", "resume"], None),
            (&["codex", "resume", "--no-daemon"], None),
            (&["claude", "-p", "one prompt"], None),
            (&["opencode", "mini"], None),
            (&["opencode", "--standalone", "mini"], None),
            (&["./claude"], None),
            (&["/bin/codex", "--no-daemon"], None),
            (&["wrapper", "opencode", "mini", "--standalone"], None),
        ] {
            assert_eq!(
                director_candidate(&argv.iter().map(|arg| (*arg).into()).collect::<Vec<_>>()),
                expected,
                "{argv:?}"
            );
        }
    }

    #[test]
    fn director_inserts_a_self_send_at_the_native_caret() {
        use crate::broker::MessageStatus::{Queued, Sent};

        for (name, left, right, quiet_ms) in [
            ("start", "", "draft text", 1000),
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
                fixture.step(director, None, quiet_ms - 50).unwrap();
                assert_eq!(fixture.io.pty.written, staged.as_bytes(), "{name}");
                fixture.step(director, None, 50).unwrap();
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
            fixture.step(director, None, 999).unwrap();
            assert_eq!(fixture.io.pty.written, staged.as_bytes());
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
    fn director_startup_selects_the_exact_bundled_profile() {
        let agent = CodingAgent::Codex;
        let version = "0.177.3";
        let selected = director_profile(agent, version).unwrap();
        let bundled = ProfileCatalog::bundled()
            .director_pty(agent, version)
            .unwrap();
        assert!(std::ptr::eq(selected, bundled));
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
        tmux: bool,
    }

    impl LaunchHarness {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = format!("{}:/usr/bin:/bin", dir.path().display());
            Self {
                dir,
                path,
                tmux: false,
            }
        }

        fn stub(&self, name: &str, body: &str) -> std::path::PathBuf {
            crate::coding_agent::test_support::executable_stub(self.dir.path(), name, body)
        }

        fn tmux(&mut self, pane_pid: &str) {
            self.tmux = true;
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
            let tmux = if self.tmux {
                "/tmp/cafleet-launch-test.sock,1,0"
            } else {
                ""
            };
            outer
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
                        ("TMUX".into(), tmux.into()),
                        ("TMUX_PANE".into(), "%1".into()),
                        ("HERDR_ENV".into(), String::new()),
                    ],
                    cwd: self.dir.path().into(),
                })
                .unwrap();
            RunningLaunch {
                outer,
                output: Vec::new(),
            }
        }

        fn read(&self, name: &str) -> Vec<u8> {
            std::fs::read(self.dir.path().join(name)).unwrap()
        }
    }

    struct RunningLaunch {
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
    fn relay_only_launch_preserves_exact_argv_working_directory_and_environment() {
        let mut harness = LaunchHarness::new();
        harness.tmux("2147483647");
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
    fn an_explicit_frontend_outside_a_multiplexer_relays_without_a_probe_or_database() {
        let harness = LaunchHarness::new();
        harness.stub("codex", "printf '%s\\000' \"$@\" > argv");
        let output = harness
            .cli(&[
                "launch",
                "--database-url",
                "not-a-database-url",
                "--",
                "codex",
                "--no-daemon",
                "resume",
            ])
            .finish(0);
        assert_eq!(harness.read("argv"), b"--no-daemon\0resume\0");
        assert!(output.contains("multiplexer"), "{output}");
    }

    #[test]
    fn an_absent_default_database_leaves_the_candidate_relay_only_before_pane_verification() {
        let mut harness = LaunchHarness::new();
        harness.tmux("2147483647");
        harness.stub("codex", "printf '%s\\000' \"$@\" > argv");
        let output = harness
            .cli(&["launch", "--", "codex", "--no-daemon", "resume"])
            .finish(0);
        assert_eq!(harness.read("argv"), b"--no-daemon\0resume\0");
        assert!(output.contains("database"), "{output}");
        assert!(!harness.dir.path().join("attempts").exists());
    }

    #[test]
    fn explicit_candidate_database_and_pane_failures_precede_probe_and_spawn() {
        for (name, initialize, incompatible, expected) in [
            ("missing selected database", false, false, "database"),
            ("incompatible selected database", true, true, "incompatible"),
            ("unverified pane", true, false, "cannot verify"),
        ] {
            let mut harness = LaunchHarness::new();
            harness.tmux("2147483647");
            harness.stub("codex", "printf 'native\\n' >> attempts");
            let database = harness.dir.path().join("registry.db");
            let database_url = format!("sqlite:///{}", database.display());
            if initialize {
                let mut conn = crate::db::connect(&database_url).unwrap();
                crate::db::initialize(&mut conn, &database_url).unwrap();
                if incompatible {
                    conn.pragma_update(None, "application_id", 17).unwrap();
                }
            }
            let output = harness
                .runtime(&database_url, &["codex", "--no-daemon"])
                .finish(1);
            assert!(output.contains(expected), "{name}: {output}");
            assert!(
                output.contains("outer terminal restored"),
                "{name}: {output}"
            );
            if name == "unverified pane" {
                assert_eq!(harness.read("attempts"), b"mux\n", "{name}");
            } else {
                assert!(!harness.dir.path().join("attempts").exists(), "{name}");
            }
            assert_eq!(database.is_file(), initialize, "{name}");
        }
    }

    #[test]
    fn unsupported_or_failed_probes_stop_before_director_registration_and_spawn() {
        for (name, probe, expected) in [
            (
                "unsupported version",
                "printf 'codex-cli 0.177.4\n'",
                "0.177.4",
            ),
            ("failed probe", "exit 27", "27"),
        ] {
            let mut harness = LaunchHarness::new();
            harness.tmux("$PPID");
            let conn = initialized_file_conn(&harness.dir);
            let database_url = format!("sqlite:///{}", conn.path().unwrap());
            conn.execute_batch(
                "CREATE TRIGGER fail_early_session BEFORE INSERT ON director_sessions
                 BEGIN SELECT RAISE(ABORT, 'session inserted before verifying version'); END;",
            )
            .unwrap();
            harness.stub(
                "codex",
                &format!(
                    "if [ \"$1\" = --version ]; then\n  printf 'probe\\n' >> attempts\n  {probe}\nelse\n  printf 'spawn\\n' >> attempts\nfi"
                ),
            );
            let output = harness
                .runtime(&database_url, &["codex", "--no-daemon"])
                .finish(1);
            assert!(
                output.contains("codex") && output.contains(expected),
                "{name}: {output}"
            );
            let attempts = String::from_utf8(harness.read("attempts")).unwrap();
            let attempts = attempts.lines().collect::<Vec<_>>();
            let (probe, preflight) = attempts.split_last().unwrap();
            assert_eq!(*probe, "probe", "{name}: {attempts:?}");
            assert!(!preflight.is_empty(), "{name}: {attempts:?}");
            assert!(
                preflight.iter().all(|line| *line == "mux"),
                "{name}: {attempts:?}"
            );
            assert_eq!(director_session_count(&conn), 0, "{name}");
        }
    }

    #[test]
    fn director_child_starts_with_geometry_changed_during_the_version_probe() {
        let mut harness = LaunchHarness::new();
        harness.tmux("$PPID");
        let conn = initialized_file_conn(&harness.dir);
        let database_url = format!("sqlite:///{}", conn.path().unwrap());
        harness.stub(
            "codex",
            "if [ \"$1\" = --version ]; then\n  : > probe-started\n  while [ ! -f finish-probe ]; do sleep 0.01; done\n  printf 'codex-cli 0.177.3\\n'\nelse\n  printf 'initial size=%s\\n' \"$(stty size)\"\nfi",
        );

        let mut launch = harness.runtime(&database_url, &["codex", "--no-daemon"]);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !harness.dir.path().join("probe-started").is_file() {
            assert!(Instant::now() < deadline, "the version probe must start");
            std::thread::sleep(Duration::from_millis(10));
        }
        launch
            .outer
            .resize(TerminalSize {
                rows: 31,
                cols: 101,
            })
            .unwrap();
        std::fs::write(harness.dir.path().join("finish-probe"), []).unwrap();

        let output = launch.finish(0);
        assert!(output.contains("initial size=31 101"), "{output}");
    }

    #[test]
    fn a_verified_candidate_publishes_a_native_generation_and_removes_its_session_on_exit() {
        let mut harness = LaunchHarness::new();
        harness.tmux("$PPID");
        let conn = initialized_file_conn(&harness.dir);
        let database_url = format!("sqlite:///{}", conn.path().unwrap());
        harness.stub(
            "codex",
            "if [ \"$1\" = --version ]; then\n  printf 'codex-cli 0.177.3\\n'\nelse\n  printf '%s\\000' \"$@\" > argv\n  printf 'native waiting\\n'\n  IFS= read -r input\n  exit 23\nfi",
        );
        let mut launch =
            harness.runtime(&database_url, &["codex", "--no-daemon", "resume", "--last"]);
        launch.wait_for("native waiting");
        let (backend, pane, pid, fleet): (String, String, i64, Option<i64>) = conn
            .query_row(
                "SELECT coding_agent, mux_pane_id, native_pid, fleet_id FROM director_sessions",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(backend, "codex");
        assert_eq!(pane, "%1");
        let child = ProcessIdentity::read(pid).unwrap().unwrap();
        assert!(child.is_alive().unwrap());
        assert_eq!(fleet, None);
        assert_eq!(harness.read("argv"), b"--no-daemon\0resume\0--last\0");
        assert_eq!(launch.outer.try_write(b"done\n").unwrap(), 5);
        let output = launch.finish(23);
        assert!(output.contains("outer terminal restored"), "{output}");
        assert_eq!(director_session_count(&conn), 0);
        assert!(!child.is_alive().unwrap());
    }

    #[test]
    fn director_session_creation_spawn_and_publication_failures_leave_no_session() {
        for (name, trigger, probe_effect, native, expected) in [
            (
                "insert",
                Some(
                    "CREATE TRIGGER fail_insert BEFORE INSERT ON director_sessions BEGIN SELECT RAISE(ABORT, 'session insert refused'); END;",
                ),
                ":",
                "printf 'spawn\\n' >> attempts",
                "session insert refused",
            ),
            (
                "spawn",
                None,
                "chmod -x \"$0\"",
                "printf 'spawn\\n' >> attempts",
                "Permission denied",
            ),
            (
                "publish",
                Some(
                    "CREATE TRIGGER fail_publish BEFORE UPDATE OF native_pid ON director_sessions BEGIN SELECT RAISE(ABORT, 'child publication refused'); END;",
                ),
                ":",
                "IFS= read -r input",
                "child publication refused",
            ),
        ] {
            let mut harness = LaunchHarness::new();
            harness.tmux("$PPID");
            let conn = initialized_file_conn(&harness.dir);
            let database_url = format!("sqlite:///{}", conn.path().unwrap());
            if let Some(trigger) = trigger {
                conn.execute_batch(trigger).unwrap();
            }
            harness.stub(
                "codex",
                &format!(
                    "if [ \"$1\" = --version ]; then\n  printf 'probe\\n' >> attempts\n  {probe_effect}\n  printf 'codex-cli 0.177.3\\n'\nelse\n  {native}\nfi"
                ),
            );
            let output = harness
                .runtime(&database_url, &["codex", "--no-daemon"])
                .finish(1);
            assert!(output.contains(expected), "{name}: {output}");
            assert!(
                output.contains("outer terminal restored"),
                "{name}: {output}"
            );
            let attempts = String::from_utf8(harness.read("attempts")).unwrap();
            assert!(attempts.starts_with("mux\n"), "{name}: {attempts}");
            assert_eq!(
                attempts.lines().filter(|line| *line == "probe").count(),
                1,
                "{name}: {attempts}"
            );
            assert!(
                attempts
                    .lines()
                    .all(|line| line == "mux" || line == "probe"),
                "{name}: {attempts}"
            );
            assert_eq!(director_session_count(&conn), 0, "{name}");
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
        fn step(
            &mut self,
            director: &mut Director<'_>,
            text: Option<&str>,
            millis: u64,
        ) -> Result<()> {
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

    fn with_delivery(test: impl FnOnce(&mut DeliveryFixture, &mut Director<'_>)) {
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
        let profile = director_profile(agent, version).unwrap();
        let mut director = Director::new(
            &launch.session,
            &settings,
            agent,
            version,
            profile,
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
            fixture.step(director, None, 900).unwrap();
            assert_eq!(fixture.io.pty.written, written);
            fixture.step(director, None, 150).unwrap();
            written.push(b'\r');
            assert_eq!(fixture.io.pty.written, written);
            assert_eq!(fixture.read(&first), staged);
            fixture.step(director, Some(""), 300).unwrap();
            fixture.step(director, None, 300).unwrap();
            assert_eq!(fixture.io.pty.written, written);
            assert_eq!(fixture.read(&next), next);
            fixture.step(director, None, 750).unwrap();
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
    fn director_inspects_once_on_coincident_turns_and_admits_only_at_inbox_deadlines() {
        use crate::broker::MessageStatus::{Queued, Sent};
        use crate::runtime::preview::test_support::{Counts, take_counts};

        for (name, empty_at, early_check, released_at, reads_at_release) in [
            ("slot-only release", 1100, Some(2099), 2149, 0),
            ("coincident release", 1250, None, 2250, 1),
        ] {
            with_delivery(|fixture, director| {
                let first = fixture.send("first message");
                let next = fixture.send("next message");
                let literal = fixture.literal(&first, "body: first message");
                let expected = format!("\x1b[200~{literal}\x1b[201~");
                take_counts();
                let mut step =
                    |fixture: &mut DeliveryFixture, text, advance, inspections, head_reads| {
                        fixture.step(director, text, advance).unwrap();
                        assert_eq!(
                            take_counts(),
                            Counts {
                                inspections,
                                head_reads
                            },
                            "{name}: {advance} ms advance"
                        );
                    };
                step(fixture, Some(""), 0, 1, 1);
                let sent = fixture.read(&first);
                assert_eq!(sent.status, Sent, "{name}");
                assert_eq!(sent.status_timestamp, fixture.clock.wall_stamp(), "{name}");
                step(fixture, Some(&literal), 50, 1, 0);
                step(fixture, None, 49, 0, 0);
                step(fixture, None, 1, 1, 0);
                step(fixture, None, 150, 1, 0);
                step(fixture, None, 750, 1, 0);
                step(fixture, None, 49, 0, 0);
                assert_eq!(fixture.io.pty.written, expected.as_bytes(), "{name}");
                step(fixture, None, 1, 1, 0);
                let submitted = [expected.as_bytes(), b"\r"].concat();
                assert_eq!(fixture.io.pty.written, submitted, "{name}");
                step(fixture, Some(""), empty_at - 1050, 1, 0);
                if let Some(early) = early_check {
                    step(fixture, None, early - empty_at, 1, 0);
                    assert_eq!(fixture.io.pty.written, submitted, "{name}");
                    assert_eq!(fixture.read(&next).status, Queued, "{name}");
                    step(fixture, None, released_at - early, 1, reads_at_release);
                    assert_eq!(fixture.read(&next).status, Queued, "{name}");
                    step(fixture, None, 200, 1, 1);
                } else {
                    step(fixture, None, released_at - empty_at, 1, reads_at_release);
                }
                assert_eq!(fixture.read(&first), sent, "{name}");
                assert_eq!(fixture.read(&next).status, Sent, "{name}");
                let next_literal = fixture.literal(&next, "body: next message");
                let next_framed = format!("\x1b[200~{next_literal}\x1b[201~");
                assert_eq!(
                    fixture.io.pty.written,
                    [submitted.as_slice(), next_framed.as_bytes()].concat(),
                    "{name}"
                );
            });
        }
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
    fn director_commits_a_short_write_before_paste_cleanup() {
        use crate::broker::MessageStatus::Uncertain;

        for (name, limit, fail_close) in [
            ("split opener", 2, false),
            ("open paste", 14, false),
            ("failed close", 14, true),
        ] {
            with_delivery(|fixture, director| {
                let message = fixture.send("recover this intact");
                let literal = fixture.literal(&message, "body: recover this intact");
                let framed = format!("\x1b[200~{literal}\x1b[201~");
                fixture.io.pty.max_write = limit;
                fixture.io.pty.zero_after = fail_close.then_some(limit);
                let result = fixture.step(director, Some(""), 0);
                if limit < 6 || fail_close {
                    assert!(result.is_err(), "{name}");
                    assert_eq!(fixture.io.pty.written, framed.as_bytes()[..limit], "{name}");
                } else {
                    result.unwrap();
                    let expected = [&framed.as_bytes()[..limit], b"\x1b[201~"].concat();
                    assert_eq!(fixture.io.pty.written, expected, "{name}");
                    fixture.step(director, None, 2000).unwrap();
                    assert_eq!(fixture.io.pty.written, expected, "{name}");
                }
                let recovery = fixture.read(&message);
                assert_eq!(recovery.status, Uncertain, "{name}");
                assert_eq!(recovery.text, message.text, "{name}");
                assert!(
                    broker::messaging::oldest_queued_message(&fixture.conn, fixture.to)
                        .unwrap()
                        .is_none(),
                    "{name}"
                );
            });
        }
    }

    #[test]
    fn director_uses_the_fetch_form_for_an_oversized_body() {
        use crate::broker::MessageStatus::Sent;

        with_delivery(|fixture, director| {
            let body = format!("{}\nend\x1b", "日本語 ".repeat(2000));
            let message = fixture.send(&body);
            let literal = fixture.literal(
                &message,
                &format!("fetch: cafleet message show {} --json", message.message_id),
            );
            fixture.step(director, Some(""), 0).unwrap();
            assert_eq!(
                fixture.io.pty.written,
                format!("\x1b[200~{literal}\x1b[201~").as_bytes()
            );
            let sent = fixture.read(&message);
            assert_eq!(sent.status, Sent);
            assert_eq!(sent.text, body);
        });
    }

    #[test]
    fn director_restarts_quiet_time_after_keyboard_activity() {
        use crate::broker::MessageStatus::{Queued, Sent};
        use crate::runtime::preview::test_support::take_counts;

        with_delivery(|fixture, director| {
            let first = fixture.send("editable message");
            let next = fixture.send("waits behind the edit");
            let literal = fixture.literal(&first, "body: editable message");
            fixture.step(director, Some(""), 0).unwrap();
            let before = fixture.io.pty.written.clone();
            fixture.step(director, Some(&literal), 100).unwrap();
            take_counts();
            fixture.io.terminal.0.chunks.push_back(b"x".to_vec());
            fixture.step(director, None, 10).unwrap();
            assert_eq!(take_counts().inspections, 0);
            assert_eq!(fixture.io.pty.written, [before.as_slice(), b"x"].concat());
            fixture.step(director, None, 1000).unwrap();
            assert_eq!(fixture.io.pty.written, [before.as_slice(), b"x"].concat());
            fixture.step(director, Some(&literal), 1100).unwrap();
            fixture.step(director, None, 950).unwrap();
            assert_eq!(fixture.io.pty.written, [before.as_slice(), b"x"].concat());
            fixture.step(director, None, 50).unwrap();
            assert_eq!(fixture.io.pty.written, [before.as_slice(), b"x\r"].concat());
            assert_eq!(fixture.read(&first).status, Sent);
            assert_eq!(fixture.read(&next).status, Queued);
        });
    }

    #[test]
    fn director_waits_for_a_submit_before_releasing_a_permanent_blank() {
        use crate::broker::MessageStatus::{Queued, Sent};

        with_delivery(|fixture, director| {
            let first = fixture.send("first message");
            let next = fixture.send("next message");
            let literal = fixture.literal(&first, "body: first message");
            fixture.step(director, Some(""), 0).unwrap();
            let sent = fixture.read(&first);
            let initial_bytes = fixture.io.pty.written.clone();
            fixture.step(director, Some(&literal), 50).unwrap();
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
            fixture.step(director, None, 999).unwrap();
            assert_eq!(fixture.io.pty.written, submitted);
            assert_eq!(fixture.read(&next).status, Queued);
            fixture.step(director, None, 50).unwrap();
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
    fn director_reuses_elapsed_quiet_time_after_a_pending_duplicate_resize() {
        with_delivery(|fixture, director| {
            let message = fixture.send("resize while due");
            let literal = fixture.literal(&message, "body: resize while due");
            fixture.step(director, Some(""), 0).unwrap();
            let staged = fixture.io.pty.written.clone();
            let sent = fixture.read(&message);
            fixture.step(director, Some(&literal), 50).unwrap();
            fixture.step(director, None, 950).unwrap();
            assert_eq!(fixture.io.pty.written, staged);

            fixture.io.resize.store(true, Ordering::Release);
            fixture.step(director, None, 50).unwrap();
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
                fixture.step(director, None, 1000).unwrap();
                let submitted_a = format!("\x1b[200~{first_literal}\x1b[201~\r");
                assert_eq!(fixture.io.pty.written, submitted_a.as_bytes(), "{name}");
                fixture.step(director, Some(""), 250).unwrap();
                fixture.step(director, None, 1000).unwrap();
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
                    fixture.step(director, Some(&second_literal), 50).unwrap();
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
                fixture.step(director, Some(&literal), 50).unwrap();
                if draft_only {
                    fixture.step(director, None, 950).unwrap();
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
                    .step(director, None, if draft_only { 50 } else { 950 })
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
            fixture.step(director, None, 900).unwrap();
            assert_eq!(fixture.io.pty.written, staged);

            fixture.step(director, None, 150).unwrap();
            assert_eq!(fixture.io.pty.written, [staged.as_slice(), b"\r"].concat());
        });
    }

    #[test]
    fn director_starts_a_new_quiet_interval_after_a_dialog_releases_the_exact_draft() {
        use crate::broker::MessageStatus::Sent;

        with_delivery(|fixture, director| {
            let message = fixture.send("wait through the dialog");
            let literal = fixture.literal(&message, "body: wait through the dialog");
            fixture.step(director, Some(""), 0).unwrap();
            let staged = fixture.io.pty.written.clone();
            assert_eq!(staged, format!("\x1b[200~{literal}\x1b[201~").as_bytes());
            fixture.step(director, Some(&literal), 100).unwrap();
            fixture.step(director, None, 700).unwrap();
            assert_eq!(fixture.io.pty.written, staged);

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
            fixture.step(director, None, 900).unwrap();
            assert_eq!(fixture.io.pty.written, staged);
            fixture.step(director, None, 150).unwrap();
            assert_eq!(fixture.io.pty.written, [staged.as_slice(), b"\r"].concat());
        });
    }
}
