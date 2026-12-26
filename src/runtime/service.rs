use crate::broker;
use crate::broker::runtime as storage;
use crate::broker::runtime::*;
use crate::config::Settings;
use crate::runtime::control::AdmittedControlFrame;
use crate::runtime::control::ServiceControlRequest;
use crate::runtime::control::decode_service_request;
use crate::runtime::control::encode_input_reply;
use crate::runtime::input::InputCoordinator;
use crate::runtime::input::InputServices;
use crate::runtime::input::RequestTokenSource;
use crate::runtime::input::receive_input_expiration;
use crate::runtime::transport::TransportProgress;
use crate::runtime::*;
use cafleet_terminal::attached::{self, AttachedTerminal};
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::ops::ControlFlow;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

pub(crate) fn terminal_size(terminal: &impl std::os::fd::AsFd) -> Result<TerminalSize> {
    attached::size(terminal)
        .map(TerminalSize::from)
        .map_err(io_error)
}

pub(super) struct SignalGuards {
    ids: Vec<signal_hook::SigId>,
}
impl SignalGuards {
    pub(super) fn new(terminate: Arc<AtomicBool>, resize: Arc<AtomicBool>) -> Result<Self> {
        let mut guard = Self { ids: Vec::new() };
        for signal in [nix::libc::SIGTERM, nix::libc::SIGINT, nix::libc::SIGHUP] {
            guard.register(signal, terminate.clone())?;
        }
        guard.register(nix::libc::SIGWINCH, resize)?;
        Ok(guard)
    }
    pub(super) fn register(&mut self, signal: i32, flag: Arc<AtomicBool>) -> Result<()> {
        self.ids
            .push(signal_hook::flag::register(signal, flag).map_err(io_error)?);
        Ok(())
    }
}
impl Drop for SignalGuards {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}
struct Client {
    id: u64,
    stream: UnixStream,
    decoder: ControlDecoder,
    output: VecDeque<u8>,
    closed: bool,
}
struct SystemRequestTokens;
impl RequestTokenSource for SystemRequestTokens {
    fn fill(&mut self, bytes: &mut [u8; 32]) -> Result<()> {
        crate::runtime::system::random_bytes(bytes).map_err(io_error)
    }
}

struct NativeIo<'a> {
    terminal: &'a mut AttachedTerminal,
    pty: &'a mut PtySession,
    transport: &'a mut Transport,
    controller: &'a mut ObservationController,
    writer: &'a EventWriter,
    clock: &'a dyn crate::time::Clock,
}
impl NativeIo<'_> {
    fn shutdown_deadlines(&self) -> ShutdownDeadlines {
        ShutdownDeadlines::starting_now(self.clock)
    }
    fn quiesce(
        &mut self,
        coordinator: &mut InputCoordinator,
        deadline: Instant,
    ) -> std::result::Result<InputDrain, InputFailure> {
        coordinator.progress_with_manual(self.transport, |transport| {
            let (mut input, mut output) = self.terminal.endpoints().map_err(io_error)?;
            transport.quiesce_for_input(
                &mut input,
                self.pty,
                &mut output,
                &mut self.controller.observer(self.writer, self.clock),
                deadline,
            )
        })
    }
}

fn input_deadline(
    request: &InputControlRequest,
    admitted_at: Instant,
    clock: &dyn crate::time::Clock,
) -> Result<Instant> {
    receive_input_expiration(request.expires_at_mono_ns, admitted_at, clock)
}
impl RunnerLoop<'_> {
    fn inspect(
        &mut self,
        request: InputControlRequest,
        admitted_at: Instant,
    ) -> Result<InputControlReply> {
        let InputControlOperation::PermissionInspect(input) = &request.operation else {
            unreachable!("inspection receives an inspection operation");
        };
        let input = input.clone();
        let context = InputContext {
            run_id: Some(self.run.run_id),
            interaction_id: Some(input.interaction_id),
            ..InputContext::default()
        };
        self.inspect_within_deadline(&request, input, admitted_at)
            .map_err(|source| CafleetError::from(context.failure(source)))
    }
    fn inspect_within_deadline(
        &mut self,
        request: &InputControlRequest,
        input: PermissionInspectInput,
        admitted_at: Instant,
    ) -> Result<InputControlReply> {
        let deadline = input_deadline(request, admitted_at, self.native.clock)?;
        request.identity.validate(&self.run)?;
        let coordinator = self
            .coordinator
            .as_mut()
            .ok_or_else(|| error("native input has not started"))?;
        self.native.quiesce(coordinator, deadline)?;
        coordinator
            .inspect_received(
                self.conn,
                input,
                (&*self.native.controller, &mut *self.native.transport),
                deadline,
            )
            .map_err(CafleetError::from)
    }
    fn submit(
        &mut self,
        request: InputControlRequest,
        admitted_at: Instant,
        client_id: u64,
    ) -> Result<Option<InputControlReply>> {
        let context = match &request.operation {
            InputControlOperation::PermissionRespond(input) => Some(InputContext {
                run_id: Some(self.run.run_id),
                interaction_id: Some(input.interaction_id),
                input_id: None,
                operation_key: None,
            }),
            _ => None,
        };
        self.submit_within_deadline(request, context.is_some(), admitted_at, client_id)
            .map_err(|source| match context {
                Some(context) => CafleetError::from(context.failure(source)),
                None => source,
            })
    }
    fn submit_within_deadline(
        &mut self,
        request: InputControlRequest,
        responds: bool,
        admitted_at: Instant,
        client_id: u64,
    ) -> Result<Option<InputControlReply>> {
        let deadline = input_deadline(&request, admitted_at, self.native.clock)?;
        let coordinator = self
            .coordinator
            .as_mut()
            .ok_or_else(|| error("native input has not started"))?;
        if responds {
            if let Some(reply) = coordinator.answered_episode_refusal(&request)? {
                return Ok(Some(reply));
            }
            let admission = self.native.quiesce(coordinator, deadline)?;
            if matches!(admission, InputDrain::Pending) {
                return Err(error(format!(
                    "permission request is blocked: {}",
                    self.native
                        .transport
                        .drain_blocker()
                        .expect("a Pending drain names its reason")
                )));
            }
        }
        let reply =
            coordinator.handle_received(self.conn, request, self.native.controller, deadline)?;
        if reply.is_none() {
            self.turns.admit_client(client_id, deadline)?;
        }
        Ok(reply)
    }
}

impl Client {
    fn poll(&mut self, clock: &dyn crate::time::Clock) -> Result<Vec<AdmittedControlFrame>> {
        let mut requests = Vec::new();
        let mut bytes = [0; 4096];
        match self.stream.read(&mut bytes) {
            Ok(0) => {
                self.decoder.finish()?;
                self.closed = true;
            }
            Ok(count) => {
                let observed_at = clock.now();
                requests = self.decoder.feed_admitted(&bytes[..count], observed_at)?;
            }
            Err(cause)
                if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(cause) => return Err(io_error(cause)),
        }
        ensure(requests.len() <= 16, "too many control requests per tick")?;
        self.flush()?;
        Ok(requests)
    }
    /// Queues a lifecycle reply; `false`, with the client closed, when it cannot be queued.
    fn answer(&mut self, result: Result<Value>) -> bool {
        let queued = crate::runtime::control::encode_reply(result.as_ref())
            .and_then(|bytes| self.queue_reply(bytes));
        self.closed |= queued.is_err();
        queued.is_ok()
    }
    /// Queues an input reply; `false`, with the client closed, when it cannot be queued.
    fn answer_input(
        &mut self,
        reply: std::result::Result<&InputControlReply, &CafleetError>,
    ) -> bool {
        let queued = encode_input_reply(reply).and_then(|bytes| self.queue_reply(bytes));
        self.closed |= queued.is_err();
        queued.is_ok()
    }
    fn queue_reply(&mut self, bytes: Vec<u8>) -> Result<()> {
        ensure(
            self.output.len() + bytes.len() <= MAX_CONTROL_FRAME + 4,
            "control reply buffer is full",
        )?;
        self.output.extend(bytes);
        self.flush()
    }
    fn flush(&mut self) -> Result<()> {
        if !self.output.is_empty() {
            match self.stream.write(self.output.make_contiguous()) {
                Ok(0) => self.closed = true,
                Ok(count) => {
                    self.output.drain(..count);
                }
                Err(cause)
                    if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(cause) => return Err(io_error(cause)),
            }
        }
        Ok(())
    }
}
struct LiveShutdown<'a> {
    pty: &'a mut PtySession,
    transport: &'a mut Transport,
    terminal: &'a mut AttachedTerminal,
    writer: &'a mut EventWriter,
    deadlines: ShutdownDeadlines,
    controller: &'a mut ObservationController,
    clock: &'a dyn crate::time::Clock,
    coordinator: Option<&'a mut InputCoordinator>,
    conn: &'a mut Connection,
    lock: &'a RunLock,
    owner: &'a RunOwner,
    degraded: bool,
}
impl LiveShutdown<'_> {
    fn poll_shutdown(&mut self) -> Result<ObservationStatus> {
        let snapshot = self.transport.snapshot();
        #[cfg(test)]
        return self.controller.poll_for(
            &snapshot,
            self.writer,
            self.clock,
            ObservationPhase::ShutdownDrain,
        );
        #[cfg(not(test))]
        self.controller.poll(&snapshot, self.writer, self.clock)
    }
    fn finish_bookkeeping(&mut self, deadline: Instant, native: Option<ChildExit>) -> Result<()> {
        check_deadline(self.clock.now(), deadline)?;
        let fenced = if let Some(coordinator) = self.coordinator.as_mut() {
            let fenced = coordinator.fence(self.conn, deadline);
            coordinator.finish_pending_attempt();
            fenced
                .map(drop)
                .map_err(|cause| cause.with_diagnostic("input fence"))
        } else {
            Ok(())
        };
        if !self.conn.is_autocommit() {
            return CafleetError::merge_cleanup(
                fenced,
                Err(error(
                    "shutdown storage requires autocommit on the runner connection",
                )),
            );
        }
        if self
            .coordinator
            .as_ref()
            .is_some_and(|coordinator| coordinator.queue_resolution_failed())
        {
            return fenced;
        }
        let degraded = if self.degraded {
            with_database_deadline(self.conn, deadline, |conn| {
                self.lock.validate(conn, self.owner)?;
                conn.execute(
                    "UPDATE member_runs SET status='degraded',last_health_at=?1
                     WHERE run_id=?2 AND owner_epoch=?3 AND status='running' AND child_pid IS NOT NULL",
                    params![self.clock.wall_stamp(), self.owner.run_id, self.owner.owner_epoch],
                )?;
                Ok(())
            })
            .map_err(|cause| cause.with_diagnostic("degraded status"))
        } else {
            Ok(())
        };
        let published = if let Some(coordinator) = self.coordinator.as_ref() {
            enqueue_stopped_results(
                self.conn,
                self.owner.run_id,
                self.controller,
                coordinator,
                deadline,
            )
            .map_err(|cause| cause.with_diagnostic("result publication"))
        } else {
            Ok(())
        };
        CafleetError::merge_cleanup(CafleetError::merge_cleanup(fenced, degraded), published)?;
        check_deadline(self.clock.now(), deadline)?;
        if let Some(exit) = native {
            self.controller.child_exited(
                exit,
                &self.transport.snapshot(),
                self.writer,
                self.clock,
            )?;
        }
        Ok(())
    }
}
impl ShutdownHost for LiveShutdown<'_> {
    fn clock(&self) -> &dyn crate::time::Clock {
        self.clock
    }
    fn gate_programmatic_input(&mut self) {
        self.transport.invalidate_input_drain();
        if let Some(coordinator) = self.coordinator.as_mut() {
            coordinator.gate_shutdown();
        }
        self.writer.set_deadline(self.deadlines.storage_deadline());
        #[cfg(test)]
        self.controller
            .begin_capture_shutdown(self.deadlines.storage_deadline());
    }
    fn term_verified_descendants(&mut self) -> Result<()> {
        self.pty.signal_verified(nix::sys::signal::Signal::SIGTERM)
    }
    fn drain_and_reap_until(&mut self, deadline: Instant) -> Result<Option<ChildExit>> {
        #[cfg(test)]
        self.transport
            .set_observation_phase(ObservationPhase::ShutdownDrain);

        while self.clock.now() < deadline {
            let mut tick = |transport: &mut Transport| {
                #[cfg(test)]
                let mut observer = self.controller.observer_for(
                    self.writer,
                    self.clock,
                    ObservationPhase::ShutdownDrain,
                );
                #[cfg(not(test))]
                let mut observer = self.controller.observer(self.writer, self.clock);
                let (mut input, mut output) = self.terminal.endpoints().map_err(io_error)?;
                transport.tick(&mut input, self.pty, &mut output, &mut observer)
            };
            let progress = match self.coordinator.as_mut() {
                Some(coordinator) => coordinator.progress_with_manual(self.transport, tick)?,
                None => tick(self.transport)?,
            };
            self.poll_shutdown()?;
            self.pty.try_wait()?;
            if !self.pty.survivors()? && progress.child_eof {
                break;
            }
            nap_until(self.clock, deadline);
        }
        self.pty.try_wait()
    }
    fn kill_verified_survivors(&mut self) -> Result<()> {
        self.pty.signal_verified(nix::sys::signal::Signal::SIGKILL)
    }
    fn close_pty(&mut self) -> Result<()> {
        self.pty.close()?;
        ensure(
            self.transport.pending_input_bytes() == 0,
            "human input tail remains undelivered after native termination",
        )
    }
    fn flush_display_until(&mut self, deadline: Instant) -> Result<u64> {
        let (_, mut output) = self.terminal.endpoints().map_err(io_error)?;
        while self.clock.now() < deadline {
            self.transport.flush_display(&mut output)?;
            let reaped = self.pty.try_wait()?.is_some() || !self.pty.has_child();
            if reaped && !self.pty.survivors()? && self.transport.pending_display_bytes() == 0 {
                break;
            }
            nap_until(self.clock, deadline);
        }
        let dropped = self.transport.discard_display_tail();
        ensure(
            !self.pty.survivors()?,
            "owned descendants remain unconfirmed",
        )?;
        Ok(dropped as u64)
    }
    fn final_native_exit(&mut self) -> Result<Option<ChildExit>> {
        self.pty.try_wait()
    }
    fn native_was_spawned(&self) -> bool {
        self.pty.has_child()
    }
    fn finish_events_until(
        &mut self,
        deadline: Instant,
        native: Option<ChildExit>,
    ) -> Result<(u64, u64)> {
        let bookkeeping = (|| {
            self.finish_bookkeeping(deadline, native)?;
            while self.controller.has_pending() && self.clock.now() < deadline {
                self.poll_shutdown()?;
                nap_until(self.clock, deadline);
            }
            Ok::<(), CafleetError>(())
        })();
        let (pending, gap) = self.writer.finish(deadline);
        let counts = (
            pending
                .checked_add(self.controller.pending_transition_count())
                .ok_or_else(|| error("pending event count overflow"))?,
            gap.checked_add(self.controller.unsaved_gap_count())
                .ok_or_else(|| error("unsaved observation count overflow"))?,
        );
        bookkeeping.map_err(|cause| {
            let (pending, gap) = counts;
            if pending > 0 || gap > 0 {
                cause.with_diagnostic(format!(
                    "pending events={pending} unsaved observation gap={gap}"
                ))
            } else {
                cause
            }
        })?;
        Ok(counts)
    }
    fn restore_terminal(&mut self) -> Result<()> {
        self.terminal.restore().map_err(io_error)
    }
}

pub(crate) struct RunnerDependencies {
    #[cfg(test)]
    pub(crate) behavior: Option<crate::coding_agent::test_support::BehaviorOverride>,
    pub(crate) clock: Arc<dyn crate::time::Clock>,
    pub(crate) diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
    #[cfg(test)]
    pub(crate) writer_hooks: Arc<dyn WriterHooks>,

    #[cfg(test)]
    pub(crate) capture: Option<crate::runtime::observation::native_capture::NativeCapturePort>,

    #[cfg(test)]
    pub(crate) observation_hooks: Option<Arc<dyn ObservationHooks>>,

    #[cfg(test)]
    pub(crate) input_stage_settle_override: Option<Duration>,

    #[cfg(test)]
    pub(crate) preview_sweep: bool,
}
pub(crate) fn run(settings: &Settings, descriptor_path: &Path) -> Result<i32> {
    run_service(
        settings,
        descriptor_path,
        RunnerDependencies {
            #[cfg(test)]
            behavior: None,
            clock: Arc::new(crate::time::SystemClock),
            diagnostics: crate::runtime::diagnostics::RunnerDiagnostics::default(),
            #[cfg(test)]
            writer_hooks: crate::runtime::writer::test_support::default_writer_hooks(),

            #[cfg(test)]
            capture: None,

            #[cfg(test)]
            observation_hooks: None,

            #[cfg(test)]
            input_stage_settle_override: None,

            #[cfg(test)]
            preview_sweep: true,
        },
    )
}
pub(crate) fn run_service(
    settings: &Settings,
    descriptor_path: &Path,
    services: RunnerDependencies,
) -> Result<i32> {
    #[cfg(test)]
    let mut services = services;
    let clock = services.clock.clone();
    let shutdown_deadlines = || ShutdownDeadlines::starting_now(clock.as_ref());

    let mut conn = crate::db::connect(&settings.database_url)?;
    crate::db::classify_selected_schema(&conn, &settings.database_url).require_current()?;
    let descriptor = load_descriptor(&conn, descriptor_path)?;
    let original = storage::get_run(&conn, descriptor.identity.run_id)?;
    let creator = original.owner_process();
    ensure(
        creator.matches()?,
        "launch creator process identity changed",
    )?;
    let lock = Arc::new(
        RunLock::acquire(&conn, &original.owner())?
            .ok_or_else(|| error("run ownership lock is held"))?,
    );
    let process = ProcessIdentity::current()?;
    let handshake_deadline = clock.now() + Duration::from_secs(10);
    let owner = lock.transfer_to_runner_with_deadline(
        &mut conn,
        &original.owner(),
        process.clone(),
        handshake_deadline,
        clock.as_ref(),
    )?;
    let run = storage::get_run(&conn, owner.run_id)?;
    with_database_deadline(&mut conn, handshake_deadline, |conn| {
        lock.validate(conn, &owner)?;
        ensure(
            run.status == RunStatus::Starting
                && run.child_pid.is_none()
                && run.child_start_identity.is_none()
                && run.started_at.is_none()
                && run.ended_at.is_none()
                && run.recovery_origin_status.is_none(),
            "live startup requires fresh run",
        )?;
        let history:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM member_interactions WHERE run_id=?1) OR EXISTS(SELECT 1 FROM member_runtime_events WHERE run_id=?1)",[run.run_id],|row|row.get(0))?;
        ensure(!history, "live startup refuses durable history")
    })?;
    let artifacts = RunArtifacts::from_run(&conn, &run)?;
    let mut terminal = AttachedTerminal::new(&std::io::stdin()).map_err(io_error)?;
    let initial_size = terminal.size().map_err(io_error)?.into();
    let mut pty = PtySession::prepare(initial_size, clock.clone())?;
    terminal.enter_raw().map_err(io_error)?;
    terminal
        .configure_nonblocking(&std::io::stdout())
        .map_err(io_error)?;
    let mut transport = Transport::new(
        initial_size,
        TransportLimits {
            input_bytes: 65536,
            display_bytes: 262144,
            bytes_per_tick: 16384,
        },
        clock.clone(),
    )?;
    InputCoordinator::configure_transport(
        #[cfg(test)]
        services.behavior.as_ref(),
        &run,
        &mut transport,
    )?;
    let listener = UnixListener::bind(&artifacts.paths.control_socket).map_err(|cause| {
        error(format!(
            "cannot bind private runtime control socket: {cause}"
        ))
    })?;
    std::fs::set_permissions(
        &artifacts.paths.control_socket,
        std::fs::Permissions::from_mode(0o600),
    )
    .map_err(io_error)?;
    listener.set_nonblocking(true).map_err(io_error)?;
    let mut controller = ObservationController::new(
        &run,
        #[cfg(test)]
        services.behavior.as_ref(),
    )?;
    controller.share_diagnostics(services.diagnostics.clone());
    #[cfg(test)]
    if let Some(hooks) = services.observation_hooks.take() {
        controller.set_observation_hooks(hooks.clone())?;
        transport.set_observation_hooks(hooks)?;
    }

    #[cfg(not(test))]
    let start_writer = EventWriter::start;
    #[cfg(test)]
    let start_writer = EventWriter::start_with_hooks;

    let mut writer = start_writer(
        settings.database_url.clone(),
        run.clone(),
        lock.clone(),
        clock.clone(),
        #[cfg(test)]
        services.writer_hooks.clone(),
        services.diagnostics.clone(),
    )?;
    let terminate = Arc::new(AtomicBool::new(false));
    let resize = Arc::new(AtomicBool::new(false));
    let _signals = SignalGuards::new(terminate.clone(), resize.clone())?;
    let mut failure = None;
    let mut runner = RunnerLoop {
        native: NativeIo {
            terminal: &mut terminal,
            pty: &mut pty,
            transport: &mut transport,
            controller: &mut controller,
            writer: &writer,
            clock: clock.as_ref(),
        },
        conn: &mut conn,
        original: &original,
        run,
        lock: &lock,
        artifacts: &artifacts,
        descriptor: &descriptor,
        process: &process,
        creator: &creator,
        listener: &listener,
        terminate: &terminate,
        resize: &resize,
        #[cfg(test)]
        behavior: services.behavior.take(),
        clock: clock.clone(),
        #[cfg(test)]
        capture: services.capture.take(),
        #[cfg(test)]
        input_stage_settle_override: services.input_stage_settle_override,
        handshake_deadline,
        clients: Vec::new(),
        next_client: 1,
        creator_connection: None,
        started: false,
        coordinator: None,
        #[cfg(not(test))]
        turns: InputTurns::new(),
        #[cfg(test)]
        turns: if services.preview_sweep {
            InputTurns::new()
        } else {
            InputTurns::without_sweep()
        },
        shutdown_client: None,
        native_exit: None,
    };
    let loop_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runner.serve()));
    let RunnerLoop {
        run,
        started,
        mut coordinator,
        mut clients,
        shutdown_client,
        native_exit,
        ..
    } = runner;
    let (loop_result, unwind) = match loop_result {
        Ok(result) => (result, None),
        Err(payload) => (Err(error("runner loop unwound")), Some(payload)),
    };
    let deadlines = match loop_result {
        Ok(deadlines) => deadlines,
        Err(cause) => {
            let deadlines = shutdown_deadlines();
            failure = Some(cause.message().into_owned());
            deadlines
        }
    };
    let deadlines = pty.begin_shutdown(deadlines);
    let mut live = LiveShutdown {
        pty: &mut pty,
        transport: &mut transport,
        terminal: &mut terminal,
        writer: &mut writer,
        deadlines,
        controller: &mut controller,
        clock: clock.as_ref(),
        coordinator: coordinator.as_mut(),
        conn: &mut conn,
        lock: &lock,
        owner: &owner,
        degraded: started && failure.is_some(),
    };
    let mut outcome = shutdown(&mut live, deadlines, native_exit);
    if let Some(cause) = failure {
        outcome.fail(cause);
    }
    if let Some(cause) = controller.pending_error() {
        outcome.fail(cause.message());
    }
    if let Some(cause) = writer.diagnostic() {
        outcome.fail(cause);
    }
    let diagnostics_at = clock.wall_stamp();
    let mut shutdown_echoes: Vec<_> = outcome
        .diagnostics
        .iter()
        .map(|message| diagnostic_text(message))
        .collect();
    let (mut diagnostics, dropped) =
        shutdown_diagnostics(&services.diagnostics, &shutdown_echoes, &diagnostics_at);
    let persisted = with_database_deadline(&mut conn, deadlines.storage_deadline(), |conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        lock.validate(&tx, &owner)?;
        if pty.has_child() && outcome.cleanup_state == CleanupState::Complete {
            let current = storage::get_run(&tx, run.run_id)?;
            if !matches_durable_exit(&tx, &current, outcome.native_exit)? {
                let message = "started child has no matching durable exit evidence";
                shutdown_echoes.push(diagnostic_text(message));
                outcome.fail(message);
            }
        }
        let evidence = match coordinator.as_ref() {
            Some(coordinator) => coordinator.preview_retirement(&tx)?,
            None => None,
        };
        if let Some(id) = broker::retire_preview(&tx, run.member_id, evidence)? {
            coordinator
                .as_ref()
                .ok_or_else(|| error("reserved preview requires a started Member"))?
                .validate_preview_teardown(&tx)?;
            diagnostics.push(RunnerDiagnosticEntry {
                source: RunnerDiagnosticSource::PreviewSweep,
                message: format!("message {id}: reserved preview retired at runner shutdown"),
                first_at: diagnostics_at.clone(),
                last_at: diagnostics_at.clone(),
                count: 1,
            });
        }
        let changed = tx.execute("UPDATE member_runs SET cleanup_state=?1,cleanup_diagnostics_json=?2,last_health_at=?3,status=CASE WHEN child_pid IS NULL THEN 'failed' ELSE status END,ended_at=CASE WHEN child_pid IS NULL THEN ?3 ELSE ended_at END WHERE run_id=?4 AND owner_epoch=?5",params![outcome.cleanup_state.as_str(),serde_json::to_string(&outcome.diagnostics).map_err(io_error)?,clock.wall_stamp(),run.run_id,owner.owner_epoch])?;
        ensure(changed == 1, "cleanup lost runtime ownership")?;
        storage::write_runner_diagnostics(&tx, run.run_id, &diagnostics, dropped, &diagnostics_at)?;
        check_deadline(clock.now(), deadlines.storage_deadline())?;
        tx.commit()?;
        Ok(())
    });
    if let Err(cause) = persisted {
        let message = format!("cleanup evidence pending: {cause}");
        shutdown_echoes.push(diagnostic_text(&message));
        outcome.fail(message);
    }
    if let Some(id) = shutdown_client
        && let Some(client) = clients.iter_mut().find(|client| client.id == id)
    {
        client.answer(serde_json::to_value(&outcome).map_err(io_error));
        while !client.output.is_empty() && clock.now() < deadlines.storage_deadline() {
            if client.closed || client.flush().is_err() {
                client.closed = true;
                break;
            }
            clock.sleep(Duration::from_millis(1));
        }
    }
    for message in shutdown_echoes {
        services
            .diagnostics
            .echo(RunnerDiagnosticSource::Shutdown, message);
    }
    if let Some(payload) = unwind {
        std::panic::resume_unwind(payload);
    }
    if !started {
        return Ok(1);
    }
    runner_exit_status(
        outcome.native_exit,
        outcome.cleanup_state == CleanupState::Complete,
    )
}

fn matches_durable_exit(
    conn: &Connection,
    run: &RunRecord,
    exit: Option<ChildExit>,
) -> Result<bool> {
    let Some(exit) = exit else {
        return Ok(false);
    };
    if run.status != RunStatus::Exited || run.child_pid.is_none() {
        return Ok(false);
    }
    let event_id = conn
        .query_row(
            "SELECT event_id FROM member_runtime_events
             WHERE run_id=?1 AND kind IN ('runner_exited','runner_lost')
             ORDER BY event_seq DESC LIMIT 1",
            [run.run_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(event_id) = event_id else {
        return Ok(false);
    };
    let event = storage::get_event(conn, event_id)?.event;
    let cause = exit.cause();
    Ok(event.kind == RuntimeEventKind::RunnerExited
        && event.payload_json.get("cause") == Some(&cause)
        && run.ended_at.as_ref() == Some(&event.observed_at)
        && run.exit_code == cause["exit_code"].as_i64())
}

fn started(coordinator: &mut Option<InputCoordinator>) -> &mut InputCoordinator {
    coordinator
        .as_mut()
        .expect("a started runner has its input coordinator")
}

/// The runner's control loop: accepts control clients, serves their requests and, once the
/// native child runs, ticks its transport and input.
struct RunnerLoop<'a> {
    native: NativeIo<'a>,
    conn: &'a mut Connection,
    original: &'a RunRecord,
    run: RunRecord,
    lock: &'a Arc<RunLock>,
    artifacts: &'a RunArtifacts,
    descriptor: &'a LaunchDescriptor,
    process: &'a ProcessIdentity,
    creator: &'a ProcessIdentity,
    listener: &'a UnixListener,
    terminate: &'a AtomicBool,
    resize: &'a AtomicBool,
    #[cfg(test)]
    behavior: Option<crate::coding_agent::test_support::BehaviorOverride>,
    clock: Arc<dyn crate::time::Clock>,
    #[cfg(test)]
    capture: Option<crate::runtime::observation::native_capture::NativeCapturePort>,
    #[cfg(test)]
    input_stage_settle_override: Option<Duration>,
    handshake_deadline: Instant,
    clients: Vec<Client>,
    next_client: u64,
    creator_connection: Option<u64>,
    started: bool,
    coordinator: Option<InputCoordinator>,
    turns: InputTurns,
    shutdown_client: Option<u64>,
    native_exit: Option<ChildExit>,
}

impl RunnerLoop<'_> {
    fn shutdown_deadlines(&self) -> ShutdownDeadlines {
        self.native.shutdown_deadlines()
    }

    fn serve(&mut self) -> Result<ShutdownDeadlines> {
        loop {
            if self.terminate.load(Ordering::Acquire) {
                return Ok(self.shutdown_deadlines());
            }
            if !self.started {
                check_deadline(self.native.clock.now(), self.handshake_deadline)?;
                ensure(
                    self.creator.matches()?,
                    "creator disconnected before native start",
                )?;
            }
            self.accept()?;
            for index in 0..self.clients.len() {
                if let Some(deadlines) = self.serve_client(index)? {
                    return Ok(deadlines);
                }
            }
            self.clients.retain(|client| !client.closed);
            let progress = if self.started {
                match self.tick_running()? {
                    ControlFlow::Break(deadlines) => return Ok(deadlines),
                    ControlFlow::Continue(progress) => progress,
                }
            } else {
                TransportProgress::default()
            };
            self.native.clock.sleep(tick_sleep(
                &progress,
                self.native.controller.status().next_deadline,
                self.native.clock.now(),
            ));
        }
    }

    fn accept(&mut self) -> Result<()> {
        let stream = match self.listener.accept() {
            Ok((stream, _)) => stream,
            Err(cause) if cause.kind() == ErrorKind::WouldBlock => return Ok(()),
            Err(cause) => return Err(io_error(cause)),
        };
        stream.set_nonblocking(true).map_err(io_error)?;
        if self.clients.len() < 32 {
            self.clients.push(Client {
                id: self.next_client,
                stream,
                decoder: ControlDecoder::new(),
                output: VecDeque::new(),
                closed: false,
            });
            self.next_client = self
                .next_client
                .checked_add(1)
                .ok_or_else(|| error("control connection sequence exhausted"))?;
        }
        Ok(())
    }

    fn creator_lost(&self, client_id: u64) -> bool {
        self.creator_connection == Some(client_id) && !self.started
    }

    fn serve_client(&mut self, index: usize) -> Result<Option<ShutdownDeadlines>> {
        let client_id = self.clients[index].id;
        let requests = match self.clients[index].poll(self.native.clock) {
            Ok(requests) => requests,
            Err(_) => {
                self.clients[index].closed = true;
                Vec::new()
            }
        };
        if self.clients[index].closed && self.creator_lost(client_id) {
            return Err(error("creator control disconnected before start"));
        }
        for frame in requests {
            let lifecycle = match decode_service_request(frame.body()) {
                Ok(ServiceControlRequest::Input(request)) => {
                    if !self.serve_input(index, *request, frame.admitted_at()) {
                        break;
                    }
                    continue;
                }
                Ok(ServiceControlRequest::Lifecycle(lifecycle)) => lifecycle,
                Err(cause) => {
                    if !self.clients[index].answer(Err(cause)) {
                        break;
                    }
                    continue;
                }
            };
            let mut accepted_startup = false;
            let result = self.serve_lifecycle(client_id, &lifecycle, &mut accepted_startup);
            if self.shutdown_client == Some(client_id) {
                return Ok(Some(self.shutdown_deadlines()));
            }
            let startup_failure = result
                .as_ref()
                .err()
                .filter(|_| accepted_startup)
                .map(|cause| cause.message().into_owned());
            self.clients[index].answer(result);
            if let Some(cause) = startup_failure {
                return Err(error(format!(
                    "native startup failed; owned compensation required: {cause}"
                )));
            }
            if self.clients[index].closed {
                if self.creator_lost(client_id) {
                    return Err(error("creator control disconnected before start"));
                }
                break;
            }
        }
        Ok(None)
    }

    /// Serves one input request; `false` when its reply could not be queued.
    fn serve_input(
        &mut self,
        index: usize,
        request: InputControlRequest,
        admitted_at: Instant,
    ) -> bool {
        let client_id = self.clients[index].id;
        if matches!(
            request.operation,
            InputControlOperation::PermissionInspect(_)
        ) {
            let result = self.inspect(request, admitted_at);
            return self.clients[index].answer_input(result.as_ref());
        }
        let result = self.submit(request, admitted_at, client_id);
        match result.as_ref().map(Option::as_ref).transpose() {
            Some(reply) => self.clients[index].answer_input(reply),
            None => true,
        }
    }

    fn serve_lifecycle(
        &mut self,
        client_id: u64,
        request: &LifecycleRequest,
        accepted_startup: &mut bool,
    ) -> Result<Value> {
        match request {
            LifecycleRequest::Prepare {
                identity,
                remaining_ms,
                ..
            } => self.prepare(client_id, identity, *remaining_ms, accepted_startup),
            LifecycleRequest::Start {
                identity, pane_id, ..
            } => {
                identity.validate(&self.run)?;
                self.start(client_id, pane_id, accepted_startup)
            }
            LifecycleRequest::Health { identity, .. } => {
                identity.validate(&self.run)?;
                self.health()
            }
            LifecycleRequest::Shutdown { identity, .. } => {
                identity.validate(&self.run)?;
                self.shutdown_client = Some(client_id);
                Ok(Value::Null)
            }
        }
    }

    fn prepare(
        &mut self,
        client_id: u64,
        identity: &ControlIdentity,
        remaining: u64,
        accepted_startup: &mut bool,
    ) -> Result<Value> {
        ensure(
            !self.started && self.creator_connection.is_none(),
            "preparation is single-use",
        )?;
        identity.validate(self.original)?;
        ensure(
            remaining > 0 && remaining <= 10000,
            "invalid handshake budget",
        )?;
        self.handshake_deadline = self
            .handshake_deadline
            .min(self.native.clock.now() + Duration::from_millis(remaining));
        self.creator_connection = Some(client_id);
        *accepted_startup = true;
        self.artifacts.remove_descriptor()?;
        serde_json::to_value(Prepared {
            identity: ControlIdentity::from_run(&self.run),
            runner: self.process.clone(),
        })
        .map_err(io_error)
    }

    fn start(&mut self, client_id: u64, pane: &str, accepted_startup: &mut bool) -> Result<Value> {
        ensure(
            !self.started && self.creator_connection == Some(client_id),
            "start requires prepared creator connection",
        )?;
        *accepted_startup = true;
        with_database_deadline(self.conn, self.handshake_deadline, |conn| {
            self.lock.validate(conn, &self.run.owner())?;
            let current = storage::get_run(conn, self.run.run_id)?;
            ensure(
                current.status == RunStatus::Prepared,
                "start requires published prepared state",
            )?;
            let member = broker::get_member(conn, self.run.member_id, self.run.fleet_id)?
                .ok_or_else(|| error("prepared member became inactive"))?;
            ensure(
                member.placement.mux_pane_id.as_deref() == Some(pane),
                "start placement changed",
            )
        })?;
        #[cfg(test)]
        let capture_placement = match &mut self.capture {
            Some(port) => {
                let (prepared, placement) =
                    with_database_deadline(self.conn, self.handshake_deadline, |conn| {
                        let prepared = storage::get_run(conn, self.run.run_id)?;
                        let placement =
                            broker::get_member(conn, self.run.member_id, self.run.fleet_id)?
                                .map(|member| member.placement)
                                .ok_or_else(|| error("capture prepared placement missing"))?;
                        Ok((prepared, placement))
                    })?;
                port.bind_service_prepared(
                    &prepared,
                    &placement,
                    &self.descriptor.spawn,
                    self.native.clock,
                )?;
                Some(placement)
            }
            None => None,
        };
        let child = self.native.pty.spawn(&self.descriptor.spawn)?;
        with_database_deadline(self.conn, self.handshake_deadline, |conn| {
            self.lock.validate(conn, &self.run.owner())?;
            let changed=conn.execute("UPDATE member_runs SET status='running',child_pid=?1,child_start_identity=?2,started_at=?3,last_health_at=?3 WHERE run_id=?4 AND owner_epoch=?5 AND status='prepared'",params![child.pid,child.start_identity,self.native.clock.wall_stamp(),self.run.run_id,self.run.owner_epoch])?;
            ensure(changed == 1, "native spawn storage lost ownership")
        })?;
        self.run = storage::get_run(self.conn, self.run.run_id)?;
        self.started = true;
        #[cfg(test)]
        if let Some(mut port) = self.capture.take() {
            let placement = capture_placement.expect("a bound capture retains its placement");
            port.finalize_source(&self.run, &placement, &child)?;
            self.native.controller.attach_capture(port)?;
        }

        self.native.controller.started(
            &self.run,
            &self.native.transport.snapshot(),
            self.native.writer,
            self.native.clock,
        )?;
        let mut coordinator = InputCoordinator::new(
            self.conn,
            &self.run,
            self.lock.clone(),
            InputServices {
                #[cfg(test)]
                behavior: self.behavior.clone(),
                token_source: Box::new(SystemRequestTokens),
                clock: self.clock.clone(),
                #[cfg(test)]
                stage_settle_override: self.input_stage_settle_override,
                #[cfg(test)]
                hooks: crate::runtime::input::test_support::default_input_hooks(),
            },
            self.handshake_deadline,
        )?;
        coordinator.share_diagnostics(self.native.writer.diagnostics().clone());
        self.coordinator = Some(coordinator);
        serde_json::to_value(Started {
            identity: ControlIdentity::from_run(&self.run),
            runner: self.process.clone(),
            child,
        })
        .map_err(io_error)
    }

    fn health(&mut self) -> Result<Value> {
        let child = self.run.child_process()?;
        let observation = self
            .started
            .then(|| self.native.controller.health(self.native.writer));
        let health = HealthSnapshot {
            identity: ControlIdentity::from_run(&self.run),
            runner: self.process.clone(),
            child,
            output_seq: self.native.transport.screen_seq(),
            observation,
            message_delivery: self
                .coordinator
                .as_ref()
                .and_then(InputCoordinator::message_delivery),
        };
        serde_json::to_value(health).map_err(io_error)
    }

    fn tick_running(&mut self) -> Result<ControlFlow<ShutdownDeadlines, TransportProgress>> {
        let selected = self.run.database_identity_json["canonical_path"]
            .as_str()
            .expect("validated database path");
        let meta = std::fs::metadata(selected).map_err(io_error)?;
        ensure(
            Some(meta.dev()) == self.run.database_identity_json["device"].as_u64()
                && Some(meta.ino()) == self.run.database_identity_json["inode"].as_u64(),
            "selected database was replaced; input fenced",
        )?;
        let native = &mut self.native;
        if self.resize.swap(false, Ordering::AcqRel) {
            let generation = native.transport.resize_generation();
            let size = native.terminal.size().map_err(io_error)?.into();
            native.transport.resize(native.pty, size)?;
            if native.transport.resize_generation() != generation {
                #[cfg(test)]
                let mut observer = native.controller.observer_for(
                    native.writer,
                    native.clock,
                    ObservationPhase::Resize,
                );
                #[cfg(not(test))]
                let mut observer = native.controller.observer(native.writer, native.clock);
                observer.observe(&native.transport.snapshot())?;
            }
        }
        let coordinator = started(&mut self.coordinator);
        let progress = coordinator.progress_with_manual(native.transport, |transport| {
            let (mut input, mut output) = native.terminal.endpoints().map_err(io_error)?;
            transport.tick(
                &mut input,
                native.pty,
                &mut output,
                &mut native.controller.observer(native.writer, native.clock),
            )
        })?;
        native
            .controller
            .poll(&native.transport.snapshot(), native.writer, native.clock)?;
        if progress.outer_eof {
            return Ok(ControlFlow::Break(self.shutdown_deadlines()));
        }
        let mut io = LoopIo {
            native,
            terminate: self.terminate,
            resize: self.resize,
            native_exit: &mut self.native_exit,
        };
        if let Some(deadlines) = io.observe_exit()? {
            return Ok(ControlFlow::Break(deadlines));
        }
        match self
            .turns
            .turn(coordinator, self.conn, &self.run, &mut io)?
        {
            InputTurnOutcome::Continue => {}
            InputTurnOutcome::Shutdown(deadlines) => return Ok(ControlFlow::Break(deadlines)),
            InputTurnOutcome::Reply { client, result } => {
                if let Some(client) = self
                    .clients
                    .iter_mut()
                    .find(|candidate| candidate.id == client && !candidate.closed)
                {
                    client.answer_input(result.as_ref());
                }
            }
        }
        Ok(ControlFlow::Continue(progress))
    }
}

/// Every runner diagnostic still buffered once the event writer finished, followed by one
/// `shutdown` entry per outcome diagnostic, with the buffer's dropped count.
fn shutdown_diagnostics(
    diagnostics: &crate::runtime::diagnostics::RunnerDiagnostics,
    messages: &[String],
    at: &str,
) -> (Vec<RunnerDiagnosticEntry>, u64) {
    let (mut entries, dropped) = diagnostics.drain();
    entries.extend(messages.iter().map(|diagnostic| RunnerDiagnosticEntry {
        source: RunnerDiagnosticSource::Shutdown,
        message: diagnostic.clone(),
        first_at: at.to_owned(),
        last_at: at.to_owned(),
        count: 1,
    }));
    (entries, dropped)
}

/// The in-flight client request that later turns drive to its reply.
struct PendingAttempt {
    id: u64,
    deadline: Instant,
}

/// What a turn's input work asks the runner loop to do next.
pub(crate) enum InputTurnOutcome {
    Continue,
    Shutdown(ShutdownDeadlines),
    /// A control client's completed request and its reply.
    Reply {
        client: u64,
        result: Result<InputControlReply>,
    },
}

/// The runner I/O that input work drives between transport turns.
pub(crate) trait InputTurnIo {
    fn clock(&self) -> &dyn crate::time::Clock;
    fn controller(&self) -> &ObservationController;
    fn result_writer_failure(&self, input_id: i64) -> Option<&'static str>;
    fn quiesce(
        &mut self,
        coordinator: &mut InputCoordinator,
        deadline: Instant,
    ) -> std::result::Result<InputDrain, InputFailure>;
    fn advance(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        deadline: Instant,
    ) -> Result<Option<InputControlReply>>;
    fn advance_message(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        allow_stage: bool,
        deadline: Instant,
    ) -> Result<()>;
    /// A termination request, which preempts any further write.
    fn terminate_requested(&self) -> bool;
    /// A pending resize, which defers a write to a later turn.
    fn resize_requested(&self) -> bool;
    /// The deadlines of the shutdown a termination request starts.
    fn shutdown_deadlines(&self) -> ShutdownDeadlines;
    /// Records an observed native exit and returns the shutdown it starts.
    fn observe_exit(&mut self) -> Result<Option<ShutdownDeadlines>>;
}

/// The runner's input work after each transport turn: queue housekeeping, the in-flight
/// client request, deferred retries and message delivery.
pub(crate) struct InputTurns {
    pending: Option<PendingAttempt>,
    #[cfg(test)]
    inbox_disabled: bool,
    deferred_retry: DeferredRetry,
    queue_housekeeping_at: Option<Instant>,
}

impl InputTurns {
    pub(crate) fn new() -> Self {
        Self {
            pending: None,
            #[cfg(test)]
            inbox_disabled: false,
            deferred_retry: DeferredRetry::default(),
            queue_housekeeping_at: None,
        }
    }

    /// Holds an accepted client request until a later turn completes it.
    pub(crate) fn admit_client(&mut self, id: u64, deadline: Instant) -> Result<()> {
        ensure(
            self.pending.is_none(),
            "an accepted immediate input requires no other attempt in flight",
        )?;
        self.pending = Some(PendingAttempt { id, deadline });
        Ok(())
    }

    /// Runs one turn's input work in the runner loop's order.
    pub(crate) fn turn(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        _run: &RunRecord,
        io: &mut impl InputTurnIo,
    ) -> Result<InputTurnOutcome> {
        self.housekeep_queue(coordinator, conn, io)?;
        coordinator.track_message_eligibility(io.controller(), io.terminate_requested());
        let now = io.clock().now();
        #[cfg(not(test))]
        let inbox_enabled = true;
        #[cfg(test)]
        let inbox_enabled = !self.inbox_disabled;
        let (inbox_due, draft_due) = coordinator.preview_due(now, inbox_enabled);
        let retry_accounting = inbox_due && coordinator.message_accounting_pending();
        if (draft_due || (inbox_due && !coordinator.message_occupied()))
            && coordinator.message_pane(true)
        {
            let deadline = io.clock().now() + Duration::from_millis(200);
            match io.quiesce(coordinator, deadline) {
                Ok(_) => {
                    if io.terminate_requested() {
                        return Ok(InputTurnOutcome::Shutdown(io.shutdown_deadlines()));
                    }
                    if let Some(deadlines) = io.observe_exit()? {
                        return Ok(InputTurnOutcome::Shutdown(deadlines));
                    }
                    io.advance_message(coordinator, conn, true, deadline)?;
                }
                Err(failure) if failure.source.transient_storage() => {
                    coordinator.reset_message_quiet();
                }
                Err(failure) => return Err(failure.into()),
            }
        }
        if retry_accounting {
            if io.terminate_requested() {
                return Ok(InputTurnOutcome::Shutdown(io.shutdown_deadlines()));
            }
            coordinator.retry_message_accounting(conn);
        }
        if self.pending.is_none() || coordinator.finalizing_deferred() {
            self.retry_deferred(coordinator, conn, io)?;
        }
        if self.pending.is_some() {
            return self.complete_pending_input(coordinator, conn, io);
        }
        Ok(InputTurnOutcome::Continue)
    }

    /// Drives the in-flight input request to its client's reply.
    fn complete_pending_input(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        io: &mut impl InputTurnIo,
    ) -> Result<InputTurnOutcome> {
        let deadline = self
            .pending
            .as_ref()
            .expect("an attempt is in flight")
            .deadline;
        if let Some(input_id) = coordinator.reconciliation_input() {
            let result = coordinator.continue_reconciliation(
                conn,
                deadline,
                io.result_writer_failure(input_id),
            );
            return Ok(self.complete_client(result));
        }
        let verify_until = coordinator.verification_deadline();
        let drain_until = verify_until.map_or(deadline, |until| deadline.min(until));
        let verification_expired = |now| verify_until.is_some_and(|until| now >= until);
        let drain = (!verification_expired(io.clock().now()))
            .then(|| io.quiesce(coordinator, drain_until))
            .filter(|_| !verification_expired(io.clock().now()));
        let result = match drain {
            Some(Err(failure)) => coordinator
                .pending_attempt_failed(conn, io.controller(), failure)
                .map(Some)
                .map_err(CafleetError::from),
            Some(Ok(InputDrain::Pending)) => Ok(None),
            Some(Ok(InputDrain::Quiescent)) | None => {
                if io.terminate_requested() {
                    return Ok(InputTurnOutcome::Shutdown(io.shutdown_deadlines()));
                }
                if let Some(deadlines) = io.observe_exit()? {
                    return Ok(InputTurnOutcome::Shutdown(deadlines));
                }
                if io.resize_requested() {
                    Ok(None)
                } else {
                    io.advance(coordinator, conn, deadline)
                }
            }
        };
        if matches!(result, Ok(None)) {
            return Ok(InputTurnOutcome::Continue);
        }
        coordinator.finish_pending_attempt();
        self.deferred_retry.next_at = None;
        Ok(self.complete_client(result))
    }

    fn complete_client(&mut self, result: Result<Option<InputControlReply>>) -> InputTurnOutcome {
        if matches!(result, Ok(None)) {
            return InputTurnOutcome::Continue;
        }
        let attempt = self.pending.take().expect("an attempt is in flight");
        InputTurnOutcome::Reply {
            client: attempt.id,
            result: result.map(|reply| reply.expect("completed input has a reply")),
        }
    }

    fn retry_deferred(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        io: &mut impl InputTurnIo,
    ) -> Result<()> {
        if !coordinator.has_deferred_work()
            || !self.deferred_retry.due(
                coordinator.deferred_attempt_writing()
                    || coordinator.pending_deadline().is_some_and(|deadline| {
                        !coordinator.finalizing_deferred() && io.clock().now() >= deadline
                    }),
                io.controller().status(),
                io.clock().now(),
            )
        {
            return Ok(());
        }
        let deadline = io.clock().now() + Duration::from_secs(5);
        let result = (|| {
            if coordinator.deferred_preflight(conn, io.controller())? {
                return Ok(());
            }
            let drain_deadline = coordinator.deferred_drain_deadline(deadline);
            if !coordinator.deferred_closing() {
                match io.quiesce(coordinator, drain_deadline) {
                    Ok(InputDrain::Quiescent) => {}
                    Err(failure) if !failure.source.transient_storage() => {
                        coordinator.deferred_transport_failed(conn, io.controller());
                        return Err(CafleetError::from(failure));
                    }
                    Ok(InputDrain::Pending) | Err(_) => {
                        coordinator.deferred_preflight(conn, io.controller())?;
                        if !coordinator.deferred_closing() {
                            return Ok(());
                        }
                    }
                }
            }
            if !io.terminate_requested() && !io.resize_requested() {
                io.advance(coordinator, conn, deadline)?;
            }
            Ok(())
        })();
        if let Err(failure) = result {
            if coordinator.deferred_failed() {
                return Err(failure);
            }
            coordinator.record_diagnostic(
                RunnerDiagnosticSource::DeferredInput,
                &format!("deferred input: {}", failure.message()),
            );
        }
        Ok(())
    }

    fn housekeep_queue(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        io: &impl InputTurnIo,
    ) -> Result<()> {
        let now = io.clock().now();
        if self.queue_housekeeping_at.is_some_and(|at| now < at) {
            return Ok(());
        }
        self.queue_housekeeping_at = Some(now + QUEUE_HOUSEKEEPING_INTERVAL);
        if let Err(failure) = coordinator.queue_housekeeping(conn, io.controller()) {
            if coordinator.deferred_failed() {
                return Err(failure);
            }
            coordinator.record_diagnostic(
                RunnerDiagnosticSource::QueueHousekeeping,
                &format!("queue housekeeping: {}", failure.message()),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
impl InputTurns {
    /// Turns whose sweep never comes due, so a runner fixture's own preview delivery races no
    /// sweep.
    pub(crate) fn without_sweep() -> Self {
        Self {
            inbox_disabled: true,
            ..Self::new()
        }
    }

    /// Whether no immediate attempt is in flight.
    pub(crate) fn idle(&self) -> bool {
        self.pending.is_none()
    }

    fn wakes(&self, coordinator: &InputCoordinator, now: Instant) -> [Option<Instant>; 3] {
        let [inbox, draft] = coordinator.preview_wakes(now, !self.inbox_disabled);
        [inbox, draft, self.queue_housekeeping_at]
    }
}

/// The live runner's I/O for its input turns.
struct LoopIo<'a, 'b> {
    native: &'a mut NativeIo<'b>,
    terminate: &'a AtomicBool,
    resize: &'a AtomicBool,
    native_exit: &'a mut Option<ChildExit>,
}

impl InputTurnIo for LoopIo<'_, '_> {
    fn clock(&self) -> &dyn crate::time::Clock {
        self.native.clock
    }
    fn controller(&self) -> &ObservationController {
        self.native.controller
    }
    fn result_writer_failure(&self, input_id: i64) -> Option<&'static str> {
        self.native.writer.delivery_result_failure(input_id)
    }
    fn quiesce(
        &mut self,
        coordinator: &mut InputCoordinator,
        deadline: Instant,
    ) -> std::result::Result<InputDrain, InputFailure> {
        self.native.quiesce(coordinator, deadline)
    }
    fn advance(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        deadline: Instant,
    ) -> Result<Option<InputControlReply>> {
        let (mut input, _) = self.native.terminal.endpoints().map_err(io_error)?;
        coordinator
            .advance(
                conn,
                self.native.transport,
                &mut input,
                self.native.pty,
                self.native.controller,
                deadline,
            )
            .map_err(CafleetError::from)
    }
    fn advance_message(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        allow_stage: bool,
        deadline: Instant,
    ) -> Result<()> {
        let terminate = self.terminate;
        let resize = self.resize;
        let (mut input, mut output) = self.native.terminal.endpoints().map_err(io_error)?;
        coordinator.advance_message(
            conn,
            self.native.transport,
            &mut input,
            self.native.pty,
            &mut output,
            self.native.controller,
            self.native.writer,
            allow_stage,
            deadline,
            || terminate.load(Ordering::Acquire),
            || resize.load(Ordering::Acquire),
        )
    }
    fn terminate_requested(&self) -> bool {
        self.terminate.load(Ordering::Acquire)
    }
    fn resize_requested(&self) -> bool {
        self.resize.load(Ordering::Acquire)
    }
    fn shutdown_deadlines(&self) -> ShutdownDeadlines {
        self.native.shutdown_deadlines()
    }
    fn observe_exit(&mut self) -> Result<Option<ShutdownDeadlines>> {
        let native = &mut *self.native;
        let Some(exit) = native.pty.try_wait()? else {
            return Ok(None);
        };
        *self.native_exit = Some(exit);
        Ok(Some(native.shutdown_deadlines()))
    }
}

fn enqueue_stopped_results(
    conn: &mut Connection,
    run_id: i64,
    controller: &ObservationController,
    coordinator: &InputCoordinator,
    deadline: Instant,
) -> Result<()> {
    let unpublished = with_database_deadline(conn, deadline, |conn| {
        storage::unpublished_delivery_results(conn, run_id)
    })?;
    for (input_id, stage, cause) in unpublished {
        let stage = if stage == "unknown" {
            coordinator
                .retained_delivery_stage(input_id)
                .map_or(stage, |stage| stage.as_str())
        } else {
            stage
        };
        controller
            .publish_delivery_result(storage::input_delivery_result_cause(input_id, stage, cause));
    }
    Ok(())
}

const IDLE_TICK_SLEEP: Duration = Duration::from_millis(2);
const DEFERRED_RETRY_INTERVAL: Duration = Duration::from_millis(100);
const QUEUE_HOUSEKEEPING_INTERVAL: Duration = Duration::from_secs(1);

/// Paces queued-input retries on the 100 ms timer, waking early when the observed gate changes,
/// such as an interaction closing or a candidate clearing, or when an active input completes.
#[derive(Default)]
struct DeferredRetry {
    next_at: Option<Instant>,
    gate: Option<(Visibility, InputEligibility)>,
}
impl DeferredRetry {
    fn due(&mut self, writing: bool, status: ObservationStatus, now: Instant) -> bool {
        let gate = (status.visibility, status.eligibility);
        let due =
            writing || self.gate != Some(gate) || self.next_at.is_none_or(|next_at| now >= next_at);
        if due {
            self.gate = Some(gate);
            self.next_at = Some(now + DEFERRED_RETRY_INTERVAL);
        }
        due
    }
}

fn tick_sleep(
    progress: &TransportProgress,
    next_deadline: Option<Instant>,
    now: Instant,
) -> Duration {
    if progress.human_bytes > 0 || progress.forwarded_bytes > 0 {
        return Duration::ZERO;
    }
    next_deadline.map_or(IDLE_TICK_SLEEP, |at| {
        IDLE_TICK_SLEEP.min(at.saturating_duration_since(now))
    })
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs::File;
    use std::io::ErrorKind;
    use std::io::Read;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::process::Command;
    use std::process::ExitStatus;
    use std::process::Stdio;
    use std::result::Result;
    use std::time::Duration;
    use std::time::Instant;

    use crate::runtime::process::signal_pid;
    use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
    use nix::libc::tcflag_t;
    use nix::sys::signal::Signal;
    use nix::sys::termios::{self, LocalFlags, SetArg};
    use serde_json::Value;
    use serde_json::json;

    use crate::broker::runtime as storage;
    use crate::broker::runtime::*;
    use crate::config::Settings;
    use crate::digest::sha256_hex;
    use crate::runtime::system::test_support::TestChild;
    use crate::runtime::test_support::*;
    use crate::runtime::*;
    pub(crate) const DESCRIPTOR_ENV: &str = "CAFLEET_REVIEW_RUNNER_DESCRIPTOR";
    pub(crate) const SERVICES_ENV: &str = "CAFLEET_REVIEW_TEST_SERVICES";
    pub(crate) const DATABASE_ENV: &str = "CAFLEET_REVIEW_RUNNER_DATABASE_URL";
    use crate::coding_agent::test_support::{
        BehaviorOverride, ComposerCase, PermissionScenario, PlainLimitCase, SYNTHETIC_VERSION,
    };

    pub(crate) fn full_stderr() -> (UnixStream, Stdio, usize) {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();
        let mut filled = 0;
        loop {
            match writer.write(&[b'x'; 4096]) {
                Ok(count) => {
                    assert!(count > 0);
                    filled += count;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => panic!("fill stderr: {error}"),
            }
        }
        assert!(filled > 0);
        writer.set_nonblocking(false).unwrap();
        (
            reader,
            Stdio::from(std::os::fd::OwnedFd::from(writer)),
            filled,
        )
    }

    #[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum ServiceScenario {
        Input,
        LimitedInput(TypedInputLimit),
        DetectingInput,
        Observation,
        Inspection,
    }

    #[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
    pub(crate) struct TypedInputLimit {
        pub(crate) framing: InputFraming,
        pub(crate) limit: PlainLimitCase,
    }

    #[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum InputFraming {
        Plain,
        BracketedPaste,
    }

    impl ServiceScenario {
        fn behavior(self) -> BehaviorOverride {
            let (permission, composer) = match self {
                Self::Input => (None, Some(ComposerCase::default())),
                Self::LimitedInput(config) => {
                    let mut composer = ComposerCase::default();
                    let framing = match config.framing {
                        InputFraming::Plain => crate::coding_agent::terminal::LiteralFraming::Plain,
                        InputFraming::BracketedPaste => {
                            crate::coding_agent::terminal::LiteralFraming::BracketedPaste
                        }
                    };
                    for plan in [composer.prompt.as_mut(), composer.exec.as_mut()] {
                        let plan = plan.expect("each default operation has a submission plan");
                        plan.framing = framing;
                        plan.plain_limit = Some(config.limit);
                    }
                    (None, Some(composer))
                }
                Self::DetectingInput => (
                    Some(PermissionScenario::RequestOnly),
                    Some(ComposerCase::default()),
                ),
                Self::Observation => (Some(PermissionScenario::RequestOnly), None),
                Self::Inspection => (Some(PermissionScenario::Inspection), None),
            };
            BehaviorOverride {
                permission,
                composer,
            }
        }
    }

    #[derive(serde::Deserialize, serde::Serialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct ServiceConfiguration {
        pub(crate) scenario: ServiceScenario,
        pub(crate) input_stage_settle_ms: Option<u64>,
        pub(crate) observation_fault: Option<injected_failures::DetectorFault>,
    }

    impl ServiceConfiguration {
        pub(crate) fn new(scenario: ServiceScenario) -> Self {
            Self {
                scenario,
                input_stage_settle_ms: None,
                observation_fault: None,
            }
        }

        fn write(&self, fixture: &Fixture) {
            observation_services::private_write(
                &fixture._dir.path().join("observation-services.json"),
                &serde_json::to_vec(self).unwrap(),
            );
        }
    }
    pub(crate) fn wire_frame(value: &Value) -> Vec<u8> {
        let body = serde_json::to_vec(value).unwrap();
        assert!(body.len() <= 65536);
        crate::runtime::control::test_support::independent_frame(&body)
    }

    pub(crate) struct Wire(pub(crate) UnixStream);

    impl Wire {
        pub(crate) fn connect(path: &Path) -> std::io::Result<Self> {
            let stream = UnixStream::connect(path)?;
            stream.set_read_timeout(Some(Duration::from_secs(1)))?;
            stream.set_write_timeout(Some(Duration::from_secs(1)))?;
            Ok(Self(stream))
        }

        pub(crate) fn exchange(&mut self, value: &Value) -> std::io::Result<Value> {
            let frame = self.exchange_frame(&wire_frame(value))?;
            let reply: Value = serde_json::from_slice(&frame[4..]).unwrap();
            assert_eq!(reply["protocol_version"], 1);
            assert!(
                reply.get("result").is_some() ^ reply.get("error").is_some(),
                "{reply}"
            );
            Ok(reply)
        }

        fn exchange_frame(&mut self, request: &[u8]) -> std::io::Result<Vec<u8>> {
            self.0.write_all(request)?;
            let mut header = [0; 4];
            self.0.read_exact(&mut header)?;
            let length = usize::try_from(u32::from_be_bytes(header)).unwrap();
            assert!(
                length > 0 && length <= 65536,
                "invalid reply length {length}"
            );
            let mut frame = header.to_vec();
            frame.resize(4 + length, 0);
            self.0.read_exact(&mut frame[4..])?;
            Ok(frame)
        }
    }

    pub(crate) fn assert_rejected(reply: &std::io::Result<Value>) {
        match reply {
            Ok(value) => assert!(value.get("error").is_some(), "{value}"),
            Err(cause) => assert!(
                matches!(
                    cause.kind(),
                    ErrorKind::UnexpectedEof
                        | ErrorKind::ConnectionReset
                        | ErrorKind::BrokenPipe
                        | ErrorKind::NotConnected
                ),
                "request rejection requires a reply or closed connection: {cause}"
            ),
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the runner test allocates its independent outer terminal"
    )]
    pub(crate) fn pty_files(rows: u16, cols: u16) -> (File, File) {
        let pair = nix::pty::openpty(
            Some(&nix::pty::Winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .expect("open the fixture PTY");
        for fd in [&pair.master, &pair.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).expect("set fixture descriptor flags");
        }
        (File::from(pair.master), File::from(pair.slave))
    }

    fn status(fd: &impl AsFd) -> OFlag {
        OFlag::from_bits_retain(
            fcntl(fd, FcntlArg::F_GETFL).expect("read fixture file status flags"),
        )
    }

    fn set_nonblocking(fd: &impl AsFd) {
        fcntl(fd, FcntlArg::F_SETFL(status(fd) | OFlag::O_NONBLOCK))
            .expect("set fixture file status flags");
    }

    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "the native input fixture manages its terminal mode independently"
    )]
    fn disable_echo_and_canonical_input(fd: &impl AsFd) {
        let mut attributes = termios::tcgetattr(fd).expect("read fixture terminal attributes");
        attributes
            .local_flags
            .remove(LocalFlags::ECHO | LocalFlags::ICANON);
        termios::tcsetattr(fd, SetArg::TCSANOW, &attributes)
            .expect("set fixture terminal attributes");
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the independent outer terminal fixture injects raw sizes before SIGWINCH"
    )]
    fn set_raw_window_size(fd: &impl AsFd, rows: u16, cols: u16) {
        rustix::termios::tcsetwinsize(
            fd,
            rustix::termios::Winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )
        .expect("set the fixture terminal window size");
    }

    #[derive(Debug, Eq, PartialEq)]
    pub(crate) struct FixtureTerminalState {
        status: OFlag,
        input: tcflag_t,
        output: tcflag_t,
        control: tcflag_t,
        local: tcflag_t,
        control_chars: [nix::libc::cc_t; nix::libc::NCCS],
        input_speed: u64,
        output_speed: u64,
        #[cfg(target_os = "linux")]
        line_discipline: nix::libc::cc_t,
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "runner and Director tests independently observe restored terminal attributes"
    )]
    pub(crate) fn terminal_state(fd: &impl AsFd) -> FixtureTerminalState {
        let attributes = termios::tcgetattr(fd).expect("read fixture terminal attributes");
        let local = attributes.local_flags.bits();
        #[cfg(target_os = "macos")]
        let local = local & !nix::libc::PENDIN;
        FixtureTerminalState {
            status: status(fd) & (OFlag::O_NONBLOCK | OFlag::O_APPEND | OFlag::O_ASYNC),
            input: attributes.input_flags.bits(),
            output: attributes.output_flags.bits(),
            control: attributes.control_flags.bits(),
            local,
            control_chars: attributes.control_chars,
            input_speed: termios::cfgetispeed(&attributes) as u64,
            output_speed: termios::cfgetospeed(&attributes) as u64,
            #[cfg(target_os = "linux")]
            line_discipline: attributes.line_discipline,
        }
    }

    pub(crate) struct ServiceFixture {
        pub(crate) fixture: Fixture,
        pub(crate) _artifacts: RunArtifacts,
        pub(crate) child: TestChild,
        pub(crate) process: Option<ProcessIdentity>,
        pub(crate) master: File,
        pub(crate) _slave: File,
        pub(super) initial_terminal_state: FixtureTerminalState,
        pub(crate) creator: Option<Wire>,
        pub(crate) prepared: Option<ControlIdentity>,
        pub(crate) output: Vec<u8>,
        pub(crate) cleanup_deadline: Option<Instant>,
        pub(crate) startup_deadline: Instant,
    }

    impl ServiceFixture {
        pub(crate) fn path(&self, name: impl AsRef<std::path::Path>) -> PathBuf {
            self.fixture._dir.path().join(name)
        }
        pub(super) fn run(&self) -> RunRecord {
            storage::get_run(&self.fixture.conn, self.fixture.run.run_id).unwrap()
        }

        pub(crate) fn connect(&self, stage: &str) -> Wire {
            Wire::connect(&self._artifacts.paths.control_socket)
                .unwrap_or_else(|cause| panic!("runner connection during {stage}: {cause}"))
        }

        pub(super) fn control(&self, kind: &str) -> Value {
            let request = self.request(kind, self.prepared.as_ref().unwrap());
            let reply = self.connect(kind).exchange(&request).unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            reply["result"].clone()
        }

        pub(crate) fn new(missing_executable: bool) -> Self {
            Self::configured(missing_executable, |_, _| {})
        }

        pub(crate) fn configured(
            missing_executable: bool,
            configure: impl FnOnce(&mut Fixture, &mut SpawnSpec),
        ) -> Self {
            Self::launch(missing_executable, configure, false, None)
        }

        pub(crate) fn startup_refusal(
            configure: impl FnOnce(&mut Fixture, &mut SpawnSpec),
        ) -> Self {
            Self::launch(false, configure, true, None)
        }

        pub(crate) fn launch(
            missing_executable: bool,
            configure: impl FnOnce(&mut Fixture, &mut SpawnSpec),
            refusal: bool,
            caller_deadline: Option<Instant>,
        ) -> Self {
            Self::launch_with_stderr(
                missing_executable,
                configure,
                refusal,
                caller_deadline,
                Stdio::piped(),
            )
        }

        pub(super) fn launch_with_stderr(
            missing_executable: bool,
            configure: impl FnOnce(&mut Fixture, &mut SpawnSpec),
            refusal: bool,
            caller_deadline: Option<Instant>,
            stderr: Stdio,
        ) -> Self {
            let startup_deadline = Instant::now() + Duration::from_secs(10);
            let until =
                caller_deadline.map_or(startup_deadline, |caller| caller.min(startup_deadline));
            assert!(Instant::now() < until, "original fixture startup deadline");
            let mut fixture = Fixture::new();
            fixture
                .conn
                .execute(
                    "UPDATE member_placements SET mux_pane_id=NULL, mux_window_id=NULL, mux_window_name=NULL WHERE member_id=?1",
                    [fixture.run.member_id],
                )
                .unwrap();
            let artifacts = fixture.artifacts();
            let mut spec = fixture.spec();
            spec.argv = if missing_executable {
                let missing = fixture._dir.path().join("missing-native-executable");
                vec![missing.to_str().unwrap().into()]
            } else {
                vec!["/bin/sh".into(), "-c".into(), "printf 'review-native-ready\\n'; while IFS= read -r line; do case \"$line\" in finish) exit 0 ;; *) printf 'review-answer=%s\\n' \"$line\" ;; esac; done".into()]
            };
            configure(&mut fixture, &mut spec);
            artifacts
                .write_descriptor(&LaunchDescriptor::new(&fixture.run, spec).unwrap())
                .unwrap();
            let (master, slave) = pty_files(24, 80);
            set_nonblocking(&master);
            use crate::runtime::observation::native_capture as capture_tools;
            let dir = fixture._dir.path();
            let capture_config = dir.join("capture-config.json");
            let capture = capture_config.exists();
            let collector = dir.join("collector-review-entry");
            let child_path = if collector.exists() {
                assert!(capture, "collector requires its private configuration");
                match std::fs::read_to_string(collector).unwrap().as_str() {
                    "resize" => capture_tools::runner_collector_resize_child_path(),
                    "export" => capture_tools::runner_collector_export_child_path(),
                    other => panic!("unknown collector {other}"),
                }
            } else if capture {
                capture_tools::native_capture_service_child_path()
            } else {
                crate::runtime::service::tests::control_service::service_child_path()
            };
            let services_config = fixture._dir.path().join("observation-services.json");
            let services_selected = services_config.exists() && !capture;
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.env_remove(SERVICES_ENV);
            if services_selected {
                command.env(SERVICES_ENV, &services_config);
            }
            command.args(["--exact", child_path, "--nocapture", "--test-threads=1"]);
            if capture {
                command
                    .arg("--ignored")
                    .env("CAFLEET_NATIVE_CAPTURE_CONFIG", &capture_config);
            }
            assert!(Instant::now() < until, "original fixture startup deadline");
            let initial_terminal_state = terminal_state(&slave);
            let child = TestChild::new(
                command
                    .env(DESCRIPTOR_ENV, &artifacts.paths.descriptor)
                    .env(
                        DATABASE_ENV,
                        format!("sqlite:///{}", fixture.conn.path().unwrap()),
                    )
                    .stdin(Stdio::from(slave.try_clone().unwrap()))
                    .stdout(Stdio::from(slave.try_clone().unwrap()))
                    .stderr(stderr)
                    .spawn()
                    .unwrap(),
            );
            let mut owned = Self {
                fixture,
                _artifacts: artifacts,
                child,
                process: None,
                master,
                _slave: slave,
                initial_terminal_state,
                creator: None,
                prepared: None,
                output: Vec::new(),
                cleanup_deadline: caller_deadline,
                startup_deadline: until,
            };
            if refusal {
                assert!(!owned.wait().success(), "nonfresh startup is refused");
            } else {
                owned.process = Some(owned.child.identity());
                owned.creator = Some(loop {
                    assert!(
                        owned.child.try_wait().unwrap().is_none(),
                        "runner exited during startup"
                    );
                    match Wire::connect(&owned._artifacts.paths.control_socket) {
                        Ok(wire) => break wire,
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::NotFound | ErrorKind::ConnectionRefused
                            ) =>
                        {
                            input_service::pause(until)
                        }
                        Err(cause) => panic!("runner startup: {cause}"),
                    }
                });
            }
            owned
        }

        pub(crate) fn request(&self, kind: &str, identity: &ControlIdentity) -> Value {
            json!({"protocol_version":1,"kind":kind,"identity":identity})
        }

        pub(crate) fn prepare(&mut self) {
            let mut request =
                self.request("prepare", &ControlIdentity::from_run(&self.fixture.run));
            request["remaining_ms"] = json!(9000);
            let reply = self.creator.as_mut().unwrap().exchange(&request).unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            let prepared: Prepared = serde_json::from_value(reply["result"].clone()).unwrap();
            assert_eq!(prepared.identity.owner_epoch, 2);
            assert_eq!(self.run().child_pid, None);
            self.prepared = Some(prepared.identity);
        }

        pub(crate) fn publish(&mut self) {
            self.fixture
                .conn
                .execute(
                    "UPDATE member_placements SET mux_pane_id='%9', mux_window_id=COALESCE(mux_window_id, '@1'), mux_window_name=COALESCE(mux_window_name, 'main') WHERE member_id=?1",
                    [self.fixture.run.member_id],
                )
                .unwrap();
            self.fixture
                .conn
                .execute(
                    "UPDATE member_runs SET status='prepared' WHERE run_id=?1",
                    [self.fixture.run.run_id],
                )
                .unwrap();
        }

        pub(crate) fn start(&mut self) -> std::io::Result<Value> {
            let mut request = self.request("start", self.prepared.as_ref().unwrap());
            request["pane_id"] = json!("%9");
            self.creator.as_mut().unwrap().exchange(&request)
        }

        pub(crate) fn resize(&self, rows: u16, cols: u16) {
            set_raw_window_size(&self.master, rows, cols);
            signal_pid(i64::from(self.child.id()), Signal::SIGWINCH).unwrap();
        }

        pub(crate) fn start_running(&mut self) -> Started {
            self.prepare();
            self.publish();
            let reply = self.start().unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            let started: Started = serde_json::from_value(reply["result"].clone()).unwrap();
            self.read_until("review-native-ready");
            started
        }

        pub(crate) fn health(&mut self) -> HealthSnapshot {
            serde_json::from_value(self.control("health")).unwrap()
        }

        pub(crate) fn read_until(&mut self, needle: &str) {
            let until = if needle == "review-native-ready" {
                self.startup_deadline
            } else {
                Instant::now() + Duration::from_secs(2)
            };
            loop {
                let mut bytes = [0; 4096];
                match self.master.read(&mut bytes) {
                    Ok(count) => self.output.extend_from_slice(&bytes[..count]),
                    Err(cause) if cause.kind() == ErrorKind::WouldBlock => {}
                    Err(cause) => panic!("owned outer PTY read: {cause}"),
                }
                if String::from_utf8_lossy(&self.output).contains(needle) {
                    return;
                }
                assert!(
                    self.child.try_wait().unwrap().is_none(),
                    "runner exited before {needle}"
                );
                input_service::pause(until);
            }
        }

        pub(crate) fn assert_manual_io(&mut self) {
            self.master.write_all(b"literal '$x' `bytes`\r").unwrap();
            self.read_until("review-answer=literal '$x' `bytes`");
        }

        pub(crate) fn wait(&mut self) -> ExitStatus {
            self.child
                .poll_until(Instant::now() + Duration::from_secs(5))
                .unwrap()
                .expect("owned runner exceeded bounded cleanup")
        }

        pub(crate) fn finish(&mut self) {
            self.master.write_all(b"finish\r").unwrap();
            assert_eq!(self.wait().code(), Some(0));
            let run = self.run();
            assert_eq!(run.status, RunStatus::Exited);
            assert_eq!(run.exit_code, Some(0));
            assert_eq!(
                run.cleanup_state,
                CleanupState::Complete,
                "{:?}",
                run.cleanup_diagnostics_json
            );
        }

        fn cleanup_recorded_native(&self) -> Result<(), crate::error::CafleetError> {
            let run = storage::get_run(&self.fixture.conn, self.fixture.run.run_id)?;
            if let Some(child) = run.child_process()?
                && child.matches()?
            {
                signal_pid(child.pid, Signal::SIGKILL)?;
            }
            Ok(())
        }
    }

    impl Drop for ServiceFixture {
        fn drop(&mut self) {
            self.creator.take();
            let until = self
                .cleanup_deadline
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(5));
            match self.child.try_wait() {
                Ok(None) => {
                    if let Err(cause) = signal_pid(i64::from(self.child.id()), Signal::SIGTERM) {
                        eprintln!("runner shutdown: {cause}");
                    }
                    if let Err(cause) = self.child.poll_until(until - Duration::from_secs(1)) {
                        eprintln!("runner cleanup: {cause}");
                    }
                }
                Ok(Some(_)) => {}
                Err(cause) => eprintln!("runner collection: {cause}"),
            }
            if let Err(cause) = self.cleanup_recorded_native() {
                eprintln!("native cleanup: {cause}");
            }
            self.child.terminate_until(until);
        }
    }

    pub(crate) mod input_service {
        use crate::runtime::service::test_support::observation_services::private_write;
        use crate::runtime::service::test_support::*;
        pub(crate) const NATIVE_ENV: &str = "CAFLEET_REVIEW_SERVICE_INPUT_NATIVE";
        pub(crate) const SYNTHETIC_EMPTY: &[u8] =
            b"\x1b[2J\x1b[23;1HSynthetic state\r\nState end\x1b[23;3H";
        /// A manual line that makes the native child show a detected permission form instead of
        /// journaling it; the next journaled line restores the composer screen.
        pub(crate) const FORM_LINE: &str = "show-permission-form";
        pub(crate) const FORM: &[u8] = b"\x1b[2J\x1b[19;1HSynthetic permission request\r\nOperation: write held.txt\r\n> Allow once\r\n  Deny once\r\nRequest form: synthetic-only\r\nSelection: ";
        pub(crate) use crate::time::SystemClock as Clock;
        pub(crate) fn expiration(until: Instant) -> u64 {
            InputExpiration::capture(until, &Clock)
                .unwrap()
                .monotonic_ns()
        }
        pub(crate) fn pause(until: Instant) {
            crate::runtime::control::pause(until, &crate::time::SystemClock)
                .expect("original owned service deadline");
        }

        fn configure(
            fixture: &mut Fixture,
            spec: &mut SpawnSpec,
            until: Instant,
            scenario: ServiceScenario,
        ) {
            let coverage = scenario.behavior().detection_coverage().as_str();
            fixture
                .conn
                .execute(
                    "UPDATE member_runs SET native_version=?2,coverage=?3 WHERE run_id=?1",
                    rusqlite::params![fixture.run.run_id, SYNTHETIC_VERSION, coverage],
                )
                .unwrap();
            fixture.run = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
            let config = fixture._dir.path().join("service-input-native.json");
            private_write(&config, &serde_json::to_vec(&expiration(until)).unwrap());
            spec.argv = vec![
                std::env::current_exe().unwrap().to_str().unwrap().into(),
                "--exact".into(),
                crate::runtime::service::tests::control_service::service_child_path().into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
            ];
            spec.environment
                .push((NATIVE_ENV.into(), config.to_str().unwrap().into()));
            ServiceConfiguration {
                input_stage_settle_ms: Some(0),
                ..ServiceConfiguration::new(scenario)
            }
            .write(fixture);
        }

        pub(crate) fn request(
            fixture: &ServiceFixture,
            key: &str,
            literal: &str,
            kind: InputKind,
            until: Instant,
        ) -> Value {
            json!({"protocol_version":1,"kind":if kind==InputKind::Exec {"submit_exec"} else {"submit_prompt"},
        "identity":fixture.prepared.as_ref().unwrap(),"expires_at_mono_ns":expiration(until),
        "operation_key":key,"input_kind":kind,"literal":literal})
        }
        pub(crate) fn exchange(fixture: &ServiceFixture, value: &Value, until: Instant) -> Value {
            let mut wire = Wire::connect(&fixture._artifacts.paths.control_socket).unwrap();
            let remaining = until.checked_duration_since(Instant::now()).unwrap();
            wire.0.set_write_timeout(Some(remaining)).unwrap();
            wire.0.set_read_timeout(Some(remaining)).unwrap();
            wire.exchange(value).unwrap()
        }
        pub(crate) fn manual(fixture: &mut ServiceFixture, line: &[u8], until: Instant) {
            let mut offset = 0;
            while offset < line.len() {
                assert!(Instant::now() < until);
                match fixture.master.write(&line[offset..]) {
                    Ok(0) => panic!("owned outer PTY closed"),
                    Ok(count) => offset += count,
                    Err(cause)
                        if matches!(
                            cause.kind(),
                            ErrorKind::WouldBlock | ErrorKind::Interrupted
                        ) =>
                    {
                        pause(until)
                    }
                    Err(cause) => panic!("owned manual write: {cause}"),
                }
            }
        }
        pub(crate) fn input_service_records(fixture: &ServiceFixture) -> Vec<Value> {
            let bytes = std::fs::read(fixture.path("service-input-lines.jsonl")).unwrap();
            assert!(bytes.len() <= 65536);
            bytes
                .split_inclusive(|byte| *byte == b'\n')
                .filter(|line| line.ends_with(b"\n"))
                .map(|line| serde_json::from_slice(line).unwrap())
                .collect()
        }
        pub(crate) fn wait_input_service_record(
            fixture: &mut ServiceFixture,
            line: &str,
            until: Instant,
        ) {
            while !input_service_records(fixture)
                .iter()
                .any(|record| record["line"] == line)
            {
                assert!(
                    fixture.child.try_wait().unwrap().is_none(),
                    "runner exited before {line}"
                );
                pause(until);
            }
        }
        pub(crate) fn input_service_composer(
            fixture: &mut ServiceFixture,
            until: Instant,
        ) -> HealthSnapshot {
            loop {
                assert!(Instant::now() < until);
                let health = fixture.health();
                if health.observation.as_ref().is_some_and(|observation| {
                    observation.eligibility == InputEligibility::ComposerEmpty
                        && !observation.degraded
                }) {
                    return health;
                }
                pause(until);
            }
        }
        pub(crate) fn input_service_barrier(fixture: &mut ServiceFixture, until: Instant) {
            let before = fixture.health().output_seq;
            manual(fixture, b"barrier\r", until);
            wait_input_service_record(fixture, "barrier", until);
            while input_service_composer(fixture, until).output_seq <= before {
                pause(until);
            }
        }

        pub(crate) fn with_input_service(body: impl FnOnce(&mut ServiceFixture, Instant)) {
            with_configured_input_service(ServiceScenario::Input, 0, body);
        }

        pub(crate) fn with_limited_input_service(
            limit: TypedInputLimit,
            body: impl FnOnce(&mut ServiceFixture, Instant),
        ) {
            with_configured_input_service(ServiceScenario::LimitedInput(limit), 0, body);
        }

        pub(crate) fn with_configured_input_service(
            scenario: ServiceScenario,
            exit_code: i32,
            body: impl FnOnce(&mut ServiceFixture, Instant),
        ) {
            let until = Instant::now() + Duration::from_secs(10);
            let mut fixture = ServiceFixture::launch(
                false,
                |fixture, spec| {
                    configure(fixture, spec, until, scenario);
                },
                false,
                Some(until),
            );
            fixture.start_running();
            input_service_composer(&mut fixture, until);
            body(&mut fixture, until);
            if fixture.child.try_wait().unwrap().is_none() {
                manual(&mut fixture, b"finish\r", until);
            }
            let status = fixture
                .child
                .poll_until(until)
                .unwrap()
                .expect("service exited in time");
            assert_eq!(status.code(), Some(exit_code));
            let run = fixture.run();
            assert_eq!(run.status, RunStatus::Exited);
            assert_eq!(
                run.cleanup_state,
                CleanupState::Complete,
                "{:?}",
                run.cleanup_diagnostics_json
            );
        }

        pub(crate) mod native {
            use crate::runtime::service::test_support::input_service::*;
            use std::fs::OpenOptions;
            use std::os::unix::fs::OpenOptionsExt;

            pub(crate) fn run(path: &Path) {
                let expires: u64 = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                let directory = path.parent().unwrap();
                let stdin = std::io::stdin();
                disable_echo_and_canonical_input(&stdin);
                set_nonblocking(&stdin);
                let mut journal = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(directory.join("service-input-lines.jsonl"))
                    .unwrap();
                let mut output = std::io::stdout().lock();
                output.write_all(b"review-native-ready\r\n").unwrap();
                output.write_all(SYNTHETIC_EMPTY).unwrap();
                output.flush().unwrap();
                let mut input = stdin.lock();
                let mut pending = Vec::new();
                let mut composer_shown = true;
                loop {
                    assert!(
                        crate::time::Clock::monotonic_sample(&Clock)
                            .unwrap()
                            .monotonic_ns
                            < expires,
                        "original owned native lifetime"
                    );
                    let mut bytes = [0; 4096];
                    let n = match input.read(&mut bytes) {
                        Ok(0) => return,
                        Ok(n) => n,
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::WouldBlock | ErrorKind::Interrupted
                            ) =>
                        {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(cause) => panic!("native input: {cause}"),
                    };
                    pending.extend_from_slice(&bytes[..n]);
                    assert!(pending.len() <= 65536);
                    if composer_shown && let Some(echo) = composer_echo(&pending) {
                        output.write_all(&echo).unwrap();
                        output.flush().unwrap();
                    }
                    while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                        let mut line = pending.drain(..=end).collect::<Vec<_>>();
                        assert_eq!(line.pop(), Some(b'\n'));
                        if line.last() == Some(&b'\r') {
                            line.pop();
                        }
                        let line = String::from_utf8(line).unwrap();
                        if line.ends_with("finish") {
                            return;
                        }
                        if line == FORM_LINE {
                            composer_shown = false;
                            output.write_all(FORM).unwrap();
                            output.flush().unwrap();
                            continue;
                        }
                        writeln!(journal, "{}", json!({"line":line})).unwrap();
                        journal.sync_all().unwrap();
                        output
                            .write_all(format!("review-answer={line}\r\n").as_bytes())
                            .unwrap();
                        output.write_all(SYNTHETIC_EMPTY).unwrap();
                        output.flush().unwrap();
                        composer_shown = true;
                    }
                }
            }

            fn composer_echo(pending: &[u8]) -> Option<Vec<u8>> {
                if pending.contains(&b'\n') {
                    return None;
                }
                let text = super::super::unframe(pending);
                let text: Vec<u8> = text
                    .into_iter()
                    .skip_while(|byte| *byte == 0x1b)
                    .filter(|byte| !byte.is_ascii_control())
                    .collect();
                (!text.is_empty()).then(|| {
                    crate::coding_agent::test_support::synthetic_composer_echo(
                        &String::from_utf8_lossy(&text),
                    )
                })
            }
        }
    }

    fn unframe(bytes: &[u8]) -> Vec<u8> {
        let mut text = bytes.to_vec();
        for marker in [b"\x1b[200~", b"\x1b[201~"] {
            while let Some(at) = text
                .windows(marker.len())
                .position(|window| window == marker)
            {
                text.drain(at..at + marker.len());
            }
        }
        text
    }

    pub(crate) mod observation_services {
        use crate::error::CafleetError;
        use crate::runtime::service::test_support::*;
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;

        pub(crate) fn synthetic(fixture: &mut Fixture, spec: &mut SpawnSpec) {
            configure(
                fixture,
                spec,
                ServiceConfiguration::new(ServiceScenario::Observation),
            );
        }

        pub(crate) fn configure(
            fixture: &mut Fixture,
            spec: &mut SpawnSpec,
            config: ServiceConfiguration,
        ) {
            spec.environment.push((
                "CAFLEET_REVIEW_NATIVE_START".into(),
                fixture
                    ._dir
                    .path()
                    .join("native-started")
                    .to_str()
                    .unwrap()
                    .into(),
            ));
            fixture.conn.execute("UPDATE member_runs SET native_version='0.0.1-synthetic',coverage='tested' WHERE run_id=?1",[fixture.run.run_id]).unwrap();
            fixture.run =
                crate::broker::runtime::get_run(&fixture.conn, fixture.run.run_id).unwrap();
            let script = fixture._dir.path().join("owned-observation-process");
            private_write(&script,b"#!/bin/sh\nif [ \"$1\" = --version ]; then printf '0.0.1-synthetic\\n'; exit 0; fi\n/usr/bin/touch \"$CAFLEET_REVIEW_NATIVE_START\"\nprintf 'review-native-ready\\n'\nwhile IFS= read -r line; do case \"$line\" in finish) exit 0 ;; form*) printf '\\033[2J\\033[19;1HSynthetic permission request\\r\\nOperation: write %s.txt\\r\\n> Allow once\\r\\n  Deny once\\r\\nRequest form: synthetic-only\\r\\nSelection: ' \"$line\" ;; transient) printf '\\033[2J\\033[19;1HSynthetic permission request\\r\\nOperation: write transient.txt\\r\\n> Allow once\\r\\n  Deny once\\r\\nRequest form: synthetic-only\\r\\nSelection: \\033[2J\\033[Hworking' ;; *) printf 'review-answer=%s\\n' \"$line\" ;; esac; done\n");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            spec.argv = vec![
                script.to_str().unwrap().into(),
                "--no-daemon".into(),
                "--approve-for-me".into(),
            ];
            config.write(fixture);
        }

        pub(crate) struct Hooks {
            pub(crate) directory: std::path::PathBuf,
        }
        impl WriterHooks for Hooks {
            fn before(
                &self,
                boundary: WriterBoundary,
                bound: &crate::runtime::writer::StepBound,
            ) -> Result<(), CafleetError> {
                if matches!(boundary, WriterBoundary::Persist)
                    && self.directory.join("fail-persist").exists()
                {
                    return Err(CafleetError::DatabaseBusy(
                        "owned synthetic persist busy".into(),
                    ));
                }
                if matches!(boundary, WriterBoundary::Persist) {
                    match std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(self.directory.join("persist-entered"))
                    {
                        Ok(_) => {}
                        Err(cause) if cause.kind() == ErrorKind::AlreadyExists => {}
                        Err(cause) => return Err(io_error(cause)),
                    }
                    while self.directory.join("block-persist").exists() {
                        if bound.check().is_err() {
                            return Err(CafleetError::DeadlineExceeded);
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
                Ok(())
            }
        }
        pub(crate) fn run_configured(
            settings: &Settings,
            descriptor: &Path,
            config: &Path,
        ) -> Result<i32, CafleetError> {
            let bytes = std::fs::read(config).map_err(io_error)?;
            let selected: ServiceConfiguration =
                serde_json::from_slice(&bytes).map_err(io_error)?;
            let services = crate::runtime::service::RunnerDependencies {
                behavior: Some(selected.scenario.behavior()),
                clock: Arc::new(crate::time::SystemClock),
                diagnostics: Default::default(),
                writer_hooks: Arc::new(Hooks {
                    directory: config.parent().unwrap().to_path_buf(),
                }),
                capture: None,
                observation_hooks: selected
                    .observation_fault
                    .map(|fault| fault.hooks(config.parent().unwrap())),
                input_stage_settle_override: selected
                    .input_stage_settle_ms
                    .map(Duration::from_millis),
                preview_sweep: false,
            };
            crate::runtime::service::run_service(settings, descriptor, services)
        }
        pub(crate) use crate::runtime::observation::native_capture::test_support::private_write;
        pub(crate) fn wait_until(ready: impl FnMut() -> bool) {
            crate::runtime::writer::test_support::wait_until_within(Duration::from_secs(3), ready);
        }
        /// Every persisted event kind of `run_id`, in event-sequence order.
        pub(crate) fn kinds(conn: &rusqlite::Connection, run_id: i64) -> Vec<String> {
            conn.prepare(
                "SELECT kind FROM member_runtime_events WHERE run_id=?1 ORDER BY event_seq",
            )
            .unwrap()
            .query_map([run_id], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        }
        pub(crate) fn count(fixture: &ServiceFixture, kind: &str) -> i64 {
            fixture
                .fixture
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM member_runtime_events WHERE run_id=?1 AND kind=?2",
                    rusqlite::params![fixture.fixture.run.run_id, kind],
                    |row| row.get(0),
                )
                .unwrap()
        }
        pub(crate) fn health(fixture: &mut ServiceFixture) -> Value {
            fixture.control("health")
        }

        pub(crate) fn capture(fixture: &mut Fixture, spec: &mut SpawnSpec) {
            let arm_path = fixture._dir.path().join("capture-arm.json");
            let arm_parent = arm_path.parent().expect("owned capture arm parent");
            std::fs::set_permissions(arm_parent, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(
                std::fs::symlink_metadata(arm_parent)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            synthetic(fixture, spec);
            let detection = crate::coding_agent::CodingAgent::Codex.detection_coverage();
            fixture
                .conn
                .execute(
                    "UPDATE member_runs SET coverage=?1 WHERE run_id=?2",
                    rusqlite::params![detection.as_str(), fixture.run.run_id],
                )
                .unwrap();
            fixture.run = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
            let evidence = fixture._dir.path().join("synthetic-source.json");
            private_write(
                &evidence,
                b"{\"kind\":\"synthetic\",\"version\":\"0.0.1-synthetic\"}",
            );
            let hash = |path: &Path| sha256_hex(&std::fs::read(path).unwrap());
            let current = std::env::current_exe().unwrap();
            let executable = Path::new(&spec.argv[0]);
            let producer = json!({"schema_version":1,"kind":"synthetic","source_manifest_ref":evidence,"source_manifest_sha256":hash(&evidence),"libtest_executable_path":current,"libtest_executable_sha256":crate::runtime::observation::native_capture::test_support::libtest_digest(),"parser_version":"0.18.1","collector_version":"1","catalog_origin":"bundled_unknown","native_executable":{"path":executable,"sha256":hash(executable),"version":"0.0.1-synthetic","version_evidence_ref":evidence},"launch_evidence_ref":evidence,"environment_evidence_ref":evidence});
            let producer_path = fixture._dir.path().join("capture-producer.json");
            private_write(&producer_path, &serde_json::to_vec(&producer).unwrap());
            let policy = fixture._dir.path().join("capture-policy.json");
            private_write(&policy, b"{\"schema_version\":1,\"masks\":[]}");
            let output = fixture._dir.path().join("capture-output");
            std::fs::create_dir(&output).unwrap();
            std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o700)).unwrap();
            let paths =
                RuntimePaths::for_run(&fixture.run.database_identity_json, fixture.run.run_id)
                    .unwrap();
            let config = crate::runtime::observation::native_capture::NativeCaptureConfig {
                schema_version: 1,
                database_url: format!("sqlite:///{}", fixture.conn.path().unwrap()),
                descriptor_path: paths.descriptor,
                expected_run_id: fixture.run.run_id,
                expected_launch_nonce: fixture.run.launch_nonce.clone(),
                arm_path,
                output_directory: output,
                producer_manifest_path: producer_path,
                capture_policy_path: policy,
            };
            private_write(
                &fixture._dir.path().join("capture-config.json"),
                &serde_json::to_vec(&config).unwrap(),
            );
        }
    }

    pub(crate) mod injected_failures {
        use crate::error::CafleetError;
        use crate::runtime::service::test_support::observation_services::count;
        use crate::runtime::service::test_support::observation_services::health;
        use crate::runtime::service::test_support::observation_services::private_write;
        use crate::runtime::service::test_support::*;
        use crate::runtime::writer::test_support::wait_until_within;
        use std::sync::Arc;

        pub(crate) const CANARY: &str = "private-observation-fault-canary";

        struct Hooks(PathBuf);

        impl ObservationHooks for Hooks {
            fn before(
                &self,
                site: ObservationPhase,
                operation: ObservationOperation,
            ) -> Result<(), CafleetError> {
                if site != ObservationPhase::Resize || operation != ObservationOperation::Detector {
                    return Ok(());
                }
                let arm = self.0.join("observation-fault-armed");
                if !arm.try_exists().map_err(io_error)? {
                    return Ok(());
                }
                std::fs::remove_file(arm).map_err(io_error)?;
                private_write(
                    &self.0.join("observation-fault-fired"),
                    format!("{site:?}/{operation:?}").as_bytes(),
                );
                Err(error(CANARY))
            }
        }
        #[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
        #[serde(rename_all = "snake_case")]
        pub(crate) enum DetectorFault {
            Resize,
        }

        impl DetectorFault {
            pub(super) fn hooks(self, directory: &Path) -> Arc<dyn ObservationHooks> {
                Arc::new(Hooks(directory.to_path_buf()))
            }
        }

        pub(crate) fn configure(fixture: &mut Fixture, spec: &mut SpawnSpec, fault: DetectorFault) {
            observation_services::configure(
                fixture,
                spec,
                ServiceConfiguration {
                    observation_fault: Some(fault),
                    ..ServiceConfiguration::new(ServiceScenario::Observation)
                },
            );
        }

        pub(crate) fn arm(fixture: &ServiceFixture) {
            private_write(&fixture.path("observation-fault-armed"), b"one-shot");
        }
        pub(crate) fn assert_fired(fixture: &ServiceFixture, expected: &str) {
            let path = fixture.path("observation-fault-fired");
            wait_until_within(Duration::from_secs(30), || path.exists());
            assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
            assert!(!fixture.path("observation-fault-armed").exists());
        }
        pub(crate) fn assert_private_cause_stays_local(fixture: &ServiceFixture) {
            let mut statement = fixture.fixture.conn.prepare(
        "SELECT payload_json FROM member_runtime_events UNION ALL SELECT evidence_json FROM member_interactions UNION ALL SELECT text FROM messages UNION ALL SELECT cleanup_diagnostics_json FROM member_runs WHERE cleanup_diagnostics_json IS NOT NULL",
    ).unwrap();
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap();
            for row in rows {
                assert!(!row.unwrap().contains(CANARY));
            }
        }
        pub(crate) fn assert_durable_gap(fixture: &ServiceFixture) {
            wait_until_within(Duration::from_secs(30), || {
                count(fixture, "runner_degraded") >= 2
            });
            let payloads: Vec<String> = fixture.fixture.conn.prepare(
        "SELECT payload_json FROM member_runtime_events WHERE run_id=?1 AND kind='runner_degraded' ORDER BY event_seq",
    ).unwrap().query_map([fixture.fixture.run.run_id], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
            let causes: Vec<Value> = payloads
                .iter()
                .map(|text| serde_json::from_str::<Value>(text).unwrap()["cause"].clone())
                .collect();
            assert!(causes.iter().any(|cause| cause["kind"] == "observer_error"
                && cause["gap_count"].as_u64().unwrap() > 0));
            assert!(
                causes
                    .iter()
                    .any(|cause| cause["kind"] == "storage_recovered")
            );
        }
        pub(crate) fn assert_live_after_fault(
            fixture: &mut ServiceFixture,
            expected_diagnostic: &str,
        ) {
            assert!(fixture.child.try_wait().unwrap().is_none());
            let status = health(fixture);
            assert!(
                status["observation"]["eligibility"]
                    .as_str()
                    .is_some_and(|eligibility| eligibility.starts_with("hold:")),
                "{status}"
            );
            assert!(status["observation"]["gap_count"].as_u64().unwrap() > 0);
            if let Some(diagnostic) = status["observation"]["diagnostic"].as_str() {
                assert_eq!(diagnostic, expected_diagnostic);
            }
            fixture.assert_manual_io();
            assert_durable_gap(fixture);
        }
        pub(crate) fn shutdown_reply(fixture: &mut ServiceFixture) -> ShutdownOutcome {
            serde_json::from_value(fixture.control("shutdown")).unwrap()
        }
    }

    pub(crate) mod scenario {
        use std::cell::Cell;
        use std::io;
        use std::rc::Rc;
        use std::sync::Arc;
        use std::time::Duration;
        use std::time::Instant;

        use crate::broker::runtime as storage;
        use crate::coding_agent::CodingAgent;
        use crate::coding_agent::ComposerOperation;
        use crate::coding_agent::geometry::TextWindow;
        use crate::coding_agent::terminal::LiteralFraming;
        use crate::coding_agent::test_support::{
            BehaviorOverride, ComposerCase, PlainLimitCase, SYNTHETIC_VERSION,
        };
        use crate::error::CafleetError;
        use crate::runtime::service::InputTurnIo;
        use crate::runtime::service::InputTurnOutcome;
        use crate::runtime::service::InputTurns;
        use crate::runtime::service::SystemRequestTokens;
        use crate::runtime::service::input_deadline;
        use crate::runtime::service::test_support::input_service::SYNTHETIC_EMPTY;
        use crate::runtime::service::tick_sleep;
        use crate::runtime::test_support::Fixture;
        use crate::runtime::transport::test_support::FakeDisplay;
        use crate::runtime::transport::test_support::FakeInput;
        use crate::runtime::writer::test_support::WriterFixture;
        use crate::runtime::writer::test_support::YieldingClock;
        use crate::runtime::*;
        use crate::time::Clock;
        use crate::time::test_support::TestClock;

        /// Every scenario's shutdown unit, so a storage deadline lies 400 ms of virtual time out.
        const SHUTDOWN_UNIT: Duration = Duration::from_millis(100);
        const TURN_LIMIT: usize = 100_000;

        #[derive(Clone, Copy)]
        pub(crate) enum Step {
            Screen(&'static str),
            Type(&'static [u8]),
            Prompt {
                key: &'static str,
                literal: &'static str,
            },
            Exec {
                key: &'static str,
                literal: &'static str,
            },
            Reconcile(&'static str),
            Message(&'static str),
            /// Another writer takes the member's pane input lock.
            HoldPane,
            ReleasePane,
        }

        #[derive(Default)]
        pub(crate) struct NativeChild {
            pub(in crate::runtime) screens: FakeInput,
            pub(crate) written: Vec<u8>,
            pub(crate) write_limit: Option<usize>,
            pub(crate) write_stop_after: Option<usize>,
            pub(crate) refuse_paste_close: bool,
            pub(crate) before_next_write: Option<Box<dyn FnOnce() -> io::Result<()>>>,
            pub(in crate::runtime) redraw: Option<(Vec<u8>, Vec<u8>)>,
            pub(in crate::runtime) painter:
                Option<crate::coding_agent::test_support::ComposerPainter>,
            pub(in crate::runtime) typed: Vec<u8>,
            /// Whether the runner's input coordinator, rather than the human, is writing.
            pub(in crate::runtime) programmatic: bool,
            pub(in crate::runtime) busy_tape:
                Option<crate::runtime::preview::test_support::BusyTape>,
        }

        impl NativeChild {
            pub(crate) fn draw(&mut self, screen: Vec<u8>) {
                assert!(!screen.is_empty(), "an empty read is end of file");
                self.screens.chunks.push_back(screen);
            }

            /// Adds the printable text of `bytes` to the composer; escape sequences such as a
            /// lone Escape or a pointer report paint nothing, and paste markers frame text.
            fn echo(&mut self, bytes: &[u8]) {
                let Some(painter) = &self.painter else {
                    return;
                };
                let text = super::unframe(bytes);
                if text.is_empty()
                    || text[0] == 0x1b
                    || (!self.programmatic && self.typed.is_empty())
                {
                    return;
                }
                self.typed
                    .extend(text.into_iter().filter(|byte| !byte.is_ascii_control()));
                let echo = painter(&String::from_utf8_lossy(&self.typed));
                self.screens.chunks.push_back(echo);
            }
        }

        impl ByteInput for NativeChild {
            fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.screens.try_read(bytes)
            }
        }

        impl PtyIo for NativeChild {
            fn wait_writable(&mut self, _: Instant) -> io::Result<()> {
                if self.write_limit == Some(0)
                    || self
                        .write_stop_after
                        .is_some_and(|offset| self.written.len() >= offset)
                {
                    Err(io::ErrorKind::TimedOut.into())
                } else {
                    Ok(())
                }
            }

            fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let result = (|| {
                    if let Some(before) = self.before_next_write.take() {
                        before()?;
                    }
                    if self.refuse_paste_close && bytes == b"\x1b[201~" {
                        return Ok(0);
                    }
                    if self
                        .write_stop_after
                        .is_some_and(|offset| self.written.len() >= offset)
                    {
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    let bytes =
                        &bytes[..self.write_limit.map_or(bytes.len(), |n| n.min(bytes.len()))];
                    if bytes.is_empty() {
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    self.written.extend_from_slice(bytes);
                    if let Some((submit, screen)) = &self.redraw
                        && self.written.ends_with(submit)
                    {
                        self.typed.clear();
                        self.screens.chunks.push_back(screen.clone());
                    } else {
                        self.echo(bytes);
                    }
                    Ok(bytes.len())
                })();
                if let Some(tape) = &self.busy_tape {
                    tape.pty(bytes, &result, !self.programmatic);
                }
                result
            }
            fn resize(&mut self, _: TerminalSize) -> Result<()> {
                Ok(())
            }
            fn close(&mut self) -> Result<()> {
                Ok(())
            }
        }

        pub(crate) fn screen_bytes(id: &str) -> Vec<u8> {
            use crate::coding_agent::detector::test_support::bundled_screen;
            use crate::coding_agent::detector::test_support::native_fixture_bytes;
            native_fixture_bytes(&bundled_screen(id))
        }

        pub(crate) fn codex_composer_frame(size: TerminalSize, literal: &str) -> Vec<u8> {
            let border = "─".repeat(usize::from(size.cols));
            let width = usize::from(size.cols) - 3;
            let mut remaining = literal;
            let mut lines = Vec::new();
            while let Some((end, _)) = remaining.char_indices().nth(width) {
                let boundary = if remaining[end..].starts_with(' ') {
                    end
                } else {
                    remaining[..end]
                        .rfind(' ')
                        .expect("the modelled long Codex literal has word breaks")
                };
                lines.push(&remaining[..boundary]);
                remaining = &remaining[boundary + 1..];
            }
            lines.push(if literal.is_empty() {
                "\x1b[2mAsk Codex\x1b[0m"
            } else {
                remaining
            });
            let editor_end = size.rows - 2;
            let upper = size.rows - 2 - u16::try_from(lines.len()).unwrap();
            let cursor = remaining.chars().count() + 3;
            let shown = lines.join("\r\n  ");
            format!("\x1b[?1049h\x1b[2J\x1b[{upper};1H{border}\r\n\x1b[1m›\x1b[0m {shown}\r\n{border}\r\n  GPT-6\x1b[{editor_end};{cursor}H").into_bytes()
        }

        pub(in crate::runtime) struct NativeScreen {
            pub(in crate::runtime) backend: CodingAgent,
            pub(in crate::runtime) version: String,
            pub(in crate::runtime) size: TerminalSize,
        }

        fn native_screen(id: &str) -> NativeScreen {
            let (backend, file) = crate::coding_agent::terminal::test_support::bundled_file(id);
            let screen = &file["screens"][id];
            let dimension = |key: &str| u16::try_from(screen[key].as_u64().unwrap()).unwrap();
            NativeScreen {
                backend,
                version: screen["native_version"].as_str().unwrap().into(),
                size: TerminalSize {
                    rows: dimension("rows"),
                    cols: dimension("cols"),
                },
            }
        }
        struct ScenarioIo<'a> {
            clock: &'a TestClock,
            controller: &'a mut ObservationController,
            writer: &'a EventWriter,
            transport: &'a mut Transport,
            human: &'a mut FakeInput,
            child: &'a mut NativeChild,
            display: &'a mut FakeDisplay,
            failed_drains: &'a mut Option<Vec<Instant>>,
        }

        impl InputTurnIo for ScenarioIo<'_> {
            fn clock(&self) -> &dyn Clock {
                self.clock
            }
            fn controller(&self) -> &ObservationController {
                self.controller
            }
            fn result_writer_failure(&self, input_id: i64) -> Option<&'static str> {
                self.writer.delivery_result_failure(input_id)
            }
            fn quiesce(
                &mut self,
                coordinator: &mut InputCoordinator,
                deadline: Instant,
            ) -> std::result::Result<InputDrain, InputFailure> {
                if let Some(deadlines) = self.failed_drains.as_mut() {
                    deadlines.push(deadline);
                    return Err(InputContext::default().failure(CafleetError::DeadlineExceeded));
                }
                coordinator.progress_with_manual(self.transport, |transport| {
                    transport.quiesce_for_input(
                        self.human,
                        self.child,
                        self.display,
                        &mut self.controller.observer(self.writer, self.clock),
                        deadline,
                    )
                })
            }
            fn advance(
                &mut self,
                coordinator: &mut InputCoordinator,
                conn: &mut rusqlite::Connection,
                deadline: Instant,
            ) -> Result<Option<InputControlReply>> {
                self.child.programmatic = true;
                let advanced = coordinator
                    .advance(
                        conn,
                        self.transport,
                        self.human,
                        self.child,
                        self.controller,
                        deadline,
                    )
                    .map_err(CafleetError::from);
                self.child.programmatic = false;
                advanced
            }
            fn advance_message(
                &mut self,
                coordinator: &mut InputCoordinator,
                conn: &mut rusqlite::Connection,
                allow_stage: bool,
                deadline: Instant,
            ) -> Result<()> {
                self.child.programmatic = true;
                let advanced = coordinator.advance_message(
                    conn,
                    self.transport,
                    self.human,
                    self.child,
                    self.display,
                    self.controller,
                    self.writer,
                    allow_stage,
                    deadline,
                    || false,
                    || false,
                );
                self.child.programmatic = false;
                advanced
            }
            fn terminate_requested(&self) -> bool {
                false
            }
            fn resize_requested(&self) -> bool {
                false
            }
            fn shutdown_deadlines(&self) -> ShutdownDeadlines {
                ShutdownDeadlines::starting_now(self.clock)
            }
            fn observe_exit(&mut self) -> Result<Option<ShutdownDeadlines>> {
                Ok(None)
            }
        }

        pub(crate) struct Runner {
            pub(crate) clock: Arc<TestClock>,
            pub(crate) fixture: Fixture,
            _artifacts: RunArtifacts,
            pub(crate) writer: EventWriter,
            pub(crate) controller: ObservationController,
            pub(crate) transport: Transport,
            pub(crate) coordinator: InputCoordinator,
            pub(crate) human: FakeInput,
            pub(crate) child: NativeChild,
            pub(crate) display: FakeDisplay,
            pub(crate) failed_drains: Option<Vec<Instant>>,
            pub(crate) replies: Vec<std::result::Result<InputControlReply, CafleetError>>,
            pub(crate) held_pane: Option<crate::pane_lock::PaneLock>,
            turns: InputTurns,
            paint: Option<Rc<Cell<Paint>>>,
            tracks_real_time: bool,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Paint {
            Whole,
            Contradicting,
            Empty,
        }

        pub(in crate::runtime::service) fn synthetic_draft(typed: &str) -> Vec<u8> {
            let col = "Synthetic input: ".len() + typed.chars().count() + 1;
            format!("\x1b[23;1H\x1b[2KSynthetic input: {typed}\r\n\x1b[2KState end\x1b[23;{col}H")
                .into_bytes()
        }

        fn synthetic_paint(paint: Paint, typed: &str) -> Vec<u8> {
            use crate::coding_agent::test_support::synthetic_composer_echo;
            use crate::coding_agent::test_support::synthetic_composer_line;
            match paint {
                Paint::Whole if typed.starts_with("[cafleet #") => synthetic_draft(typed),
                Paint::Whole => synthetic_composer_echo(typed),
                Paint::Contradicting => format!(
                    "\x1b[2J\x1b[23;1H{}\r\nState end",
                    synthetic_composer_line("an unrelated draft")
                )
                .into_bytes(),
                Paint::Empty => SYNTHETIC_EMPTY.to_vec(),
            }
        }

        impl Runner {
            pub(crate) fn new(screen: &str, redraw: Option<&str>) -> Self {
                Self::with_clock_lead(screen, redraw, crate::runtime::test_support::VIRTUAL_LEAD)
            }

            pub(crate) fn with_clock_lead(
                screen: &str,
                redraw: Option<&str>,
                clock_lead: Duration,
            ) -> Self {
                let native = native_screen(screen);
                let painter: Option<crate::coding_agent::test_support::ComposerPainter> =
                    if native.backend == CodingAgent::Codex {
                        let size = native.size;
                        Some(Box::new(move |typed| codex_composer_frame(size, typed)))
                    } else {
                        crate::coding_agent::terminal::test_support::native_composer_painter(
                            native.backend,
                            native.size,
                            &screen_bytes(screen),
                        )
                    };
                Self::build(
                    None,
                    native,
                    screen_bytes(screen),
                    painter,
                    redraw.map(screen_bytes),
                    clock_lead,
                )
            }

            pub(crate) fn message_runner(paint: Paint) -> Self {
                let mut runner = Self::synthetic_with(Rc::new(Cell::new(paint)), |composer| {
                    composer.prompt.as_mut().unwrap().plain_limit =
                        Some(PlainLimitCase::Bytes(128));
                    composer.geometry.text_window = TextWindow::Fraction {
                        fraction: 0.0,
                        offset: 0,
                        min: 2,
                    };
                });
                runner.resize_editor(160);
                runner.clear_synthetic_screen();
                runner.settle();
                runner
            }

            pub(crate) fn resize_editor(&mut self, cols: u16) {
                let size = TerminalSize { rows: 24, cols };
                self.transport.resize(&mut self.child, size).unwrap();
            }

            pub(crate) fn clear_synthetic_screen(&mut self) {
                self.child.draw(SYNTHETIC_EMPTY.to_vec());
            }

            pub(crate) fn synthetic_with(
                paint: Rc<Cell<Paint>>,
                change: impl FnOnce(&mut ComposerCase),
            ) -> Self {
                let mut composer = ComposerCase::default();
                change(&mut composer);
                let behavior = BehaviorOverride::composer(composer);
                let native = NativeScreen {
                    backend: CodingAgent::Codex,
                    version: SYNTHETIC_VERSION.into(),
                    size: TerminalSize { rows: 24, cols: 80 },
                };
                let mut runner = Self::build(
                    Some(behavior),
                    native,
                    SYNTHETIC_EMPTY.to_vec(),
                    Some(Box::new({
                        let paint = paint.clone();
                        move |typed: &str| synthetic_paint(paint.get(), typed)
                    })),
                    Some(SYNTHETIC_EMPTY.to_vec()),
                    crate::runtime::test_support::VIRTUAL_LEAD,
                );
                runner.paint = Some(paint);
                runner
            }

            pub(crate) fn repaint(&mut self, paint: Paint) {
                self.set_paint(paint);
                let typed = String::from_utf8_lossy(&self.child.typed).into_owned();
                self.child.draw(synthetic_paint(paint, &typed));
            }

            pub(in crate::runtime) fn build(
                behavior: Option<BehaviorOverride>,
                native: NativeScreen,
                screen: Vec<u8>,
                painter: Option<crate::coding_agent::test_support::ComposerPainter>,
                redraw: Option<Vec<u8>>,
                clock_lead: Duration,
            ) -> Self {
                let clock = Arc::new(
                    TestClock::starting_at(Instant::now() + clock_lead)
                        .with_shutdown_unit(SHUTDOWN_UNIT),
                );
                let WriterFixture {
                    mut fixture,
                    artifacts,
                    lock,
                } = WriterFixture::new();
                let coverage = behavior.as_ref().map_or_else(
                    || native.backend.detection_coverage(),
                    BehaviorOverride::detection_coverage,
                );
                fixture
                    .conn
                    .execute(
                        "UPDATE member_runs SET backend=?1,native_version=?2,coverage=?3 WHERE run_id=?4",
                        rusqlite::params![
                            native.backend.name(),
                            native.version,
                            coverage.as_str(),
                            fixture.run.run_id
                        ],
                    )
                    .unwrap();
                fixture
                    .conn
                    .execute(
                        "UPDATE member_placements SET coding_agent=?1 WHERE member_id=?2",
                        rusqlite::params![native.backend.name(), fixture.run.member_id],
                    )
                    .unwrap();
                fixture.run = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
                let mut controller =
                    ObservationController::new(&fixture.run, behavior.as_ref()).unwrap();
                let writer = EventWriter::start(
                    format!("sqlite:///{}", fixture.conn.path().unwrap()),
                    fixture.run.clone(),
                    lock.clone(),
                    Arc::new(YieldingClock(clock.clone())),
                    crate::runtime::diagnostics::RunnerDiagnostics::default(),
                )
                .unwrap();
                let child = ProcessIdentity::current().unwrap();
                fixture
                    .conn
                    .execute(
                        "UPDATE member_runs SET status='running',child_pid=?1,child_start_identity=?2,started_at=?3 WHERE run_id=?4",
                        rusqlite::params![
                            child.pid,
                            child.start_identity,
                            clock.wall_stamp(),
                            fixture.run.run_id
                        ],
                    )
                    .unwrap();
                fixture.run = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
                let mut transport = Transport::new(
                    native.size,
                    TransportLimits {
                        input_bytes: 65536,
                        display_bytes: 262144,
                        bytes_per_tick: 16384,
                    },
                    clock.clone(),
                )
                .unwrap();
                InputCoordinator::configure_transport(
                    behavior.as_ref(),
                    &fixture.run,
                    &mut transport,
                )
                .unwrap();
                controller
                    .started(&fixture.run, &transport.snapshot(), &writer, clock.as_ref())
                    .unwrap();
                let coordinator = InputCoordinator::new(
                    &mut fixture.conn,
                    &fixture.run,
                    lock,
                    InputServices {
                        behavior: behavior.clone(),
                        token_source: Box::new(SystemRequestTokens),
                        clock: clock.clone(),
                        stage_settle_override: None,
                        hooks: crate::runtime::input::test_support::default_input_hooks(),
                    },
                    clock.now() + Duration::from_secs(10),
                )
                .unwrap();
                let redraw = redraw.map(|bytes| {
                    let plan = behavior
                        .as_ref()
                        .map_or_else(
                            || native.backend.composer_plan(ComposerOperation::Prompt),
                            |behavior| behavior.composer_plan(ComposerOperation::Prompt),
                        )
                        .expect("a redraw after submit needs a prompt plan");
                    let submit = plan
                        .stages("x", LiteralFraming::Plain)
                        .unwrap()
                        .into_iter()
                        .last()
                        .expect("a prompt plan ends with its submit key");
                    (submit, bytes)
                });
                let mut child = NativeChild {
                    redraw,
                    painter,
                    ..Default::default()
                };
                child.draw(screen);
                Self {
                    clock,
                    fixture,
                    _artifacts: artifacts,
                    writer,
                    controller,
                    transport,
                    coordinator,
                    human: FakeInput::default(),
                    child,
                    display: FakeDisplay::default(),
                    failed_drains: None,
                    replies: Vec::new(),
                    held_pane: None,
                    turns: InputTurns::new(),
                    paint: None,
                    tracks_real_time: clock_lead.is_zero(),
                }
            }

            pub(crate) fn step(&mut self, step: Step) {
                match step {
                    Step::Screen(id) => self.child.draw(screen_bytes(id)),
                    Step::Type(bytes) => {
                        assert!(!bytes.is_empty(), "an empty read is end of file");
                        self.human.chunks.push_back(bytes.to_vec());
                    }
                    Step::Prompt { key, literal } => {
                        self.submit(InputControlOperation::SubmitPrompt(SubmitInput {
                            operation_key: key.into(),
                            input_kind: storage::InputKind::Prompt,
                            literal: literal.into(),
                        }))
                    }
                    Step::Exec { key, literal } => {
                        self.submit(InputControlOperation::SubmitExec(SubmitInput {
                            operation_key: key.into(),
                            input_kind: storage::InputKind::Exec,
                            literal: literal.into(),
                        }))
                    }
                    Step::Reconcile(key) => {
                        let input =
                            storage::find_input(&self.fixture.conn, self.fixture.run.run_id, key)
                                .unwrap()
                                .unwrap_or_else(|| panic!("{key} has a receipt"));
                        self.submit(InputControlOperation::Receipt(ReceiptAction::Reconcile {
                            input_id: input.input_id,
                            expected: storage::InputState::Uncertain,
                            disposition: storage::InputDisposition::Submitted,
                            evidence_ref: "audit:pane-shows-the-input".into(),
                        }))
                    }
                    Step::Message(body) => {
                        self.send(body);
                    }
                    Step::HoldPane => {
                        assert!(self.held_pane.is_none(), "one held pane lock");
                        let url = format!("sqlite:///{}", self.fixture.conn.path().unwrap());
                        let placement = crate::broker::get_member(
                            &self.fixture.conn,
                            self.fixture.run.member_id,
                            self.fixture.run.fleet_id,
                        )
                        .unwrap()
                        .unwrap()
                        .placement;
                        self.held_pane = Some(
                            crate::pane_lock::PaneLock::acquire_released(&url, &placement)
                                .unwrap()
                                .expect("the member's pane input lock is free"),
                        );
                    }
                    Step::ReleasePane => {
                        self.held_pane.take().expect("a held pane lock");
                    }
                }
            }

            /// Turns until every queued screen and typed byte is consumed and nothing more moves.
            pub(crate) fn settle(&mut self) {
                for _ in 0..TURN_LIMIT {
                    let start = self.clock.elapsed();
                    self.turn();
                    if self.child.screens.chunks.is_empty()
                        && self.human.chunks.is_empty()
                        && self.turns.idle()
                        && self.clock.elapsed() > start
                    {
                        return;
                    }
                }
                panic!("the scenario settles within {TURN_LIMIT} turns");
            }

            pub(crate) fn run_for(&mut self, duration: Duration) {
                self.run_until(self.clock.elapsed() + duration, |_| false);
            }

            pub(in crate::runtime::service) fn run_until(
                &mut self,
                until: Duration,
                done: impl Fn(&Self) -> bool,
            ) -> bool {
                for _ in 0..TURN_LIMIT {
                    if done(self) {
                        return true;
                    }
                    if self.clock.elapsed() >= until {
                        return false;
                    }
                    self.skip_idle_turns(self.clock.now() + (until - self.clock.elapsed()));
                    self.turn();
                }
                panic!("the scenario reaches {until:?} of virtual time within {TURN_LIMIT} turns");
            }

            pub(crate) fn turn(&mut self) {
                self.try_turn().unwrap();
            }

            pub(crate) fn try_turn(&mut self) -> Result<()> {
                let progress = self.turn_before_idle_sleep()?;
                let pause = tick_sleep(
                    &progress,
                    self.controller.status().next_deadline,
                    self.clock.now(),
                );
                if !pause.is_zero() {
                    self.clock.sleep(pause);
                }
                Ok(())
            }

            pub(crate) fn turn_before_idle_sleep(&mut self) -> Result<TransportProgress> {
                self.await_writer();
                self.catch_up_to_real_time();
                let clock = self.clock.clone();
                let progress = self
                    .coordinator
                    .progress_with_manual(&mut self.transport, |transport| {
                        transport.tick(
                            &mut self.human,
                            &mut self.child,
                            &mut self.display,
                            &mut self.controller.observer(&self.writer, clock.as_ref()),
                        )
                    })
                    .unwrap();
                self.controller
                    .poll(&self.transport.snapshot(), &self.writer, clock.as_ref())
                    .unwrap();
                self.catch_up_to_real_time();
                let mut io = ScenarioIo {
                    clock: clock.as_ref(),
                    controller: &mut self.controller,
                    writer: &self.writer,
                    transport: &mut self.transport,
                    human: &mut self.human,
                    child: &mut self.child,
                    display: &mut self.display,
                    failed_drains: &mut self.failed_drains,
                };
                match self.turns.turn(
                    &mut self.coordinator,
                    &mut self.fixture.conn,
                    &self.fixture.run,
                    &mut io,
                )? {
                    InputTurnOutcome::Continue => {}
                    InputTurnOutcome::Reply { result, .. } => self.replies.push(result),
                    InputTurnOutcome::Shutdown(_) => {
                        unreachable!("a scenario runner requests no shutdown")
                    }
                }
                self.await_writer();
                Ok(progress)
            }

            // SQLite checks real monotonic deadlines in the delayed-commit scenario.
            fn catch_up_to_real_time(&self) {
                if self.tracks_real_time {
                    self.clock
                        .advance(Instant::now().saturating_duration_since(self.clock.now()));
                }
            }

            /// Moves the clock to the next turn that can do work, or to `limit`, while nothing is
            /// in flight: the turns in between read no bytes and reach no timer.
            fn skip_idle_turns(&mut self, limit: Instant) {
                let idle = self.turns.idle()
                    && !self.coordinator.has_deferred_work()
                    && !self.coordinator.message_staged()
                    && self.child.screens.chunks.is_empty()
                    && self.human.chunks.is_empty()
                    && self.transport.pending_input_bytes() == 0
                    && !self.controller.has_pending();
                if !idle {
                    return;
                }
                let now = self.clock.now();
                let wake = self
                    .turns
                    .wakes(&self.coordinator, now)
                    .into_iter()
                    .chain([self.controller.status().next_deadline])
                    .flatten()
                    .chain([limit])
                    .min()
                    .expect("the limit bounds every wake");
                if wake > now {
                    self.clock.advance(wake - now);
                }
            }

            pub(in crate::runtime) fn await_writer(&self) {
                crate::runtime::writer::test_support::yield_until(|| {
                    let status = self.writer.status();
                    status.pending_count == 0 || status.diagnostic.is_some()
                });
            }

            pub(crate) fn submit(&mut self, operation: InputControlOperation) {
                self.catch_up_to_real_time();
                let expires = self.clock.now() + Duration::from_secs(30);
                self.submit_expiring_at(operation, expires);
            }

            pub(in crate::runtime) fn submit_expiring_at(
                &mut self,
                operation: InputControlOperation,
                expires: Instant,
            ) {
                let request = InputControlRequest {
                    identity: ControlIdentity::from_run(&self.fixture.run),
                    expires_at_mono_ns: InputExpiration::capture(expires, self.clock.as_ref())
                        .unwrap()
                        .monotonic_ns(),
                    operation,
                };
                let deadline =
                    input_deadline(&request, self.clock.now(), self.clock.as_ref()).unwrap();
                match self.coordinator.handle_received(
                    &mut self.fixture.conn,
                    request,
                    &self.controller,
                    deadline,
                ) {
                    Ok(Some(reply)) => self.replies.push(Ok(reply)),
                    Ok(None) => self.turns.admit_client(0, deadline).unwrap(),
                    Err(failure) => self.replies.push(Err(CafleetError::from(failure))),
                }
            }

            pub(in crate::runtime) fn send(&mut self, body: &str) -> crate::broker::MessageRecord {
                let run = &self.fixture.run;
                let (director, member) = (run.director_member_id, run.member_id);
                crate::broker::send_message(&mut self.fixture.conn, director, member, body).unwrap()
            }

            pub(crate) fn message_line(&self, body: &str) -> String {
                let message = self.message(body);
                format!(
                    "[cafleet #{} from #{}] resume your work if something was running | body: {body}",
                    message.message_id, message.from_member_id,
                )
            }

            pub(crate) fn message(&self, body: &str) -> crate::broker::MessageRecord {
                let id: i64 = self
                    .fixture
                    .conn
                    .query_row(
                        "SELECT message_id FROM messages WHERE text=?1",
                        [body],
                        |row| row.get(0),
                    )
                    .unwrap_or_else(|cause| panic!("message {body:?}: {cause}"));
                crate::broker::get_message(&self.fixture.conn, id).unwrap()
            }

            pub(crate) fn message_status(&self, body: &str) -> crate::broker::MessageStatus {
                self.message(body).status
            }

            pub(crate) fn set_paint(&self, paint: Paint) {
                self.paint
                    .as_ref()
                    .expect("a synthetic runner paints")
                    .set(paint);
            }

            pub(crate) fn payloads(&self, kind: &str) -> Vec<serde_json::Value> {
                self.fixture
                    .conn
                    .prepare(
                        "SELECT payload_json FROM member_runtime_events WHERE run_id=?1 AND kind=?2 ORDER BY event_seq",
                    )
                    .unwrap()
                    .query_map(rusqlite::params![self.fixture.run.run_id, kind], |row| {
                        row.get::<_, String>(0)
                    })
                    .unwrap()
                    .map(|text| serde_json::from_str(&text.unwrap()).unwrap())
                    .collect()
            }

            pub(in crate::runtime::service) fn probe_while_accounting_pending(
                &mut self,
            ) -> (Vec<u8>, Vec<u8>) {
                use crate::runtime::control::test_support::independent_frame;
                use crate::runtime::service::test_support::{Wire, pty_files};
                use crate::runtime::service::{NativeIo, RunnerLoop};
                use cafleet_terminal::attached::AttachedTerminal;
                use std::os::unix::net::UnixListener;
                use std::sync::atomic::AtomicBool;

                let run = self.fixture.run.clone();
                let clock = self.clock.clone();
                let process = ProcessIdentity::current().unwrap();
                let lock = self.coordinator.test_run_lock();
                let descriptor = LaunchDescriptor::new(&run, self.fixture.spec()).unwrap();
                let listener = UnixListener::bind(&self._artifacts.paths.control_socket).unwrap();
                listener.set_nonblocking(true).unwrap();
                let request = independent_frame(
                    &serde_json::to_vec(&LifecycleRequest::health(&run)).unwrap(),
                );
                let replacement = InputCoordinator::new(
                    &mut self.fixture.conn,
                    &run,
                    lock.clone(),
                    InputServices {
                        behavior: None,
                        token_source: Box::new(SystemRequestTokens),
                        clock: clock.clone(),
                        stage_settle_override: None,
                        hooks: crate::runtime::input::test_support::default_input_hooks(),
                    },
                    clock.now() + Duration::from_secs(1),
                )
                .unwrap();
                let retained = std::mem::replace(&mut self.coordinator, replacement);
                let size = TerminalSize { rows: 24, cols: 80 };
                let (_master, slave) = pty_files(size.rows, size.cols);
                let mut terminal = AttachedTerminal::new(&slave).unwrap();
                let mut pty = PtySession::prepare(size, clock.clone()).unwrap();
                let terminate = AtomicBool::new(false);
                let resize = AtomicBool::new(false);
                let mut service = RunnerLoop {
                    native: NativeIo {
                        terminal: &mut terminal,
                        pty: &mut pty,
                        transport: &mut self.transport,
                        controller: &mut self.controller,
                        writer: &self.writer,
                        clock: clock.as_ref(),
                    },
                    conn: &mut self.fixture.conn,
                    original: &run,
                    run: run.clone(),
                    lock: &lock,
                    artifacts: &self._artifacts,
                    descriptor: &descriptor,
                    process: &process,
                    creator: &process,
                    listener: &listener,
                    terminate: &terminate,
                    resize: &resize,
                    behavior: None,
                    clock: clock.clone(),
                    capture: None,
                    input_stage_settle_override: None,
                    handshake_deadline: clock.now(),
                    clients: Vec::new(),
                    next_client: 1,
                    creator_connection: None,
                    started: true,
                    coordinator: Some(retained),
                    turns: InputTurns::new(),
                    shutdown_client: None,
                    native_exit: None,
                };
                let reply = std::thread::scope(|scope| {
                    let path = &self._artifacts.paths.control_socket;
                    let client = scope.spawn(|| {
                        Wire::connect(path)
                            .unwrap()
                            .exchange_frame(&request)
                            .unwrap()
                    });
                    let deadline = Instant::now() + Duration::from_secs(1);
                    while !client.is_finished() {
                        assert!(
                            Instant::now() < deadline,
                            "Member health request did not return"
                        );
                        if service.clients.is_empty() {
                            service.accept().unwrap();
                        }
                        if !service.clients.is_empty() {
                            assert!(service.serve_client(0).unwrap().is_none());
                            service.clients[0].flush().unwrap();
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    client.join().unwrap()
                });
                self.coordinator = service.coordinator.take().unwrap();
                (request, reply)
            }

            pub(crate) fn event_kinds(&self) -> Vec<String> {
                super::observation_services::kinds(&self.fixture.conn, self.fixture.run.run_id)
            }

            pub(crate) fn eligibility(&self) -> InputEligibility {
                self.controller.health(&self.writer).eligibility
            }
        }

        impl Drop for Runner {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    return;
                }
                self.await_writer();
                let until = ShutdownDeadlines::starting_now(self.clock.as_ref()).storage_deadline();
                self.writer.begin_shutdown(until);
                if self.writer.status().pending_count > 0 {
                    self.clock
                        .advance(until.saturating_duration_since(self.clock.now()));
                }
                self.writer.finish(until);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::Path;
    use std::time::Duration;
    use std::time::Instant;

    use serde_json::Value;
    use serde_json::json;

    use crate::broker::runtime as storage;
    use crate::broker::runtime::*;
    use crate::config::Settings;
    use crate::runtime::service::test_support::*;
    use crate::runtime::*;

    pub(super) mod control_service {
        use crate::runtime::service::tests::*;
        pub(crate) fn service_child_path() -> &'static str {
            test_path!(service_child)
        }

        #[test]
        fn service_child() {
            if let Some(config) =
                std::env::var_os(crate::runtime::service::test_support::input_service::NATIVE_ENV)
            {
                crate::runtime::service::test_support::input_service::native::run(Path::new(
                    &config,
                ));
                std::process::exit(0);
            }
            let Some(descriptor) = std::env::var_os(DESCRIPTOR_ENV) else {
                return;
            };
            let database_url = std::env::var(DATABASE_ENV).unwrap();
            let settings =
                Settings::for_database(Path::new(crate::db::database_path(&database_url).unwrap()));
            let outcome = match std::env::var_os(SERVICES_ENV) {
                Some(configured) => {
                    let configured = Path::new(&configured);
                    assert!(
                        configured.is_absolute(),
                        "explicit service configuration is absolute"
                    );
                    observation_services::run_configured(
                        &settings,
                        Path::new(&descriptor),
                        configured,
                    )
                }
                None => run(&settings, Path::new(&descriptor)),
            };
            match outcome {
                Ok(status) => std::process::exit(status),
                Err(cause) => {
                    eprintln!("service child runner failed: {cause}");
                    std::process::exit(1);
                }
            }
        }

        #[test]
        fn hidden_runner_rejects_invalid_spawn_data_before_transferring_ownership() {
            use crate::runtime::artifacts::DESCRIPTOR_LIMIT;

            let cases = [
                ("environment key", "invalid native environment override"),
                (
                    "descriptor size",
                    "launch descriptor exceeds private size limit",
                ),
            ];
            for (name, expected) in cases {
                let mut fixture = crate::runtime::test_support::Fixture::new();
                let artifacts = fixture.artifacts();
                let path = &artifacts.paths.descriptor;
                let mut descriptor = LaunchDescriptor::new(&fixture.run, fixture.spec()).unwrap();
                artifacts.write_descriptor(&descriptor).unwrap();
                if name == "environment key" {
                    descriptor
                        .spawn
                        .environment
                        .push(("A=B".into(), "private-value".into()));
                    std::fs::write(path, serde_json::to_vec(&descriptor).unwrap()).unwrap();
                } else {
                    let mut bytes = std::fs::read(path).unwrap();
                    bytes.resize(usize::try_from(DESCRIPTOR_LIMIT + 1).unwrap(), b' ');
                    std::fs::write(path, bytes).unwrap();
                }
                let before = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", service_child_path(), "--nocapture"])
                    .env_remove(SERVICES_ENV)
                    .env(DESCRIPTOR_ENV, path)
                    .env(
                        DATABASE_ENV,
                        format!("sqlite:///{}", fixture.conn.path().unwrap()),
                    );
                let output = child.output().unwrap();
                assert_eq!(output.status.code(), Some(1), "{name}");
                let stderr = String::from_utf8(output.stderr).unwrap();
                assert_eq!(
                    stderr,
                    format!("service child runner failed: {expected}\n"),
                    "{name}"
                );
                assert_eq!(
                    storage::get_run(&fixture.conn, before.run_id).unwrap(),
                    before,
                    "{name}"
                );
                assert!(!artifacts.paths.control_socket.exists(), "{name}");
                assert!(path.is_file(), "{name}");
            }
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn darwin_child_start_identity_preserves_raw_timeval_precision() {
            use crate::runtime::process::test_support::raw_darwin_start_time;

            for _ in 0..3 {
                let mut fixture = ServiceFixture::new(false);
                let started = fixture.start_running();
                let pid = started.child.pid;
                let (seconds, micros) = raw_darwin_start_time(pid);
                if micros == 0 {
                    fixture.finish();
                    continue;
                }

                let expected = format!("{seconds}:{micros}");
                let run =
                    storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
                assert_eq!(run.child_pid, Some(pid));
                assert_eq!(run.child_start_identity.as_deref(), Some(expected.as_str()));
                let child = fixture.health().child.expect("the fixture child is live");
                assert_eq!(child.pid, pid);
                assert_eq!(child.start_identity, expected);
                fixture.finish();
                return;
            }
            panic!("three Darwin fixture children started on an exact second");
        }

        #[test]
        fn control_noncreator_start_is_isolated_before_and_after_spawn() {
            let mut fixture = ServiceFixture::new(false);
            assert!(fixture._artifacts.paths.descriptor.is_file());
            let transferred = fixture.run();
            assert_eq!(transferred.owner_epoch, fixture.fixture.run.owner_epoch + 1);
            assert_eq!(transferred.owner_kind, OwnerKind::Runner);
            assert_eq!(transferred.child_pid, None);
            fixture.prepare();
            assert!(!fixture._artifacts.paths.descriptor.exists());
            fixture.publish();
            let mut request = fixture.request("start", fixture.prepared.as_ref().unwrap());
            request["pane_id"] = json!("%9");
            for (field, stale) in [
                ("run_id", json!(transferred.run_id + 1)),
                ("launch_nonce", json!("0".repeat(64))),
                ("owner_epoch", json!(transferred.owner_epoch - 1)),
            ] {
                let mut mismatched = request.clone();
                mismatched["identity"][field] = stale;
                let reply = fixture.creator.as_mut().unwrap().exchange(&mismatched);
                assert_rejected(&reply);
                assert_eq!(fixture.run().child_pid, None, "{field}");
            }
            let mut noncreator = fixture.connect("noncreator before start");
            assert_rejected(&noncreator.exchange(&request));
            let health = fixture.control("health");
            crate::broker::runtime::test_support::assert_key_order(
                &health,
                &[
                    "identity",
                    "runner",
                    "child",
                    "output_seq",
                    "observation",
                    "message_delivery",
                ],
            );
            assert!(health["child"].is_null(), "{health}");
            assert!(health["observation"].is_null(), "{health}");
            assert!(health["message_delivery"].is_null(), "{health}");
            let reply = fixture.start().unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            let started: Started = serde_json::from_value(reply["result"].clone()).unwrap();
            let running = fixture.run();
            assert_eq!(running.child_pid, Some(started.child.pid));
            assert_eq!(
                running.child_start_identity.as_deref(),
                Some(started.child.start_identity.as_str())
            );
            assert!(running.started_at.is_some());
            fixture.read_until("review-native-ready");
            let mut second = fixture.connect("noncreator after start");
            assert_rejected(&second.exchange(&request));
            assert_eq!(fixture.health().child, Some(started.child));
            fixture.assert_manual_io();
            fixture.finish();
        }

        #[test]
        fn control_startup_failure_keeps_published_placement_without_a_child() {
            for (name, wrong_pane) in [("creator disconnect", false), ("wrong pane", true)] {
                let mut fixture = ServiceFixture::new(false);
                fixture.prepare();
                fixture.publish();
                if wrong_pane {
                    let mut request = fixture.request("start", fixture.prepared.as_ref().unwrap());
                    request["pane_id"] = json!("%wrong");
                    let reply = fixture.creator.as_mut().unwrap().exchange(&request);
                    assert_rejected(&reply);
                }
                drop(fixture.creator.take());
                assert_eq!(fixture.wait().code(), Some(1), "{name}");
                let run = fixture.run();
                assert_eq!(run.child_pid, None, "{name}");
                assert_eq!(run.status, RunStatus::Failed, "{name}");
                assert!(run.ended_at.is_some(), "{name}");
                let placement =
                    crate::runtime::artifacts::placement_of(&fixture.fixture.conn, run.member_id)
                        .unwrap()
                        .expect(name);
                assert_eq!(placement.mux_pane_id.as_deref(), Some("%9"), "{name}");
                assert!(
                    RunLock::acquire_released(&fixture.fixture.conn, &run.owner())
                        .unwrap()
                        .is_some(),
                    "{name}"
                );
            }
        }

        #[test]
        fn failed_final_cleanup_replies_and_releases_the_run_lock_with_stderr_full() {
            let (_blocked_reader, stderr, _) = crate::runtime::service::test_support::full_stderr();
            let mut fixture =
                ServiceFixture::launch_with_stderr(false, |_, _| {}, false, None, stderr);
            let started = fixture.start_running();
            assert_eq!(fixture.health().child, Some(started.child));
            fixture.fixture.conn.execute_batch(
                "CREATE TRIGGER reject_final_cleanup BEFORE UPDATE OF cleanup_state ON member_runs
                 BEGIN SELECT RAISE(ABORT,'fixture final cleanup rejected'); END",
            ).unwrap();
            let requested = Instant::now();
            let request = fixture.request("shutdown", fixture.prepared.as_ref().unwrap());
            let mut peer = fixture.connect("cleanup failure");
            peer.0
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let reply = peer.exchange(&request).unwrap();
            let outcome: ShutdownOutcome = serde_json::from_value(reply["result"].clone()).unwrap();
            assert_eq!(outcome.cleanup_state, CleanupState::Incomplete, "{reply}");
            assert!(
                outcome
                    .diagnostics
                    .iter()
                    .any(|line| line.contains("fixture final cleanup rejected")),
                "{reply}"
            );
            let status = fixture
                .child
                .poll_until(requested + Duration::from_secs(5))
                .unwrap()
                .expect("runner exits while stderr is still full");
            assert!(!status.success());
            let run = fixture.run();
            assert_ne!(run.cleanup_state, CleanupState::Complete);
            assert!(
                RunLock::acquire_released(&fixture.fixture.conn, &run.owner())
                    .unwrap()
                    .is_some()
            );
        }

        #[test]
        fn control_accepted_start_spawn_and_storage_failures_compensate() {
            for storage_failure in [false, true] {
                let mut fixture = ServiceFixture::new(!storage_failure);
                fixture.prepare();
                fixture.publish();
                if storage_failure {
                    fixture.fixture.conn.execute_batch("CREATE TRIGGER reject_review_running BEFORE UPDATE OF status ON member_runs WHEN NEW.status='running' BEGIN SELECT RAISE(ABORT,'fixture running persistence blocked'); END").unwrap();
                }
                let reply = fixture.start();
                assert_rejected(&reply);
                assert_eq!(fixture.wait().code(), Some(1));
                let run =
                    storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
                assert_eq!(run.status, RunStatus::Failed);
                assert!(run.ended_at.is_some());
                let diagnostic = run.cleanup_diagnostics_json.as_ref().unwrap().to_string();
                let reported = format!("{reply:?} {diagnostic}");
                if storage_failure {
                    assert!(
                        reported.contains("fixture running persistence blocked"),
                        "{reported}"
                    );
                    let count: i64 = fixture.fixture.conn.query_row(
                        "SELECT sum(count) FROM member_runner_diagnostics WHERE source='shutdown' AND run_id=?1 AND message LIKE '%fixture running persistence blocked%'",
                        [run.run_id],|row| row.get(0)).unwrap();
                    assert!(count > 0);
                }
                assert!(!fixture._artifacts.paths.descriptor.exists());
                assert!(
                    RunLock::acquire_released(&fixture.fixture.conn, &run.owner())
                        .unwrap()
                        .is_some()
                );
            }
        }
    }

    fn progress(conn: &rusqlite::Connection, id: i64) -> (i64, i64, Option<String>) {
        conn.query_row(
            "SELECT preview_total,preview_written,preview_reserved_at FROM messages WHERE message_id=?1",
            [id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).unwrap()
    }

    mod input_service {
        use crate::runtime::service::test_support::input_service::*;
        use crate::runtime::service::tests::*;
        fn submit(fixture: &ServiceFixture, value: &Value, until: Instant) -> SubmissionResult {
            let reply = exchange(fixture, value, until);
            assert_eq!(reply["result"]["kind"], "submission", "{reply}");
            serde_json::from_value(reply["result"]["submission"].clone()).unwrap()
        }

        fn assert_one_delivery(fixture: &mut ServiceFixture, literal: &str, until: Instant) {
            input_service_barrier(fixture, until);
            assert_eq!(
                input_service_records(fixture),
                [json!({"line":literal}), json!({"line":"barrier"})]
            );
        }

        #[test]
        fn reservation_expires_without_writing_and_fresh_socket_replay_delivers_once() {
            with_input_service(|fixture, until| {
                let conn = &fixture.fixture.conn;
                let run = fixture.fixture.run.run_id;
                conn.pragma_update(None, "journal_mode", "WAL").unwrap();
                conn.execute_batch("BEGIN IMMEDIATE").unwrap();
                let expires = Instant::now() + Duration::from_millis(400);
                let expired = request(fixture, "expired", "blocked", InputKind::Prompt, expires);
                let failure = exchange(fixture, &expired, until);
                let returned = Instant::now();
                let tolerance = Duration::from_millis(100);
                assert!(returned >= expires - tolerance && returned <= expires + tolerance);
                let cause = failure["error"].as_str().unwrap();
                assert!(
                    cause.contains("deadline") || cause.contains("database is locked"),
                    "{cause}"
                );
                assert!(storage::find_input(conn, run, "expired").unwrap().is_none());
                assert!(input_service_records(fixture).is_empty());
                conn.execute_batch("ROLLBACK").unwrap();

                let literal = "fresh after expiry";
                let fresh = request(fixture, "fresh", literal, InputKind::Prompt, until);
                let accepted = submit(fixture, &fresh, until);
                assert_eq!(accepted.status, SubmissionStatus::Accepted);
                assert_eq!(accepted.stage, SubmissionStage::Submitted);
                let row = storage::get_input(conn, accepted.input_id.unwrap()).unwrap();
                assert_eq!(row.state, InputState::Accepted);
                assert_eq!(row.operation_key, "fresh");
                wait_input_service_record(fixture, literal, until);
                let replay = submit(fixture, &fresh, until);
                assert_eq!(replay.status, SubmissionStatus::Accepted);
                assert_eq!(replay.stage, SubmissionStage::Submitted);
                assert_eq!(replay.input_id, accepted.input_id);
                assert_one_delivery(fixture, literal, until);
                assert_eq!(
                    storage::get_input(&fixture.fixture.conn, row.input_id).unwrap(),
                    row
                );
                assert!(
                    storage::find_input(&fixture.fixture.conn, run, "expired")
                        .unwrap()
                        .is_none()
                );
            });
        }

        #[test]
        fn service_input_post_write_failure_preserves_known_identity_and_original_history() {
            with_input_service(|fixture, until| {
                let key = "prompt:service:known-input-error";
                let literal = "SERVICE_R2_PRIVATE_LITERAL_λ";
                fixture.fixture.conn.execute_batch(&format!(
            "CREATE TRIGGER owned_input_accept_failure BEFORE UPDATE OF state ON member_input_operations
             WHEN OLD.operation_key='{key}' AND OLD.state='in_progress' AND NEW.state='accepted'
             BEGIN SELECT RAISE(FAIL,'owned accepted update failure'); END"
        )).unwrap();
                let value = request(fixture, key, literal, InputKind::Prompt, until);
                let reply = exchange(fixture, &value, until);
                fixture
                    .fixture
                    .conn
                    .execute_batch("DROP TRIGGER owned_input_accept_failure")
                    .unwrap();
                let cause = reply["error"].as_str().unwrap();
                assert!(
                    cause.contains("owned accepted update failure") && !cause.contains(literal)
                );
                let original =
                    storage::find_input(&fixture.fixture.conn, fixture.fixture.run.run_id, key)
                        .unwrap()
                        .unwrap();
                assert_eq!(original.state, InputState::Uncertain);
                assert_eq!(original.stop_cause, Some(StopCause::WriteFailed));
                wait_input_service_record(fixture, literal, until);
                let retained = submit(fixture, &value, until);
                assert_eq!(retained.input_id, Some(original.input_id));
                assert_eq!(retained.status, SubmissionStatus::Uncertain);
                assert_eq!(retained.stage, SubmissionStage::Submitted);
                assert_one_delivery(fixture, literal, until);
                assert_eq!(
                    storage::get_input(&fixture.fixture.conn, original.input_id).unwrap(),
                    original
                );
                assert!(cause.contains(&format!("input_id={}", original.input_id)));
                assert!(cause.contains(&format!("run_id={}", original.run_id)));
                assert!(cause.contains(&format!("operation_key={key:?}")));
            });
        }

        fn assert_stopped(fixture: &ServiceFixture, id: i64) {
            let conn = &fixture.fixture.conn;
            let row = storage::get_input(conn, id).unwrap();
            assert_eq!(row.disposition, Some(InputDisposition::NotSubmitted));
            assert_eq!(row.delivery_reason.as_deref(), Some("runner_stopped"));
            assert_eq!(row.stop_cause, None);
            let events: Vec<String> = conn.prepare(
                "SELECT CASE WHEN kind='runner_exited' THEN kind
                    WHEN json_extract(payload_json,'$.cause') IS NULL THEN json_extract(payload_json,'$.delivery.reason') END
                 FROM member_runtime_events WHERE run_id=?1 AND (kind='runner_exited' OR
                 (kind='input_delivery_result' AND json_extract(payload_json,'$.input_id')=?2)) ORDER BY event_seq"
            ).unwrap().query_map([row.run_id,id], |row| row.get(0))
                .unwrap().collect::<rusqlite::Result<_>>().unwrap();
            assert_eq!(events, ["runner_stopped", "runner_exited"]);
        }

        fn queue(fixture: &mut ServiceFixture, until: Instant) -> i64 {
            manual(fixture, format!("{FORM_LINE}\r").as_bytes(), until);
            loop {
                let observation = fixture.health().observation.unwrap();
                if observation.eligibility == InputEligibility::Hold(GateReason::Interaction)
                    && observation.pending_count == 0
                {
                    break;
                }
                pause(until);
            }
            let value = request(fixture, "queued", "queued", InputKind::Prompt, until);
            let result = submit(fixture, &value, until);
            assert_eq!(result.status, SubmissionStatus::Queued);
            assert_eq!(result.stage, SubmissionStage::ZeroBytes);
            result.input_id.expect("queued work has a durable input ID")
        }

        #[test]
        fn native_exit_retires_zero_progress_and_publishes_queued_results_first() {
            use crate::broker::MessageStatus::{Queued, Uncertain};
            use crate::time::{Clock, SystemClock};
            with_configured_input_service(ServiceScenario::DetectingInput, 0, |fixture, until| {
                let id = queue(fixture, until);
                let run = &fixture.fixture.run;
                let conn = &mut fixture.fixture.conn;
                let mut send = |body: &str| {
                    crate::broker::send_message(conn, run.director_member_id, run.member_id, body)
                        .unwrap()
                };
                let message = send(&"word ".repeat(150));
                let next = send("next");
                let reserved_at = SystemClock.wall_stamp();
                assert_eq!(conn.execute(
                    "UPDATE messages SET preview_total=2,preview_written=0,preview_reserved_at=?1 WHERE message_id=?2",
                    rusqlite::params![reserved_at,message.message_id],
                ).unwrap(), 1);
                manual(fixture, b"finish\r", until);
                assert_eq!(fixture.wait().code(), Some(0));
                assert_stopped(fixture, id);
                let conn = &fixture.fixture.conn;
                let settled = crate::broker::get_message(conn, message.message_id).unwrap();
                assert_eq!(settled.status, Uncertain);
                assert_eq!(settled.status_timestamp, reserved_at);
                assert_eq!(settled.text, message.text);
                assert_eq!(progress(conn, message.message_id), (0, 0, None));
                assert_eq!(next.status, Queued);
                assert_eq!(
                    crate::broker::get_message(conn, next.message_id).unwrap(),
                    next
                );
            });
        }

        #[test]
        fn sqlite_writer_contention_cannot_delay_term_or_the_descendant_cutoff() {
            use std::fs;

            const NATIVE: &str = r#"
                trap '' HUP
                trap 'printf "native drain marker\n"; exit 23' TERM
                (
                    trap ': > descendant-term' TERM
                    : > descendant-ready
                    while :; do sleep 0.02; done
                ) &
                printf '%s\n' "$!" > descendant.pid
                while [ ! -f descendant-ready ]; do sleep 0.01; done
                printf 'review-native-ready\n'
                while [ ! -f exit-now ]; do sleep 0.02; done
                printf 'native drain marker\n'
                exit 23
            "#;
            for (name, requested) in [("native exit", false), ("termination request", true)] {
                let mut fixture = ServiceFixture::configured(false, |_, spec| {
                    spec.argv = vec!["/bin/sh".into(), "-c".into(), NATIVE.into()];
                });
                let started = fixture.start_running();
                fixture.resize(3, 20);
                let prepare_by = Instant::now() + Duration::from_secs(4);
                loop {
                    let observation = fixture.health().observation.unwrap();
                    if observation.eligibility == InputEligibility::Hold(GateReason::Geometry) {
                        break;
                    }
                    pause(prepare_by);
                }
                let queued = request(
                    &fixture,
                    "queued",
                    "blocked by geometry",
                    InputKind::Prompt,
                    prepare_by,
                );
                let receipt = submit(&fixture, &queued, prepare_by);
                assert_eq!(receipt.status, SubmissionStatus::Queued, "{name}");
                assert_eq!(receipt.stage, SubmissionStage::ZeroBytes, "{name}");
                let pid = fs::read_to_string(fixture.path("descendant.pid"))
                    .unwrap()
                    .trim_end()
                    .parse()
                    .unwrap();
                let descendant = ProcessIdentity::read(pid).unwrap().unwrap();
                assert!(descendant.is_alive().unwrap(), "{name}");

                let writer =
                    rusqlite::Connection::open(fixture.fixture.conn.path().unwrap()).unwrap();
                writer.execute_batch("BEGIN IMMEDIATE").unwrap();
                let start = Instant::now();
                if requested {
                    signal_pid(
                        i64::from(fixture.child.id()),
                        nix::sys::signal::Signal::SIGTERM,
                    )
                    .unwrap();
                } else {
                    fs::write(fixture.path("exit-now"), []).unwrap();
                }
                fixture.read_until("native drain marker");
                let term = fixture.path("descendant-term");
                let term_deadline = start + Duration::from_millis(1500);
                while !term.exists() {
                    assert!(Instant::now() < term_deadline, "{name}: TERM was delayed");
                    std::thread::sleep(Duration::from_millis(10));
                }
                let cutoff = start + Duration::from_millis(2750);
                while descendant.is_alive().unwrap() {
                    assert!(
                        Instant::now() < cutoff,
                        "{name}: descendant survived cutoff"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(!started.child.is_alive().unwrap(), "{name}");
                writer.execute_batch("ROLLBACK").unwrap();

                assert_eq!(fixture.wait().code(), Some(23), "{name}");
                assert_eq!(
                    terminal_state(&fixture._slave),
                    fixture.initial_terminal_state,
                    "{name}"
                );
                assert!(
                    Instant::now() < start + Duration::from_millis(4750),
                    "{name}: shutdown exceeded storage cutoff"
                );
            }
        }

        #[test]
        fn rejected_native_exit_keeps_cleanup_incomplete_and_preserves_the_rejection() {
            use crate::db::test_support::FaultPlan;

            const REJECT_EXIT: FaultPlan = FaultPlan::Abort {
                trigger: "reject_runner_exited",
                on: "BEFORE INSERT ON member_runtime_events WHEN NEW.kind='runner_exited'",
                message: "injected native exit rejection",
            };
            let mut fixture = ServiceFixture::new(false);
            fixture.start_running();
            REJECT_EXIT.arm(&mut fixture.fixture.conn);

            let request = fixture.request("shutdown", fixture.prepared.as_ref().unwrap());
            let reply = exchange(&fixture, &request, Instant::now() + Duration::from_secs(5));
            let outcome: ShutdownOutcome = serde_json::from_value(reply["result"].clone()).unwrap();
            assert_eq!(outcome.native_exit, Some(ChildExit::Signal(15)));
            assert_eq!(fixture.wait().code(), Some(143));
            assert_eq!(
                terminal_state(&fixture._slave),
                fixture.initial_terminal_state
            );

            let run = fixture.run();
            let conn = &fixture.fixture.conn;
            let kinds: Vec<String> = conn
                .prepare(
                    "SELECT kind FROM member_runtime_events
                     WHERE run_id=?1 AND (kind='runner_exited' OR
                     json_extract(payload_json,'$.cause.rejected_kind')='runner_exited')
                     ORDER BY event_seq",
                )
                .unwrap()
                .query_map([run.run_id], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert_eq!(kinds, ["runner_degraded"]);
            assert_eq!(
                outcome.cleanup_state,
                CleanupState::Incomplete,
                "{outcome:?}"
            );
            assert_eq!(run.cleanup_state, CleanupState::Incomplete, "{run:?}");
            assert!(!run.is_settled(), "{run:?}");
        }

        #[test]
        fn shutdown_publishes_queued_results_before_exit() {
            with_configured_input_service(
                ServiceScenario::DetectingInput,
                143,
                |fixture, until| {
                    let id = queue(fixture, until);
                    let cancelled = submit(
                        fixture,
                        &request(fixture, "cancelled", "cancelled", InputKind::Prompt, until),
                        until,
                    )
                    .input_id
                    .expect("queued cancellation receipt");
                    let reconcile = json!({
                        "protocol_version":1,
                        "kind":"receipt",
                        "identity":fixture.prepared.as_ref().unwrap(),
                        "expires_at_mono_ns":expiration(until),
                        "action":"reconcile",
                        "input_id":cancelled,
                        "expected_state":"ready",
                        "disposition":"not_submitted",
                        "evidence_ref":"audit:no-start"
                    });
                    let reply = exchange(fixture, &reconcile, until);
                    assert!(reply.get("error").is_none(), "{reply}");
                    let run = fixture.run();
                    let conn = &fixture.fixture.conn;
                    conn.execute(
                        "INSERT INTO member_input_operations
                         (run_id,operation_key,kind,payload_digest,state,created_at,updated_at,
                          disposition,evidence_ref,delivery_method,delivery_reason,deferred_at,defer_reason,stop_cause)
                         VALUES (?1,'interrupted','prompt',?2,'settled',?3,?3,'not_submitted',
                          'audit:partial','fallback','submission_plan_unavailable',?3,'interaction_open','short_write')",
                        rusqlite::params![run.run_id, "d".repeat(64), storage::test_support::NOW],
                    ).unwrap();
                    let interrupted = conn.last_insert_rowid();
                    let outcome = super::injected_failures::shutdown_reply(fixture);
                    assert_eq!(
                        outcome.cleanup_state,
                        CleanupState::Complete,
                        "{:?}",
                        outcome.diagnostics
                    );
                    assert_eq!(fixture.wait().code(), Some(143));
                    assert_stopped(fixture, id);
                    let conn = &fixture.fixture.conn;
                    let results: Vec<(i64, i64)> = conn
                        .prepare(
                            "SELECT event_id,json_extract(payload_json,'$.input_id')
                         FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_result'
                         ORDER BY event_seq",
                        )
                        .unwrap()
                        .query_map([run.run_id], |row| Ok((row.get(0)?, row.get(1)?)))
                        .unwrap()
                        .collect::<rusqlite::Result<_>>()
                        .unwrap();
                    assert_eq!(results.len(), 2);
                    let event_id = results
                        .iter()
                        .find(|(_, input)| *input == interrupted)
                        .unwrap()
                        .0;
                    let event = storage::get_event(conn, event_id).unwrap().event;
                    assert_eq!(event.payload_json["stage"], "unknown");
                    assert_eq!(event.payload_json["cause"], json!({"kind":"short_write"}));
                    assert_eq!(event.payload_json["delivery"]["status"], "uncertain");
                    assert_eq!(event.payload_json["delivery"]["method"], "fallback");
                    let cancelled_row = storage::get_input(conn, cancelled).unwrap();
                    assert_eq!(
                        cancelled_row.evidence_ref.as_deref(),
                        Some("audit:no-start")
                    );
                    assert_eq!(
                        cancelled_row.disposition,
                        Some(InputDisposition::NotSubmitted)
                    );
                    storage::test_support::assert_one_inbox_result(conn, &run, interrupted);
                },
            );
        }
    }

    mod observation_contract {
        use crate::runtime::service::test_support::observation_services::count;
        use crate::runtime::service::test_support::observation_services::health;
        use crate::runtime::service::test_support::observation_services::private_write;
        use crate::runtime::service::test_support::observation_services::synthetic;
        use crate::runtime::service::test_support::observation_services::wait_until;
        use crate::runtime::service::tests::*;
        #[test]
        fn service_sqlite_and_writer_failures_keep_health_manual_display_and_resize_live() {
            for boundary in ["fail-persist", "block-persist"] {
                let mut fixture = ServiceFixture::configured(false, synthetic);
                fixture.start_running();
                let hook = fixture.fixture._dir.path().join(boundary);
                private_write(&hook, b"owned test gate");
                fixture.master.write_all(b"form-pressure\r").unwrap();
                fixture.read_until("Operation: write form-pressure.txt");
                wait_until(|| {
                    health(&mut fixture)["observation"]["degraded"] == true
                        || fixture.fixture._dir.path().join("persist-entered").exists()
                });
                fixture
                    .fixture
                    .conn
                    .execute_batch("BEGIN IMMEDIATE")
                    .unwrap();
                let begin = Instant::now();
                let status = health(&mut fixture);
                assert!(begin.elapsed() < Duration::from_millis(500));
                assert!(
                    status["observation"]["eligibility"]
                        .as_str()
                        .is_some_and(|eligibility| eligibility.starts_with("hold:")),
                    "{status}"
                );
                assert!(status["observation"]["pending_count"].as_u64().unwrap() <= 130);
                fixture.assert_manual_io();
                let sequence = health(&mut fixture)["output_seq"].as_u64().unwrap();
                assert!(fixture.process.as_ref().unwrap().matches().unwrap());
                fixture.resize(25, 90);
                wait_until(|| health(&mut fixture)["output_seq"].as_u64().unwrap() > sequence);
                fixture.fixture.conn.execute_batch("ROLLBACK").unwrap();
                std::fs::remove_file(hook).unwrap();
                wait_until(|| count(&fixture, "interaction_opened") == 1);
                fixture.finish();
            }
        }
        #[test]
        fn service_each_durable_history_table_is_checked_before_native_spawn() {
            for interaction in [false, true] {
                let mut seeded = None;
                let fixture = ServiceFixture::startup_refusal(|fixture, spec| {
                    synthetic(fixture, spec);
                    let run = &fixture.run;
                    let evidence =
                        crate::broker::runtime::run_evidence(run, "runner-lifecycle", 1).unwrap();
                    if interaction {
                        seeded = Some(evidence.to_string());
                        fixture.conn.execute("INSERT INTO member_interactions(run_id,episode_seq,classification,evidence_digest,opened_at,evidence_json) VALUES(?1,1,'permission_request',?2,'2026-10-26T17:00:00Z',?3)",rusqlite::params![run.run_id,evidence["evidence_digest"].as_str().unwrap(),evidence.to_string()]).unwrap();
                    } else {
                        let payload = json!({"event_id":1,"event_seq":1,"run_id":run.run_id,"member_id":run.member_id,"fleet_id":run.fleet_id,"director_member_id":run.director_member_id,"kind":"coverage_unknown","interaction_id":null,"classification":null,"observed_at":"2026-10-26T17:00:00Z","source":"runner_lifecycle","decision_outcome":"unknown","director_action":null,"evidence":evidence,"cause":{"kind":"coverage_unknown"}});
                        seeded = Some(payload.to_string());
                        fixture.conn.execute("INSERT INTO member_runtime_events(run_id,event_seq,kind,observed_at,payload_json,notification_state,archive_reason) VALUES(?1,1,'coverage_unknown','2026-10-26T17:00:00Z',?2,'archived','member_inactive')",rusqlite::params![run.run_id,payload.to_string()]).unwrap();
                    }
                });
                let run = fixture.run();
                assert!(run.child_pid.is_none());
                assert!(!fixture.path("native-started").exists());
                let query = if interaction {
                    "SELECT evidence_json FROM member_interactions WHERE run_id=?1"
                } else {
                    "SELECT payload_json FROM member_runtime_events WHERE run_id=?1"
                };
                let retained: String = fixture
                    .fixture
                    .conn
                    .query_row(query, [run.run_id], |row| row.get(0))
                    .unwrap();
                assert_eq!(Some(retained), seeded);
            }
        }

        #[test]
        fn resize_failure_preserves_the_native_exit_and_restores_the_terminal() {
            let mut fixture = ServiceFixture::configured(false, |_, spec| {
                spec.argv[2].insert_str(0, "trap '' TERM; ");
            });
            let started = fixture.start_running();
            assert_ne!(
                terminal_state(&fixture._slave),
                fixture.initial_terminal_state
            );
            fixture.resize(0, 0);
            assert_eq!(fixture.wait().code(), Some(137));
            let run = fixture.run();
            assert_eq!(run.child_pid, Some(started.child.pid));
            assert_eq!(run.status, RunStatus::Exited);
            assert_eq!(run.cleanup_state, CleanupState::Incomplete);
            assert!(
                run.cleanup_diagnostics_json
                    .unwrap()
                    .to_string()
                    .contains("terminal dimensions must be positive")
            );
            assert!(!started.child.matches().unwrap());
            assert_eq!(
                terminal_state(&fixture._slave),
                fixture.initial_terminal_state
            );
        }
    }

    mod admission {
        use crate::runtime::service::*;
        use crate::runtime::transport::TransportProgress;
        use crate::time::Clock;
        use crate::time::test_support::TestClock;

        #[test]
        fn outer_input_runs_immediately_and_idle_waits_for_observation() {
            let now = Instant::now();
            let cases = [
                ("read", 1, 0, 0),
                ("forward", 0, 1, 0),
                ("idle", 0, 0, 2000),
            ];
            for (name, human_bytes, forwarded_bytes, micros) in cases {
                let progress = TransportProgress {
                    human_bytes,
                    forwarded_bytes,
                    ..Default::default()
                };
                assert_eq!(
                    tick_sleep(&progress, None, now),
                    Duration::from_micros(micros),
                    "{name}"
                );
            }
            let early = Duration::from_micros(500);
            assert_eq!(
                tick_sleep(&TransportProgress::default(), Some(now + early), now),
                early
            );
        }

        #[test]
        fn client_frames_keep_first_byte_admission_across_coalescence() {
            use crate::runtime::control::test_support::independent_frame;
            let clock = TestClock::starting_at(Instant::now());
            let (stream, mut peer) = UnixStream::pair().unwrap();
            stream.set_nonblocking(true).unwrap();
            let mut client = Client {
                id: 1,
                stream,
                decoder: ControlDecoder::new(),
                output: VecDeque::new(),
                closed: false,
            };
            assert!(client.poll(&clock).unwrap().is_empty());
            clock.advance(Duration::from_millis(1));
            let first = clock.now();
            let bytes = independent_frame(b"first");
            peer.write_all(&bytes[..1]).unwrap();
            assert!(client.poll(&clock).unwrap().is_empty());
            clock.advance(Duration::from_millis(1));
            let second = clock.now();
            peer.write_all(&[&bytes[1..], &independent_frame(b"second")].concat())
                .unwrap();
            let frames = client.poll(&clock).unwrap();
            assert_eq!(frames.len(), 2);
            clock.advance(Duration::from_secs(1));
            let expires =
                InputExpiration::capture(clock.now() + Duration::from_secs(10), &clock).unwrap();
            for (frame, body, at) in [(&frames[0], "first", first), (&frames[1], "second", second)]
            {
                assert_eq!(frame.body(), body.as_bytes(), "{body}");
                assert_eq!(frame.admitted_at(), at, "{body}");
                assert_eq!(
                    expires.receive(frame.admitted_at(), &clock).unwrap(),
                    at + Duration::from_secs(5),
                    "{body}"
                );
            }
        }
    }

    mod message_delivery {
        use crate::broker::MessageStatus::{Queued, Sent, Uncertain};
        use crate::coding_agent::terminal::LiteralFraming;
        use crate::runtime::preview::test_support::multipart_payload;
        use crate::runtime::service::test_support::scenario::*;
        use crate::time::Clock;
        use std::time::Duration;

        use serde_json::{Value, json};

        const BODY: &str = "first message";
        const NEXT: &str = "next message";
        const LONG: &str = "日本語 日本語 日本語 日本語 日本語 日本語 日本語 日本語 日本語 日本語 日本語 日本語\nsecond line \x1b \"quoted\"";

        fn reassembled_submissions(bytes: &[u8], message: &crate::broker::MessageRecord) -> String {
            let submitted = std::str::from_utf8(bytes).unwrap();
            let parts: Vec<_> = submitted
                .strip_suffix('\r')
                .expect("the final part was submitted")
                .split('\r')
                .collect();
            let mut reassembled = String::new();
            for (part, literal) in parts.iter().enumerate() {
                let (payload, index, total) = multipart_payload(literal, message);
                assert_eq!((index, total), (part + 1, parts.len()));
                assert!(literal.len() <= 128);
                reassembled.push_str(payload);
            }
            reassembled
        }

        fn member_trace(
            runner: &mut Runner,
            scenario: &'static str,
            head: &crate::broker::MessageRecord,
        ) -> Option<crate::runtime::preview::test_support::ReconciliationTrace> {
            let trace = crate::runtime::preview::test_support::ReconciliationTrace::new(
                "member",
                scenario,
                runner.clock.clone(),
                &mut runner.fixture.conn,
                head,
            );
            runner.child.busy_tape = trace.as_ref().map(|trace| trace.tape());
            trace
        }

        fn frame_evidence(runner: &Runner) -> Value {
            let screen = runner.transport.snapshot();
            json!({
                "screen_seq":screen.screen_seq,
                "rows":screen.rows,"cols":screen.cols,
                "painted_cols":screen.painted_cols,
                "text":screen.view().contents(),
                "cursor":screen.cursor,
            })
        }

        fn staged_with_trace(
            paint: Paint,
            scenario: &'static str,
        ) -> (
            Runner,
            Option<crate::runtime::preview::test_support::ReconciliationTrace>,
        ) {
            let mut runner = Runner::message_runner(paint);
            let head = runner.send(BODY);
            let trace = member_trace(&mut runner, scenario, &head);
            runner.clock.advance(Duration::from_millis(500));
            runner.turn();
            assert_eq!(runner.child.written, runner.message_line(BODY).as_bytes());
            assert_eq!(runner.message_status(BODY), Sent);
            (runner, trace)
        }

        fn staged(paint: Paint) -> Runner {
            let mut runner = Runner::message_runner(paint);
            runner.step(Step::Message(BODY));
            runner.clock.advance(Duration::from_millis(500));
            runner.turn();
            assert_eq!(runner.child.written, runner.message_line(BODY).as_bytes());
            assert_eq!(runner.message_status(BODY), Sent);
            runner
        }

        #[test]
        fn member_admits_on_release_and_preserves_the_regular_inbox_deadline() {
            let cases = [
                ("waiting at release", true),
                ("queued after release", false),
            ];
            for (name, waiting) in cases {
                let mut runner = Runner::message_runner(Paint::Empty);
                let head = runner.send(BODY);
                let mut trace = member_trace(&mut runner, "empty_queue_release", &head);
                let base = runner.clock.now();
                let start = base + Duration::from_millis(500);
                let mut turns = Vec::new();
                let mut frames = Vec::new();
                let mut tick = |r: &mut Runner, millis| {
                    r.clock
                        .advance(start + Duration::from_millis(millis) - r.clock.now());
                    let now = r.clock.now();
                    let wakes = r.coordinator.preview_wakes(now, true).map(|wake| {
                        wake.map(|deadline| deadline.saturating_duration_since(base).as_millis())
                    });
                    turns.push(json!({"monotonic_ms":now.duration_since(base).as_millis(),"deadline_ms":wakes}));
                    r.turn_before_idle_sleep().unwrap();
                    frames.push(frame_evidence(r));
                };
                tick(&mut runner, 0);
                tick(&mut runner, 2);
                let first = runner.message_line(BODY);
                assert_eq!(runner.child.written, first.as_bytes(), "{name}");
                runner.repaint(Paint::Whole);
                tick(&mut runner, 52);
                let sent = format!("{first}\r");
                assert_eq!(runner.child.written, sent.as_bytes(), "{name}");
                if waiting {
                    runner.step(Step::Message(NEXT));
                }
                runner.repaint(Paint::Empty);
                tick(&mut runner, 102);
                if !waiting {
                    runner.step(Step::Message(NEXT));
                    tick(&mut runner, 249);
                    assert_eq!(runner.child.written, sent.as_bytes(), "{name}");
                    assert_eq!(runner.message_status(NEXT), Queued, "{name}");
                    tick(&mut runner, 250);
                }
                assert_eq!(
                    runner.child.written,
                    format!("{sent}{}", runner.message_line(NEXT)).as_bytes(),
                    "{name}"
                );
                assert_eq!(runner.message_status(NEXT), Sent, "{name}");
                if let Some(trace) = &mut trace {
                    trace.observe("turn_deadlines", json!(turns));
                    trace.observe("editor_frame", json!(frames));
                    if waiting {
                        trace.finish_as(
                            "first_occupied_inspection",
                            &["turn_deadlines", "editor_frame"],
                            &runner.fixture.conn,
                            &runner.child.written,
                        );
                    } else {
                        trace.finish(&runner.fixture.conn, &runner.child.written);
                    }
                }
            }
        }

        #[test]
        fn member_services_coincident_regular_and_occupied_deadlines() {
            let (mut runner, mut trace) = staged_with_trace(Paint::Empty, "coincident_deadlines");
            let before = runner.child.written.clone();
            let initial = frame_evidence(&runner);
            let origin = runner.clock.now();
            let regular = runner.coordinator.preview_wakes(origin, true)[0].unwrap();
            runner
                .clock
                .advance(regular - Duration::from_millis(50) - origin);
            runner.turn_before_idle_sleep().unwrap();

            let now = runner.clock.now();
            let wakes = runner.coordinator.preview_wakes(now, true);
            assert_eq!(wakes, [Some(regular), Some(regular)]);
            runner.clock.advance(regular - now);
            runner.turn_before_idle_sleep().unwrap();
            assert_eq!(runner.child.written, before);
            assert_eq!(runner.message_status(BODY), Sent);
            if let Some(trace) = &mut trace {
                let wakes = wakes.map(|wake| wake.map(|at| at.duration_since(origin).as_millis()));
                trace.observe(
                    "turn_deadlines",
                    json!({
                        "deadline_ms":wakes,
                        "evaluation_ms":runner.clock.now().duration_since(origin).as_millis(),
                    }),
                );
                trace.observe("editor_frame", json!([initial, frame_evidence(&runner)]));
                trace.finish(&runner.fixture.conn, &runner.child.written);
            }
        }

        #[test]
        fn member_holds_preview_during_manual_paste_and_after_a_draft_repaint() {
            let mut runner = Runner::message_runner(Paint::Empty);
            runner.step(Step::Type(b"\x1b[200~human draft"));
            runner.step(Step::Message(BODY));
            runner.run_for(Duration::from_secs(1));
            assert_eq!(runner.child.written, b"\x1b[200~human draft");
            assert_eq!(runner.message_status(BODY), Queued);

            runner.step(Step::Type(b"\x1b[201~"));
            runner
                .child
                .draw(crate::coding_agent::test_support::synthetic_composer_echo(
                    "human draft",
                ));
            runner.run_for(Duration::from_secs(1));
            assert_eq!(runner.child.written, b"\x1b[200~human draft\x1b[201~");
            assert_eq!(runner.message_status(BODY), Queued);

            runner.step(Step::Type(b"\r"));
            runner.repaint(Paint::Empty);
            runner.run_for(Duration::from_secs(1));
            let manual = b"\x1b[200~human draft\x1b[201~\r";
            assert_eq!(
                runner.child.written,
                [manual.as_slice(), runner.message_line(BODY).as_bytes()].concat()
            );
            assert_eq!(runner.message_status(BODY), Sent);
        }

        #[test]
        fn member_gives_queued_explicit_input_priority_on_off_cycle_release() {
            const PROMPT: &str = "waiting explicit prompt";
            let (mut runner, mut trace) =
                staged_with_trace(Paint::Empty, "earlier_explicit_priority");
            let start = runner.clock.now();
            let literal = runner.message_line(BODY);
            runner.step(Step::Message(NEXT));
            let next = runner.message(NEXT);
            runner.step(Step::Prompt {
                key: "prompt:before-off-cycle-admission",
                literal: PROMPT,
            });
            runner.turn();
            runner.repaint(Paint::Whole);
            runner.clock.advance(Duration::from_millis(50));
            runner.turn();
            let submitted = format!("{literal}\r");
            assert_eq!(runner.child.written, submitted.as_bytes());

            runner.repaint(Paint::Empty);
            runner.set_paint(Paint::Whole);
            runner.clock.advance(Duration::from_millis(50));
            runner.turn();
            assert_eq!(runner.coordinator.staged_message_id(), None);
            assert_eq!(runner.message(NEXT), next);
            let released = runner.clock.now();
            let wakes = runner
                .coordinator
                .preview_wakes(released, true)
                .map(|wake| {
                    wake.map(|deadline| deadline.saturating_duration_since(start).as_millis())
                });
            runner.run_for(Duration::from_secs(5));
            assert_eq!(
                runner.child.written,
                format!("{submitted}{PROMPT}\r{}\r", runner.message_line(NEXT)).as_bytes()
            );
            assert_eq!(runner.message_status(NEXT), Sent);
            if let Some(trace) = &mut trace {
                trace.observe(
                    "turn_deadlines",
                    json!({
                        "release_ms":released.duration_since(start).as_millis(),
                        "preview_wakes_ms":wakes,
                        "final_ms":runner.clock.now().duration_since(start).as_millis(),
                    }),
                );
                trace.finish(&runner.fixture.conn, &runner.child.written);
            }
        }

        #[test]
        fn member_resize_keeps_a_stably_empty_editor_occupied_until_manual_submit() {
            let (mut runner, mut trace) = staged_with_trace(Paint::Empty, "resize_invalidation");
            let original = frame_evidence(&runner);
            let literal = runner.message_line(BODY);
            runner.run_for(Duration::from_millis(300));
            runner.resize_editor(145);
            runner.repaint(Paint::Empty);
            runner.step(Step::Message(NEXT));
            runner.run_for(Duration::from_secs(3));
            assert_eq!(runner.child.written, literal.as_bytes());
            assert_eq!(runner.message_status(NEXT), Queued);
            let resized = frame_evidence(&runner);
            let resize_seq = runner.transport.resize_generation();
            runner.step(Step::Type(b"\r"));
            runner.run_for(Duration::from_millis(350));
            let next = runner.message(NEXT);
            let written = format!("{literal}\r{}", runner.message_line(NEXT));
            assert_eq!(next.status, Sent);
            assert_eq!(runner.child.written, written.as_bytes());
            if let Some(trace) = &mut trace {
                trace.observe("pane_resize", json!({
                    "old_cols":original["cols"], "new_cols":resized["cols"], "generation":resize_seq,
                }));
                trace.observe(
                    "editor_frame",
                    json!([original, resized, frame_evidence(&runner)]),
                );
                trace.finish(&runner.fixture.conn, &runner.child.written);
            }
        }

        #[test]
        fn an_owned_multipart_message_precedes_waiting_explicit_input_and_a_backdated_message() {
            use crate::broker::runtime::{InputState, find_input};
            use crate::pane_lock::PaneLock;

            const PROMPT_KEY: &str = "prompt:after-owned-multipart";
            const PROMPT: &str = "waiting explicit prompt";
            let mut runner = Runner::message_runner(Paint::Empty);
            let queued = runner.send(LONG);
            let mut trace = member_trace(&mut runner, "frozen_multipart", &queued);
            runner.run_for(Duration::from_secs(1));
            let message = runner.message(LONG);
            let first = std::str::from_utf8(&runner.child.written)
                .unwrap()
                .to_owned();
            assert_eq!(multipart_payload(&first, &message).1, 1);
            assert_eq!(message.status, Queued);

            runner.step(Step::Prompt {
                key: PROMPT_KEY,
                literal: PROMPT,
            });
            runner.step(Step::Message(NEXT));
            let conn = &runner.fixture.conn;
            let recipient = runner.fixture.run.member_id;
            conn.execute(
                "UPDATE messages SET created_at = '1970-01-01T00:00:00Z' WHERE message_id=?1",
                [runner.message(NEXT).message_id],
            )
            .unwrap();
            assert_eq!(
                crate::broker::queued_head_id(conn, recipient).unwrap(),
                Some(message.message_id)
            );
            assert_eq!(
                crate::broker::oldest_queued_message(conn, recipient).unwrap(),
                Some(message.clone())
            );
            let (total, written, stamp) = super::progress(conn, message.message_id);
            assert!(written > 0 && written < total && stamp.is_some());
            runner.run_for(Duration::from_millis(200));
            assert_eq!(runner.child.written, first.as_bytes());
            assert_eq!(runner.message_status(NEXT), Queued);

            runner.repaint(Paint::Whole);
            let until = runner.clock.elapsed() + Duration::from_secs(5);
            let prompt_completed = runner.run_until(until, |runner| {
                find_input(&runner.fixture.conn, runner.fixture.run.run_id, PROMPT_KEY)
                    .unwrap()
                    .is_some_and(|receipt| receipt.state == InputState::Accepted)
            });
            if prompt_completed {
                let conn = &runner.fixture.conn;
                let url = format!("sqlite:///{}", conn.path().unwrap());
                let placement = crate::runtime::artifacts::placement_of(conn, recipient)
                    .unwrap()
                    .unwrap();
                let pane = PaneLock::acquire_released(&url, &placement)
                    .unwrap()
                    .expect("the completed prompt releases its pane lock");
                pane.release().unwrap();
                runner.run_until(until, |_| false);
            }
            let next_literal = runner.message_line(NEXT);
            let expected_tail = format!("{PROMPT}\r{next_literal}\r");
            let writes = std::str::from_utf8(&runner.child.written).unwrap();
            let parts = writes.strip_suffix(&expected_tail).unwrap_or_else(|| {
                let tail_start =
                    writes.floor_char_boundary(writes.len().saturating_sub(expected_tail.len()));
                panic!(
                    "explicit input and the next head follow the last part: expected suffix {expected_tail:?}, actual suffix {:?}",
                    &writes[tail_start..]
                )
            });
            assert!(prompt_completed, "the explicit prompt completed durably");
            assert!(parts.starts_with(&first));
            assert_eq!(
                reassembled_submissions(parts.as_bytes(), &message),
                LONG.replace('\n', "⏎").replace('\x1b', "\\x1b")
            );
            if let Some(trace) = &mut trace {
                let parts: Vec<_> = parts.strip_suffix('\r').unwrap().split('\r').collect();
                trace.observe(
                    "frozen_parts",
                    json!({"parts":parts,"reserved_total":total,"written_early":written}),
                );
                trace.observe("editor_frame", frame_evidence(&runner));
                let next = runner.message(NEXT);
                trace.observe("later_row_identity", json!({
                    "id":next.message_id,"sender":next.from_member_id,"recipient":next.to_member_id,
                    "created_at":next.created_at,"status_timestamp":next.status_timestamp,"text":next.text,
                }));
                trace.finish_as(
                    "frozen_multipart",
                    &["frozen_parts", "editor_frame"],
                    &runner.fixture.conn,
                    &runner.child.written,
                );
                trace.finish_as(
                    "later_queued_rows",
                    &["later_row_identity"],
                    &runner.fixture.conn,
                    &runner.child.written,
                );
            }
            let stored =
                crate::broker::get_message(&runner.fixture.conn, message.message_id).unwrap();
            assert_eq!(stored.text, LONG);
            assert_eq!(stored.status, Sent);
            assert_eq!(
                super::progress(&runner.fixture.conn, message.message_id),
                (0, 0, None)
            );
            assert_eq!(runner.message_status(NEXT), Sent);
        }

        #[test]
        fn the_literal_owns_the_write_transaction_until_its_sent_record_commits() {
            let mut runner = Runner::message_runner(Paint::Whole);
            let url = format!("sqlite:///{}", runner.fixture.conn.path().unwrap());
            let mut rival = crate::db::connect(&url).unwrap();
            rival.busy_timeout(Duration::ZERO).unwrap();
            runner.child.before_next_write = Some(Box::new(move || {
                let error = rival
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .unwrap_err();
                assert_eq!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy)
                );
                Ok(())
            }));
            runner.step(Step::Message(BODY));
            runner.run_for(Duration::from_secs(3));
            assert!(runner.child.before_next_write.is_none());
            assert_eq!(runner.message_status(BODY), Sent);
        }

        fn hold_reader_at_literal(
            runner: &mut Runner,
            message_id: i64,
        ) -> std::rc::Rc<rusqlite::Connection> {
            hold_traced_reader_at_literal(runner, message_id, None)
        }

        fn hold_traced_reader_at_literal(
            runner: &mut Runner,
            message_id: i64,
            tape: Option<crate::runtime::preview::test_support::BusyTape>,
        ) -> std::rc::Rc<rusqlite::Connection> {
            let conn = &runner.fixture.conn;
            let mode: String = conn
                .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
                .unwrap();
            assert_eq!(mode, "delete");
            let reader =
                std::rc::Rc::new(rusqlite::Connection::open(conn.path().unwrap()).unwrap());
            reader.busy_timeout(Duration::ZERO).unwrap();
            let during_write = reader.clone();
            let clock = runner.clock.clone();
            runner.child.before_next_write = Some(Box::new(move || {
                during_write.execute_batch("BEGIN").unwrap();
                let (total, written, stamp) = super::progress(&during_write, message_id);
                assert!(total > 0);
                assert_eq!(written, 0);
                assert!(stamp.is_some());
                if let Some(tape) = tape {
                    tape.reader_locked();
                    clock.advance_wall(Duration::from_secs(1));
                }
                Ok(())
            }));
            reader
        }

        #[test]
        fn member_paired_busy_reconciliation_records_the_native_boundary() {
            use crate::runtime::preview::test_support::{BusyTrace, advance_wall_on_next_commit};

            for (branch, body, multipart) in [
                ("untouched_draft", BODY, false),
                ("submitted_intermediate", LONG, true),
            ] {
                let mut runner = Runner::message_runner(Paint::Whole);
                runner.child.redraw = None;
                let head = runner.send(body);
                let id = head.message_id;
                let mut trace = BusyTrace::new(
                    "member",
                    branch,
                    runner.clock.clone(),
                    &mut runner.fixture.conn,
                    &head,
                );
                runner.child.busy_tape = Some(trace.tape());
                let mut visible_trace = if multipart {
                    crate::runtime::preview::test_support::ReconciliationTrace::share(
                        "member",
                        "visible_header_after_manual_enter",
                        trace.tape(),
                        &runner.fixture.conn,
                    )
                } else {
                    None
                };
                let reader = hold_traced_reader_at_literal(&mut runner, id, Some(trace.tape()));
                advance_wall_on_next_commit(&mut runner.fixture.conn, runner.clock.clone());
                let tick = |runner: &mut Runner, trace: &mut BusyTrace, millis| {
                    runner.clock.advance(Duration::from_millis(millis));
                    let now = runner.clock.now();
                    let regular = runner.coordinator.preview_wakes(now, true)[0].unwrap();
                    let before = runner.coordinator.message_accounting_pending();
                    let start = trace.begin_turn(now);
                    runner.turn_before_idle_sleep().unwrap();
                    let after = runner.coordinator.message_accounting_pending();
                    if let Some(account) = runner.coordinator.retained_busy_account() {
                        trace.retain(account);
                    }
                    let empty = runner.coordinator.busy_editor_is_empty(&runner.transport);
                    trace.observe_turn(
                        start,
                        now,
                        regular,
                        (&runner.transport, empty),
                        (before, after),
                        &runner.fixture.conn,
                    );
                };
                tick(&mut runner, &mut trace, 250);
                assert!(runner.coordinator.message_accounting_pending(), "{branch}");
                runner
                    .fixture
                    .conn
                    .commit_hook(None::<fn() -> bool>)
                    .unwrap();
                let literal = String::from_utf8(runner.child.written.clone()).unwrap();
                if multipart {
                    assert_eq!(multipart_payload(&literal, &head).1, 1);
                } else {
                    assert_eq!(literal, runner.message_line(BODY));
                }
                tick(&mut runner, &mut trace, 0);
                if multipart {
                    runner.step(Step::Type(b"\r"));
                }
                tick(&mut runner, &mut trace, 50);
                let pending_bytes = runner.child.written.clone();
                if multipart {
                    assert_eq!(pending_bytes, format!("{literal}\r").as_bytes());
                    runner.repaint(Paint::Whole);
                    tick(&mut runner, &mut trace, 0);
                    let header =
                        crate::runtime::marker::notification_header(id, head.from_member_id);
                    assert!(
                        runner
                            .transport
                            .snapshot()
                            .view()
                            .contents()
                            .contains(&header)
                    );
                    let (generation, watermark) =
                        runner.transport.verified_manual_submit().unwrap();
                    if let Some(trace) = &mut visible_trace {
                        trace.observe(
                            "manual_submission",
                            json!({"generation":generation,"watermark":watermark}),
                        );
                        trace.observe("editor_frame", frame_evidence(&runner));
                    }
                    runner.repaint(Paint::Empty);
                    tick(&mut runner, &mut trace, 50);
                    assert!(runner.transport.screen_seq() > watermark);
                    assert!(
                        !runner
                            .transport
                            .snapshot()
                            .view()
                            .contents()
                            .contains(&header)
                    );
                } else {
                    assert_eq!(pending_bytes, literal.as_bytes());
                    tick(&mut runner, &mut trace, 50);
                }
                tick(&mut runner, &mut trace, 150);
                tick(&mut runner, &mut trace, 250);
                assert_eq!(runner.child.written, pending_bytes, "{branch}");
                assert!(runner.coordinator.message_accounting_pending(), "{branch}");
                assert_eq!(runner.message(body), head);
                trace.before_release(&reader);
                tick(&mut runner, &mut trace, 250);
                assert!(!runner.coordinator.message_accounting_pending(), "{branch}");
                assert_eq!(runner.child.written, pending_bytes, "{branch}");
                trace.after_settlement(&runner.fixture.conn);
                if multipart {
                    assert_eq!(super::progress(&runner.fixture.conn, id).1, 1);
                    for _ in 0..4 {
                        tick(&mut runner, &mut trace, 50);
                        if runner.child.written.len() > pending_bytes.len() {
                            break;
                        }
                    }
                    let continuation =
                        std::str::from_utf8(&runner.child.written[pending_bytes.len()..]).unwrap();
                    assert_eq!(multipart_payload(continuation, &head).1, 2);
                } else {
                    assert_eq!(runner.message_status(BODY), Sent);
                }
                trace.finish(&runner.child.written);
                if let Some(trace) = visible_trace {
                    trace.finish(&runner.fixture.conn, &runner.child.written);
                }
            }
        }

        #[test]
        fn member_observes_live_retirement_and_owner_mismatch() {
            use crate::broker::runtime::get_run;
            use crate::runtime::preview::test_support::{
                ReconciliationTrace, advance_wall_on_next_commit,
            };

            for (scenario, changed_owner) in [("live_retirement", false), ("owner_mismatch", true)]
            {
                let mut runner = Runner::message_runner(Paint::Whole);
                let head = runner.send(BODY);
                let later = runner.send(NEXT);
                let mut trace = member_trace(&mut runner, scenario, &head);
                let id = head.message_id;
                let reader = hold_reader_at_literal(&mut runner, id);
                advance_wall_on_next_commit(&mut runner.fixture.conn, runner.clock.clone());
                let lock_at_write = runner.child.before_next_write.take().unwrap();
                let write_clock = runner.clock.clone();
                let attempted_at = std::rc::Rc::new(std::cell::OnceCell::new());
                let observed_attempt = attempted_at.clone();
                runner.child.before_next_write = Some(Box::new(move || {
                    observed_attempt.set(write_clock.wall_stamp()).unwrap();
                    lock_at_write()
                }));
                runner.clock.advance(Duration::from_millis(250));
                runner.turn_before_idle_sleep().unwrap();
                runner
                    .fixture
                    .conn
                    .commit_hook(None::<fn() -> bool>)
                    .unwrap();
                assert!(runner.coordinator.message_accounting_pending());
                let before = runner.fixture.run.clone();
                let reserved = super::progress(&reader, id);
                reader.execute_batch("ROLLBACK").unwrap();
                let reserved_at = reserved.2.as_deref().unwrap();
                let attempted_at = attempted_at.get().unwrap().as_str();
                assert!(reserved_at < attempted_at);
                let rows_at_retirement = ReconciliationTrace::rows(&runner.fixture.conn);
                if changed_owner {
                    crate::runtime::recovery::test_support::bump_epoch(
                        &runner.fixture.conn,
                        before.run_id,
                    );
                    let expected = head.clone();
                    runner.run_for(Duration::from_millis(500));
                    assert_eq!(runner.message(BODY), expected);
                } else {
                    let tx = runner.fixture.conn.transaction().unwrap();
                    let evidence = runner.coordinator.preview_retirement(&tx).unwrap();
                    assert_eq!(evidence.unwrap().attempted_at, attempted_at);
                    assert_eq!(
                        crate::broker::retire_preview(&tx, before.member_id, evidence).unwrap(),
                        Some(id)
                    );
                    runner.coordinator.validate_preview_teardown(&tx).unwrap();
                    tx.commit().unwrap();
                    let retired = runner.message(BODY);
                    assert_eq!(retired.status, Uncertain);
                    assert_eq!(retired.status_timestamp, attempted_at);
                    assert_eq!(super::progress(&runner.fixture.conn, id), (0, 0, None));
                }
                assert_eq!(runner.child.written, runner.message_line(BODY).as_bytes());
                assert_eq!(runner.message(NEXT), later);
                if let Some(trace) = &mut trace {
                    let after = get_run(&runner.fixture.conn, before.run_id).unwrap();
                    trace.observe(
                        "original_binding",
                        json!({
                            "run_id":before.run_id, "owner_before":before.owner_epoch,
                            "owner_after":after.owner_epoch, "owner_pid":before.owner_pid,
                            "database":before.database_identity_json,
                        }),
                    );
                    if changed_owner {
                        trace.observe("transaction_phases", trace.transaction_phases());
                    } else {
                        let retired = runner.message(BODY);
                        trace.observe("retirement_timestamps", json!({
                            "reserved_at":reserved_at, "attempted_at":attempted_at,
                            "status_timestamp":retired.status_timestamp, "rows_at_retirement":rows_at_retirement,
                        }));
                    }
                    trace.finish(&runner.fixture.conn, &runner.child.written);
                }
            }
        }

        #[test]
        fn member_probes_pending_accounting_without_advancing_the_pty_or_durable_row() {
            let mut runner = Runner::message_runner(Paint::Whole);
            let head = runner.send(BODY);
            let mut trace = member_trace(&mut runner, "live_probes_while_pending", &head);
            let reader = hold_reader_at_literal(&mut runner, head.message_id);
            runner.clock.advance(Duration::from_millis(250));
            runner.turn_before_idle_sleep().unwrap();
            assert!(runner.coordinator.message_accounting_pending());
            let bytes = runner.child.written.clone();

            let (request_frame, reply_frame) = runner.probe_while_accounting_pending();
            let request: Value = serde_json::from_slice(&request_frame[4..]).unwrap();
            let reply: Value = serde_json::from_slice(&reply_frame[4..]).unwrap();
            assert_eq!(reply["protocol_version"], 1);
            assert!(reply.get("error").is_none(), "{reply}");
            assert_eq!(
                reply["result"]["message_delivery"]["state"], "accounting_pending",
                "{reply}"
            );
            assert_eq!(
                reply["result"]["message_delivery"]["message_id"],
                head.message_id
            );
            assert_eq!(runner.child.written, bytes);
            assert_eq!(runner.message(BODY), head);
            assert!(runner.coordinator.message_accounting_pending());
            if let Some(trace) = &mut trace {
                trace.request("health", request.clone());
                trace.observe("observation_health", reply["result"]["observation"].clone());
                trace.observe(
                    "probe_request_and_reply",
                    json!({
                        "request":request, "reply":reply,
                        "request_hex":crate::digest::hex(&request_frame),
                        "reply_hex":crate::digest::hex(&reply_frame),
                    }),
                );
                trace.finish(&runner.fixture.conn, &runner.child.written);
            }
            reader.execute_batch("ROLLBACK").unwrap();
        }

        #[test]
        fn failed_accounting_rollback_discards_the_active_connection_and_fences_the_pty() {
            use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
            use std::sync::Arc;
            use std::sync::atomic::{AtomicBool, Ordering};

            let mut runner = Runner::message_runner(Paint::Whole);
            let head = runner.send(BODY);
            let next = runner.send(NEXT);
            let reader = hold_reader_at_literal(&mut runner, head.message_id);
            let denied = Arc::new(AtomicBool::new(false));
            let saw_rollback = Arc::clone(&denied);
            runner
                .fixture
                .conn
                .authorizer(Some(move |context: AuthContext<'_>| match context.action {
                    AuthAction::Transaction {
                        operation: TransactionOperation::Rollback,
                    } => {
                        saw_rollback.store(true, Ordering::SeqCst);
                        Authorization::Deny
                    }
                    _ => Authorization::Allow,
                }))
                .unwrap();
            runner.clock.advance(Duration::from_millis(250));
            runner.turn_before_idle_sleep().unwrap();

            assert!(denied.load(Ordering::SeqCst));
            let literal = runner.message_line(BODY);
            assert_eq!(runner.child.written, literal.as_bytes());
            let reserved = super::progress(&reader, head.message_id);
            assert_eq!(
                super::progress(&runner.fixture.conn, head.message_id),
                reserved
            );
            assert_eq!(runner.message(BODY), head);
            assert!(runner.fixture.conn.is_autocommit());

            reader.execute_batch("ROLLBACK").unwrap();
            runner
                .fixture
                .conn
                .execute_batch("BEGIN IMMEDIATE; ROLLBACK")
                .unwrap();
            assert!(runner.fixture.conn.is_autocommit());
            runner.run_for(Duration::from_millis(500));
            assert_eq!(runner.child.written, literal.as_bytes());

            runner.step(Step::Type(b"\r"));
            runner.run_for(Duration::from_millis(500));
            assert_eq!(runner.child.written, format!("{literal}\r").as_bytes());
            assert_eq!(runner.coordinator.staged_message_id(), None);
            assert_eq!(runner.message(BODY), head);
            assert_eq!(
                super::progress(&runner.fixture.conn, head.message_id),
                reserved
            );
            assert_eq!(runner.message(NEXT), next);
        }

        #[test]
        fn member_retries_accounting_on_regular_ticks_and_keeps_the_original_completion_time() {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicUsize, Ordering};

            for manual_submit in [false, true] {
                let mut runner = Runner::message_runner(Paint::Whole);
                let head = runner.send(BODY);
                let next = runner.send(NEXT);
                let id = head.message_id;
                let updates = Arc::new(AtomicUsize::new(0));
                let counts = updates.clone();
                let reservation_clock = runner.clock.clone();
                runner
                    .fixture
                    .conn
                    .update_hook(Some(move |_, _: &str, table: &str, row| {
                        if table == "messages"
                            && row == id
                            && counts.fetch_add(1, Ordering::SeqCst) == 0
                        {
                            reservation_clock.advance_wall(Duration::from_secs(1));
                        }
                    }))
                    .unwrap();
                let reader = hold_reader_at_literal(&mut runner, id);
                let lock_at_write = runner.child.before_next_write.take().unwrap();
                let write_clock = runner.clock.clone();
                let attempt_stamp = std::rc::Rc::new(std::cell::OnceCell::new());
                let observed_attempt = attempt_stamp.clone();
                runner.child.before_next_write = Some(Box::new(move || {
                    observed_attempt.set(write_clock.wall_stamp()).unwrap();
                    write_clock.advance_wall(Duration::from_secs(1));
                    lock_at_write()
                }));
                if manual_submit {
                    runner.child.redraw = None;
                }
                let tick = |runner: &mut Runner, millis| {
                    runner.clock.advance(Duration::from_millis(millis));
                    runner.turn_before_idle_sleep().unwrap();
                };
                tick(&mut runner, 250);
                let completed_at = runner.clock.wall_stamp();
                let literal = runner.message_line(BODY);
                assert_eq!(runner.child.written, literal.as_bytes());
                assert_eq!(updates.load(Ordering::SeqCst), 2, "reserve and account");
                let reserved = super::progress(&reader, id);
                let reserved_at = reserved.2.as_deref().unwrap();
                let attempted_at = attempt_stamp.get().unwrap().as_str();
                assert!(reserved_at < attempted_at && attempted_at < completed_at.as_str());
                let retained_attempt = runner
                    .coordinator
                    .preview_retirement(&runner.fixture.conn)
                    .unwrap()
                    .unwrap();
                assert_eq!(retained_attempt.attempted_at, attempted_at);
                let (account, _, _) = runner.coordinator.retained_busy_account().unwrap();
                assert_eq!(account["reserved_at"].as_str(), Some(reserved_at));
                assert_eq!(
                    account["completed_at"].as_str(),
                    Some(completed_at.as_str())
                );
                assert_eq!(super::progress(&runner.fixture.conn, id), reserved);
                assert!(runner.fixture.conn.is_autocommit());
                assert_eq!(runner.message(BODY), head);

                let display_before = runner.display.bytes.len();
                tick(&mut runner, 0);
                assert!(
                    runner.display.bytes[display_before..]
                        .windows(literal.len())
                        .any(|bytes| bytes == literal.as_bytes())
                );
                if manual_submit {
                    runner.step(Step::Type(b"\r"));
                }
                tick(&mut runner, 49);
                let while_pending = if manual_submit {
                    format!("{literal}\r")
                } else {
                    literal.clone()
                };
                assert_eq!(runner.child.written, while_pending.as_bytes());
                tick(&mut runner, 200);
                assert_eq!(updates.load(Ordering::SeqCst), 2);
                tick(&mut runner, 1);
                assert_eq!(updates.load(Ordering::SeqCst), 3);

                for expected in 4..=7 {
                    tick(&mut runner, 249);
                    assert_eq!(updates.load(Ordering::SeqCst), expected - 1);
                    tick(&mut runner, 1);
                    assert_eq!(updates.load(Ordering::SeqCst), expected);
                    assert!(runner.fixture.conn.is_autocommit());
                    assert_eq!(super::progress(&runner.fixture.conn, id), reserved);
                    assert_eq!(runner.message(BODY), head);
                    assert_eq!(runner.message(NEXT), next);
                    assert_eq!(runner.child.written, while_pending.as_bytes());
                }
                reader.execute_batch("ROLLBACK").unwrap();
                tick(&mut runner, 249);
                assert_eq!(runner.message(BODY), head);
                tick(&mut runner, 1);
                assert_ne!(runner.clock.wall_stamp(), completed_at);
                let mut sent = head;
                sent.status = Sent;
                sent.status_timestamp = completed_at;
                assert_eq!(runner.message(BODY), sent);
                assert_eq!(super::progress(&runner.fixture.conn, id), (0, 0, None));
                assert_eq!(updates.load(Ordering::SeqCst), 8);
                assert_eq!(runner.child.written, while_pending.as_bytes());

                tick(&mut runner, 50);
                assert_eq!(runner.child.written, format!("{literal}\r").as_bytes());
                assert_eq!(runner.message(BODY), sent);
                assert_eq!(runner.message(NEXT), next);
            }
        }

        #[test]
        fn pending_multipart_keeps_manual_clearance_for_the_frozen_continuation() {
            let mut expected_continuation = None;
            for (draft, admits) in [("/a-later-draft", false), ("draft", true)] {
                let mut runner = Runner::message_runner(Paint::Empty);
                let head = runner.send(LONG);
                let next = runner.send(NEXT);
                let mut trace = if admits {
                    None
                } else {
                    member_trace(&mut runner, "manual_clearance_with_draft_redraw", &head)
                };
                let id = head.message_id;
                let reader = hold_reader_at_literal(&mut runner, id);
                runner.clock.advance(Duration::from_millis(250));
                runner.turn_before_idle_sleep().unwrap();
                let first = String::from_utf8(runner.child.written.clone()).unwrap();
                let (_, index, total) = multipart_payload(&first, &head);
                assert_eq!(index, 1);
                let reserved = super::progress(&reader, id);
                assert_eq!(reserved.0, i64::try_from(total).unwrap());
                assert_eq!(reserved.1, 0);
                runner.repaint(Paint::Whole);
                runner.turn_before_idle_sleep().unwrap();
                runner.step(Step::Type(b"\r"));
                runner.run_for(Duration::from_millis(180));
                assert_eq!(runner.child.written, format!("{first}\r").as_bytes());
                assert_eq!(runner.message(LONG), head);
                assert_eq!(super::progress(&runner.fixture.conn, id), reserved);
                let visible_after_enter = frame_evidence(&runner);
                let verified_submit = runner.transport.verified_manual_submit();
                assert!(verified_submit.is_some());

                let origin = runner.clock.now();
                let before_wakes = runner.coordinator.preview_wakes(origin, true);
                runner.child.draw(synthetic_draft(draft));
                runner.run_for(Duration::from_millis(120));
                let draft_redraw = frame_evidence(&runner);
                let submitted = format!("{first}\r");
                assert_eq!(runner.child.written, submitted.as_bytes(), "{draft}");
                assert_eq!(
                    super::progress(&runner.fixture.conn, id),
                    reserved,
                    "{draft}"
                );
                reader.execute_batch("ROLLBACK").unwrap();
                runner.run_for(Duration::from_millis(500));
                assert_eq!(runner.message(NEXT), next, "{draft}");
                if admits {
                    let bytes = std::str::from_utf8(&runner.child.written).unwrap();
                    let literal = bytes.strip_prefix(&format!("{submitted} ")).expect(bytes);
                    assert_eq!(Some(literal), expected_continuation.as_deref(), "{draft}");
                    let (_, index, count) = multipart_payload(literal, &head);
                    assert_eq!((index, count), (2, total), "{draft}");
                    let progress = if total == 2 {
                        (0, 0, None)
                    } else {
                        (reserved.0, 2, reserved.2.clone())
                    };
                    assert_eq!(
                        super::progress(&runner.fixture.conn, id),
                        progress,
                        "{draft}"
                    );
                    assert_eq!(runner.coordinator.staged_message_id(), Some(id), "{draft}");
                    continue;
                }
                assert_eq!(runner.child.written, submitted.as_bytes(), "{draft}");
                assert_eq!(runner.coordinator.staged_message_id(), None, "{draft}");
                let released_at = runner.clock.now();
                let after_wakes = runner.coordinator.preview_wakes(released_at, true);
                assert_eq!(runner.message(LONG), head, "{draft}");
                assert_eq!(
                    super::progress(&runner.fixture.conn, id),
                    (reserved.0, 1, reserved.2),
                    "{draft}"
                );
                runner.repaint(Paint::Empty);
                runner.set_paint(Paint::Whole);
                runner.run_for(Duration::from_secs(5));
                let next_literal = runner.message_line(NEXT);
                let bytes = std::str::from_utf8(&runner.child.written).unwrap();
                let parts = bytes
                    .strip_suffix(&format!("{next_literal}\r"))
                    .expect("the later message follows the frozen continuation");
                let continuation = parts.strip_prefix(&submitted).unwrap();
                expected_continuation = Some(continuation.split_once('\r').unwrap().0.to_owned());
                assert_eq!(
                    reassembled_submissions(parts.as_bytes(), &head),
                    LONG.replace('\n', "⏎").replace('\x1b', "\\x1b")
                );
                assert_eq!(runner.message_status(LONG), Sent);
                assert_eq!(super::progress(&runner.fixture.conn, id), (0, 0, None));
                if let Some(trace) = &mut trace {
                    trace.observe("manual_submission", json!({
                        "verified_submit":verified_submit, "submitted_bytes_hex":crate::digest::hex(submitted.as_bytes()),
                    }));
                    trace.observe(
                        "editor_frame",
                        json!([visible_after_enter, draft_redraw, frame_evidence(&runner)]),
                    );
                    trace.finish_as(
                        "manual_clearance_with_draft_redraw",
                        &["manual_submission", "editor_frame"],
                        &runner.fixture.conn,
                        &runner.child.written,
                    );
                    let relative = |wakes: [Option<std::time::Instant>; 2]| {
                        wakes.map(|wake| {
                            wake.map(|at| at.saturating_duration_since(origin).as_millis())
                        })
                    };
                    trace.observe(
                        "turn_deadlines",
                        json!({
                            "before_ms":relative(before_wakes),"after_ms":relative(after_wakes),
                            "released_ms":released_at.duration_since(origin).as_millis(),
                        }),
                    );
                    trace.finish_as(
                        "draft_release",
                        &["turn_deadlines", "editor_frame"],
                        &runner.fixture.conn,
                        &runner.child.written,
                    );
                }
            }
        }

        #[test]
        fn a_replacement_after_a_clear_submits_only_after_ten_quiet_minutes() {
            let mut runner = staged(Paint::Empty);
            let literal = runner.message_line(BODY);
            runner.clock.advance(Duration::from_millis(100));
            runner.turn();
            runner.step(Step::Type(b"x"));
            runner.turn();
            assert_eq!(runner.child.written, format!("{literal}x").as_bytes());
            runner.step(Step::Message(NEXT));
            runner.repaint(Paint::Empty);
            runner.run_for(Duration::from_secs(4));
            assert_eq!(runner.child.written, format!("{literal}x").as_bytes());
            let sent = runner.message(BODY);
            let queued = runner.message(NEXT);
            runner.child.draw(synthetic_draft("private-text stand-in"));
            runner.clock.advance(Duration::from_millis(50));
            let observed_at = runner.clock.now();
            runner.turn();
            runner
                .clock
                .advance((observed_at + Duration::from_millis(599_999)) - runner.clock.now());
            runner.turn();
            assert_eq!(runner.child.written, format!("{literal}x").as_bytes());
            runner.clock.advance(Duration::from_millis(50));
            runner.turn();
            assert_eq!(runner.child.written, format!("{literal}x\r").as_bytes());
            assert_eq!(runner.message(BODY), sent);
            assert_eq!(runner.message(NEXT), queued);
        }

        #[test]
        fn a_dialog_enter_after_a_skipped_inspection_keeps_the_next_message_queued() {
            let (mut runner, mut trace) =
                staged_with_trace(Paint::Empty, "observation_invalidation");
            let previous = frame_evidence(&runner);
            let literal = runner.message_line(BODY);
            runner.step(Step::HoldPane);
            runner.step(Step::Screen("codex-0.167.0-allow-pre-stage-tmux-120-1"));
            runner.run_for(Duration::from_millis(200));
            let invalid = frame_evidence(&runner);
            let health = runner.controller.status();
            runner.step(Step::Type(b"\r"));
            runner.run_for(Duration::from_millis(200));
            runner.clear_synthetic_screen();
            runner.step(Step::Message(NEXT));
            runner.step(Step::ReleasePane);
            runner.run_for(Duration::from_secs(2));
            assert_eq!(runner.child.written, format!("{literal}\r").as_bytes());
            assert_eq!(runner.message_status(BODY), Sent);
            assert_eq!(runner.message_status(NEXT), Queued);
            if let Some(trace) = &mut trace {
                trace.observe(
                    "editor_frame",
                    json!([previous, invalid, frame_evidence(&runner)]),
                );
                trace.observe(
                    "observation_health",
                    json!({
                        "visibility":format!("{:?}",health.visibility),
                        "eligibility":format!("{:?}",health.eligibility),
                        "retained_draft":health.retained_draft,
                        "gap_count":runner.controller.gap_count(),
                    }),
                );
                trace.finish(&runner.fixture.conn, &runner.child.written);
            }
        }

        #[test]
        fn an_unfinishable_paste_leaves_the_message_uncertain() {
            use std::cell::Cell;
            use std::rc::Rc;
            let mut runner = Runner::synthetic_with(Rc::new(Cell::new(Paint::Whole)), |composer| {
                composer.prompt.as_mut().unwrap().framing = LiteralFraming::BracketedPaste;
            });
            runner.resize_editor(160);
            runner.clear_synthetic_screen();
            runner.child.draw(b"\x1b[?2004h".to_vec());
            runner.settle();
            runner.child.write_limit = Some(12);
            runner.child.write_stop_after = Some(12);
            runner.child.refuse_paste_close = true;
            runner.step(Step::Message(BODY));
            (0..1000)
                .find_map(|_| runner.try_turn().err())
                .expect("paste close failed");
            assert_eq!(runner.child.written, b"\x1b[200~[cafle");
            assert_eq!(runner.message_status(BODY), Uncertain);
        }

        #[test]
        fn an_unrecorded_literal_fences_further_message_writes_on_that_pty() {
            let mut runner = Runner::message_runner(Paint::Whole);
            runner
                .fixture
                .conn
                .execute_batch(
                    "CREATE TRIGGER fail_sent_record BEFORE UPDATE ON messages
                 WHEN NEW.status_state='sent'
                 BEGIN SELECT RAISE(ABORT, 'cannot record sent'); END;",
                )
                .unwrap();
            let queued = runner.send(BODY);
            let mut trace = member_trace(&mut runner, "permanent_accounting_failure", &queued);
            runner.run_for(Duration::from_secs(3));
            let literal = runner.message_line(BODY);
            assert_eq!(runner.child.written, literal.as_bytes());
            assert_eq!(queued.status, Queued);
            assert_eq!(runner.message(BODY), queued);

            runner
                .fixture
                .conn
                .execute_batch("DROP TRIGGER fail_sent_record")
                .unwrap();
            runner.repaint(Paint::Empty);
            runner.step(Step::Message(NEXT));
            runner.child.before_next_write = Some(Box::new(|| panic!("fenced PTY write")));
            runner.run_for(Duration::from_secs(4));
            assert_eq!(runner.child.written, literal.as_bytes());
            assert_eq!(runner.message(BODY), queued);
            assert_eq!(runner.message_status(NEXT), Queued);
            if let Some(trace) = &mut trace {
                trace.observe("transaction_phases", trace.transaction_phases());
                trace.finish(&runner.fixture.conn, &runner.child.written);
            }
        }

        #[test]
        fn an_accounting_retry_fence_preserves_manual_clearance_and_releases_queued_explicit_input()
        {
            const PROMPT: &str = "waiting explicit prompt";
            for failure in [
                "permanent recording error",
                "reservation timestamp mismatch",
            ] {
                let mut runner = Runner::message_runner(Paint::Whole);
                let head = runner.send(BODY);
                let next = runner.send(NEXT);
                let id = head.message_id;
                let mut trace = if failure == "reservation timestamp mismatch" {
                    member_trace(&mut runner, "reservation_mismatch", &head)
                } else {
                    None
                };
                let reader = hold_reader_at_literal(&mut runner, id);
                runner.clock.advance(Duration::from_millis(250));
                runner.turn_before_idle_sleep().unwrap();
                let initial = super::progress(&runner.fixture.conn, id);
                let literal = runner.message_line(BODY);
                runner.turn_before_idle_sleep().unwrap();
                runner.step(Step::Type(b"\r"));
                runner.run_for(Duration::from_millis(150));
                assert_eq!(
                    runner.child.written,
                    format!("{literal}\r").as_bytes(),
                    "{failure}"
                );
                assert_eq!(runner.message(BODY), head, "{failure}");

                reader.execute_batch("ROLLBACK").unwrap();
                if failure == "permanent recording error" {
                    runner
                        .fixture
                        .conn
                        .execute_batch(
                            "CREATE TRIGGER fail_retry BEFORE UPDATE ON messages
                         WHEN NEW.status_state='sent'
                         BEGIN SELECT RAISE(ABORT, 'cannot record retry'); END;",
                        )
                        .unwrap();
                } else {
                    runner.fixture.conn.execute(
                        "UPDATE messages SET preview_reserved_at='2000-01-01T00:00:00Z' WHERE message_id=?1",
                        [id],
                    ).unwrap();
                }
                let reservation = super::progress(&runner.fixture.conn, id);
                runner.child.draw(synthetic_draft("a later draft"));
                runner.step(Step::Prompt {
                    key: "prompt:after-accounting-fence",
                    literal: PROMPT,
                });
                runner.run_for(Duration::from_millis(500));
                assert_eq!(
                    runner.child.written,
                    format!("{literal}\r").as_bytes(),
                    "{failure}"
                );
                assert_eq!(runner.coordinator.staged_message_id(), None, "{failure}");
                assert_eq!(runner.message(BODY), head, "{failure}");
                assert_eq!(
                    super::progress(&runner.fixture.conn, id),
                    reservation,
                    "{failure}"
                );
                runner
                    .fixture
                    .conn
                    .execute_batch("DROP TRIGGER IF EXISTS fail_retry")
                    .unwrap();

                runner.repaint(Paint::Empty);
                runner.set_paint(Paint::Whole);
                runner.run_for(Duration::from_secs(2));
                assert_eq!(
                    runner.child.written,
                    format!("{literal}\r{PROMPT}\r").as_bytes(),
                    "{failure}"
                );
                assert_eq!(runner.message(BODY), head, "{failure}");
                assert_eq!(runner.message(NEXT), next, "{failure}");
                if let Some(trace) = &mut trace {
                    trace.observe("original_binding", json!({
                        "run_id":runner.fixture.run.run_id,"owner_epoch":runner.fixture.run.owner_epoch,
                        "message_id":id,"retained":initial,"attempted_against":reservation,
                    }));
                    trace.observe("transaction_phases", trace.transaction_phases());
                    trace.finish(&runner.fixture.conn, &runner.child.written);
                }
            }
        }

        #[test]
        fn a_failed_zero_byte_release_fences_delivery_with_a_free_editor() {
            const PROMPT: &str = "explicit input after an unwritten preview";
            let mut runner = Runner::message_runner(Paint::Whole);
            let head = runner.send(BODY);
            let next = runner.send(NEXT);
            let mut trace = member_trace(&mut runner, "failed_zero_byte_release", &head);
            runner
                .fixture
                .conn
                .execute_batch(
                    "CREATE TRIGGER fail_release BEFORE UPDATE ON messages
                 WHEN OLD.preview_total > 0 AND NEW.preview_total = 0
                 BEGIN SELECT RAISE(ABORT, 'cannot release preview'); END;",
                )
                .unwrap();
            runner.child.write_limit = Some(0);
            runner.run_for(Duration::from_millis(500));
            assert!(runner.child.written.is_empty());
            let reservation = super::progress(&runner.fixture.conn, head.message_id);
            assert_eq!((reservation.0, reservation.1), (1, 0));
            assert!(reservation.2.is_some());
            runner
                .fixture
                .conn
                .execute_batch("DROP TRIGGER fail_release")
                .unwrap();
            runner.child.write_limit = None;
            runner.step(Step::Prompt {
                key: "prompt:after-unwritten-preview",
                literal: PROMPT,
            });
            runner.run_for(Duration::from_secs(2));
            assert_eq!(runner.child.written, format!("{PROMPT}\r").as_bytes());
            assert_eq!(runner.message(BODY), head);
            assert_eq!(runner.message(NEXT), next);
            assert_eq!(
                super::progress(&runner.fixture.conn, head.message_id),
                reservation
            );
            if let Some(trace) = &mut trace {
                trace.observe("transaction_phases", trace.transaction_phases());
                trace.finish(&runner.fixture.conn, &runner.child.written);
            }
        }

        #[test]
        fn a_zero_byte_enter_retries_on_the_next_inspection_without_repainting() {
            let mut runner = staged(Paint::Empty);
            runner.repaint(Paint::Whole);
            runner.child.before_next_write =
                Some(Box::new(|| Err(std::io::ErrorKind::WouldBlock.into())));
            let first_observation = runner.clock.now();
            runner.turn();
            assert!(runner.child.before_next_write.is_none());
            assert!(!runner.child.written.ends_with(b"\r"));
            runner
                .clock
                .advance((first_observation + Duration::from_millis(49)) - runner.clock.now());
            runner.turn();
            assert!(!runner.child.written.ends_with(b"\r"));
            runner.turn();
            assert_eq!(
                runner.child.written,
                format!("{}\r", runner.message_line(BODY)).as_bytes()
            );
            assert_eq!(runner.message_status(BODY), Sent);
        }
    }

    mod scenarios {
        use std::time::Duration;

        use crate::time::Clock;

        use crate::coding_agent::terminal::LiteralFraming;
        use crate::runtime::service::test_support::scenario::*;
        use crate::runtime::*;

        const IDLE: &str = "codex-0.177.3-composer-259-tmux-member-clear-120";
        const APPROVAL: &str = "codex-0.167.0-allow-pre-stage-tmux-120-1";
        const DRAFT: &str = "codex-0.177.3-composer-259-tmux-member-draft-120";

        fn prompt_program(literal: &str) -> Vec<u8> {
            format!("{literal}\r").into_bytes()
        }

        fn composer(runner: &mut Runner, literal: &str) {
            let screen = runner.transport.snapshot();
            let size = TerminalSize {
                rows: screen.rows,
                cols: screen.cols,
            };
            runner.child.draw(codex_composer_frame(size, literal));
        }

        fn submission(reply: &Result<InputControlReply>) -> &SubmissionResult {
            match reply {
                Ok(InputControlReply::Submission(submission)) => submission,
                Ok(_) => panic!("a submission reply"),
                Err(cause) => panic!("a submission reply, got {cause}"),
            }
        }

        #[test]
        fn a_dialog_blocks_staging_and_enter_until_chat_is_verified_again() {
            use crate::broker::MessageStatus::{Queued, Sent};
            const BODY: &str = "wait for the dialog";
            let mut runner = Runner::new(IDLE, Some(IDLE));
            runner.step(Step::Screen(APPROVAL));
            runner.run_for(Duration::from_millis(500));
            assert!(matches!(runner.eligibility(), InputEligibility::Hold(_)));
            runner.step(Step::Message(BODY));
            runner.run_for(Duration::from_secs(2));
            assert!(runner.child.written.is_empty());
            assert_eq!(runner.message_status(BODY), Queued);

            runner.step(Step::Screen(IDLE));
            deferred_deadlines::turn_until(&mut runner, |r| r.message_status(BODY) == Sent);
            let literal = runner.message_line(BODY);
            let staged = runner.child.written.clone();
            assert!(staged.ends_with(literal.as_bytes()) || staged.ends_with(b"\x1b[201~"));
            runner.step(Step::Screen(APPROVAL));
            runner.run_for(Duration::from_secs(3));
            assert_eq!(runner.child.written, staged);

            composer(&mut runner, &literal);
            runner.run_for(Duration::from_secs(3));
            assert_eq!(runner.child.written, [staged.as_slice(), b"\r"].concat());
        }

        #[test]
        fn reconciled_explicit_input_keeps_preview_admission_blocked_until_fresh_empty_chat() {
            const KEY: &str = "prompt:retained-after-reconcile";
            const LITERAL: &str = "explicit draft";
            const NOTICE: &str = "message behind the retained explicit draft";
            let mut runner = Runner::new(IDLE, Some(IDLE));
            runner.settle();
            let painter = runner.child.painter.take();
            runner.step(Step::Prompt {
                key: KEY,
                literal: LITERAL,
            });
            deferred_deadlines::turn_until(&mut runner, |r| r.child.written == LITERAL.as_bytes());
            runner.step(Step::Screen(APPROVAL));
            runner.child.painter = painter;
            runner.run_for(Duration::from_secs(3));
            assert_eq!(
                runner.event_kinds(),
                ["input_delivery_result", "interaction_opened"]
            );
            assert_eq!(
                submission(&runner.replies[0]).status,
                SubmissionStatus::Uncertain
            );
            assert_eq!(runner.child.written, LITERAL.as_bytes());
            composer(&mut runner, LITERAL);
            runner.run_for(Duration::from_secs(1));
            runner.step(Step::Message(NOTICE));
            let queued = runner.message(NOTICE);
            runner.step(Step::Reconcile(KEY));
            runner.run_for(Duration::from_secs(3));
            assert_eq!(runner.child.written, LITERAL.as_bytes());
            assert_eq!(runner.message(NOTICE), queued);
            runner.step(Step::Screen(IDLE));
            runner.run_for(Duration::from_secs(4));
            assert_eq!(
                runner.message_status(NOTICE),
                crate::broker::MessageStatus::Sent
            );
            assert_eq!(
                runner.child.written,
                format!("{LITERAL}{}\r", runner.message_line(NOTICE)).as_bytes()
            );
        }

        mod deferred_deadlines {
            use super::*;
            use crate::broker::runtime as storage;
            use std::time::Instant;

            const HEAD: &str = "deferred:head";
            const FOLLOWER: &str = "deferred:follower";
            const LITERAL: &str = "queued text";

            fn receipt(runner: &Runner, key: &str) -> storage::InputOperation {
                storage::find_input(&runner.fixture.conn, runner.fixture.run.run_id, key)
                    .unwrap()
                    .unwrap()
            }

            #[track_caller]
            pub(super) fn turn_until(runner: &mut Runner, done: impl Fn(&Runner) -> bool) {
                for _ in 0..2000 {
                    if done(runner) {
                        return;
                    }
                    runner.turn();
                }
                panic!("condition unmet, child bytes {:?}", runner.child.written);
            }

            fn queue(runner: &mut Runner, key: &'static str, literal: &'static str) {
                runner.step(Step::Prompt { key, literal });
                assert_eq!(
                    submission(runner.replies.last().unwrap()).status,
                    SubmissionStatus::Queued
                );
            }

            fn start(runner: &mut Runner) -> Instant {
                turn_until(runner, |r| {
                    receipt(r, HEAD).state == storage::InputState::InProgress
                });
                assert!(runner.child.written.is_empty());
                runner
                    .coordinator
                    .pending_deadline()
                    .expect("a begun attempt has a deadline")
            }

            fn queued(redraw: Option<&str>) -> Runner {
                let mut runner = Runner::new(DRAFT, redraw);
                runner.settle();
                queue(&mut runner, HEAD, LITERAL);
                runner
            }

            fn native(redraw: Option<&str>) -> (Runner, Instant) {
                let mut runner = queued(redraw);
                runner.step(Step::Screen(IDLE));
                let deadline = start(&mut runner);
                (runner, deadline)
            }

            fn advance_to(runner: &Runner, at: Instant) {
                runner
                    .clock
                    .advance(at.checked_duration_since(runner.clock.now()).unwrap());
            }

            fn assert_result(runner: &Runner, stage: &str, cause: Option<&str>) {
                check_result(runner, HEAD, stage, cause);
            }

            fn check_result(runner: &Runner, key: &str, stage: &str, cause: Option<&str>) {
                let row = receipt(runner, key);
                let results = runner
                    .payloads("input_delivery_result")
                    .into_iter()
                    .filter(|payload| payload["input_id"] == row.input_id)
                    .collect::<Vec<_>>();
                assert_eq!(results.len(), 1, "{results:?}");
                assert_eq!(results[0]["stage"], stage);
                assert_eq!(
                    results[0]["delivery"],
                    serde_json::to_value(row.delivery()).unwrap()
                );
                assert_eq!(results[0]["cause"]["kind"].as_str(), cause);
                assert_eq!(row.stop_cause.map(|c| c.as_str()), cause);
            }

            fn assert_zero_byte_settlement(runner: &Runner, reason: &str) {
                let row = receipt(runner, HEAD);
                assert_eq!(row.state, storage::InputState::Settled);
                assert_eq!(
                    row.disposition,
                    Some(storage::InputDisposition::NotSubmitted)
                );
                assert_eq!(row.delivery_reason.as_deref(), Some(reason));
                assert_eq!(row.delivery_method, None);
                assert!(runner.child.written.is_empty());
            }

            fn hold_database_writer(runner: &mut Runner) -> rusqlite::Connection {
                let path = runner.fixture.conn.path().unwrap().to_owned();
                let open = || {
                    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                        | rusqlite::OpenFlags::SQLITE_OPEN_SHARED_CACHE;
                    let conn = rusqlite::Connection::open_with_flags(&path, flags).unwrap();
                    conn.pragma_update(None, "foreign_keys", true).unwrap();
                    conn
                };
                // Shared-cache writer contention returns SQLITE_LOCKED without a wall-clock sleep.
                runner.fixture.conn = open();
                let writer = open();
                let mode: String = writer
                    .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(mode, "wal");
                writer.execute_batch("BEGIN IMMEDIATE").unwrap();
                writer
            }

            fn after_receipt_commit(
                runner: &mut Runner,
                mut response: impl FnMut() + Send + 'static,
            ) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
                use std::sync::Arc;
                use std::sync::atomic::{AtomicBool, Ordering};

                let input_id = receipt(runner, HEAD).input_id;
                let conn = &mut runner.fixture.conn;
                let mode: String = conn
                    .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(mode, "wal");
                let updated = Arc::new(AtomicBool::new(false));
                let matching = updated.clone();
                conn.update_hook(Some(move |_, _: &str, table: &str, row| {
                    if table == "member_input_operations" && row == input_id {
                        matching.store(true, Ordering::SeqCst);
                    }
                }))
                .unwrap();
                let fired = Arc::new(AtomicBool::new(false));
                let once = fired.clone();
                conn.wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _| {
                    if updated.swap(false, Ordering::SeqCst) && !once.load(Ordering::SeqCst) {
                        response();
                        once.store(true, Ordering::SeqCst);
                    }
                    Ok(())
                }))
                .unwrap();
                fired
            }

            #[test]
            fn a_committed_deferred_transition_survives_a_late_deadline_response() {
                use std::sync::atomic::Ordering;
                let mut runner = Runner::with_clock_lead(DRAFT, Some(IDLE), Duration::ZERO);
                runner.settle();
                queue(&mut runner, HEAD, LITERAL);
                queue(&mut runner, FOLLOWER, "following");
                runner.step(Step::Screen(IDLE));
                let clock = runner.clock.clone();
                let fired = after_receipt_commit(&mut runner, move || {
                    let deadline = crate::time::Deadline::inherited_or_new().instant();
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    assert!(remaining < Duration::from_secs(10));
                    std::thread::sleep(remaining + Duration::from_millis(5));
                    clock.advance(Instant::now().saturating_duration_since(clock.now()));
                    clock.advance(Duration::from_secs(5));
                });
                turn_until(&mut runner, |_| fired.load(Ordering::SeqCst));
                assert!(runner.child.written.is_empty());
                runner.run_for(Duration::from_secs(8));
                assert_eq!(
                    receipt(&runner, HEAD).disposition,
                    Some(storage::InputDisposition::NotSubmitted)
                );
                assert_result(&runner, "zero_bytes", None);
                assert_eq!(runner.child.written, prompt_program("following"));
                assert_eq!(
                    receipt(&runner, FOLLOWER).state,
                    storage::InputState::Accepted
                );
                check_result(&runner, FOLLOWER, "submitted", None);
            }

            #[test]
            fn a_blocked_deferred_begin_requires_a_matching_committed_selection() {
                let cases = [("profile", true), ("conflicting fallback", false)];
                for (name, matching) in cases {
                    let mut runner = queued(Some(IDLE));
                    let id = receipt(&runner, HEAD).input_id;
                    let writer = hold_database_writer(&mut runner);
                    runner.step(Step::Screen(IDLE));
                    turn_until(&mut runner, |r| r.coordinator.pending_deadline().is_some());
                    let selection = if matching {
                        "UPDATE member_input_operations SET state='in_progress',delivery_method='profile' WHERE input_id=?1 AND state='ready'"
                    } else {
                        "UPDATE member_input_operations SET state='in_progress',delivery_method='fallback',
                         delivery_reason='submission_plan_unavailable' WHERE input_id=?1 AND state='ready'"
                    };
                    assert_eq!(writer.execute(selection, [id]).unwrap(), 1, "{name}");
                    runner.run_for(Duration::from_millis(400));
                    assert!(runner.child.written.is_empty(), "{name}");
                    writer.execute_batch("COMMIT").unwrap();
                    if matching {
                        runner.run_for(Duration::from_secs(5));
                        assert_eq!(runner.child.written, prompt_program(LITERAL), "{name}");
                        assert_eq!(
                            receipt(&runner, HEAD).state,
                            storage::InputState::Accepted,
                            "{name}"
                        );
                        assert_result(&runner, "submitted", None);
                    } else {
                        let error = (0..1500)
                            .find_map(|_| runner.try_turn().err())
                            .expect("conflicting selection");
                        assert!(
                            error.message().contains("deferred receipt"),
                            "{name}: {error}"
                        );
                        assert!(runner.coordinator.deferred_failed(), "{name}");
                        assert!(runner.child.written.is_empty(), "{name}");
                    }
                }
            }

            #[test]
            fn an_unconfirmed_deferred_begin_retries_or_expires_from_its_unchanged_source() {
                for (name, expired) in [("before expiry", false), ("at expiry", true)] {
                    let mut runner = queued(Some(IDLE));
                    let source = receipt(&runner, HEAD);
                    let writer = hold_database_writer(&mut runner);
                    runner.step(Step::Screen(IDLE));
                    turn_until(&mut runner, |r| r.coordinator.pending_deadline().is_some());
                    let deadline = runner.coordinator.pending_deadline().unwrap();
                    runner.run_for(Duration::from_millis(400));
                    assert_eq!(receipt(&runner, HEAD), source, "{name}");
                    assert!(runner.child.written.is_empty(), "{name}");
                    assert!(
                        runner.payloads("input_delivery_result").is_empty(),
                        "{name}"
                    );

                    writer.execute_batch("ROLLBACK").unwrap();
                    if expired {
                        advance_to(&runner, deadline);
                    }
                    runner.run_for(Duration::from_secs(3));
                    assert_eq!(receipt(&runner, HEAD).input_id, source.input_id, "{name}");
                    if expired {
                        assert_zero_byte_settlement(&runner, "storage_unavailable");
                        assert_result(&runner, "zero_bytes", None);
                    } else {
                        assert_eq!(runner.child.written, prompt_program(LITERAL), "{name}");
                        assert_eq!(
                            receipt(&runner, HEAD).state,
                            storage::InputState::Accepted,
                            "{name}"
                        );
                        assert_result(&runner, "submitted", None);
                    }
                }
            }

            #[test]
            fn the_last_zero_byte_expiry_retries_with_an_empty_fifo_and_failed_drains() {
                let (mut runner, deadline) = native(Some(IDLE));
                let writer = hold_database_writer(&mut runner);
                runner.failed_drains = Some(Vec::new());
                advance_to(&runner, deadline);
                runner.turn();
                assert_eq!(
                    receipt(&runner, HEAD).state,
                    storage::InputState::InProgress
                );
                runner.step(Step::HoldPane);
                runner.step(Step::ReleasePane);
                assert!(runner.payloads("input_delivery_result").is_empty());
                writer.execute_batch("ROLLBACK").unwrap();
                runner.clock.advance(Duration::from_millis(100));
                runner.turn();
                assert_zero_byte_settlement(&runner, "delivery_budget_exhausted");
                runner.run_for(Duration::from_secs(1));
                assert_result(&runner, "zero_bytes", None);
            }

            #[test]
            fn deferred_paste_cleanup_at_the_literal_cutoff_preserves_the_written_prefix() {
                const OPEN: &[u8] = b"\x1b[200~";
                const CLOSE: &[u8] = b"\x1b[201~";
                let cases = [
                    ("open marker split", 3, false, b"".as_slice(), "short_write"),
                    ("UTF-8 split", 7, false, CLOSE, "short_write"),
                    (
                        "close retries in reserve",
                        8,
                        false,
                        CLOSE,
                        "deadline_expired",
                    ),
                    ("target moved", 8, true, b"", "write_failed"),
                ];
                for (name, prefix, moved, closed, cause) in cases {
                    let mut runner = Runner::synthetic_with(
                        std::rc::Rc::new(std::cell::Cell::new(Paint::Whole)),
                        |composer| {
                            composer.prompt.as_mut().unwrap().framing =
                                LiteralFraming::BracketedPaste
                        },
                    );
                    runner.repaint(Paint::Contradicting);
                    runner.child.draw(b"\x1b[?2004h".to_vec());
                    runner.settle();
                    queue(&mut runner, HEAD, "éclair");
                    runner.repaint(Paint::Empty);
                    runner.set_paint(Paint::Whole);
                    let deadline = start(&mut runner);
                    runner.child.write_limit = Some(prefix);
                    turn_until(&mut runner, |r| !r.child.written.is_empty());
                    let program = [OPEN, "éclair".as_bytes(), CLOSE].concat();
                    assert_eq!(runner.child.written, program[..prefix], "{name}");
                    runner.child.write_limit = Some(0);
                    if moved {
                        assert_eq!(runner.fixture.conn.execute(
                            "UPDATE member_placements SET mux_pane_id='%1234' WHERE member_id=?1",
                            [runner.fixture.run.member_id]).unwrap(), 1);
                    }
                    runner.failed_drains = Some(Vec::new());
                    advance_to(&runner, deadline - Duration::from_millis(250));
                    runner.run_for(Duration::from_millis(100));
                    assert_eq!(runner.child.written, program[..prefix], "{name}");
                    runner.child.write_limit = None;
                    runner.run_for(Duration::from_millis(500));
                    assert_eq!(
                        receipt(&runner, HEAD).state,
                        storage::InputState::Uncertain,
                        "{name}"
                    );
                    assert_eq!(
                        runner.child.written,
                        [&program[..prefix], closed].concat(),
                        "{name}"
                    );
                    runner.step(Step::HoldPane);
                    assert_result(&runner, "partial", Some(cause));
                }
            }

            #[test]
            fn a_deferred_literal_without_a_fresh_comparison_stops_at_the_comparison_deadline() {
                let (mut runner, _) = native(Some(IDLE));
                let conn = rusqlite::Connection::open(runner.fixture.conn.path().unwrap()).unwrap();
                let id = receipt(&runner, HEAD).input_id;
                runner.child.before_next_write = Some(Box::new(move || {
                    assert_eq!(
                        storage::get_input(&conn, id).unwrap().state,
                        storage::InputState::InProgress
                    );
                    Ok(())
                }));
                turn_until(&mut runner, |r| r.child.written == LITERAL.as_bytes());
                assert!(runner.child.before_next_write.is_none());
                runner.failed_drains = Some(Vec::new());
                runner.run_for(Duration::from_millis(2150));
                assert_eq!(receipt(&runner, HEAD).state, storage::InputState::Uncertain);
                assert_eq!(runner.child.written, LITERAL.as_bytes());
                assert_result(&runner, "partial", Some("composer_unreadable"));
            }

            #[test]
            fn a_deferred_verified_submit_preserves_its_margin_when_drainage_stalls() {
                let (mut runner, deadline) = native(Some(IDLE));
                advance_to(&runner, deadline - Duration::from_secs(3));
                turn_until(&mut runner, |r| r.child.written == LITERAL.as_bytes());
                runner.failed_drains = Some(Vec::new());
                let margin = deadline - Duration::from_millis(2250);
                advance_to(&runner, margin - Duration::from_millis(100));
                runner.turn();
                assert_eq!(
                    receipt(&runner, HEAD).state,
                    storage::InputState::InProgress
                );
                let drains = runner.failed_drains.as_ref().unwrap();
                assert!(!drains.is_empty());
                assert!(drains.iter().all(|d| *d <= margin), "{drains:?}");
                advance_to(&runner, margin);
                runner.turn();
                assert_eq!(receipt(&runner, HEAD).state, storage::InputState::Uncertain);
                runner.run_for(Duration::from_millis(150));
                assert_eq!(runner.child.written, LITERAL.as_bytes());
                assert_result(&runner, "partial", Some("deadline_expired"));
            }

            #[test]
            fn a_deferred_complete_submit_expires_at_its_verification_deadline() {
                let (mut runner, _) = native(None);
                let expected = prompt_program(LITERAL);
                turn_until(&mut runner, |r| r.child.written == expected);
                runner.failed_drains = Some(Vec::new());
                runner.run_for(Duration::from_millis(2150));
                assert_eq!(receipt(&runner, HEAD).state, storage::InputState::Uncertain);
                assert_eq!(runner.child.written, expected);
                assert_result(&runner, "submitted", Some("submit_unconfirmed"));
            }
        }
    }
}
