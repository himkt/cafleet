use crate::broker;
use crate::broker::runtime as storage;
use crate::broker::runtime::*;
use crate::coding_agent::Detector;
use crate::coding_agent::ObservationKind;
use crate::coding_agent::catalog::CompareOutcome;
use crate::coding_agent::catalog::ComposerOperation;
use crate::coding_agent::catalog::DirectorDelivery;
use crate::coding_agent::catalog::LiteralFraming;
use crate::coding_agent::detector::{
    ComposerContext, ComposerGuard, ComposerInspection, ComposerOccupancy, ComposerPhase,
    ComposerSource, DirectorQueueEvidence, ExpectedComposer,
};
use crate::config::Settings;
use crate::db::{SharedDeadline, with_shared_database_deadline};
use crate::multiplexer::{DirectorCaptureWindow, LiteralWrite, Multiplexer, MuxBackend};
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
use filedescriptor::FileDescriptor;
use rusqlite::Connection;
use rusqlite::params;
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::ops::ControlFlow;
use std::os::fd::AsRawFd;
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
    let size = rustix::termios::tcgetwinsize(terminal).map_err(io_error)?;
    let size = TerminalSize {
        rows: size.ws_row,
        cols: size.ws_col,
    };
    size.validate()?;
    Ok(size)
}
struct NonblockingFile {
    file: FileDescriptor,
    flags: nix::fcntl::OFlag,
    restored: bool,
}
impl NonblockingFile {
    fn new(source: &impl AsRawFd) -> Result<Self> {
        let mut file = FileDescriptor::dup(source).map_err(io_error)?;
        let flags = nix::fcntl::OFlag::from_bits_retain(
            nix::fcntl::fcntl(&file, nix::fcntl::FcntlArg::F_GETFL).map_err(io_error)?,
        );
        file.set_non_blocking(true).map_err(io_error)?;
        Ok(Self {
            file,
            flags,
            restored: false,
        })
    }
    fn restore(&mut self) -> Result<()> {
        if !self.restored {
            nix::fcntl::fcntl(&self.file, nix::fcntl::FcntlArg::F_SETFL(self.flags))
                .map_err(io_error)?;
            self.restored = true;
        }
        Ok(())
    }
}
impl Drop for NonblockingFile {
    fn drop(&mut self) {
        if let Err(cause) = self.restore() {
            eprintln!("{cause}");
        }
    }
}
impl ByteInput for NonblockingFile {
    fn try_read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.file.read(bytes)
    }
}
impl Display for NonblockingFile {
    fn try_write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.file.write(bytes)
    }
    fn try_flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}
struct SignalGuards {
    ids: Vec<signal_hook::SigId>,
}
impl SignalGuards {
    fn new(terminate: Arc<AtomicBool>, resize: Arc<AtomicBool>) -> Result<Self> {
        let mut guard = Self { ids: Vec::new() };
        for signal in [nix::libc::SIGTERM, nix::libc::SIGINT, nix::libc::SIGHUP] {
            guard
                .ids
                .push(signal_hook::flag::register(signal, terminate.clone()).map_err(io_error)?);
        }
        guard
            .ids
            .push(signal_hook::flag::register(nix::libc::SIGWINCH, resize).map_err(io_error)?);
        Ok(guard)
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
    input: &'a mut NonblockingFile,
    pty: &'a mut PtySession,
    output: &'a mut NonblockingFile,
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
            transport.quiesce_for_input(
                self.input,
                self.pty,
                self.output,
                &mut self.controller.observer(self.writer, self.clock),
                deadline,
            )
        })
    }
    /// Records a native exit after `before_exit` has queued every deferred result, so the
    /// results precede `runner_exited`.
    fn observe_exit(
        &mut self,
        native_exit: &mut Option<ChildExit>,
        before_exit: impl FnOnce(&ObservationController) -> Result<()>,
    ) -> Result<Option<ShutdownDeadlines>> {
        let Some(exit) = self.pty.try_wait()? else {
            return Ok(None);
        };
        *native_exit = Some(exit);
        before_exit(self.controller)?;
        self.controller
            .child_exited(exit, &self.transport.snapshot(), self.writer, self.clock)?;
        Ok(Some(self.shutdown_deadlines()))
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
    input: &'a mut NonblockingFile,
    output: &'a mut NonblockingFile,
    raw: &'a mut RawTerminalGuard,
    writer: &'a mut EventWriter,
    deadlines: ShutdownDeadlines,
    controller: &'a mut ObservationController,
    clock: &'a dyn crate::time::Clock,
    coordinator: Option<&'a mut InputCoordinator>,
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
    #[cfg(test)]
    fn await_native_exit_before_parsing(&mut self, deadline: Instant) -> Result<()> {
        if !self
            .transport
            .order_shutdown_parsing_after_native_exit(deadline)
        {
            return Ok(());
        }
        while self.clock.now() < deadline {
            self.transport.prefetch_child_bytes(self.pty)?;
            if self.pty.try_wait()?.is_some() {
                self.send_exit()?;
                if !self.controller.has_pending() {
                    return Ok(());
                }
            }
            nap_until(self.clock, deadline);
        }
        Err(CafleetError::DeadlineExceeded)
    }

    fn send_exit(&mut self) -> Result<()> {
        if let Some(exit) = self.pty.try_wait()? {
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

        #[cfg(test)]
        self.await_native_exit_before_parsing(deadline)?;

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
                transport.tick(self.input, self.pty, self.output, &mut observer)
            };
            let progress = match self.coordinator.as_mut() {
                Some(coordinator) => coordinator.progress_with_manual(self.transport, tick)?,
                None => tick(self.transport)?,
            };
            self.poll_shutdown()?;
            self.send_exit()?;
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
        while self.clock.now() < self.deadlines.storage_deadline() {
            if (self.pty.try_wait()?.is_some() || !self.pty.has_child()) && !self.pty.survivors()? {
                break;
            }
            nap_until(self.clock, self.deadlines.storage_deadline());
        }
        self.send_exit()?;
        ensure(
            self.transport.pending_input_bytes() == 0,
            "human input tail remains undelivered after native termination",
        )?;
        ensure(
            !self.pty.survivors()?,
            "owned descendants remain unconfirmed",
        )
    }
    fn flush_display_until(&mut self, deadline: Instant) -> Result<u64> {
        while self.transport.pending_display_bytes() > 0 && self.clock.now() < deadline {
            self.transport.flush_display(self.output)?;
            nap_until(self.clock, deadline);
        }
        Ok(self.transport.discard_display_tail() as u64)
    }
    fn final_native_exit(&mut self) -> Result<Option<ChildExit>> {
        self.pty.try_wait()
    }
    fn native_was_spawned(&self) -> bool {
        self.pty.has_child()
    }
    fn finish_events_until(&mut self, deadline: Instant) -> Result<(u64, u64)> {
        self.send_exit()?;
        if self
            .deadlines
            .remaining_storage_at(self.clock.now())
            .is_zero()
        {
            return Err(crate::error::CafleetError::DeadlineExceeded);
        }
        while self.controller.has_pending() && self.clock.now() < deadline {
            self.poll_shutdown()?;
            nap_until(self.clock, deadline);
        }
        let (pending, gap) = self.writer.finish(deadline);
        Ok((
            pending
                .checked_add(self.controller.pending_transition_count())
                .ok_or_else(|| error("pending event count overflow"))?,
            gap.checked_add(self.controller.unsaved_gap_count())
                .ok_or_else(|| error("unsaved observation count overflow"))?,
        ))
    }
    fn restore_terminal(&mut self) -> Result<()> {
        let mut errors = Vec::new();
        note(&mut errors, self.output.restore());
        note(&mut errors, self.input.restore());
        note(&mut errors, self.raw.restore());
        if errors.is_empty() {
            Ok(())
        } else {
            Err(error(errors.join("; ")))
        }
    }
}

pub(crate) struct RunnerDependencies {
    #[cfg(test)]
    pub(crate) catalog: &'static crate::coding_agent::ProfileCatalog,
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
            catalog: crate::coding_agent::ProfileCatalog::bundled(),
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
    #[cfg(not(test))]
    let catalog = crate::coding_agent::ProfileCatalog::bundled();
    #[cfg(test)]
    let catalog = services.catalog;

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
    let terminal = FileDescriptor::dup(&std::io::stdin())
        .map_err(io_error)?
        .as_file()
        .map_err(io_error)?;
    let initial_size = terminal_size(&terminal)?;
    let mut pty = PtySession::prepare(initial_size, clock.clone())?;
    let mut raw = RawTerminalGuard::enter(&terminal)?;
    let mut input = NonblockingFile::new(&std::io::stdin())?;
    let mut output = NonblockingFile::new(&std::io::stdout())?;
    let mut transport = Transport::new(
        initial_size,
        TransportLimits {
            input_bytes: 65536,
            display_bytes: 262144,
            bytes_per_tick: 16384,
        },
        clock.clone(),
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
    let mut controller = ObservationController::new(&run, catalog)?;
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
            input: &mut input,
            pty: &mut pty,
            output: &mut output,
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
        terminal: &terminal,
        terminate: &terminate,
        resize: &resize,
        catalog,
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
        director_sweep: None,
    };
    let loop_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runner.serve()));
    let RunnerLoop {
        run,
        started,
        mut coordinator,
        mut clients,
        shutdown_client,
        native_exit,
        director_sweep,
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
            let mut message = cause.message().into_owned();
            if started {
                let degraded = with_database_deadline(
                    &mut conn,
                    deadlines.storage_deadline(),
                    |conn| {
                        lock.validate(conn, &owner)?;
                        conn.execute("UPDATE member_runs SET status='degraded',last_health_at=?1 WHERE run_id=?2 AND owner_epoch=?3 AND status='running' AND child_pid IS NOT NULL",params![clock.wall_stamp(),run.run_id,owner.owner_epoch])?;
                        Ok(())
                    },
                );
                if let Err(cause) = degraded {
                    message.push_str(&format!("; degraded status: {}", cause.message()));
                }
            }
            failure = Some(message);
            deadlines
        }
    };
    if let Some(director_sweep) = director_sweep {
        director_sweep.stop_and_join(deadlines.child_deadline());
    }
    if let Some(coordinator) = coordinator.as_mut() {
        let fenced = coordinator.fence(deadlines.storage_deadline());
        coordinator.finish_pending_attempt();
        let unpublished = with_database_deadline(&mut conn, deadlines.storage_deadline(), |conn| {
            storage::unpublished_delivery_results(conn, run.run_id)
        });
        if let Ok(unpublished) = &unpublished {
            for &(input_id, stage, cause) in unpublished {
                controller.publish_delivery_result(storage::input_delivery_result_cause(
                    input_id, stage, cause,
                ));
            }
        }
        for (step, result) in [
            ("input fence", fenced.map(|_| ())),
            ("result publication", unpublished.map(|_| ())),
        ] {
            if let Err(cause) = result {
                let message = format!("{step}: {}", cause.message());
                if let Some(prior) = &mut failure {
                    prior.push_str(&format!("; {message}"));
                } else {
                    failure = Some(message);
                }
            }
        }
    }
    let deadlines = pty.begin_shutdown(deadlines);
    let mut live = LiveShutdown {
        pty: &mut pty,
        transport: &mut transport,
        input: &mut input,
        output: &mut output,
        raw: &mut raw,
        writer: &mut writer,
        deadlines,
        controller: &mut controller,
        clock: clock.as_ref(),
        coordinator: coordinator.as_mut(),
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
    let diagnostics = shutdown_diagnostics(&services.diagnostics, &outcome, &diagnostics_at);
    let persisted = with_database_deadline(&mut conn, deadlines.storage_deadline(), |conn| {
        lock.validate(conn, &owner)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("UPDATE member_runs SET cleanup_state=?1,cleanup_diagnostics_json=?2,last_health_at=?3,status=CASE WHEN child_pid IS NULL THEN 'failed' ELSE status END,ended_at=CASE WHEN child_pid IS NULL THEN ?3 ELSE ended_at END WHERE run_id=?4 AND owner_epoch=?5",params![outcome.cleanup_state.as_str(),serde_json::to_string(&outcome.diagnostics).map_err(io_error)?,clock.wall_stamp(),run.run_id,owner.owner_epoch])?;
        storage::write_runner_diagnostics(
            &tx,
            run.run_id,
            &diagnostics.0,
            diagnostics.1,
            &diagnostics_at,
        )?;
        tx.commit()?;
        Ok(())
    });
    if let Err(cause) = persisted {
        outcome.fail(format!("cleanup evidence pending: {cause}"));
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
    for diagnostic in &outcome.diagnostics {
        eprintln!("member runtime: {diagnostic}");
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
    terminal: &'a std::fs::File,
    terminate: &'a AtomicBool,
    resize: &'a AtomicBool,
    catalog: &'static crate::coding_agent::ProfileCatalog,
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
    director_sweep: Option<DirectorSweepThread>,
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
                catalog: self.catalog.clone(),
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
        self.director_sweep = Some(DirectorSweepThread::start(
            format!(
                "sqlite:///{}",
                self.conn
                    .path()
                    .ok_or_else(|| error("runner database has no file path"))?
            ),
            self.run.clone(),
            self.catalog.clone(),
            self.clock.clone(),
            self.native.writer.diagnostics().clone(),
        ));
        serde_json::to_value(Started {
            identity: ControlIdentity::from_run(&self.run),
            runner: self.process.clone(),
            child,
        })
        .map_err(io_error)
    }

    fn health(&mut self) -> Result<Value> {
        #[cfg(test)]
        let before = crate::runtime::transport::test_support::SNAPSHOT_COUNT.get();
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
        };
        #[cfg(test)]
        {
            let record = Path::new(&self.run.runtime_path).join(test_support::HEALTH_SNAPSHOTS);
            if record.is_file() {
                let count = crate::runtime::transport::test_support::SNAPSHOT_COUNT.get() - before;
                std::fs::write(record, count.to_string()).map_err(io_error)?;
            }
        }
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
            native
                .transport
                .resize(native.pty, terminal_size(self.terminal)?)?;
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
        let coordinator = started(&mut self.coordinator);
        let progress = coordinator.progress_with_manual(native.transport, |transport| {
            transport.tick(
                native.input,
                native.pty,
                native.output,
                &mut native.controller.observer(native.writer, native.clock),
            )
        })?;
        native
            .controller
            .poll(&native.transport.snapshot(), native.writer, native.clock)?;
        if progress.outer_eof {
            return Ok(ControlFlow::Break(self.shutdown_deadlines()));
        }
        if let Some(deadlines) = self.observe_exit()? {
            return Ok(ControlFlow::Break(deadlines));
        }
        let mut io = LoopIo {
            native: &mut self.native,
            terminate: self.terminate,
            resize: self.resize,
            native_exit: &mut self.native_exit,
            run_id: self.run.run_id,
        };
        let coordinator = started(&mut self.coordinator);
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

    fn observe_exit(&mut self) -> Result<Option<ShutdownDeadlines>> {
        let coordinator = started(&mut self.coordinator);
        let (conn, run_id) = (&mut *self.conn, self.run.run_id);
        let clock = self.native.clock;
        self.native
            .observe_exit(&mut self.native_exit, |controller| {
                publish_stopped_results(coordinator, conn, run_id, controller, clock)
            })
    }
}

/// Every runner diagnostic still buffered once the event writer finished, followed by one
/// `shutdown` entry per outcome diagnostic, with the buffer's dropped count.
fn shutdown_diagnostics(
    diagnostics: &crate::runtime::diagnostics::RunnerDiagnostics,
    outcome: &ShutdownOutcome,
    at: &str,
) -> (Vec<RunnerDiagnosticEntry>, u64) {
    let (mut entries, dropped) = diagnostics.drain();
    entries.extend(
        outcome
            .diagnostics
            .iter()
            .map(|diagnostic| RunnerDiagnosticEntry {
                source: RunnerDiagnosticSource::Shutdown,
                message: diagnostic_text(diagnostic),
                first_at: at.to_owned(),
                last_at: at.to_owned(),
                count: 1,
            }),
    );
    (entries, dropped)
}

fn record_sweep_failure(coordinator: &InputCoordinator, cause: &CafleetError) {
    coordinator.record_diagnostic(
        RunnerDiagnosticSource::PreviewSweep,
        &format!("preview sweep: {}", cause.message()),
    );
}

/// The sweep's read snapshot: the run's member is an active ordinary member whose recorded run
/// is this run with a concrete placement, and its oldest unnotified pending message.
fn sweep_snapshot(conn: &mut Connection, run: &RunRecord) -> Result<Option<broker::MessageRecord>> {
    let tx = conn.transaction()?;
    let Some(fleet_id) = broker::active_member_fleet(&tx, run.member_id)? else {
        return Ok(None);
    };
    let current = broker::get_member(&tx, run.member_id, fleet_id)?.filter(|member| {
        member.kind == broker::MemberKind::Member
            && member.placement.mux_pane_id.is_some()
            && member
                .runtime
                .as_ref()
                .is_some_and(|runtime| runtime.run.run_id == run.run_id)
    });
    let message = match current {
        Some(_) => broker::oldest_pending_preview(&tx, run.member_id)?,
        None => None,
    };
    tx.commit()?;
    Ok(message)
}

/// The Director sweep on its own runner thread, connection and multiplexer adapter.
struct DirectorSweepThread {
    stop: Arc<AtomicBool>,
    shutdown: Arc<std::sync::Mutex<Option<Instant>>>,
    storage_shutdown: SharedDeadline,
    clock: Arc<dyn crate::time::Clock>,
    handle: std::thread::JoinHandle<()>,
}

impl DirectorSweepThread {
    fn start(
        database_url: String,
        run: RunRecord,
        catalog: crate::coding_agent::ProfileCatalog,
        clock: Arc<dyn crate::time::Clock>,
        diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
    ) -> Self {
        Self::start_with_runner(database_url, run, catalog, clock, diagnostics, || {
            std::rc::Rc::new(crate::runtime::system::SystemRunner)
        })
    }

    /// Starts the sweep with the command runner `runner` builds on the sweep thread.
    fn start_with_runner(
        database_url: String,
        run: RunRecord,
        catalog: crate::coding_agent::ProfileCatalog,
        clock: Arc<dyn crate::time::Clock>,
        diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
        runner: impl FnOnce() -> std::rc::Rc<dyn crate::multiplexer::CommandRunner> + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(std::sync::Mutex::new(None));
        let storage_shutdown = SharedDeadline::default();
        let storage_shutting_down = storage_shutdown.clone();
        let thread_clock = clock.clone();
        let (stopping, shutting_down) = (stop.clone(), shutdown.clone());
        let handle = std::thread::spawn(move || {
            let clock = thread_clock;
            let runner = std::rc::Rc::new(ShutdownBoundRunner {
                inner: runner(),
                shutdown: shutting_down.clone(),
                clock: clock.clone(),
            });
            let mut sweep = DirectorSweep::new(run, catalog, runner, clock.clone(), diagnostics);
            sweep.storage_shutdown = storage_shutting_down;
            let mut conn = None;
            while !stopping.load(Ordering::Acquire) {
                let deadline = *shutting_down
                    .lock()
                    .expect("the shutdown deadline lock is never poisoned");
                if conn.is_none() {
                    conn = sweep.connect(&database_url);
                }
                if let Some(conn) = conn.as_mut()
                    && let Err(cause) = sweep.tick(conn, &stopping, deadline)
                {
                    sweep.storage_unavailable(&cause);
                }
                if !stopping.load(Ordering::Acquire) {
                    clock.sleep(DIRECTOR_SWEEP_IDLE);
                }
            }
            if let Some(conn) = conn.as_mut() {
                let storage_deadline = sweep
                    .storage_shutdown_deadline()
                    .expect("stop publishes the storage shutdown deadline");
                sweep.finish_park_on_stop(conn, storage_deadline);
            }
        });
        Self {
            stop,
            shutdown,
            storage_shutdown,
            clock,
            handle,
        }
    }

    /// Clips every later attempt to `shutdown`, then stops the sweep before its next stage; a
    /// stopped attempt starts no new writing stage.
    fn stop_and_join(self, shutdown: Instant) {
        let storage_now = Instant::now();
        let remaining = shutdown.saturating_duration_since(self.clock.now());
        *self
            .storage_shutdown
            .lock()
            .expect("the storage shutdown deadline lock is never poisoned") =
            Some(storage_now + remaining);
        *self
            .shutdown
            .lock()
            .expect("the shutdown deadline lock is never poisoned") = Some(shutdown);
        self.stop.store(true, Ordering::Release);
        if self.handle.join().is_err() {
            eprintln!("member runtime: director delivery: the sweep thread panicked");
        }
    }
}

/// Clips every subprocess of the sweep to the shutdown deadline once the runner hands it over,
/// including a process of an attempt already in flight.
struct ShutdownBoundRunner {
    inner: std::rc::Rc<dyn crate::multiplexer::CommandRunner>,
    shutdown: Arc<std::sync::Mutex<Option<Instant>>>,
    clock: Arc<dyn crate::time::Clock>,
}

impl crate::multiplexer::CommandRunner for ShutdownBoundRunner {
    fn binary_exists(&self, name: &str) -> bool {
        self.inner.binary_exists(name)
    }

    fn run(&self, argv: &[String]) -> std::result::Result<String, crate::multiplexer::RunError> {
        match self.remaining() {
            None => self.inner.run(argv),
            Some(remaining) => self.run_for(argv, remaining),
        }
    }

    fn run_for(
        &self,
        argv: &[String],
        timeout: Duration,
    ) -> std::result::Result<String, crate::multiplexer::RunError> {
        let timeout = self
            .remaining()
            .map_or(timeout, |remaining| timeout.min(remaining));
        if timeout.is_zero() {
            return Err(crate::multiplexer::RunError::deadline_expired());
        }
        self.inner.run_for(argv, timeout)
    }
}

impl ShutdownBoundRunner {
    fn remaining(&self) -> Option<Duration> {
        self.shutdown
            .lock()
            .expect("the shutdown deadline lock is never poisoned")
            .map(|shutdown| shutdown.saturating_duration_since(self.clock.now()))
    }
}

const DIRECTOR_SWEEP_IDLE: Duration = Duration::from_millis(100);

/// The root Director's oldest pending message and the placement the Director sweep types into.
pub(crate) struct DirectorTarget {
    pub(crate) message: broker::MessageRecord,
    pub(crate) placement: broker::Placement,
}

/// One read transaction: the run's member is current, the fleet's root Director is active with a
/// concrete pane whose backend declares Director delivery on its multiplexer, and its oldest
/// unnotified pending message.
pub(crate) fn director_sweep_snapshot(
    conn: &mut Connection,
    run: &RunRecord,
    catalog: &crate::coding_agent::ProfileCatalog,
) -> Result<Option<DirectorTarget>> {
    let tx = conn.transaction()?;
    let target = director_target(&tx, run, catalog)?;
    tx.commit()?;
    Ok(target)
}

fn director_target(
    conn: &Connection,
    run: &RunRecord,
    catalog: &crate::coding_agent::ProfileCatalog,
) -> Result<Option<DirectorTarget>> {
    let Some(fleet_id) = broker::active_member_fleet(conn, run.member_id)? else {
        return Ok(None);
    };
    let current = broker::get_member(conn, run.member_id, fleet_id)?.is_some_and(|member| {
        member.kind == broker::MemberKind::Member
            && member
                .runtime
                .as_ref()
                .is_some_and(|runtime| runtime.run.run_id == run.run_id)
    });
    if !current || broker::active_member_fleet(conn, run.director_member_id)? != Some(fleet_id) {
        return Ok(None);
    }
    let Some(director) = broker::get_member(conn, run.director_member_id, fleet_id)?
        .filter(|director| director.kind == broker::MemberKind::Director)
    else {
        return Ok(None);
    };
    let placement = director.placement;
    if placement.mux_pane_id.is_none() {
        return Ok(None);
    }
    let backend = crate::coding_agent::coding_agent(&placement.coding_agent)
        .ok_or_else(|| error("the Director placement names an unknown backend"))?;
    let multiplexer = crate::multiplexer::MuxBackend::parse(&placement.backend)
        .map_err(|cause| error(cause.to_string()))?;
    if !catalog
        .director_delivery(backend)
        .is_some_and(|delivery| delivery.covers(multiplexer))
    {
        return Ok(None);
    }
    Ok(
        broker::oldest_pending_preview(conn, run.director_member_id)?
            .map(|message| DirectorTarget { message, placement }),
    )
}

pub(crate) const DIRECTOR_SWEEP_INTERVAL: Duration = Duration::from_secs(1);
const DIRECTOR_ATTEMPT: Duration = Duration::from_secs(5);
const DIRECTOR_PRE_SUBMIT_WINDOW: Duration = Duration::from_secs(2);
const DIRECTOR_RENDER_SETTLE: Duration = Duration::from_secs(1);
const DIRECTOR_VERIFICATION: Duration = Duration::from_secs(2);
const DIRECTOR_VERIFICATION_POLL: Duration = Duration::from_millis(100);
const DIRECTOR_WRITE_MARGIN: Duration = Duration::from_millis(250);
const DIRECTOR_HELD_REPORT: Duration = Duration::from_secs(180);

const DIRECTOR_BARE_CONFIRMATION: Duration = Duration::from_millis(50);

#[derive(Clone)]
struct DirectorPreview {
    literal: String,
    submit: Vec<u8>,
    framing: LiteralFraming,
    require_visible_literal: bool,
}

enum DirectorPhase<'a> {
    Admission,
    PreSubmit(&'a DirectorPreview),
    Parked(&'a DirectorPreview),
    Verify(&'a DirectorPreview),
}

struct DirectorSample {
    rows: u16,
    cols: u16,
    painted_cols: u16,
    inspection: ComposerInspection,
}

impl DirectorSample {
    fn comparison(&self) -> CompareOutcome {
        if self.inspection.guard == ComposerGuard::Clear {
            self.inspection.comparison
        } else {
            CompareOutcome::Unreadable
        }
    }

    fn admitted(&self) -> bool {
        self.inspection.guard == ComposerGuard::Clear
            && self.inspection.observation.kind == ObservationKind::ComposerEmpty
    }
}

struct DirectorPane<'a> {
    mux: Box<dyn Multiplexer>,
    pane: &'a str,
    backend: MuxBackend,
    agent: crate::coding_agent::CodingAgent,
    message_id: i64,
    detector: Detector,
    delivery: DirectorDelivery,
    clock: Arc<dyn crate::time::Clock>,
}

impl DirectorPane<'_> {
    fn sample(
        &self,
        phase: DirectorPhase<'_>,
        until: Instant,
        stopped: &dyn Fn() -> bool,
    ) -> std::result::Result<DirectorSample, String> {
        let (phase, preview) = match phase {
            DirectorPhase::Admission => (ComposerPhase::Admission, None),
            DirectorPhase::PreSubmit(preview) => (ComposerPhase::PreSubmit, Some(preview)),
            DirectorPhase::Parked(preview) => (ComposerPhase::Parked, Some(preview)),
            DirectorPhase::Verify(preview) => (ComposerPhase::Verify, Some(preview)),
        };
        let mut requested =
            if self.backend == MuxBackend::Tmux && !matches!(phase, ComposerPhase::Parked) {
                self.detector.director_capture_window(&self.delivery)
            } else {
                None
            };
        let chunks = preview.map(|preview| [preview.literal.as_str()]);
        let expected = preview
            .zip(chunks.as_ref())
            .map(|(preview, chunks)| ExpectedComposer {
                chunks,
                require_visible_literal: preview.require_visible_literal,
            });
        loop {
            if stopped() || self.clock.now() >= until {
                return Err("Director capture stopped or expired".into());
            }
            let capture_deadline = crate::time::Deadline::until(
                Instant::now() + until.saturating_duration_since(self.clock.now()),
            );
            let frame = self
                .mux
                .bounded(capture_deadline)
                .capture_director_screen(self.pane, requested)
                .map_err(|cause| cause.to_string())?;
            let cols = fit_columns(self.backend, &frame.screen);
            let screen = TerminalState::replay_director(&frame)
                .map_err(|cause| cause.message().into_owned())?;
            let full = screen.covered_rows == (0..screen.rows);
            if requested.is_none() && !full {
                return Err("whole Director capture omitted viewport rows".into());
            }
            let inspection = self
                .detector
                .inspect_composer(
                    &screen,
                    ComposerContext {
                        source: ComposerSource::Director(&self.delivery),
                        phase,
                        operation: ComposerOperation::Prompt,
                        fit_cols: cols,
                        expected,
                    },
                )
                .map_err(|cause| cause.message().into_owned())?;
            let conclusive = inspection.editor.is_some()
                && match phase {
                    ComposerPhase::Admission => {
                        inspection.occupancy != ComposerOccupancy::Unknown
                            && inspection.live_composer().is_some()
                    }
                    ComposerPhase::PreSubmit | ComposerPhase::Parked => matches!(
                        inspection.comparison,
                        CompareOutcome::Complete
                            | CompareOutcome::TrailingNewline
                            | CompareOutcome::Contradicts
                    ),
                    ComposerPhase::Verify => inspection.occupancy != ComposerOccupancy::Unknown,
                };
            if full
                || requested
                    .is_some_and(|window| Self::covers_window(&screen, window) && conclusive)
            {
                return Ok(DirectorSample {
                    rows: screen.rows,
                    cols,
                    painted_cols: screen.painted_cols,
                    inspection,
                });
            }
            requested = None;
        }
    }

    fn covers_window(screen: &ScreenSnapshot, window: DirectorCaptureWindow) -> bool {
        // The Codex rule spans count physical rows only when replay never joins them.
        screen.alternate_screen == Some(true)
            && screen.cursor.is_some_and(|(row, _)| {
                screen.covered_rows.start <= row.saturating_sub(window.rows_above_cursor)
            })
            && screen.covered_rows.start <= screen.rows.saturating_sub(window.min_rows)
            && screen.covered_rows.end == screen.rows
            && !screen
                .covered_rows
                .clone()
                .any(|row| screen.screen.row_wrapped(row))
    }
}

#[derive(Clone, Copy)]
struct DirectorEvidence {
    layout: &'static str,
    cursor: &'static str,
    after: &'static str,
}

impl DirectorEvidence {
    const UNKNOWN: Self = Self {
        layout: "unknown",
        cursor: "unknown",
        after: "unknown",
    };

    fn from_inspection(inspection: &ComposerInspection) -> Self {
        Self {
            layout: inspection.layout_name(),
            cursor: inspection.cursor_name(),
            after: inspection.after_name(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DirectorClearState {
    rows: u16,
    cols: u16,
    painted_cols: u16,
    layout: crate::coding_agent::detector::ComposerLayout,
    editable: crate::coding_agent::detector::ScreenRegion,
}

struct DirectorVerification {
    bare_since: Option<(Instant, DirectorClearState)>,
    evidence: DirectorEvidence,
    retained_newline: bool,
}

impl DirectorVerification {
    fn confirms(
        &mut self,
        sample: &DirectorSample,
        before: &ComposerInspection,
        now: Instant,
    ) -> bool {
        let inspection = &sample.inspection;
        let evidence = DirectorEvidence::from_inspection(inspection);
        let newline = inspection.comparison == CompareOutcome::TrailingNewline;
        if newline || !self.retained_newline {
            self.evidence = evidence;
        }
        self.retained_newline |= newline;
        let retained = inspection.occupancy == ComposerOccupancy::Draft
            || matches!(
                inspection.comparison,
                CompareOutcome::Complete
                    | CompareOutcome::TrailingNewline
                    | CompareOutcome::Partial
            );
        if !retained && inspection.guard == ComposerGuard::Clear {
            let cleared = sample.admitted() || inspection.structural_bare_clear();
            if inspection.occupancy == ComposerOccupancy::Suggestion
                || (cleared
                    && ((before.queue == DirectorQueueEvidence::Absent
                        && inspection.queue == DirectorQueueEvidence::Present)
                        || inspection.transcript_confirms(before)))
            {
                return true;
            }
        }
        let Some(editor) = inspection.editor.as_ref().filter(|_| {
            !retained && sample.admitted() && inspection.occupancy == ComposerOccupancy::Empty
        }) else {
            self.bare_since = None;
            return false;
        };
        let clear = DirectorClearState {
            rows: sample.rows,
            cols: sample.cols,
            painted_cols: sample.painted_cols,
            layout: editor.layout,
            editable: editor.editable,
        };
        if let Some((first, previous)) = self.bare_since
            && clear == previous
        {
            return now.saturating_duration_since(first) >= DIRECTOR_BARE_CONFIRMATION;
        }
        self.bare_since = Some((now, clear));
        false
    }
}

enum DirectorDiagnosticPhase {
    Admission,
    PreSubmit { before: &'static str },
    Verify,
}

impl DirectorDiagnosticPhase {
    fn fields(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Admission => ("admission", "zero_bytes", "unknown"),
            Self::PreSubmit { before } => ("pre_submit", "partial", before),
            Self::Verify => ("verify", "submitted", "literal_complete"),
        }
    }
}

struct DirectorDiagnostic {
    phase: DirectorDiagnosticPhase,
    evidence: DirectorEvidence,
    cause: &'static str,
}

impl DirectorDiagnostic {
    fn render(
        self,
        message_id: i64,
        agent: &str,
        backend: &str,
        preview: Option<&DirectorPreview>,
    ) -> String {
        let (phase, stage, before) = self.phase.fields();
        let DirectorEvidence {
            layout,
            cursor,
            after,
        } = self.evidence;
        let mut record = format!(
            "composer message={message_id} role=director backend={agent} mux={backend} phase={phase} stage={stage} layout={layout} cursor={cursor} before={before} after={after}"
        );
        use std::fmt::Write as _;
        if let Some(preview) = preview {
            let framing = match preview.framing {
                LiteralFraming::Plain => "plain",
                LiteralFraming::BracketedPaste => "bracketed_paste",
            };
            write!(
                record,
                " framing={framing} bytes={} scalars={}",
                preview.literal.len(),
                preview.literal.chars().count(),
            )
            .expect("writing to a string succeeds");
        } else {
            record.push_str(" framing=unknown");
        }
        write!(
            record,
            " settle_ms={} cause={}",
            DIRECTOR_RENDER_SETTLE.as_millis(),
            self.cause,
        )
        .expect("writing to a string succeeds");
        record
    }
}

/// Why a Director preview waits with zero bytes written.
#[derive(Clone, Copy)]
enum DirectorHold {
    ComposerBusy(DirectorEvidence),
    /// No rung fits the verified empty composer, or no rule matches a pane below the minimum.
    ComposerTooSmall,
    /// The verified empty screen selects no single `composer.text` rule.
    ComposerGeometryUnavailable,
    InteractionOpen,
    PaneUnavailable,
    StorageUnavailable,
}

impl DirectorHold {
    fn reason(self) -> &'static str {
        match self {
            Self::ComposerBusy(_) => "composer_busy",
            Self::ComposerTooSmall => "composer_too_small",
            Self::ComposerGeometryUnavailable => "composer_geometry_unavailable",
            Self::InteractionOpen => "interaction_open",
            Self::PaneUnavailable => "pane_unavailable",
            Self::StorageUnavailable => "storage_unavailable",
        }
    }
}

/// How one locked Director attempt ended.
enum DirectorOutcome {
    Delivered {
        stamp: storage::PreviewStamp,
    },
    Held(DirectorHold),
    /// A capture or multiplexer failure before any byte, with its cause.
    Unavailable(String),
    /// Bytes may be in the Director composer and the message stays unnotified.
    Uncertain(&'static str),
    /// The typed literal waits for a fresh attempt to authorize submission.
    Parked {
        cause: &'static str,
        preview: DirectorPreview,
        awaiting_render: bool,
        ready_at: Option<Instant>,
        stamp: storage::PreviewStamp,
    },
    /// The stop signal or the attempt budget ended the attempt before its first byte.
    NotStarted,
}

/// A Director preview typed into the pane and parked for late submission until `until`.
#[derive(Clone)]
struct DirectorPark {
    reservation: storage::PreviewReservation,
    placement: broker::Placement,
    preview: DirectorPreview,
    cause: &'static str,
    until: Instant,
    awaiting_render: bool,
    ready_at: Option<Instant>,
    /// The stamp the typing attempt chose from its rung; a late submission confirms with it.
    stamp: storage::PreviewStamp,
}

#[derive(Clone, Copy)]
enum DirectorParkEnd {
    Uncertain(&'static str),
    Confirmed(storage::PreviewStamp),
    Consumed,
}

enum DirectorParkWrite {
    Waiting,
    Expired,
    Superseded,
    Consumed,
    Submitted,
    WriteFailed,
}

enum DirectorParkSettlement {
    Pending,
    Consumed,
    Unchanged,
    Failed,
}

#[cfg(test)]
type AfterParkWrite = std::cell::RefCell<Option<Box<dyn FnOnce(Instant)>>>;

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_PARK_WRITE: AfterParkWrite = const { std::cell::RefCell::new(None) };
}

/// A held head's continuous hold, reported once when it reaches [`DIRECTOR_HELD_REPORT`].
struct HeldHead {
    message_id: i64,
    since: Instant,
    reported: bool,
}

/// Types the root Director's pending previews into its pane from one member runner; it owns no
/// member PTY, receipt or runtime event.
pub(crate) struct DirectorSweep {
    run: RunRecord,
    catalog: crate::coding_agent::ProfileCatalog,
    runner: std::rc::Rc<dyn crate::multiplexer::CommandRunner>,
    clock: Arc<dyn crate::time::Clock>,
    diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
    next_pass: Option<Instant>,
    backoff: Duration,
    backoff_until: Option<Instant>,
    held: Option<HeldHead>,
    parked: Option<DirectorPark>,
    park_cleanup: VecDeque<storage::PreviewReservation>,
    storage_shutdown: SharedDeadline,
}

impl DirectorSweep {
    pub(crate) fn new(
        run: RunRecord,
        catalog: crate::coding_agent::ProfileCatalog,
        runner: std::rc::Rc<dyn crate::multiplexer::CommandRunner>,
        clock: Arc<dyn crate::time::Clock>,
        diagnostics: crate::runtime::diagnostics::RunnerDiagnostics,
    ) -> Self {
        Self {
            run,
            catalog,
            runner,
            clock,
            diagnostics,
            next_pass: None,
            backoff: SWEEP_BACKOFF_FLOOR,
            backoff_until: None,
            held: None,
            parked: None,
            park_cleanup: VecDeque::new(),
            storage_shutdown: SharedDeadline::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn backoff_until(&self) -> Option<Instant> {
        self.backoff_until
    }

    /// The sweep's connection, retried under the storage backoff with a diagnostic per failure.
    fn connect(&mut self, database_url: &str) -> Option<Connection> {
        let now = self.clock.now();
        if self.backoff_until.is_some_and(|at| now < at) {
            return None;
        }
        match crate::db::connect(database_url) {
            Ok(conn) => Some(conn),
            Err(cause) => {
                self.storage_unavailable(&cause);
                None
            }
        }
    }

    /// Records a storage failure that no selected message owns and backs off.
    fn storage_unavailable(&mut self, cause: &CafleetError) {
        self.record(&format!(
            "director delivery: storage unavailable: {}",
            cause.message()
        ));
        self.back_off(self.clock.now());
    }

    /// Holds `message_id` for storage and backs off.
    fn storage_hold(&mut self, message_id: i64) {
        self.note_hold(message_id, DirectorHold::StorageUnavailable, None);
        self.back_off(self.clock.now());
    }

    fn storage_shutdown_deadline(&self) -> Option<Instant> {
        *self
            .storage_shutdown
            .lock()
            .expect("the storage shutdown deadline lock is never poisoned")
    }

    fn with_storage_deadline<T>(
        &self,
        conn: &mut Connection,
        until: Instant,
        operation: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        with_shared_database_deadline(conn, until, &self.storage_shutdown, operation)
    }

    /// One sweep pass at most once per interval and after the backoff; every storage step and
    /// the attempt are clipped to `shutdown`.
    pub(crate) fn tick(
        &mut self,
        conn: &mut Connection,
        stop: &AtomicBool,
        shutdown: Option<Instant>,
    ) -> Result<()> {
        let now = self.clock.now();
        let clock = self.clock.clone();
        let clipped = |at: Instant| shutdown.map_or(at, |shutdown| shutdown.min(at));
        let storage_until =
            |at: Instant| Instant::now() + at.saturating_duration_since(clock.now());
        if stop.load(Ordering::Acquire) {
            if self.storage_shutdown_deadline().is_none() {
                self.finish_park_on_stop(conn, storage_until(clipped(now + DIRECTOR_ATTEMPT)));
            }
            return Ok(());
        }
        if self.next_pass.is_some_and(|at| now < at)
            || self.backoff_until.is_some_and(|at| now < at)
        {
            return Ok(());
        }
        self.next_pass = Some(now + DIRECTOR_SWEEP_INTERVAL);
        if self.retry_consumed_park(conn, storage_until(clipped(now + DIRECTOR_ATTEMPT))) {
            return Ok(());
        }
        if self.parked.is_some() {
            return self.tick_park(conn, stop, clipped(now + DIRECTOR_ATTEMPT));
        }
        let snapshot = self.with_storage_deadline(
            conn,
            storage_until(clipped(now + DIRECTOR_ATTEMPT)),
            |conn| director_sweep_snapshot(conn, &self.run, &self.catalog),
        );
        let target = match snapshot {
            Ok(Some(target)) => target,
            Ok(None) => {
                self.held = None;
                return Ok(());
            }
            Err(cause) => {
                match self.held.as_ref().map(|held| held.message_id) {
                    Some(message_id) => self.storage_hold(message_id),
                    None => self.storage_unavailable(&cause),
                }
                return Ok(());
            }
        };
        let message_id = target.message.message_id;
        let database_url = director_database_url(conn)?;
        let lock = match crate::pane_lock::PaneLock::try_acquire(&database_url, &target.placement) {
            Ok(Some(lock)) => lock,
            Ok(None) => return Ok(()),
            Err(_) => {
                self.storage_hold(message_id);
                return Ok(());
            }
        };
        let deadline = clipped(self.clock.now() + DIRECTOR_ATTEMPT);
        let rechecked = self.with_storage_deadline(conn, storage_until(deadline), |conn| {
            director_target(conn, &self.run, &self.catalog)
        });
        match rechecked {
            Ok(current)
                if current.as_ref().is_some_and(|current| {
                    current.message.message_id == message_id
                        && current.placement == target.placement
                }) => {}
            Ok(_) => return Ok(()),
            Err(_) => {
                self.storage_hold(message_id);
                return Ok(());
            }
        }
        let state = self.with_storage_deadline(conn, storage_until(deadline), |conn| {
            Ok((
                storage::preview_parked_until(conn, message_id)?,
                storage::preview_typings(conn, message_id)?,
            ))
        });
        let (parked, typings) = match state {
            Ok(state) => state,
            Err(_) => {
                self.storage_hold(message_id);
                return Ok(());
            }
        };
        if parked
            .as_ref()
            .is_some_and(|until| *until > crate::time::format_utc(self.clock.wall_now()))
        {
            return Ok(());
        }
        if let Some(parked_until) = parked {
            let reservation = storage::PreviewReservation {
                message_id,
                typings,
                parked_until,
            };
            let settlement = self.settle_park(
                conn,
                storage_until(deadline),
                reservation,
                DirectorParkEnd::Uncertain("runner_stopped"),
            );
            if !matches!(settlement, DirectorParkSettlement::Pending) || typings == 2 {
                return Ok(());
            }
        } else if typings == 2 {
            self.abandon(
                conn,
                storage_until(deadline),
                message_id,
                "typings_exhausted",
            );
            return Ok(());
        }
        let mut counted = None;
        let mut count = || {
            let wall_now = crate::time::format_utc(self.clock.wall_now());
            self.with_storage_deadline(conn, storage_until(deadline), |conn| {
                let tx =
                    conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                storage::validate_owner(&tx, &self.run.owner())?;
                let current = director_target(&tx, &self.run, &self.catalog)?;
                if !current.is_some_and(|head| {
                    head.message.message_id == message_id && head.placement == target.placement
                }) || storage::preview_typings(&tx, message_id)? != typings
                {
                    return Ok(false);
                }
                let reserved = storage::count_preview_typing(&tx, message_id, &wall_now)?;
                tx.commit()?;
                // The deadline wrapper can report expiration after the update commits.
                counted = reserved;
                Ok(counted.is_some())
            })
        };
        let outcome = self.attempt(&target, deadline, stop, typings, &mut count);
        if let Some(reserved) = counted
            && matches!(
                &outcome,
                DirectorOutcome::Held(_)
                    | DirectorOutcome::Unavailable(_)
                    | DirectorOutcome::NotStarted
            )
        {
            let release_until = clipped(deadline.max(clock.now() + DIRECTOR_WRITE_MARGIN));
            self.with_storage_deadline(conn, storage_until(release_until), |conn| {
                storage::release_preview_typing(conn, message_id, reserved)
            })?;
        }
        let second = counted == Some(2);
        match outcome {
            DirectorOutcome::Delivered { stamp } => {
                let stamped = self.with_storage_deadline(conn, storage_until(deadline), |conn| {
                    crate::broker::runtime::stamp_director_preview(
                        conn,
                        &self.run.owner(),
                        message_id,
                        stamp,
                    )
                });
                if stamped.is_ok() {
                    self.backoff = SWEEP_BACKOFF_FLOOR;
                    self.backoff_until = None;
                    self.held = None;
                } else {
                    self.record(&format!(
                        "director delivery: message {message_id} uncertain: storage_unavailable"
                    ));
                    self.back_off(self.clock.now());
                }
            }
            DirectorOutcome::Held(hold) => {
                self.note_hold(message_id, hold, Some(&target.placement))
            }
            DirectorOutcome::Unavailable(cause) => {
                let pane = target
                    .placement
                    .mux_pane_id
                    .as_deref()
                    .expect("concrete pane");
                self.record(&format!(
                    "director delivery: pane {pane} unavailable: {cause}"
                ));
                self.note_hold(message_id, DirectorHold::PaneUnavailable, None);
                self.back_off(now);
            }
            DirectorOutcome::Uncertain(cause) if second => {
                self.abandon(conn, storage_until(deadline), message_id, cause);
            }
            DirectorOutcome::Uncertain(cause) => {
                self.record(&format!(
                    "director delivery: message {message_id} uncertain: {cause}"
                ));
            }
            DirectorOutcome::Parked {
                cause,
                preview,
                awaiting_render,
                ready_at,
                stamp,
            } => {
                let wall_until = self
                    .clock
                    .wall_now()
                    .checked_add(crate::runtime::input::LATE_SUBMISSION_WINDOW)
                    .map_err(|error| {
                        CafleetError::App(format!("Director preview expiry: {error}"))
                    })?;
                let until = crate::time::format_utc(wall_until);
                let storage_deadline = storage_until(deadline);
                let mut written = None;
                let result = self.with_storage_deadline(conn, storage_deadline, |conn| {
                    let parked = storage::park_preview(conn, message_id, &until)?;
                    written = Some(parked);
                    #[cfg(test)]
                    if parked
                        && let Some(after_write) = AFTER_PARK_WRITE.with_borrow_mut(Option::take)
                    {
                        after_write(storage_deadline);
                    }
                    Ok(parked)
                });
                let result = match (result, written) {
                    (Err(CafleetError::DeadlineExceeded), Some(parked)) => Ok(parked),
                    (result, _) => result,
                };
                match result {
                    Ok(true) => {
                        self.parked = Some(DirectorPark {
                            reservation: storage::PreviewReservation {
                                message_id,
                                typings: counted.expect("a parked preview reserved a typing"),
                                parked_until: until,
                            },
                            placement: target.placement.clone(),
                            preview,
                            cause,
                            until: self.clock.now() + crate::runtime::input::LATE_SUBMISSION_WINDOW,
                            awaiting_render,
                            ready_at,
                            stamp,
                        });
                    }
                    Ok(false) => self.record(&format!(
                        "director delivery: message {message_id} park ended: consumed"
                    )),
                    Err(_) => self.record(&format!(
                        "director delivery: message {message_id} uncertain: {cause}"
                    )),
                }
            }
            DirectorOutcome::NotStarted => {}
        }
        drop(lock);
        Ok(())
    }

    fn finish_park_on_stop(&mut self, conn: &mut Connection, storage_deadline: Instant) {
        let mut retained = std::mem::take(&mut self.park_cleanup);
        if let Some(park) = self.parked.take() {
            retained.push_front(park.reservation);
        }
        while Instant::now() < storage_deadline
            && let Some(reservation) = retained.pop_front()
        {
            self.settle_park(
                conn,
                storage_deadline,
                reservation,
                DirectorParkEnd::Uncertain("runner_stopped"),
            );
        }
        self.park_cleanup.append(&mut retained);
    }

    fn retry_consumed_park(&mut self, conn: &mut Connection, storage_deadline: Instant) -> bool {
        for _ in 0..self.park_cleanup.len() {
            let reservation = self
                .park_cleanup
                .pop_front()
                .expect("each queued park is visited at most once per pass");
            match self
                .with_storage_deadline(conn, storage_deadline, |conn| reservation.status(conn))
            {
                Ok(Some(broker::MessageStatus::Completed)) => {}
                Ok(Some(broker::MessageStatus::InputRequired)) => {
                    self.park_cleanup.push_back(reservation);
                    continue;
                }
                Ok(None) => continue,
                Err(cause) => {
                    self.park_cleanup.push_back(reservation);
                    self.storage_unavailable(&cause);
                    return true;
                }
            }
            let settlement = self.settle_park(
                conn,
                storage_deadline,
                reservation,
                DirectorParkEnd::Consumed,
            );
            if matches!(
                settlement,
                DirectorParkSettlement::Consumed | DirectorParkSettlement::Failed
            ) {
                return true;
            }
        }
        false
    }

    fn keep_park_for_cleanup(&mut self, reservation: storage::PreviewReservation) {
        if !self.park_cleanup.contains(&reservation) {
            self.park_cleanup.push_back(reservation);
        }
    }

    fn end_park(&mut self, conn: &mut Connection, storage_deadline: Instant, end: DirectorParkEnd) {
        let park = self.parked.take().expect("a park ends only while parked");
        self.settle_park(conn, storage_deadline, park.reservation, end);
    }

    /// Stamps a message that ends its typings uncertain, so the head advances; it stays
    /// `input_required` for a later poll.
    fn abandon(
        &mut self,
        conn: &mut Connection,
        storage_deadline: Instant,
        message_id: i64,
        cause: &str,
    ) {
        match self.with_storage_deadline(conn, storage_deadline, |conn| {
            crate::broker::runtime::stamp_director_preview(
                conn,
                &self.run.owner(),
                message_id,
                storage::PreviewStamp::Notify,
            )
        }) {
            Ok(_) => {
                self.held = None;
                self.record(&format!(
                    "director delivery: message {message_id} abandoned after pointer retry: {cause}"
                ));
            }
            Err(_) => self.storage_hold(message_id),
        }
    }

    fn settle_park(
        &mut self,
        conn: &mut Connection,
        storage_deadline: Instant,
        reservation: storage::PreviewReservation,
        end: DirectorParkEnd,
    ) -> DirectorParkSettlement {
        let message_id = reservation.message_id;
        let settlement = match end {
            DirectorParkEnd::Uncertain(_) if reservation.typings == 2 => {
                storage::PreviewSettlement::StampPending {
                    stamp: storage::PreviewStamp::Notify,
                }
            }
            DirectorParkEnd::Uncertain(_) => storage::PreviewSettlement::ClearPending,
            DirectorParkEnd::Confirmed(stamp) => storage::PreviewSettlement::StampPending { stamp },
            DirectorParkEnd::Consumed => storage::PreviewSettlement::CompletedOnly,
        };
        let stamp_pending = matches!(settlement, storage::PreviewSettlement::StampPending { .. });
        let mut observed_status = None;
        let mut committed = None;
        let result = self.with_storage_deadline(conn, storage_deadline, |conn| {
            let settled =
                reservation.settle(conn, &self.run.owner(), settlement, &mut observed_status)?;
            committed = Some(settled);
            Ok(settled)
        });
        let result = match (result, committed) {
            (Err(CafleetError::DeadlineExceeded), Some(settled)) => Ok(settled),
            (result, _) => result,
        };
        match result {
            Ok(Some(broker::MessageStatus::InputRequired)) => {
                if stamp_pending {
                    self.held = None;
                }
                match end {
                    DirectorParkEnd::Uncertain(cause) => {
                        let result = if stamp_pending {
                            "abandoned after pointer retry"
                        } else {
                            "uncertain"
                        };
                        self.record(&format!(
                            "director delivery: message {message_id} {result}: {cause}"
                        ));
                    }
                    DirectorParkEnd::Confirmed(_) => {
                        self.backoff = SWEEP_BACKOFF_FLOOR;
                        self.backoff_until = None;
                    }
                    DirectorParkEnd::Consumed => unreachable!("consumption is irreversible"),
                }
                DirectorParkSettlement::Pending
            }
            Ok(Some(broker::MessageStatus::Completed)) => {
                self.record(&format!(
                    "director delivery: message {message_id} park ended: consumed"
                ));
                DirectorParkSettlement::Consumed
            }
            Ok(None) => DirectorParkSettlement::Unchanged,
            Err(cause) => {
                self.keep_park_for_cleanup(reservation);
                if matches!(end, DirectorParkEnd::Confirmed(_))
                    && observed_status != Some(broker::MessageStatus::Completed)
                {
                    self.record(&format!(
                        "director delivery: message {message_id} uncertain: storage_unavailable"
                    ));
                } else {
                    self.storage_unavailable(&cause);
                }
                DirectorParkSettlement::Failed
            }
        }
    }

    /// One check of the parked preview: a consumed message ends the park, a whole literal is
    /// submitted under a fresh attempt deadline, and contradicting text, an emptied composer or
    /// the window's end stops it as uncertain.
    fn tick_park(
        &mut self,
        conn: &mut Connection,
        stop: &AtomicBool,
        deadline: Instant,
    ) -> Result<()> {
        let clock = self.clock.clone();
        let storage_until =
            |at: Instant| Instant::now() + at.saturating_duration_since(clock.now());
        let park = self.parked.clone().expect("a parked preview");
        let message_id = park.reservation.message_id;
        match self.with_storage_deadline(conn, storage_until(deadline), |conn| {
            park.reservation.status(conn)
        }) {
            Ok(Some(broker::MessageStatus::InputRequired)) => {}
            Ok(Some(broker::MessageStatus::Completed)) => {
                self.end_park(conn, storage_until(deadline), DirectorParkEnd::Consumed);
                return Ok(());
            }
            Ok(None) => {
                self.parked = None;
                return Ok(());
            }
            Err(_) => {
                self.back_off(self.clock.now());
                return Ok(());
            }
        }
        let wall_until = park
            .reservation
            .parked_until
            .parse::<jiff::Timestamp>()
            .expect("the parked expiry was stored as a UTC timestamp");
        if clock.now() >= park.until || clock.wall_now() >= wall_until {
            self.end_park(
                conn,
                storage_until(deadline),
                DirectorParkEnd::Uncertain(park.cause),
            );
            return Ok(());
        }
        let stopped = || stop.load(Ordering::Acquire);
        let Ok(pane) = self.director_tools(&park.placement, message_id, deadline) else {
            return Ok(());
        };
        let sample_until = deadline.min(park.until);
        let Ok(sample) = pane.sample(DirectorPhase::Parked(&park.preview), sample_until, &stopped)
        else {
            self.parked.as_mut().expect("a parked preview").ready_at = None;
            return Ok(());
        };
        if sample.admitted() {
            if !park.awaiting_render {
                self.end_park(
                    conn,
                    storage_until(deadline),
                    DirectorParkEnd::Uncertain(park.cause),
                );
            }
            return Ok(());
        }
        let comparison = sample.comparison();
        let pending = self.parked.as_mut().expect("a parked preview");
        pending.awaiting_render &= comparison == CompareOutcome::Unreadable;
        if comparison != CompareOutcome::Complete {
            pending.ready_at = None;
        }
        match comparison {
            CompareOutcome::Complete => {
                let now = clock.now();
                let ready_at = pending.ready_at.get_or_insert(now + DIRECTOR_RENDER_SETTLE);
                if now < *ready_at {
                    return Ok(());
                }
            }
            CompareOutcome::Contradicts | CompareOutcome::TrailingNewline => {
                self.end_park(
                    conn,
                    storage_until(deadline),
                    DirectorParkEnd::Uncertain("literal_mismatch"),
                );
                return Ok(());
            }
            CompareOutcome::Partial | CompareOutcome::Unreadable => return Ok(()),
        }
        let database_url = director_database_url(conn)?;
        let Ok(Some(lock)) =
            crate::pane_lock::PaneLock::try_acquire(&database_url, &park.placement)
        else {
            return Ok(());
        };
        let locked = match pane.sample(DirectorPhase::Parked(&park.preview), sample_until, &stopped)
        {
            Ok(sample) if sample.comparison() == CompareOutcome::Complete => sample,
            _ => {
                self.parked.as_mut().expect("a parked preview").ready_at = None;
                return Ok(());
            }
        };
        let outcome =
            match self.write_parked_submit(conn, &pane, &park, deadline, wall_until, &stopped) {
                Ok(DirectorParkWrite::Waiting) => return Ok(()),
                Ok(DirectorParkWrite::Expired) => {
                    self.end_park(
                        conn,
                        storage_until(deadline),
                        DirectorParkEnd::Uncertain(park.cause),
                    );
                    return Ok(());
                }
                Ok(DirectorParkWrite::Superseded) => {
                    self.parked = None;
                    return Ok(());
                }
                Ok(DirectorParkWrite::Consumed) => {
                    self.end_park(conn, storage_until(deadline), DirectorParkEnd::Consumed);
                    return Ok(());
                }
                Ok(DirectorParkWrite::Submitted) => {
                    self.verify_submit(&pane, &park.preview, &locked.inspection, deadline, &stopped)
                }
                Ok(DirectorParkWrite::WriteFailed) => DirectorOutcome::Uncertain("write_failed"),
                Err(_) => {
                    self.storage_hold(message_id);
                    return Ok(());
                }
            };
        match outcome {
            DirectorOutcome::Delivered { .. } => {
                self.end_park(
                    conn,
                    storage_until(deadline),
                    DirectorParkEnd::Confirmed(park.stamp),
                );
            }
            DirectorOutcome::Uncertain(cause) => {
                self.end_park(
                    conn,
                    storage_until(deadline),
                    DirectorParkEnd::Uncertain(cause),
                );
            }
            DirectorOutcome::Held(_)
            | DirectorOutcome::Unavailable(_)
            | DirectorOutcome::Parked { .. }
            | DirectorOutcome::NotStarted => {}
        }
        drop(lock);
        Ok(())
    }

    fn write_parked_submit(
        &self,
        conn: &mut Connection,
        pane: &DirectorPane<'_>,
        park: &DirectorPark,
        deadline: Instant,
        wall_until: jiff::Timestamp,
        stopped: &dyn Fn() -> bool,
    ) -> Result<DirectorParkWrite> {
        let previous_timeout: u32 = conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
        conn.busy_timeout(Duration::ZERO)?;
        let result = (|| {
            // Poll uses a separate connection and does not take the pane lock.
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            storage::validate_owner(&tx, &self.run.owner())?;
            match park.reservation.status(&tx)? {
                None => return Ok(DirectorParkWrite::Superseded),
                Some(broker::MessageStatus::Completed) => return Ok(DirectorParkWrite::Consumed),
                Some(broker::MessageStatus::InputRequired) => {}
            }
            let target = director_target(&tx, &self.run, &self.catalog)?;
            if !target.is_some_and(|head| {
                head.message.message_id == park.reservation.message_id
                    && head.placement == park.placement
            }) || stopped()
            {
                return Ok(DirectorParkWrite::Waiting);
            }
            let real_now = Instant::now();
            let now = self.clock.now();
            let wall_remaining = wall_until.duration_since(self.clock.wall_now());
            let wall_remaining = if wall_remaining.is_negative() {
                Duration::ZERO
            } else {
                Duration::try_from(wall_remaining)
                    .expect("a nonnegative Director park remainder fits in Duration")
            };
            let park_remaining = wall_remaining.min(park.until.saturating_duration_since(now));
            if park_remaining.is_zero() {
                return Ok(DirectorParkWrite::Expired);
            }
            let attempt_remaining = deadline.saturating_duration_since(now);
            if attempt_remaining < DIRECTOR_VERIFICATION + DIRECTOR_WRITE_MARGIN {
                return Ok(DirectorParkWrite::Waiting);
            }
            let key_budget = park_remaining.min(attempt_remaining - DIRECTOR_VERIFICATION);
            let key_deadline = crate::time::Deadline::until(real_now + key_budget);
            let written = pane
                .mux
                .bounded(key_deadline)
                .press_submit(pane.pane, &park.preview.submit);
            drop(tx);
            Ok(if written.is_ok() {
                DirectorParkWrite::Submitted
            } else {
                DirectorParkWrite::WriteFailed
            })
        })();
        conn.busy_timeout(Duration::from_millis(u64::from(previous_timeout)))
            .expect("the open sweep connection accepts its previous busy timeout");
        result
    }

    /// The bounded multiplexer, detector and Director delivery of a Director placement.
    fn director_tools<'pane>(
        &self,
        placement: &'pane broker::Placement,
        message_id: i64,
        deadline: Instant,
    ) -> std::result::Result<DirectorPane<'pane>, String> {
        let backend = crate::coding_agent::coding_agent(&placement.coding_agent)
            .expect("the snapshot resolved the Director backend");
        let delivery = self
            .catalog
            .director_delivery(backend)
            .expect("the snapshot found Director delivery");
        let detector = crate::coding_agent::Detector::new(&self.catalog, backend, None);
        let real_deadline = crate::time::Deadline::until(
            Instant::now() + deadline.saturating_duration_since(self.clock.now()),
        );
        let mux = crate::multiplexer::multiplexer_for_server(
            &placement.backend,
            &placement.mux_server,
            self.runner.clone(),
        )
        .map_err(|cause| cause.to_string())?
        .bounded(real_deadline);
        Ok(DirectorPane {
            mux,
            pane: placement.mux_pane_id.as_deref().expect("concrete pane"),
            backend: MuxBackend::parse(&placement.backend).map_err(|cause| cause.to_string())?,
            detector,
            delivery: delivery.clone(),
            agent: backend,
            message_id,
            clock: self.clock.clone(),
        })
    }

    fn back_off(&mut self, now: Instant) {
        self.backoff_until = Some(now + self.backoff);
        self.backoff = (self.backoff * 2).min(SWEEP_BACKOFF_CAP);
    }

    fn record(&self, message: &str) {
        self.diagnostics.record(
            storage::RunnerDiagnosticSource::DirectorDelivery,
            message,
            &self.clock.wall_stamp(),
        );
    }

    fn note_hold(
        &mut self,
        message_id: i64,
        hold: DirectorHold,
        placement: Option<&broker::Placement>,
    ) {
        let now = self.clock.now();
        let held = match self.held.take() {
            Some(held) if held.message_id == message_id => held,
            _ => HeldHead {
                message_id,
                since: now,
                reported: false,
            },
        };
        let reached = matches!(hold, DirectorHold::ComposerTooSmall)
            || now.saturating_duration_since(held.since) >= DIRECTOR_HELD_REPORT;
        let reported = held.reported || reached;
        if reached && !held.reported {
            self.record(&format!(
                "director delivery: message {message_id} held: {}",
                hold.reason()
            ));
            if let DirectorHold::ComposerBusy(evidence) = hold
                && matches!(evidence.after, "unsupported_layout" | "ambiguous_layout")
            {
                let placement = placement.expect("a composer hold has a Director placement");
                self.record(
                    &DirectorDiagnostic {
                        phase: DirectorDiagnosticPhase::Admission,
                        evidence,
                        cause: hold.reason(),
                    }
                    .render(
                        message_id,
                        &placement.coding_agent,
                        &placement.backend,
                        None,
                    ),
                );
            }
        }
        self.held = Some(HeldHead { reported, ..held });
    }

    fn attempt(
        &self,
        target: &DirectorTarget,
        deadline: Instant,
        stop: &AtomicBool,
        typings: u8,
        count: &mut dyn FnMut() -> Result<bool>,
    ) -> DirectorOutcome {
        let placement = &target.placement;
        let backend = crate::coding_agent::coding_agent(&placement.coding_agent)
            .expect("the snapshot resolved the Director backend");
        let plan = self
            .catalog
            .composer_plan(backend, crate::coding_agent::ComposerOperation::Prompt)
            .expect("Director delivery requires a prompt plan");
        let stopped = || stop.load(Ordering::Acquire);
        let pane = match self.director_tools(placement, target.message.message_id, deadline) {
            Ok(tools) => tools,
            Err(cause) => return DirectorOutcome::Unavailable(cause),
        };
        if stopped() {
            return DirectorOutcome::NotStarted;
        }
        let required = DIRECTOR_RENDER_SETTLE + DIRECTOR_VERIFICATION + DIRECTOR_WRITE_MARGIN;
        let admission_until = deadline - required;
        let initial = match pane.sample(DirectorPhase::Admission, admission_until, &stopped) {
            Ok(sample) => sample,
            Err(_) if stopped() || self.clock.now() >= admission_until => {
                return DirectorOutcome::NotStarted;
            }
            Err(cause) => return DirectorOutcome::Unavailable(cause),
        };
        if !initial.admitted() {
            return DirectorOutcome::Held(match initial.inspection.guard {
                ComposerGuard::Interaction | ComposerGuard::Menu => DirectorHold::InteractionOpen,
                ComposerGuard::Clear
                    if initial.inspection.occupancy == ComposerOccupancy::Unknown
                        && self.catalog.composer_minimum(backend).is_some_and(
                            |(min_rows, min_columns)| {
                                initial.rows < min_rows || initial.cols < min_columns
                            },
                        ) =>
                {
                    DirectorHold::ComposerTooSmall
                }
                _ => DirectorHold::ComposerBusy(DirectorEvidence::from_inspection(
                    &initial.inspection,
                )),
            });
        }
        let framing = pane.delivery.literal_framing();
        let require_visible_literal = initial.inspection.require_visible_literal();
        let (rung, line) = match crate::runtime::preview::select_rung_with_visibility(
            &target.message,
            typings,
            initial.inspection.live_composer(),
            framing,
            require_visible_literal,
            &|literal| {
                framing == LiteralFraming::BracketedPaste
                    || pane.delivery.plain_literal_allowed(literal)
            },
        ) {
            crate::runtime::preview::RungSelection::Selected { rung, literal } => (rung, literal),
            crate::runtime::preview::RungSelection::ComposerTooSmall => {
                return DirectorOutcome::Held(DirectorHold::ComposerTooSmall);
            }
            crate::runtime::preview::RungSelection::ComposerGeometryUnavailable => {
                return DirectorOutcome::Held(DirectorHold::ComposerGeometryUnavailable);
            }
        };
        let stamp = if rung.consumes_on_delivery() {
            storage::PreviewStamp::Consume
        } else {
            storage::PreviewStamp::Notify
        };
        // The multiplexer applies framing at the write. Comparison uses the unframed literal.
        let [literal, submit] = plan
            .stages(&line, LiteralFraming::Plain)
            .expect("a measured Director prompt plan encodes a plain preview line");
        let preview = DirectorPreview {
            literal: String::from_utf8(literal).expect("an encoded preview is UTF-8"),
            submit,
            framing,
            require_visible_literal,
        };
        if stopped() || self.clock.now() >= admission_until {
            return DirectorOutcome::NotStarted;
        }
        match count() {
            Ok(true) => {}
            Ok(false) => return DirectorOutcome::NotStarted,
            Err(_) => return DirectorOutcome::Held(DirectorHold::StorageUnavailable),
        }
        if stopped() || self.clock.now() >= admission_until {
            return DirectorOutcome::NotStarted;
        }
        match pane
            .mux
            .type_literal_until(pane.pane, &preview.literal, preview.framing, &stopped)
        {
            Ok(LiteralWrite::Complete) => {}
            Ok(LiteralWrite::StoppedUnwritten) => return DirectorOutcome::NotStarted,
            Ok(LiteralWrite::StoppedPartial) => {
                return DirectorOutcome::Uncertain("runner_stopped");
            }
            Err(failure) if failure.submission_started() => {
                return DirectorOutcome::Uncertain("write_failed");
            }
            Err(failure) => return DirectorOutcome::Unavailable(failure.to_string()),
        }
        if stopped() {
            return DirectorOutcome::Uncertain("runner_stopped");
        }
        let window_until = (self.clock.now() + DIRECTOR_PRE_SUBMIT_WINDOW + DIRECTOR_RENDER_SETTLE)
            .min(deadline - (DIRECTOR_VERIFICATION + DIRECTOR_WRITE_MARGIN));
        let mut saw_partial = false;
        let mut ready_at = None;
        let baseline = loop {
            let sample = pane
                .sample(DirectorPhase::PreSubmit(&preview), window_until, &stopped)
                .ok();
            if stopped() {
                return DirectorOutcome::Uncertain("runner_stopped");
            }
            let comparison = sample
                .as_ref()
                .map_or(CompareOutcome::Unreadable, DirectorSample::comparison);
            let now = self.clock.now();
            if comparison == CompareOutcome::Complete {
                let ready = *ready_at.get_or_insert(now + DIRECTOR_RENDER_SETTLE);
                if now >= ready && now <= window_until {
                    break sample
                        .expect("the complete literal came from a capture")
                        .inspection;
                }
            } else {
                ready_at = None;
            }
            saw_partial |= comparison == CompareOutcome::Partial;
            let next_sample = ready_at.unwrap_or(now + DIRECTOR_VERIFICATION_POLL);
            if now >= window_until || next_sample >= window_until {
                let empty = sample.as_ref().is_some_and(DirectorSample::admitted);
                let cause = match comparison {
                    CompareOutcome::Complete => "deadline_expired",
                    CompareOutcome::Partial => "composer_clipped",
                    CompareOutcome::TrailingNewline => "literal_mismatch",
                    CompareOutcome::Contradicts if !empty => "literal_mismatch",
                    _ => "composer_unreadable",
                };
                let evidence = sample.as_ref().map_or(DirectorEvidence::UNKNOWN, |sample| {
                    DirectorEvidence::from_inspection(&sample.inspection)
                });
                self.record(
                    &DirectorDiagnostic {
                        phase: DirectorDiagnosticPhase::PreSubmit {
                            before: initial.inspection.after_name(),
                        },
                        evidence,
                        cause,
                    }
                    .render(
                        pane.message_id,
                        pane.agent.name(),
                        pane.backend.name(),
                        Some(&preview),
                    ),
                );
                if cause == "literal_mismatch" {
                    return DirectorOutcome::Uncertain(cause);
                }
                return DirectorOutcome::Parked {
                    cause,
                    preview,
                    awaiting_render: !saw_partial && empty,
                    ready_at,
                    stamp,
                };
            }
            self.clock.sleep(next_sample.saturating_duration_since(now));
        };
        if stopped() {
            return DirectorOutcome::Uncertain("runner_stopped");
        }
        if pane.mux.press_submit(pane.pane, &preview.submit).is_err() {
            return DirectorOutcome::Uncertain("write_failed");
        }
        match self.verify_submit(&pane, &preview, &baseline, deadline, &stopped) {
            DirectorOutcome::Delivered { .. } => DirectorOutcome::Delivered { stamp },
            outcome => outcome,
        }
    }

    fn verify_submit(
        &self,
        pane: &DirectorPane<'_>,
        preview: &DirectorPreview,
        baseline: &ComposerInspection,
        deadline: Instant,
        stopped: &dyn Fn() -> bool,
    ) -> DirectorOutcome {
        let verify_until = (self.clock.now() + DIRECTOR_VERIFICATION).min(deadline);
        let mut verification = DirectorVerification {
            bare_since: None,
            evidence: DirectorEvidence::UNKNOWN,
            retained_newline: false,
        };
        while self.clock.now() < verify_until {
            if stopped() {
                return DirectorOutcome::Uncertain("runner_stopped");
            }
            let sample = pane.sample(DirectorPhase::Verify(preview), verify_until, stopped);
            let now = self.clock.now();
            if stopped() {
                return DirectorOutcome::Uncertain("runner_stopped");
            }
            if now >= verify_until {
                break;
            }
            match sample {
                Ok(sample) if verification.confirms(&sample, baseline, now) => {
                    return DirectorOutcome::Delivered {
                        stamp: storage::PreviewStamp::Notify,
                    };
                }
                Ok(_) => {}
                Err(_) => {
                    verification.bare_since = None;
                    if !verification.retained_newline {
                        verification.evidence = DirectorEvidence::UNKNOWN;
                    }
                }
            }
            self.clock
                .sleep(DIRECTOR_VERIFICATION_POLL.min(verify_until.saturating_duration_since(now)));
        }
        if stopped() {
            return DirectorOutcome::Uncertain("runner_stopped");
        }
        let cause = "submit_unconfirmed";
        self.record(
            &DirectorDiagnostic {
                phase: DirectorDiagnosticPhase::Verify,
                evidence: verification.evidence,
                cause,
            }
            .render(
                pane.message_id,
                pane.agent.name(),
                pane.backend.name(),
                Some(preview),
            ),
        );
        DirectorOutcome::Uncertain(cause)
    }
}

/// The `sqlite:///` URL of the Director sweep's database file.
fn director_database_url(conn: &Connection) -> Result<String> {
    Ok(format!(
        "sqlite:///{}",
        conn.path()
            .ok_or_else(|| error("the Director sweep database has no file path"))?
    ))
}

/// The columns a herdr pane's layout `rect` adds around its PTY.
pub(crate) const HERDR_PANE_CHROME_COLUMNS: u16 = 2;

/// The text columns a Director capture fits a preview into. tmux reports the PTY width; herdr
/// reports the layout `rect`, which a tab off screen no longer matches, so the fit takes the
/// narrower of the rect less its chrome and the widest captured row, since no captured row is
/// wider than the PTY.
pub(crate) fn fit_columns(
    backend: crate::multiplexer::MuxBackend,
    capture: &crate::multiplexer::ScreenCapture,
) -> u16 {
    match backend {
        crate::multiplexer::MuxBackend::Tmux => capture.cols,
        crate::multiplexer::MuxBackend::Herdr => capture
            .cols
            .saturating_sub(HERDR_PANE_CHROME_COLUMNS)
            .min(capture.widest_row_columns()),
    }
}

/// The in-flight immediate input attempt that later turns drive to its reply.
enum PendingAttempt {
    /// A control client's attempt, answered on that client.
    Client { id: u64, deadline: Instant },
    /// The runner's own sweep preview, which has no client to answer.
    Sweep { deadline: Instant },
}

/// What a turn's input work asks the runner loop to do next.
pub(crate) enum InputTurnOutcome {
    Continue,
    Shutdown(ShutdownDeadlines),
    /// A control client's completed immediate attempt and its reply.
    Reply {
        client: u64,
        result: Result<InputControlReply>,
    },
}

/// The runner I/O that input work drives between transport turns.
pub(crate) trait InputTurnIo {
    fn clock(&self) -> &dyn crate::time::Clock;
    fn controller(&self) -> &ObservationController;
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
    /// A termination request, which preempts any further write.
    fn terminate_requested(&self) -> bool;
    /// A pending resize, which defers a write to a later turn.
    fn resize_requested(&self) -> bool;
    /// The deadlines of the shutdown a termination request starts.
    fn shutdown_deadlines(&self) -> ShutdownDeadlines;
    /// Records an observed native exit and returns the shutdown it starts.
    fn observe_exit(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
    ) -> Result<Option<ShutdownDeadlines>>;
}

/// The runner's input work after each transport turn: queue housekeeping, the in-flight
/// immediate attempt, deferred retries and the preview sweep.
pub(crate) struct InputTurns {
    pending: Option<PendingAttempt>,
    preview_sweep: PreviewSweep,
    deferred_retry: DeferredRetry,
    queue_housekeeping_at: Option<Instant>,
}

impl InputTurns {
    pub(crate) fn new() -> Self {
        Self {
            pending: None,
            preview_sweep: PreviewSweep::default(),
            deferred_retry: DeferredRetry::default(),
            queue_housekeeping_at: None,
        }
    }

    /// Holds a client's accepted immediate attempt until a later turn completes it.
    pub(crate) fn admit_client(&mut self, id: u64, deadline: Instant) -> Result<()> {
        ensure(
            self.pending.is_none(),
            "an accepted immediate input requires no other attempt in flight",
        )?;
        self.pending = Some(PendingAttempt::Client { id, deadline });
        Ok(())
    }

    /// Runs one turn's input work in the runner loop's order.
    pub(crate) fn turn(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        run: &RunRecord,
        io: &mut impl InputTurnIo,
    ) -> Result<InputTurnOutcome> {
        self.housekeep_queue(coordinator, conn, io)?;
        if self.pending.is_none() || coordinator.finalizing_deferred() {
            self.retry_deferred(coordinator, conn, io)?;
        }
        if self.pending.is_some() {
            return self.complete_pending_input(coordinator, conn, io);
        }
        self.sweep_previews(coordinator, conn, run, io)?;
        Ok(InputTurnOutcome::Continue)
    }

    /// Drives the in-flight immediate input to its reply: a client-owned attempt answers its
    /// client, and the runner's own sweep attempt settles without a reply.
    fn complete_pending_input(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        io: &mut impl InputTurnIo,
    ) -> Result<InputTurnOutcome> {
        let deadline = match self.pending.as_ref().expect("an attempt is in flight") {
            PendingAttempt::Client { deadline, .. } => *deadline,
            PendingAttempt::Sweep { deadline } => {
                coordinator.pending_deadline().unwrap_or(*deadline)
            }
        };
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
                if let Some(deadlines) = io.observe_exit(coordinator, conn)? {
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
        match self.pending.take().expect("an attempt is in flight") {
            PendingAttempt::Sweep { .. } => {
                self.finish_sweep(
                    coordinator,
                    result.map(|reply| reply.expect("a completed sweep attempt has a reply")),
                    io.clock().now(),
                );
                Ok(InputTurnOutcome::Continue)
            }
            PendingAttempt::Client { id, .. } => Ok(InputTurnOutcome::Reply {
                client: id,
                result: result.map(|reply| reply.expect("completed input has a reply")),
            }),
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

    /// Delivers the member's oldest unnotified pending message, strictly oldest-first, when no
    /// ordinary attempt is active and the FIFO is empty.
    fn sweep_previews(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
        run: &RunRecord,
        io: &impl InputTurnIo,
    ) -> Result<()> {
        let now = io.clock().now();
        self.preview_sweep
            .observe(io.controller().status().eligibility);
        if !coordinator.sweep_may_start() || !self.preview_sweep.due(now) {
            return Ok(());
        }
        let deadline = now + SWEEP_ATTEMPT_BUDGET;
        match with_database_deadline(conn, deadline, |conn| sweep_snapshot(conn, run)) {
            Ok(Some(message)) => {
                let reply = coordinator
                    .handle_preview(conn, &message, io.controller(), deadline)
                    .map_err(CafleetError::from);
                match reply {
                    Ok(None) => self.pending = Some(PendingAttempt::Sweep { deadline }),
                    Ok(Some(reply)) => {
                        self.finish_sweep(coordinator, Ok(reply), io.clock().now());
                    }
                    Err(cause) => self.finish_sweep(coordinator, Err(cause), io.clock().now()),
                }
            }
            Ok(None) => {}
            Err(cause) => {
                record_sweep_failure(coordinator, &cause);
                self.preview_sweep.back_off(io.clock().now());
            }
        }
        Ok(())
    }

    /// Feeds a completed sweep attempt's outcome to the run-wide backoff: a submitted preview
    /// resets it, and a transient obstacle arms it.
    fn finish_sweep(
        &mut self,
        coordinator: &InputCoordinator,
        reply: Result<InputControlReply>,
        now: Instant,
    ) {
        let submission = match reply {
            Ok(InputControlReply::Submission(submission)) => submission,
            Ok(_) => unreachable!("a preview submission replies with a submission"),
            Err(cause) => {
                record_sweep_failure(coordinator, &cause);
                self.preview_sweep.back_off(now);
                return;
            }
        };
        match submission.status {
            SubmissionStatus::Accepted => self.preview_sweep.reset(),
            SubmissionStatus::Held
                if matches!(
                    submission.reason.as_deref(),
                    Some(
                        "pane_input_busy"
                            | "storage_unavailable"
                            | "observer_unavailable"
                            | "delivery_budget_exhausted"
                    )
                ) =>
            {
                self.preview_sweep.back_off(now)
            }
            SubmissionStatus::Held
            | SubmissionStatus::Queued
            | SubmissionStatus::Rejected
            | SubmissionStatus::Uncertain => {}
        }
    }
}

#[cfg(test)]
impl InputTurns {
    /// Turns whose sweep never comes due, so a runner fixture's own preview delivery races no
    /// sweep.
    pub(crate) fn without_sweep() -> Self {
        Self {
            preview_sweep: PreviewSweep::disabled(),
            ..Self::new()
        }
    }

    /// Whether no immediate attempt is in flight.
    pub(crate) fn idle(&self) -> bool {
        self.pending.is_none()
    }

    /// The earliest instants at which a turn has timer work: the next sweep pass (after any
    /// backoff) and the next queue housekeeping.
    pub(crate) fn wakes(&self, now: Instant) -> [Option<Instant>; 2] {
        let sweep = self
            .preview_sweep
            .next_at
            .into_iter()
            .chain(self.preview_sweep.backoff_until)
            .max()
            .unwrap_or(now);
        [Some(sweep), self.queue_housekeeping_at]
    }
}

/// The live runner's I/O for its input turns.
struct LoopIo<'a, 'b> {
    native: &'a mut NativeIo<'b>,
    terminate: &'a AtomicBool,
    resize: &'a AtomicBool,
    native_exit: &'a mut Option<ChildExit>,
    run_id: i64,
}

impl InputTurnIo for LoopIo<'_, '_> {
    fn clock(&self) -> &dyn crate::time::Clock {
        self.native.clock
    }
    fn controller(&self) -> &ObservationController {
        self.native.controller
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
        coordinator
            .advance(
                conn,
                self.native.transport,
                self.native.pty,
                self.native.controller,
                deadline,
            )
            .map_err(CafleetError::from)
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
    fn observe_exit(
        &mut self,
        coordinator: &mut InputCoordinator,
        conn: &mut Connection,
    ) -> Result<Option<ShutdownDeadlines>> {
        let (clock, run_id) = (self.native.clock, self.run_id);
        self.native.observe_exit(self.native_exit, |controller| {
            publish_stopped_results(coordinator, conn, run_id, controller, clock)
        })
    }
}

/// Fences ordinary input after the native exit and queues every durable deferred result that
/// has no event yet.
fn publish_stopped_results(
    coordinator: &mut InputCoordinator,
    conn: &mut Connection,
    run_id: i64,
    controller: &ObservationController,
    clock: &dyn crate::time::Clock,
) -> Result<()> {
    let deadline = clock.now() + Duration::from_secs(1);
    coordinator.fence(deadline)?;
    let unpublished = with_database_deadline(conn, deadline, |conn| {
        storage::unpublished_delivery_results(conn, run_id)
    })?;
    for (input_id, stage, cause) in unpublished {
        controller
            .publish_delivery_result(storage::input_delivery_result_cause(input_id, stage, cause));
    }
    Ok(())
}

const IDLE_TICK_SLEEP: Duration = Duration::from_millis(2);
const DEFERRED_RETRY_INTERVAL: Duration = Duration::from_millis(100);
pub(crate) const PREVIEW_SWEEP_INTERVAL: Duration = Duration::from_secs(1);
const QUEUE_HOUSEKEEPING_INTERVAL: Duration = Duration::from_secs(1);
const SWEEP_BACKOFF_FLOOR: Duration = Duration::from_secs(1);
const SWEEP_BACKOFF_CAP: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
pub(crate) struct SweepBackoff {
    delay: Duration,
}

impl SweepBackoff {
    pub(crate) fn delay(&self) -> Duration {
        self.delay
    }

    pub(crate) fn transient(&mut self) {
        self.delay = if self.delay.is_zero() {
            SWEEP_BACKOFF_FLOOR
        } else {
            (self.delay * 2).min(SWEEP_BACKOFF_CAP)
        };
    }

    pub(crate) fn reset(&mut self) {
        self.delay = Duration::ZERO;
    }
}

const SWEEP_ATTEMPT_BUDGET: Duration = Duration::from_secs(5);

/// Paces the pending-preview sweep: one pass per interval, none before the run-wide backoff
/// expires.
#[derive(Default)]
struct PreviewSweep {
    next_at: Option<Instant>,
    backoff: SweepBackoff,
    backoff_until: Option<Instant>,
    eligibility: Option<InputEligibility>,
    #[cfg(test)]
    disabled: bool,
}

impl PreviewSweep {
    fn due(&mut self, now: Instant) -> bool {
        #[cfg(test)]
        if self.disabled {
            return false;
        }
        let due = self.next_at.is_none_or(|next_at| now >= next_at)
            && self.backoff_until.is_none_or(|until| now >= until);
        if due {
            self.next_at = Some(now + PREVIEW_SWEEP_INTERVAL);
        }
        due
    }

    /// An interaction closing or a candidate clearing resets the backoff.
    fn observe(&mut self, eligibility: InputEligibility) {
        let released = matches!(
            self.eligibility,
            Some(InputEligibility::Hold(
                GateReason::Interaction | GateReason::Candidate
            ))
        ) && !matches!(
            eligibility,
            InputEligibility::Hold(GateReason::Interaction | GateReason::Candidate)
        );
        if released {
            self.reset();
        }
        self.eligibility = Some(eligibility);
    }

    fn back_off(&mut self, now: Instant) {
        self.backoff.transient();
        self.backoff_until = Some(now + self.backoff.delay());
    }

    fn reset(&mut self) {
        self.backoff.reset();
        self.backoff_until = None;
    }
}

#[cfg(test)]
impl PreviewSweep {
    /// A sweep that never comes due, so a runner fixture's own preview delivery races no sweep.
    fn disabled() -> Self {
        Self {
            disabled: true,
            ..Self::default()
        }
    }
}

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
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::process::Command;
    use std::process::ExitStatus;
    use std::process::Stdio;
    use std::result::Result;
    use std::time::Duration;
    use std::time::Instant;

    use nix::sys::signal::Signal;
    use nix::sys::signal::kill;
    use nix::sys::wait::WaitPidFlag;
    use nix::sys::wait::WaitStatus;
    use nix::sys::wait::waitpid;
    use nix::unistd::Pid;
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
    pub(super) const HEALTH_SNAPSHOTS: &str = "health-snapshot-count";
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
            self.0.write_all(&wire_frame(value))?;
            let mut header = [0; 4];
            self.0.read_exact(&mut header)?;
            let length = usize::try_from(u32::from_be_bytes(header)).unwrap();
            assert!(
                length > 0 && length <= 65536,
                "invalid reply length {length}"
            );
            let mut bytes = vec![0; length];
            self.0.read_exact(&mut bytes)?;
            let reply: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(reply["protocol_version"], 1);
            assert!(
                reply.get("result").is_some() ^ reply.get("error").is_some(),
                "{reply}"
            );
            Ok(reply)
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

    pub(crate) struct ServiceFixture {
        pub(crate) fixture: Fixture,
        pub(crate) _artifacts: RunArtifacts,
        pub(crate) child: TestChild,
        pub(crate) process: Option<ProcessIdentity>,
        pub(crate) master: File,
        pub(crate) _slave: File,
        pub(crate) creator: Option<Wire>,
        pub(crate) prepared: Option<ControlIdentity>,
        pub(crate) output: Vec<u8>,
        pub(crate) stopped: bool,
        pub(crate) cleanup_deadline: Option<Instant>,
        pub(crate) startup_deadline: Instant,
    }

    impl ServiceFixture {
        /// A path inside the fixture's private directory.
        pub(crate) fn path(&self, name: impl AsRef<std::path::Path>) -> PathBuf {
            self.fixture._dir.path().join(name)
        }
        pub(crate) fn assert_selected_config(&self, path: &Path) {
            let selected: Value = serde_json::from_slice(
                &std::fs::read(self.fixture._dir.path().join("config-selected.json"))
                    .expect("explicit configured service selection record"),
            )
            .unwrap();
            assert_eq!(selected["configuration"], json!(path));
            assert_eq!(
                selected["sha256"],
                sha256_hex(&std::fs::read(path).unwrap())
            );
        }
        pub(crate) fn connection_diagnostic(&mut self, stage: &str) -> String {
            let status = self.child.try_wait();
            let socket = std::fs::symlink_metadata(&self._artifacts.paths.control_socket);
            let stderr = self.child.stderr.as_mut().unwrap();
            let flags = nix::fcntl::OFlag::from_bits_retain(
                nix::fcntl::fcntl(&*stderr, nix::fcntl::FcntlArg::F_GETFL).unwrap(),
            );
            nix::fcntl::fcntl(
                &*stderr,
                nix::fcntl::FcntlArg::F_SETFL(flags | nix::fcntl::OFlag::O_NONBLOCK),
            )
            .unwrap();
            let mut bytes = Vec::new();
            let read = stderr.take(64 * 1024).read_to_end(&mut bytes);
            let panics = crate::runtime::service::test_support::input_service::panic_records(
                self.fixture._dir.path(),
            );
            format!(
                "stage={stage}; runner_pid={}; prepared={}; exit={status:?}; socket={socket:?}; stderr_read={read:?}; stderr={:?}; panic_records={panics:?}",
                self.child.id(),
                self.prepared.is_some(),
                String::from_utf8_lossy(&bytes),
            )
        }

        pub(crate) fn connect(&mut self, stage: &str) -> Wire {
            match Wire::connect(&self._artifacts.paths.control_socket) {
                Ok(wire) => wire,
                Err(cause) => panic!(
                    "owned runner connection failed: {cause}; {}; backtrace={}",
                    self.connection_diagnostic(stage),
                    std::backtrace::Backtrace::force_capture(),
                ),
            }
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

        pub(crate) fn configured_until(
            missing_executable: bool,
            until: Instant,
            configure: impl FnOnce(&mut Fixture, &mut SpawnSpec),
        ) -> Self {
            Self::launch(missing_executable, configure, false, Some(until))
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
                vec![
                    fixture
                        ._dir
                        .path()
                        .join("missing-native-executable")
                        .to_str()
                        .unwrap()
                        .into(),
                ]
            } else {
                vec!["/bin/sh".into(), "-c".into(), "printf 'review-native-ready\\n'; while IFS= read -r line; do case \"$line\" in finish) exit 0 ;; *) printf 'review-answer=%s\\n' \"$line\" ;; esac; done".into()]
            };
            configure(&mut fixture, &mut spec);
            artifacts
                .write_descriptor(&LaunchDescriptor::new(&fixture.run, spec).unwrap())
                .unwrap();
            let outer = nix::pty::openpty(
                Some(&nix::pty::Winsize {
                    ws_row: 24,
                    ws_col: 80,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                }),
                None,
            )
            .unwrap();
            let master = File::from(outer.master);
            let slave = File::from(outer.slave);
            for file in [&master, &slave] {
                nix::fcntl::fcntl(
                    file,
                    nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
                )
                .unwrap();
            }
            let flags = nix::fcntl::OFlag::from_bits_retain(
                nix::fcntl::fcntl(&master, nix::fcntl::FcntlArg::F_GETFL).unwrap(),
            );
            nix::fcntl::fcntl(
                &master,
                nix::fcntl::FcntlArg::F_SETFL(flags | nix::fcntl::OFlag::O_NONBLOCK),
            )
            .unwrap();
            let capture_config = fixture._dir.path().join("capture-config.json");
            let capture = capture_config.exists();
            let collector_entry = fixture._dir.path().join("collector-review-entry");
            let capture_review = if collector_entry.exists() {
                assert!(
                    capture,
                    "collector review requires its private capture configuration"
                );
                Some(
                    match std::fs::read_to_string(collector_entry).unwrap().as_str() {
                        "resize" => crate::runtime::observation::native_capture::runner_collector_resize_child_path(),
                        "export" => crate::runtime::observation::native_capture::runner_collector_export_child_path(),
                        other => panic!("unknown owned collector entry: {other}"),
                    },
                )
            } else {
                None
            };
            let services_config = fixture._dir.path().join("observation-services.json");
            let services_selected = services_config.exists() && !capture;
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.env_remove(SERVICES_ENV);
            if services_selected {
                command.env(SERVICES_ENV, &services_config);
            }
            command.args([
                "--exact",
                if let Some(entry) = capture_review {
                    entry
                } else if capture {
                    crate::runtime::observation::native_capture::native_capture_service_child_path()
                } else {
                    crate::runtime::service::tests::control_service::service_child_path()
                },
                "--nocapture",
                "--test-threads=1",
            ]);
            if capture {
                command
                    .arg("--ignored")
                    .env("CAFLEET_NATIVE_CAPTURE_CONFIG", &capture_config);
            }
            assert!(Instant::now() < until, "original fixture startup deadline");
            let child = TestChild::new(
                command
                    .env(DESCRIPTOR_ENV, &artifacts.paths.descriptor)
                    .env(
                        DATABASE_ENV,
                        format!("sqlite:///{}", fixture.conn.path().unwrap()),
                    )
                    .stdin(Stdio::from(slave.try_clone().unwrap()))
                    .stdout(Stdio::from(slave.try_clone().unwrap()))
                    .stderr(Stdio::piped())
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
                creator: None,
                prepared: None,
                output: Vec::new(),
                stopped: false,
                cleanup_deadline: caller_deadline,
                startup_deadline: until,
            };
            if refusal {
                assert!(!owned.wait().success(), "nonfresh startup is refused");
                if services_selected {
                    owned.assert_selected_config(&services_config);
                }
                return owned;
            }
            owned.process = Some(
                ProcessIdentity::read(i64::from(owned.child.id()))
                    .unwrap()
                    .unwrap(),
            );
            loop {
                if let Some(status) = owned.child.try_wait().unwrap() {
                    panic!(
                        "owned runner stopped before initial connection: {status}; {}",
                        owned.connection_diagnostic("startup"),
                    );
                }
                assert!(
                    Instant::now() < until,
                    "owned runner did not accept its initial connection: {}",
                    owned.connection_diagnostic("startup timeout"),
                );
                match Wire::connect(&owned._artifacts.paths.control_socket) {
                    Ok(wire) => {
                        owned.creator = Some(wire);
                        break;
                    }
                    Err(cause)
                        if matches!(
                            cause.kind(),
                            ErrorKind::NotFound | ErrorKind::ConnectionRefused
                        ) => {}
                    Err(cause) => panic!(
                        "owned runner initial connection failed: {cause}; {}",
                        owned.connection_diagnostic("startup"),
                    ),
                }
                std::thread::sleep(
                    Duration::from_millis(5).min(until.saturating_duration_since(Instant::now())),
                );
            }
            if services_selected {
                owned.assert_selected_config(&services_config);
            }
            owned
        }

        pub(crate) fn request(&self, kind: &str, identity: &ControlIdentity) -> Value {
            json!({"protocol_version":1,"kind":kind,"identity":identity})
        }

        pub(crate) fn prepare(&mut self) {
            let mut creator = self
                .creator
                .take()
                .expect("connected initial creator stream");
            let mut request =
                self.request("prepare", &ControlIdentity::from_run(&self.fixture.run));
            request["remaining_ms"] = json!(9000);
            let reply = creator
                .exchange(&request)
                .expect("versioned length-prefixed prepare reply");
            assert!(reply.get("error").is_none(), "{reply}");
            let prepared: Prepared = serde_json::from_value(reply["result"].clone()).unwrap();
            assert_eq!(prepared.identity.owner_epoch, 2);
            assert_eq!(
                storage::get_run(&self.fixture.conn, self.fixture.run.run_id)
                    .unwrap()
                    .child_pid,
                None
            );
            self.prepared = Some(prepared.identity);
            self.creator = Some(creator);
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

        /// Resizes the outer terminal and signals the runner the way a terminal emulator does.
        pub(crate) fn resize(&self, rows: u16, cols: u16) {
            rustix::termios::tcsetwinsize(
                &self.master,
                rustix::termios::Winsize {
                    ws_row: rows,
                    ws_col: cols,
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                },
            )
            .unwrap();
            nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(i32::try_from(self.child.id()).unwrap()),
                nix::sys::signal::Signal::SIGWINCH,
            )
            .unwrap();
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
            let mut client = self.connect("health");
            let reply = client
                .exchange(&self.request("health", self.prepared.as_ref().unwrap()))
                .unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            serde_json::from_value(reply["result"].clone()).unwrap()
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
                    Instant::now() < until,
                    "missing native output {needle}: {}; outer_bytes={:?}",
                    self.connection_diagnostic("native output timeout"),
                    self.output,
                );
                assert!(
                    self.child.try_wait().unwrap().is_none(),
                    "runner stopped during manual I/O: {}",
                    self.connection_diagnostic("native output runner exit"),
                );
                std::thread::sleep(Duration::from_millis(5));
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
            let run = storage::get_run(&self.fixture.conn, self.fixture.run.run_id).unwrap();
            assert_eq!(run.status, RunStatus::Exited);
            assert_eq!(run.exit_code, Some(0));
            assert_eq!(
                run.cleanup_state,
                CleanupState::Complete,
                "{:?}",
                run.cleanup_diagnostics_json
            );
        }

        pub(crate) fn stop_for_disconnect(&mut self) {
            assert!(self.process.as_ref().unwrap().matches().unwrap());
            let pid = Pid::from_raw(i32::try_from(self.child.id()).unwrap());
            kill(pid, Signal::SIGSTOP).unwrap();
            self.stopped = true;
            let until = Instant::now() + Duration::from_secs(1);
            loop {
                match waitpid(pid, Some(WaitPidFlag::WUNTRACED | WaitPidFlag::WNOHANG)).unwrap() {
                    WaitStatus::Stopped(observed, Signal::SIGSTOP) => {
                        assert_eq!(observed, pid);
                        return;
                    }
                    WaitStatus::StillAlive => {}
                    other => panic!("unexpected owned runner state: {other:?}"),
                }
                assert!(Instant::now() < until, "owned runner did not stop");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        pub(crate) fn resume(&mut self) {
            assert!(self.process.as_ref().unwrap().matches().unwrap());
            kill(
                Pid::from_raw(i32::try_from(self.child.id()).unwrap()),
                Signal::SIGCONT,
            )
            .unwrap();
            self.stopped = false;
        }

        pub(crate) fn cleanup_recorded_native(&self) {
            let run = match storage::get_run(&self.fixture.conn, self.fixture.run.run_id) {
                Ok(run) => run,
                Err(cause) => {
                    eprintln!("owned fixture cleanup cannot inspect its run: {cause}");
                    return;
                }
            };
            let Some((pid, start_identity)) = run.child_pid.zip(run.child_start_identity) else {
                return;
            };
            let owned = ProcessIdentity {
                pid,
                start_identity,
            };
            match owned.matches() {
                Ok(true) => {
                    let raw = match i32::try_from(pid) {
                        Ok(raw) => raw,
                        Err(cause) => {
                            eprintln!("owned native fixture PID conversion failed: {cause}");
                            return;
                        }
                    };
                    if let Err(cause) = kill(Pid::from_raw(raw), Signal::SIGKILL) {
                        eprintln!("owned native fixture termination failed: {cause}");
                    }
                }
                Ok(false) => {}
                Err(cause) => eprintln!("owned native fixture identity is unconfirmed: {cause}"),
            }
        }
    }

    impl Drop for ServiceFixture {
        fn drop(&mut self) {
            self.creator.take();
            let raw_pid = match i32::try_from(self.child.id()) {
                Ok(pid) => pid,
                Err(cause) => {
                    eprintln!("owned runner PID conversion failed: {cause}");
                    self.cleanup_recorded_native();
                    return;
                }
            };
            let pid = Pid::from_raw(raw_pid);
            if self.stopped {
                if let Err(cause) = kill(pid, Signal::SIGCONT) {
                    eprintln!("owned runner resume failed during cleanup: {cause}");
                }
                self.stopped = false;
            }
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    self.cleanup_recorded_native();
                    return;
                }
                Ok(None) => {}
                Err(cause) => {
                    eprintln!("owned runner collection failed: {cause}");
                    self.cleanup_recorded_native();
                    return;
                }
            }
            if let Err(cause) = kill(pid, Signal::SIGTERM) {
                eprintln!("owned runner termination failed: {cause}");
            }
            let until = self
                .cleanup_deadline
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(5));
            match self.child.poll_until(until - Duration::from_secs(1)) {
                Ok(Some(_)) => {
                    self.cleanup_recorded_native();
                    return;
                }
                Ok(None) => {}
                Err(cause) => {
                    eprintln!("owned runner collection failed: {cause}");
                    self.cleanup_recorded_native();
                    return;
                }
            }
            self.cleanup_recorded_native();
            self.child.terminate_until(until);
        }
    }

    pub(crate) mod input_service {
        use crate::runtime::service::test_support::observation_services::private_write;
        use crate::runtime::service::test_support::*;
        use std::panic::AssertUnwindSafe;
        use std::panic::catch_unwind;
        use std::panic::resume_unwind;
        pub(crate) fn native(path: &Path) {
            install_panic_record(path.parent().unwrap(), "native");
            crate::runtime::service::test_support::input_service::native::run(path);
        }
        pub(crate) const NATIVE_ENV: &str = "CAFLEET_REVIEW_SERVICE_INPUT_NATIVE";
        pub(crate) const SCREEN: &[u8] = b"\x1b[2J\x1b[23;1HSynthetic state\r\nState end";
        /// A manual line that makes the native child show a detected permission form instead of
        /// journaling it; the next journaled line restores the composer screen.
        pub(crate) const FORM_LINE: &str = "show-permission-form";
        pub(crate) const FORM: &[u8] = b"\x1b[2J\x1b[19;1HSynthetic permission request\r\nOperation: write held.txt\r\n> Allow once\r\n  Deny once\r\nRequest form: synthetic-only\r\nSelection: ";
        /// A manual line that makes the native child show a composer holding a draft, which no
        /// composer rule matches; the next journaled line restores the composer screen.
        pub(crate) const DRAFT_LINE: &str = "show-composer-draft";
        pub(crate) const DRAFT: &[u8] =
            b"\x1b[2J\x1b[23;1HSynthetic draft: half-typed\r\nState end";
        /// Literal text that makes the native child show the detected permission form while the
        /// literal is still unsubmitted, once per native process, so the write stops mid-stage.
        pub(crate) const FORM_MID_WRITE: &str = "open-form-mid-write";
        pub(crate) const PANIC_RECORD_LIMIT: usize = 16 * 1024;
        pub(crate) const PANIC_DIRECTORY: &str = "service-input-panics";

        pub(crate) fn install_panic_record(directory: &Path, role: &'static str) {
            use std::os::unix::fs::OpenOptionsExt;
            use std::os::unix::fs::PermissionsExt;

            assert!(matches!(role, "native" | "runner"));
            let directory = directory.join(PANIC_DIRECTORY);
            assert_eq!(
                std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
                0o700,
            );
            let pid = std::process::id();
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(directory.join(format!("service-input-panic-{role}-{pid}.txt")))
                .unwrap();
            let record = std::sync::Mutex::new(Some(file));
            let prior = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                match record.lock() {
                    Ok(mut slot) => {
                        if let Some(mut file) = slot.take() {
                            let message = format!(
                                "role={role}; pid={pid}; location={:?}; panic={info}\n",
                                info.location(),
                            );
                            let bytes =
                                &message.as_bytes()[..message.len().min(PANIC_RECORD_LIMIT)];
                            if let Err(cause) = file.write_all(bytes).and_then(|()| file.flush()) {
                                eprintln!("owned {role} panic record failed: {cause}");
                            }
                        }
                    }
                    Err(cause) => eprintln!("owned {role} panic record lock failed: {cause}"),
                }
                prior(info);
            }));
        }

        pub(crate) fn panic_records(directory: &Path) -> std::io::Result<Vec<(String, String)>> {
            use std::os::unix::fs::PermissionsExt;

            let mut records = Vec::new();
            for entry in std::fs::read_dir(directory.join(PANIC_DIRECTORY))? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("service-input-panic-") {
                    continue;
                }
                let metadata = std::fs::symlink_metadata(entry.path())?;
                if records.len() >= 2
                    || !metadata.is_file()
                    || metadata.permissions().mode() & 0o777 != 0o600
                {
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidData,
                        "owned panic records require two private regular files at most",
                    ));
                }
                let mut bytes = Vec::new();
                File::open(entry.path())?
                    .take(u64::try_from(PANIC_RECORD_LIMIT + 1).unwrap())
                    .read_to_end(&mut bytes)?;
                if bytes.len() > PANIC_RECORD_LIMIT {
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidData,
                        "owned panic record exceeds its original limit",
                    ));
                }
                records.push((name, String::from_utf8_lossy(&bytes).into_owned()));
            }
            records.sort();
            Ok(records)
        }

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

        /// `detecting` adds the synthetic permission-form detector, so `FORM_LINE` opens a
        /// detected interaction and the run's coverage is tested.
        pub(crate) fn configure_with(
            fixture: &mut Fixture,
            spec: &mut SpawnSpec,
            until: Instant,
            detecting: bool,
        ) {
            use std::os::unix::fs::DirBuilderExt;

            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(fixture._dir.path().join(PANIC_DIRECTORY))
                .unwrap();
            let mut catalog = crate::coding_agent::catalog::test_support::synthetic_definitions();
            let permission_rule = catalog["codex"]["profile"]["rules"][0].clone();
            catalog["codex"]["screens"]["synthetic-service-submission"] =
                crate::coding_agent::catalog::test_support::fixture_at(
                    crate::coding_agent::catalog::test_support::VERSION,
                );
            let rule = &mut catalog["codex"]["profile"]["rules"][0];
            rule["id"] = json!("synthetic-service-composer");
            rule["observation"] = json!("composer_empty");
            rule["region"]["start_pattern"] = json!("^Synthetic state$");
            rule["region"]["end_pattern"] = json!("^State end$");
            rule["matchers"] = json!([{"id":"state","scope":"line","pattern":"^Synthetic state$"}]);
            rule["extract"] = json!({"operation":null,"choices":[]});
            rule["verified_noninteraction"] = json!(true);
            catalog["codex"]["profile"]["capabilities"] = json!({"detection":null,"answers":[],"composer":{
                "rule_ids":["synthetic-service-composer"],"fixture_ids":[crate::coding_agent::catalog::test_support::FIXTURE],
                "submission":{
                    "prompt":{"literal_framing":"plain","plain_literal_limit":null,"prefix_hex":"","submit_hex":"0d","fixture_ids":["synthetic-service-submission"]},
                    "exec":{"literal_framing":"plain","plain_literal_limit":null,"prefix_hex":"2120","submit_hex":"0d","fixture_ids":["synthetic-service-submission"]}
                }
            }});
            crate::coding_agent::catalog::test_support::add_synthetic_composer_text(
                &mut catalog,
                "codex",
            );
            let coverage = if detecting {
                let fixture_id = crate::coding_agent::catalog::test_support::FIXTURE;
                catalog["codex"]["profile"]["rules"]
                    .as_array_mut()
                    .unwrap()
                    .push(permission_rule);
                catalog["codex"]["profile"]["capabilities"]["detection"] =
                    json!({"rule_ids":["synthetic-permission"],"fixture_ids":[fixture_id]});
                "tested"
            } else {
                "unknown"
            };
            fixture.conn.execute("UPDATE member_runs SET native_version='0.0.1-synthetic',coverage=?2 WHERE run_id=?1",rusqlite::params![fixture.run.run_id, coverage]).unwrap();
            fixture.run = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
            let config = fixture._dir.path().join("service-input-native.json");
            private_write(
                &config,
                &serde_json::to_vec(&json!({
                    "database_url":format!("sqlite:///{}",fixture.conn.path().unwrap()),
                    "run_id":fixture.run.run_id,"expires_at_mono_ns":expiration(until)
                }))
                .unwrap(),
            );
            spec.argv = vec![
                std::env::current_exe().unwrap().to_str().unwrap().into(),
                "--exact".into(),
                crate::runtime::service::tests::control_service::service_child_path().into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
            ];
            spec.environment
                .push((NATIVE_ENV.into(), config.to_str().unwrap().into()));
            private_write(
                &fixture._dir.path().join("observation-services.json"),
                &serde_json::to_vec(&json!({"catalog":catalog,"input_stage_settle_ms":0})).unwrap(),
            );
        }

        pub(crate) struct Peer {
            pub(crate) stream: UnixStream,
            pub(crate) decoder: ControlDecoder,
        }
        impl Peer {
            pub(crate) fn connect(fixture: &ServiceFixture) -> Self {
                let stream = UnixStream::connect(&fixture._artifacts.paths.control_socket).unwrap();
                stream.set_nonblocking(true).unwrap();
                Self {
                    stream,
                    decoder: ControlDecoder::new(),
                }
            }
            pub(crate) fn send(&mut self, bytes: &[u8], until: Instant) {
                crate::runtime::test_support::write_fixture_bytes(&mut self.stream, bytes, until);
            }
            pub(crate) fn reply(&mut self, until: Instant) -> Value {
                loop {
                    assert!(Instant::now() < until, "original reply observation bound");
                    let mut bytes = [0; 4096];
                    match self.stream.read(&mut bytes) {
                        Ok(0) => {
                            self.decoder.finish().unwrap();
                            panic!("owned control disconnected before a complete reply");
                        }
                        Ok(count) => {
                            let mut frames = crate::runtime::control::test_support::feed_values(
                                &mut self.decoder,
                                &bytes[..count],
                            )
                            .unwrap();
                            if !frames.is_empty() {
                                assert_eq!(frames.len(), 1);
                                self.decoder.finish().unwrap();
                                return frames.remove(0);
                            }
                        }
                        Err(cause)
                            if matches!(
                                cause.kind(),
                                ErrorKind::WouldBlock | ErrorKind::Interrupted
                            ) =>
                        {
                            pause(until)
                        }
                        Err(cause) => panic!("owned control read: {cause}"),
                    }
                }
            }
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
        pub(crate) fn submission(reply: Value) -> SubmissionResult {
            assert!(
                reply.get("error").is_none(),
                "actual service submission: {reply}"
            );
            assert_eq!(reply["result"]["kind"], "submission", "{reply}");
            let result: SubmissionResult =
                serde_json::from_value(reply["result"]["submission"].clone()).unwrap();
            assert_eq!(result.status, SubmissionStatus::Accepted);
            assert_eq!(result.stage, SubmissionStage::Submitted);
            result
        }
        pub(crate) fn exchange(fixture: &ServiceFixture, value: &Value, until: Instant) -> Value {
            let mut peer = Peer::connect(fixture);
            peer.send(&encode_control_frame(value).unwrap(), until);
            peer.reply(until)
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
            let bytes = std::fs::read(
                fixture
                    .fixture
                    ._dir
                    .path()
                    .join("service-input-lines.jsonl"),
            )
            .unwrap();
            assert!(bytes.len() <= 65536);
            bytes
                .split_inclusive(|byte| *byte == b'\n')
                .filter(|line| line.ends_with(b"\n"))
                .map(|line| serde_json::from_slice(line).unwrap())
                .collect()
        }
        pub(crate) fn failure_diagnostic(fixture: &mut ServiceFixture, stage: &str) -> String {
            let flags = nix::fcntl::OFlag::from_bits_retain(
                nix::fcntl::fcntl(&fixture.master, nix::fcntl::FcntlArg::F_GETFL).unwrap(),
            );
            assert!(flags.contains(nix::fcntl::OFlag::O_NONBLOCK));
            let mut bytes = Vec::new();
            let outer_read = (&mut fixture.master)
                .take(64 * 1024)
                .read_to_end(&mut bytes);
            let prior =
                String::from_utf8_lossy(&fixture.output[..fixture.output.len().min(64 * 1024)])
                    .into_owned();
            let connection = fixture.connection_diagnostic(stage);
            format!(
                "{connection}; outer_read={outer_read:?}; outer_bytes={:?}; previous_outer_bytes={prior:?}",
                String::from_utf8_lossy(&bytes),
            )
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
                    "runner remains live while awaiting its native journal: {}",
                    failure_diagnostic(fixture, "native journal wait"),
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
        /// Waits until the runner observes a non-degraded screen with no open interaction and
        /// no pending observation work, which also holds on a run without composer verification.
        pub(crate) fn input_service_settled(fixture: &mut ServiceFixture, until: Instant) {
            loop {
                assert!(Instant::now() < until);
                let health = fixture.health();
                if health.observation.as_ref().is_some_and(|observation| {
                    !observation.degraded
                        && observation.eligibility
                            != InputEligibility::Hold(GateReason::Interaction)
                        && observation.pending_count == 0
                }) {
                    return;
                }
                pause(until);
            }
        }
        fn composer_ready(fixture: &mut ServiceFixture, until: Instant) {
            input_service_composer(fixture, until);
        }
        pub(crate) fn with_input_service(body: impl FnOnce(&mut ServiceFixture, Instant)) {
            with_configured_input_service(false, 0, body);
        }

        pub(crate) fn with_input_service_catalog(
            configure_catalog: impl FnOnce(&mut Value),
            body: impl FnOnce(&mut ServiceFixture, Instant),
        ) {
            with_configured_input_service_catalog(false, 0, configure_catalog, body);
        }

        pub(crate) fn with_detecting_input_service(
            body: impl FnOnce(&mut ServiceFixture, Instant),
        ) {
            with_configured_input_service(true, 0, body);
        }

        /// Runs a detecting input service whose body ends the run, which then exits with
        /// `exit_code`.
        pub(crate) fn with_detecting_input_service_exiting(
            exit_code: i32,
            body: impl FnOnce(&mut ServiceFixture, Instant),
        ) {
            with_configured_input_service(true, exit_code, body);
        }

        /// A sweeping input service whose catalog `configure_catalog` adjusts first.
        pub(crate) fn with_sweeping_input_service_catalog(
            lifetime: Duration,
            detecting: bool,
            configure_catalog: impl FnOnce(&mut Value),
            body: impl FnOnce(&mut ServiceFixture, Instant),
        ) {
            with_input_service_lifetime(
                lifetime,
                detecting,
                0,
                |config| {
                    config["preview_sweep"] = json!(true);
                    configure_catalog(&mut config["catalog"]);
                },
                input_service_settled,
                body,
            );
        }

        fn with_configured_input_service(
            detecting: bool,
            exit_code: i32,
            body: impl FnOnce(&mut ServiceFixture, Instant),
        ) {
            with_configured_input_service_catalog(detecting, exit_code, |_| {}, body);
        }

        fn with_configured_input_service_catalog(
            detecting: bool,
            exit_code: i32,
            configure_catalog: impl FnOnce(&mut Value),
            body: impl FnOnce(&mut ServiceFixture, Instant),
        ) {
            with_input_service_lifetime(
                Duration::from_secs(10),
                detecting,
                exit_code,
                |config| configure_catalog(&mut config["catalog"]),
                composer_ready,
                body,
            );
        }

        fn with_input_service_lifetime(
            lifetime: Duration,
            detecting: bool,
            exit_code: i32,
            configure: impl FnOnce(&mut Value),
            ready: impl FnOnce(&mut ServiceFixture, Instant),
            body: impl FnOnce(&mut ServiceFixture, Instant),
        ) {
            let until = Instant::now() + lifetime;
            let mut fixture = ServiceFixture::configured_until(false, until, |fixture, spec| {
                configure_with(fixture, spec, until, detecting);
                let path = fixture._dir.path().join("observation-services.json");
                let mut config: Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                configure(&mut config);
                std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
            });
            fixture.cleanup_deadline = Some(until);
            let primary = catch_unwind(AssertUnwindSafe(|| {
                fixture.start_running();
                ready(&mut fixture, until);
                body(&mut fixture, until);
            }));
            let cleanup = catch_unwind(AssertUnwindSafe(|| {
                if fixture.stopped {
                    fixture.resume();
                }
                manual(&mut fixture, b"finish\r", until);
                let status = fixture.child.poll_until(until).unwrap();
                if status.is_none() {
                    fixture.child.terminate_until(until);
                }
                assert_eq!(
                    status
                        .expect("owned service reaped under original deadline")
                        .code(),
                    Some(exit_code),
                    "owned service cleanup retains its original exit expectation: {}",
                    failure_diagnostic(&mut fixture, "service cleanup"),
                );
                let run =
                    storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
                assert_eq!(run.status, RunStatus::Exited);
                assert_eq!(
                    run.cleanup_state,
                    CleanupState::Complete,
                    "{:?}",
                    run.cleanup_diagnostics_json
                );
            }));
            if let Err(primary) = primary {
                if let Err(cleanup) = &cleanup {
                    eprintln!("service input cleanup also failed: {cleanup:?}");
                }
                resume_unwind(primary);
            }
            if let Err(cleanup) = cleanup {
                resume_unwind(cleanup);
            }
        }

        pub(crate) mod native {
            use crate::runtime::service::test_support::input_service::*;
            use nix::fcntl::FcntlArg;
            use nix::fcntl::OFlag;
            use nix::fcntl::fcntl;
            use nix::sys::termios::LocalFlags;
            use nix::sys::termios::SetArg;
            use nix::sys::termios::tcgetattr;
            use nix::sys::termios::tcsetattr;
            use std::fs::OpenOptions;
            use std::os::unix::fs::OpenOptionsExt;

            pub(crate) fn receipt_inputs(
                conn: &rusqlite::Connection,
                run_id: i64,
                expires: u64,
            ) -> rusqlite::Result<Vec<Value>> {
                loop {
                    assert!(
                        crate::time::Clock::monotonic_sample(&Clock)
                            .unwrap()
                            .monotonic_ns
                            < expires,
                        "original owned native lifetime"
                    );
                    let result = (|| {
                        let mut statement = conn.prepare("SELECT input_id,state FROM member_input_operations WHERE run_id=?1 ORDER BY input_id")?;
                        let rows = statement.query_map([run_id], |row| {
                Ok(json!({"input_id":row.get::<_,i64>(0)?,"state":row.get::<_,String>(1)?}))
            })?;
                        rows.collect::<rusqlite::Result<Vec<_>>>()
                    })();
                    match result {
                        Err(cause)
                            if matches!(
                                cause.sqlite_error_code(),
                                Some(
                                    rusqlite::ErrorCode::DatabaseBusy
                                        | rusqlite::ErrorCode::DatabaseLocked
                                )
                            ) =>
                        {
                            let now = crate::time::Clock::monotonic_sample(&Clock)
                                .unwrap()
                                .monotonic_ns;
                            assert!(now < expires, "original owned native lifetime");
                            std::thread::sleep(
                                Duration::from_millis(2).min(Duration::from_nanos(expires - now)),
                            );
                        }
                        result => return result,
                    }
                }
            }

            pub(crate) fn run(path: &Path) {
                let config: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                let directory = path.parent().unwrap();
                let expires = config["expires_at_mono_ns"].as_u64().unwrap();
                let run_id = config["run_id"].as_i64().unwrap();
                let conn = crate::db::connect(config["database_url"].as_str().unwrap()).unwrap();
                conn.busy_timeout(Duration::ZERO).unwrap();
                let stdin = std::io::stdin();
                let mut terminal = tcgetattr(&stdin).unwrap();
                terminal
                    .local_flags
                    .remove(LocalFlags::ECHO | LocalFlags::ICANON);
                tcsetattr(&stdin, SetArg::TCSANOW, &terminal).unwrap();
                let flags = OFlag::from_bits_retain(fcntl(&stdin, FcntlArg::F_GETFL).unwrap());
                fcntl(&stdin, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)).unwrap();
                let mut journal = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(directory.join("service-input-lines.jsonl"))
                    .unwrap();
                private_write(
                    &directory.join("service-input-native-identity.json"),
                    &serde_json::to_vec(&ProcessIdentity::current().unwrap()).unwrap(),
                );
                let mut output = std::io::stdout().lock();
                output.write_all(b"review-native-ready\r\n").unwrap();
                output.write_all(SCREEN).unwrap();
                output.flush().unwrap();
                let mut input = stdin.lock();
                let mut pending = Vec::new();
                let mut form_mid_write_shown = false;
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
                    let received = match input.read(&mut bytes) {
                        Ok(0) => return,
                        Ok(count) => {
                            pending.extend_from_slice(&bytes[..count]);
                            true
                        }
                        Err(cause)
                            if matches!(
                                cause.kind(),
                                ErrorKind::WouldBlock | ErrorKind::Interrupted
                            ) =>
                        {
                            false
                        }
                        Err(cause) => panic!("owned synthetic native input: {cause}"),
                    };
                    assert!(pending.len() <= 65536);
                    if received
                        && composer_shown
                        && let Some(echo) = composer_echo(&pending)
                    {
                        output.write_all(&echo).unwrap();
                        output.flush().unwrap();
                    }
                    if !form_mid_write_shown
                        && !pending.contains(&b'\n')
                        && pending
                            .windows(FORM_MID_WRITE.len())
                            .any(|window| window == FORM_MID_WRITE.as_bytes())
                    {
                        form_mid_write_shown = true;
                        composer_shown = false;
                        output.write_all(FORM).unwrap();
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
                        if line == DRAFT_LINE {
                            composer_shown = false;
                            output.write_all(DRAFT).unwrap();
                            output.flush().unwrap();
                            continue;
                        }
                        let inputs = receipt_inputs(&conn, run_id, expires).unwrap();
                        journal
                            .write_all(
                                &serde_json::to_vec(&json!({"line":line,"inputs":inputs})).unwrap(),
                            )
                            .unwrap();
                        journal.write_all(b"\n").unwrap();
                        journal.sync_all().unwrap();
                        output
                            .write_all(format!("review-answer={line}\r\n").as_bytes())
                            .unwrap();
                        output.write_all(SCREEN).unwrap();
                        output.flush().unwrap();
                        composer_shown = true;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }

            /// The synthetic composer painting the unsubmitted line, or nothing while no
            /// printable text is pending; paste markers and a leading Escape are not text.
            fn composer_echo(pending: &[u8]) -> Option<Vec<u8>> {
                if pending.contains(&b'\n') {
                    return None;
                }
                let mut text = pending.to_vec();
                for marker in [b"\x1b[200~".as_slice(), b"\x1b[201~"] {
                    while let Some(at) = text
                        .windows(marker.len())
                        .position(|window| window == marker)
                    {
                        text.drain(at..at + marker.len());
                    }
                }
                let text: Vec<u8> = text
                    .into_iter()
                    .skip_while(|byte| *byte == 0x1b)
                    .filter(|byte| !byte.is_ascii_control())
                    .collect();
                (!text.is_empty()).then(|| {
                    crate::coding_agent::catalog::test_support::synthetic_composer_echo(
                        &String::from_utf8_lossy(&text),
                    )
                })
            }
        }
    }

    pub(crate) mod observation_services {
        use crate::error::CafleetError;
        use crate::runtime::service::test_support::*;
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;

        pub(crate) fn synthetic(
            fixture: &mut crate::runtime::test_support::Fixture,
            spec: &mut crate::runtime::SpawnSpec,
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
            let definitions = crate::coding_agent::catalog::test_support::synthetic_definitions();
            private_write(
                &fixture._dir.path().join("observation-services.json"),
                &serde_json::to_vec(&json!({"catalog":definitions})).unwrap(),
            );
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
                if matches!(boundary, WriterBoundary::Flush)
                    && self.directory.join("fail-flush").exists()
                {
                    return Err(CafleetError::DatabaseBusy(
                        "owned synthetic flush busy".into(),
                    ));
                }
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
            let value: Value = serde_json::from_slice(&std::fs::read(config).map_err(io_error)?)
                .map_err(io_error)?;
            let catalog = crate::coding_agent::catalog::test_support::load(&value["catalog"])?;
            private_write(&config.parent().unwrap().join("config-selected.json"),&serde_json::to_vec(&json!({"configuration":config,"sha256":sha256_hex(&std::fs::read(config).map_err(io_error)?)})).map_err(io_error)?);
            let diagnostics = crate::runtime::diagnostics::RunnerDiagnostics::default();
            if let Some(seeded) = value.get("seed_diagnostics") {
                let stamp = crate::time::Clock::wall_stamp(&crate::time::SystemClock);
                for index in 0..seeded.as_u64().expect("seed_diagnostics is an entry count") {
                    diagnostics.record(
                        crate::broker::runtime::RunnerDiagnosticSource::QueueHousekeeping,
                        &format!("label: seeded {index:02}"),
                        &stamp,
                    );
                }
            }
            let services = crate::runtime::service::RunnerDependencies {
                catalog: Box::leak(Box::new(catalog)),
                clock: Arc::new(crate::time::SystemClock),
                diagnostics,
                writer_hooks: Arc::new(Hooks {
                    directory: config.parent().unwrap().to_path_buf(),
                }),
                capture: None,
                observation_hooks: crate::runtime::service::test_support::injected_failures::hooks(
                    &value,
                    config.parent().unwrap(),
                )?,
                input_stage_settle_override: value.get("input_stage_settle_ms").map(|settle| {
                    Duration::from_millis(settle.as_u64().expect("input settle in milliseconds"))
                }),
                preview_sweep: match value.get("preview_sweep") {
                    None => false,
                    Some(enabled) => enabled.as_bool().expect("preview_sweep is a boolean"),
                },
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
            let mut client = fixture.connect("observation status");
            let reply = client
                .exchange(&fixture.request("health", fixture.prepared.as_ref().unwrap()))
                .unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            reply["result"].clone()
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
            let bundled = crate::coding_agent::ProfileCatalog::bundled()
                .capabilities(crate::coding_agent::CodingAgent::Codex);
            fixture
                .conn
                .execute(
                    "UPDATE member_runs SET coverage=?1 WHERE run_id=?2",
                    rusqlite::params![bundled.detection.as_str(), fixture.run.run_id],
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
        use crate::runtime::service::test_support::observation_services::synthetic;
        use crate::runtime::service::test_support::*;
        use crate::runtime::writer::test_support::wait_until_within;
        use std::sync::Arc;
        use std::sync::OnceLock;

        pub(crate) const CANARY: &str = "private-observation-fault-canary";

        pub(crate) struct Hooks {
            pub(crate) site: ObservationPhase,
            pub(crate) operation: ObservationOperation,
            pub(crate) directory: std::path::PathBuf,
            pub(crate) buffered_tail: Option<BufferedTail>,
        }

        pub(crate) struct BufferedTail {
            pub(crate) database_url: String,
            pub(crate) run_id: i64,
            pub(crate) deadline: OnceLock<Instant>,
        }

        impl BufferedTail {
            pub(crate) fn synchronize(&self, directory: &Path) -> Result<(), CafleetError> {
                let deadline = *self
                    .deadline
                    .get()
                    .expect("original service child deadline precedes the actual Parser operation");
                check_deadline(Instant::now(), deadline)?;
                ensure(
                    directory.join("buffered-tail-written").exists(),
                    "successful real native write precedes parse-after-exit Parser operation",
                )?;
                private_write(
                    &directory.join("buffered-tail-parser-entered"),
                    b"actual nonempty PTY read under original child deadline",
                );
                let mut conn = crate::db::connect(&self.database_url)?;
                let run = with_database_deadline(&mut conn, deadline, |conn| {
                    storage::get_run(conn, self.run_id)
                })?;
                let child = ProcessIdentity {
                    pid: run
                        .child_pid
                        .ok_or_else(|| error("original native child PID required"))?,
                    start_identity: run
                        .child_start_identity
                        .ok_or_else(|| error("original native child generation required"))?,
                };
                let current = ProcessIdentity::read(child.pid)?;
                ensure(
                    current.is_none(),
                    "PtySession reaps the actual native child before selected Parser entry",
                )?;
                private_write(
                    &directory.join("buffered-tail-native-terminated"),
                    &serde_json::to_vec(&child).map_err(io_error)?,
                );
                private_write(
                    &directory.join("buffered-tail-parser-native.json"),
                    &serde_json::to_vec(&json!({"pinned":child,"current":current}))
                        .map_err(io_error)?,
                );
                loop {
                    let count = with_database_deadline(&mut conn, deadline, |conn| {
                        conn.query_row("SELECT COUNT(*) FROM member_runtime_events WHERE run_id=?1 AND kind='runner_exited'", [self.run_id], |row| row.get::<_, i64>(0)).map_err(io_error)
                    })?;
                    if count == 1 {
                        break;
                    }
                    ensure(count == 0, "one original terminal event required")?;
                    check_deadline(Instant::now(), deadline)?;
                    std::thread::sleep(
                        Duration::from_millis(2)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
                private_write(
            &directory.join("buffered-tail-post-fence-parser"),
            b"actual nonempty Parser operation after durable runner_exited under original deadline",
        );
                Ok(())
            }
        }
        impl ObservationHooks for Hooks {
            fn order_shutdown_parsing_after_native_exit(&self, deadline: Instant) -> bool {
                let Some(tail) = &self.buffered_tail else {
                    return false;
                };
                check_deadline(Instant::now(), deadline)
                    .expect("live original service child deadline");
                tail.deadline
                    .set(deadline)
                    .expect("one original shutdown child deadline");
                private_write(&self.directory.join("buffered-tail-order-selected.json"), &serde_json::to_vec(&json!({"run_id":tail.run_id,"remaining_ns":deadline.saturating_duration_since(Instant::now()).as_nanos()})).unwrap());
                true
            }
            fn before(
                &self,
                site: ObservationPhase,
                operation: ObservationOperation,
            ) -> Result<(), CafleetError> {
                if site != self.site || operation != self.operation {
                    return Ok(());
                }
                let arm = self.directory.join("observation-fault-armed");
                if !arm.try_exists().map_err(io_error)? {
                    return Ok(());
                }
                if let Some(tail) = &self.buffered_tail
                    && let Err(cause) = tail.synchronize(&self.directory)
                {
                    private_write(
                        &self.directory.join("buffered-tail-gate-error"),
                        cause.message().as_bytes(),
                    );
                    panic!("owned buffered-tail prerequisite failed: {cause}");
                }
                std::fs::remove_file(arm).map_err(io_error)?;
                private_write(
                    &self.directory.join("observation-fault-fired"),
                    format!("{site:?}/{operation:?}").as_bytes(),
                );
                Err(error(CANARY))
            }
        }
        pub(crate) fn hooks(
            value: &Value,
            directory: &Path,
        ) -> Result<Option<Arc<dyn ObservationHooks>>, CafleetError> {
            let Some(selected) = value.get("observation_fault") else {
                return Ok(None);
            };
            let site = match selected["site"].as_str() {
                Some("child_output") => ObservationPhase::ChildOutput,
                Some("quiet_timer") => ObservationPhase::QuietTimer,
                Some("resize") => ObservationPhase::Resize,
                Some("shutdown_drain") => ObservationPhase::ShutdownDrain,
                _ => return Err(error("owned observation fault site required")),
            };
            let operation = match selected["operation"].as_str() {
                Some("parser") => ObservationOperation::Parser,
                Some("detector") => ObservationOperation::Detector,
                _ => return Err(error("owned observation fault operation required")),
            };
            Ok(Some(Arc::new(Hooks {
                site,
                operation,
                directory: directory.to_path_buf(),
                buffered_tail: value.get("buffered_tail").map(|tail| BufferedTail {
                    database_url: tail["database_url"]
                        .as_str()
                        .expect("owned buffered-tail database")
                        .into(),
                    run_id: tail["run_id"].as_i64().expect("owned buffered-tail run"),
                    deadline: OnceLock::new(),
                }),
            })))
        }
        pub(crate) fn configure(
            fixture: &mut Fixture,
            spec: &mut SpawnSpec,
            site: &str,
            operation: &str,
        ) {
            synthetic(fixture, spec);
            let path = fixture._dir.path().join("observation-services.json");
            let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            config["observation_fault"] = json!({"site":site,"operation":operation});
            std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
        }
        pub(crate) fn arm(fixture: &ServiceFixture) {
            private_write(
                &fixture.fixture._dir.path().join("observation-fault-armed"),
                b"owned one-shot fault",
            );
        }
        pub(crate) fn assert_fired(fixture: &ServiceFixture, expected: &str) {
            let path = fixture.fixture._dir.path().join("observation-fault-fired");
            wait_until_within(Duration::from_secs(30), || path.exists());
            assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
            assert!(
                !fixture
                    .fixture
                    ._dir
                    .path()
                    .join("observation-fault-armed")
                    .exists()
            );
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
            assert_eq!(status["observation"]["eligibility"]["state"], "hold");
            assert!(status["observation"]["gap_count"].as_u64().unwrap() > 0);
            if let Some(diagnostic) = status["observation"]["diagnostic"].as_str() {
                assert_eq!(diagnostic, expected_diagnostic);
            }
            fixture.assert_manual_io();
            assert_durable_gap(fixture);
        }
        pub(crate) fn install_trap(spec: &SpawnSpec, command: &str) {
            let script = Path::new(&spec.argv[0]);
            let body = std::fs::read_to_string(script).unwrap();
            let (prefix, suffix) = body
                .split_once("while IFS=")
                .expect("owned synthetic input loop");
            std::fs::write(
                script,
                format!("{prefix}trap '{command}' TERM\nwhile IFS={suffix}"),
            )
            .unwrap();
        }
        pub(crate) fn shutdown_reply(fixture: &mut ServiceFixture) -> ShutdownOutcome {
            let mut wire = fixture.connect("observation fault shutdown");
            let reply = wire
                .exchange(&fixture.request("shutdown", fixture.prepared.as_ref().unwrap()))
                .unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            serde_json::from_value(reply["result"].clone()).unwrap()
        }
    }

    /// The runtime scenario harness: the runner's transport, observation, event writer and input
    /// coordinator over a scripted native child, fake terminal and temporary database, driven in
    /// the runner loop's turn order on one virtual [`TestClock`].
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
        use crate::coding_agent::ProfileCatalog;
        use crate::coding_agent::catalog::LiteralFraming;
        use crate::db::test_support::FaultPlan;
        use crate::error::CafleetError;
        use crate::runtime::service::InputTurnIo;
        use crate::runtime::service::InputTurnOutcome;
        use crate::runtime::service::InputTurns;
        use crate::runtime::service::SystemRequestTokens;
        use crate::runtime::service::input_deadline;
        use crate::runtime::service::tick_sleep;
        use crate::runtime::test_support::Fixture;
        use crate::runtime::transport::test_support::FakeDisplay;
        use crate::runtime::transport::test_support::FakeInput;
        use crate::runtime::writer::WriterBoundary;
        use crate::runtime::writer::WriterHooks;
        use crate::runtime::writer::test_support::WriterFixture;
        use crate::runtime::writer::test_support::YieldingClock;
        use crate::runtime::*;
        use crate::time::Clock;
        use crate::time::test_support::TestClock;

        /// Every scenario's shutdown unit, so a storage deadline lies 400 ms of virtual time out.
        const SHUTDOWN_UNIT: Duration = Duration::from_millis(100);
        /// The real-time bound on waiting for the event writer's thread.
        const WRITER_WAIT: Duration = Duration::from_secs(10);
        const TURN_LIMIT: usize = 100_000;

        /// One scripted step of a scenario.
        #[derive(Clone, Copy, Debug)]
        pub(crate) enum Step {
            /// The native child draws the bundled fixture screen with this id.
            Screen(&'static str),
            /// The human types these bytes into the outer terminal.
            Type(&'static [u8]),
            /// Runner turns until the virtual clock has advanced by at least this much.
            Run(Duration),
            /// A control client submits this prompt under the operation key.
            Prompt {
                key: &'static str,
                literal: &'static str,
            },
            /// A control client submits this exec under the operation key.
            Exec {
                key: &'static str,
                literal: &'static str,
            },
            /// A control client reconciles the uncertain receipt of the operation key as
            /// submitted.
            Reconcile(&'static str),
            /// The Director sends the member a message with this body.
            Message(&'static str),
            /// The Director sends the member a message the member has already consumed.
            Consumed(&'static str),
            /// Another writer takes the member's pane input lock.
            HoldPane,
            ReleasePane,
            Arm(FaultPlan),
            /// Every event writer persist fails with a transient busy cause while set.
            FailPersist(bool),
        }

        /// A scenario as data: the native screen the child starts on, the screen it redraws after
        /// each submit key, the screen it draws once the bytes written to it contain a marker,
        /// the steps, and the runtime event kinds the run records, in order.
        pub(crate) struct Scenario {
            pub(crate) name: &'static str,
            pub(crate) screen: &'static str,
            pub(crate) redraw: Option<&'static str>,
            pub(crate) interrupt: Option<Interrupt>,
            pub(crate) steps: &'static [Step],
            pub(crate) events: &'static [&'static str],
        }

        /// The native child draws `screen` once, as soon as the bytes written to it contain
        /// `marker`.
        #[derive(Clone, Copy)]
        pub(crate) struct Interrupt {
            pub(crate) marker: &'static str,
            pub(crate) screen: &'static str,
        }

        impl Scenario {
            /// Runs every step and asserts the recorded event kinds, returning the finished runner
            /// for further row and byte assertions.
            pub(crate) fn run(&self) -> Runner {
                self.run_with(|_| {})
            }

            /// Like [`Scenario::run`], with `configure` applied to the started runner first.
            pub(crate) fn run_with(&self, configure: impl FnOnce(&mut Runner)) -> Runner {
                let mut runner = Runner::new(self.screen, self.redraw);
                runner.child.interrupt = self.interrupt.map(|interrupt| {
                    (
                        interrupt.marker.as_bytes().to_vec(),
                        screen_bytes(interrupt.screen),
                    )
                });
                configure(&mut runner);
                runner.settle();
                for step in self.steps {
                    runner.step(*step);
                }
                runner.settle();
                assert_eq!(
                    runner.event_kinds(),
                    self.events,
                    "{}: delivery results {:?}, child received {:?}",
                    self.name,
                    runner.payloads("input_delivery_result"),
                    String::from_utf8_lossy(&runner.child.written)
                );
                runner
            }
        }

        #[derive(Default)]
        struct ScenarioWriterHooks {
            fail_persist: std::sync::atomic::AtomicBool,
        }

        impl WriterHooks for ScenarioWriterHooks {
            fn before(
                &self,
                boundary: WriterBoundary,
                _: &crate::runtime::writer::StepBound,
            ) -> Result<()> {
                if matches!(boundary, WriterBoundary::Persist)
                    && self.fail_persist.load(std::sync::atomic::Ordering::Acquire)
                {
                    return Err(CafleetError::DatabaseBusy("scenario persist busy".into()));
                }
                Ok(())
            }
        }

        /// The native child behind the PTY: it draws queued screens, records every byte the
        /// runner writes to it, paints the text written since the last submit key into its
        /// composer, and draws the `redraw` screen after each write that ends with its submit
        /// key.
        pub(crate) struct NativeChild {
            screens: FakeInput,
            pub(crate) written: Vec<u8>,
            pub(crate) write_limit: Option<usize>,
            pub(crate) before_next_write: Option<Box<dyn FnOnce() -> io::Result<()>>>,
            redraw: Option<(Vec<u8>, Vec<u8>)>,
            interrupt: Option<(Vec<u8>, Vec<u8>)>,
            painter: Option<crate::coding_agent::catalog::test_support::ComposerPainter>,
            typed: Vec<u8>,
            /// Whether the runner's input coordinator, rather than the human, is writing.
            programmatic: bool,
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
                let mut text = bytes.to_vec();
                for marker in [b"\x1b[200~".as_slice(), b"\x1b[201~"] {
                    while let Some(at) = text
                        .windows(marker.len())
                        .position(|window| window == marker)
                    {
                        text.drain(at..at + marker.len());
                    }
                }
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
            fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if let Some(before) = self.before_next_write.take() {
                    before()?;
                }
                let bytes = &bytes[..self.write_limit.map_or(bytes.len(), |n| n.min(bytes.len()))];
                if bytes.is_empty() {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                self.written.extend_from_slice(bytes);
                if self.interrupt.as_ref().is_some_and(|(marker, _)| {
                    self.written
                        .windows(marker.len())
                        .any(|window| window == marker.as_slice())
                }) {
                    let (_, screen) = self.interrupt.take().expect("the armed interrupt");
                    self.screens.chunks.push_back(screen);
                } else if let Some((submit, screen)) = &self.redraw
                    && self.written.ends_with(submit)
                {
                    self.typed.clear();
                    self.screens.chunks.push_back(screen.clone());
                } else {
                    self.echo(bytes);
                }
                Ok(bytes.len())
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

        struct NativeScreen {
            backend: CodingAgent,
            version: String,
            size: TerminalSize,
        }

        fn native_screen(id: &str) -> NativeScreen {
            let (backend, file) = crate::coding_agent::catalog::test_support::bundled_file(id);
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

        /// The runner I/O the production input turns drive: the scenario's fake terminal,
        /// scripted child and observation, with no termination, resize or native exit.
        struct ScenarioIo<'a> {
            clock: &'a TestClock,
            controller: &'a mut ObservationController,
            writer: &'a EventWriter,
            transport: &'a mut Transport,
            human: &'a mut FakeInput,
            child: &'a mut NativeChild,
            display: &'a mut FakeDisplay,
            drain_probe: &'a mut Option<DrainProbe>,
        }

        #[derive(Default)]
        pub(crate) struct DrainProbe {
            pub(crate) fail: bool,
            pub(crate) deadlines: Vec<Instant>,
        }

        impl InputTurnIo for ScenarioIo<'_> {
            fn clock(&self) -> &dyn Clock {
                self.clock
            }
            fn controller(&self) -> &ObservationController {
                self.controller
            }
            fn quiesce(
                &mut self,
                coordinator: &mut InputCoordinator,
                deadline: Instant,
            ) -> std::result::Result<InputDrain, InputFailure> {
                if let Some(probe) = self.drain_probe.as_mut() {
                    probe.deadlines.push(deadline);
                    if probe.fail {
                        return Err(InputContext::default().failure(CafleetError::DeadlineExceeded));
                    }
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
                    .advance(conn, self.transport, self.child, self.controller, deadline)
                    .map_err(CafleetError::from);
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
            fn observe_exit(
                &mut self,
                _: &mut InputCoordinator,
                _: &mut rusqlite::Connection,
            ) -> Result<Option<ShutdownDeadlines>> {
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
            pub(crate) drain_probe: Option<DrainProbe>,
            pub(crate) replies: Vec<std::result::Result<InputControlReply, CafleetError>>,
            pub(crate) held_pane: Option<crate::pane_lock::PaneLock>,
            writer_hooks: Arc<ScenarioWriterHooks>,
            turns: InputTurns,
            /// How a synthetic runner's child paints written text.
            paint: Option<Rc<Cell<Paint>>>,
            tracks_real_time: bool,
            finished: bool,
        }

        /// How the synthetic child paints the text written since the last submit key.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Paint {
            /// The whole text in its composer row above `State end`.
            Whole,
            /// Its first twenty scalars on the last screen row, which closes the composer.
            Clipped,
            /// Other text in a whole composer.
            Contradicting,
            /// Plain output with no composer.
            Unrelated,
            /// The empty composer.
            Empty,
        }

        pub(crate) const SYNTHETIC_EMPTY: &[u8] = b"\x1b[2J\x1b[23;1HSynthetic state\r\nState end";

        fn synthetic_paint(paint: Paint, typed: &str) -> Vec<u8> {
            use crate::coding_agent::catalog::test_support::synthetic_composer_echo;
            use crate::coding_agent::catalog::test_support::synthetic_composer_line;
            match paint {
                Paint::Whole => synthetic_composer_echo(typed),
                Paint::Clipped => {
                    let shown = typed.chars().take(20).collect::<String>();
                    format!("\x1b[2J\x1b[24;1H{}", synthetic_composer_line(&shown)).into_bytes()
                }
                Paint::Contradicting => format!(
                    "\x1b[2J\x1b[23;1H{}\r\nState end",
                    synthetic_composer_line("an unrelated draft")
                )
                .into_bytes(),
                Paint::Unrelated => b"\x1b[2J\x1b[1;1Hunrelated output".to_vec(),
                Paint::Empty => SYNTHETIC_EMPTY.to_vec(),
            }
        }

        impl Runner {
            /// A started run of the backend and version that recorded `screen`, at its size, with
            /// the child showing `screen`.
            pub(crate) fn new(screen: &str, redraw: Option<&str>) -> Self {
                Self::with_clock_lead(screen, redraw, crate::runtime::test_support::VIRTUAL_LEAD)
            }

            pub(crate) fn with_clock_lead(
                screen: &str,
                redraw: Option<&str>,
                clock_lead: Duration,
            ) -> Self {
                let native = native_screen(screen);
                let painter: Option<crate::coding_agent::catalog::test_support::ComposerPainter> =
                    if native.backend == CodingAgent::Codex {
                        let size = native.size;
                        Some(Box::new(move |typed| codex_composer_frame(size, typed)))
                    } else {
                        crate::coding_agent::catalog::test_support::native_composer_painter(
                            native.backend,
                            native.size,
                            &screen_bytes(screen),
                        )
                    };
                Self::build(
                    ProfileCatalog::bundled(),
                    native,
                    screen_bytes(screen),
                    painter,
                    redraw.map(screen_bytes),
                    clock_lead,
                )
            }

            /// A started run of the synthetic codex composer at 24x80 on its empty screen,
            /// whose child paints written text as `paint` currently says and shows the empty
            /// composer again after each submit key.
            pub(crate) fn synthetic(paint: Rc<Cell<Paint>>) -> Self {
                Self::synthetic_with(paint, |_| {})
            }

            pub(crate) fn unverified(interrupt: Option<&str>) -> Self {
                let catalog = crate::coding_agent::catalog::test_support::load(
                    &crate::coding_agent::catalog::test_support::synthetic_definitions(),
                )
                .unwrap();
                let native = NativeScreen {
                    backend: CodingAgent::Codex,
                    version: crate::coding_agent::catalog::test_support::VERSION.into(),
                    size: TerminalSize { rows: 24, cols: 80 },
                };
                let mut runner = Self::build(
                    &catalog,
                    native,
                    SYNTHETIC_EMPTY.to_vec(),
                    None,
                    None,
                    crate::runtime::test_support::VIRTUAL_LEAD,
                );
                runner.child.interrupt = interrupt.map(|marker| {
                    (
                        marker.as_bytes().to_vec(),
                        crate::runtime::service::test_support::input_service::FORM.to_vec(),
                    )
                });
                runner
            }

            pub(crate) fn clear_synthetic_screen(&mut self) {
                self.child.draw(SYNTHETIC_EMPTY.to_vec());
            }

            /// [`Runner::synthetic`] with its composer capability adjusted by `change`.
            pub(crate) fn synthetic_with(
                paint: Rc<Cell<Paint>>,
                change: impl FnOnce(&mut serde_json::Value),
            ) -> Self {
                let mut definition =
                    crate::coding_agent::catalog::test_support::definition(Some("0d"), Some("0d"));
                change(&mut definition["codex"]["profile"]["capabilities"]["composer"]);
                let catalog =
                    crate::coding_agent::catalog::test_support::load(&definition).unwrap();
                let native = NativeScreen {
                    backend: CodingAgent::Codex,
                    version: crate::coding_agent::catalog::test_support::VERSION.into(),
                    size: TerminalSize { rows: 24, cols: 80 },
                };
                let mut runner = Self::build(
                    &catalog,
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

            /// Switches the synthetic child to `paint` and repaints the text written since the
            /// last submit key.
            pub(crate) fn repaint(&mut self, paint: Paint) {
                self.paint
                    .as_ref()
                    .expect("a synthetic runner repaints")
                    .set(paint);
                let typed = String::from_utf8_lossy(&self.child.typed).into_owned();
                self.child.draw(synthetic_paint(paint, &typed));
            }

            fn build(
                catalog: &ProfileCatalog,
                native: NativeScreen,
                screen: Vec<u8>,
                painter: Option<crate::coding_agent::catalog::test_support::ComposerPainter>,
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
                let coverage = catalog.capabilities(native.backend).detection;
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
                let mut controller = ObservationController::new(&fixture.run, catalog).unwrap();
                let writer_hooks = Arc::new(ScenarioWriterHooks::default());
                let writer = EventWriter::start_with_hooks(
                    format!("sqlite:///{}", fixture.conn.path().unwrap()),
                    fixture.run.clone(),
                    lock.clone(),
                    Arc::new(YieldingClock(clock.clone())),
                    writer_hooks.clone(),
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
                let transport = Transport::new(
                    native.size,
                    TransportLimits {
                        input_bytes: 65536,
                        display_bytes: 262144,
                        bytes_per_tick: 16384,
                    },
                    clock.clone(),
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
                        catalog: catalog.clone(),
                        token_source: Box::new(SystemRequestTokens),
                        clock: clock.clone(),
                        stage_settle_override: None,
                        hooks: crate::runtime::input::test_support::default_input_hooks(),
                    },
                    clock.now() + Duration::from_secs(10),
                )
                .unwrap();
                let redraw = redraw.map(|bytes| {
                    let plan = catalog
                        .composer_plan(native.backend, ComposerOperation::Prompt)
                        .expect("a redraw after submit needs the profile's prompt plan");
                    let submit = plan
                        .stages("x", LiteralFraming::Plain)
                        .unwrap()
                        .into_iter()
                        .last()
                        .expect("a prompt plan ends with its submit key");
                    (submit, bytes)
                });
                let mut child = NativeChild {
                    screens: FakeInput::default(),
                    written: Vec::new(),
                    write_limit: None,
                    before_next_write: None,
                    redraw,
                    interrupt: None,
                    painter,
                    typed: Vec::new(),
                    programmatic: false,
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
                    drain_probe: None,
                    replies: Vec::new(),
                    held_pane: None,
                    writer_hooks,
                    turns: InputTurns::new(),
                    paint: None,
                    tracks_real_time: clock_lead.is_zero(),
                    finished: false,
                }
            }

            pub(crate) fn step(&mut self, step: Step) {
                match step {
                    Step::Screen(id) => self.child.draw(screen_bytes(id)),
                    Step::Type(bytes) => {
                        assert!(!bytes.is_empty(), "an empty read is end of file");
                        self.human.chunks.push_back(bytes.to_vec());
                    }
                    Step::Run(duration) => self.run_for(duration),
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
                    Step::Consumed(body) => {
                        let message = self.send(body);
                        self.fixture
                            .conn
                            .execute(
                                "UPDATE messages SET status_state='completed' WHERE message_id=?1",
                                [message.message_id],
                            )
                            .unwrap();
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
                            crate::pane_lock::PaneLock::try_acquire(&url, &placement)
                                .unwrap()
                                .expect("the member's pane input lock is free"),
                        );
                    }
                    Step::ReleasePane => {
                        self.held_pane.take().expect("a held pane lock");
                    }
                    Step::Arm(plan) => plan.arm(&mut self.fixture.conn),
                    Step::FailPersist(failing) => self
                        .writer_hooks
                        .fail_persist
                        .store(failing, std::sync::atomic::Ordering::Release),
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
                let until = self.clock.elapsed() + duration;
                for _ in 0..TURN_LIMIT {
                    if self.clock.elapsed() >= until {
                        return;
                    }
                    self.skip_idle_turns(self.clock.now() + (until - self.clock.elapsed()));
                    self.turn();
                }
                panic!("{duration:?} of virtual time passes within {TURN_LIMIT} turns");
            }

            /// One runner loop turn of a started runner: the transport tick and observation poll,
            /// the production input turns, then the loop's idle sleep.
            pub(crate) fn turn(&mut self) {
                self.try_turn().unwrap();
            }

            pub(crate) fn try_turn(&mut self) -> Result<()> {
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
                    drain_probe: &mut self.drain_probe,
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
                let pause = tick_sleep(
                    &progress,
                    self.controller.status().next_deadline,
                    clock.now(),
                );
                if !pause.is_zero() {
                    clock.sleep(pause);
                }
                Ok(())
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
                    .wakes(now)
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

            /// Waits in real time until the writer has persisted every accepted event or reported
            /// a failure, so each turn observes a settled sink.
            fn await_writer(&self) {
                let until = Instant::now() + WRITER_WAIT;
                loop {
                    let status = self.writer.status();
                    if status.pending_count == 0 || status.diagnostic.is_some() {
                        return;
                    }
                    assert!(
                        Instant::now() < until,
                        "the event writer settles: {status:?}"
                    );
                    std::thread::yield_now();
                }
            }

            /// Admits a control request the way the runner serves an input client.
            pub(crate) fn submit(&mut self, operation: InputControlOperation) {
                self.catch_up_to_real_time();
                let expires = self.clock.now() + Duration::from_secs(30);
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

            fn send(&mut self, body: &str) -> crate::broker::MessageRecord {
                let run = &self.fixture.run;
                let (director, member) = (run.director_member_id, run.member_id);
                crate::broker::send_message(&mut self.fixture.conn, director, member, body).unwrap()
            }

            /// The preview line the sweep types for the message with this body.
            pub(crate) fn preview_line(&self, body: &str) -> String {
                let message = self.message(body);
                crate::runtime::preview::canonical_preview_line(&message)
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

            /// How many times the child received `text`.
            pub(crate) fn typed(&self, text: &str) -> usize {
                String::from_utf8_lossy(&self.child.written)
                    .matches(text)
                    .count()
            }

            /// The byte offset of the first `text` the child received.
            pub(crate) fn typed_at(&self, text: &str) -> usize {
                String::from_utf8_lossy(&self.child.written)
                    .find(text)
                    .unwrap_or_else(|| panic!("the child received {text:?}"))
            }

            pub(crate) fn notified(&self, body: &str) -> bool {
                self.fixture
                    .conn
                    .query_row(
                        "SELECT notified_at IS NOT NULL FROM messages WHERE text=?1",
                        [body],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            /// The message's `status_state`, and whether its `status_timestamp` is its
            /// `notified_at`, as a consuming stamp sets it.
            pub(crate) fn status(&self, body: &str) -> (String, bool) {
                self.fixture
                    .conn
                    .query_row(
                        "SELECT status_state, status_timestamp IS notified_at FROM messages WHERE text=?1",
                        [body],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .unwrap()
            }

            /// The messages the run's member polls now, consuming them.
            pub(crate) fn poll(&self) -> Vec<crate::broker::MessageRecord> {
                crate::broker::messaging::poll_messages(
                    &self.fixture.conn,
                    self.fixture.run.member_id,
                )
                .unwrap()
            }

            pub(crate) fn typings(&self, body: &str) -> i64 {
                self.fixture
                    .conn
                    .query_row(
                        "SELECT preview_typings FROM messages WHERE text=?1",
                        [body],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            pub(crate) fn set_typings(&self, body: &str, typings: i64) {
                self.fixture
                    .conn
                    .execute(
                        "UPDATE messages SET preview_typings=?2 WHERE text=?1",
                        rusqlite::params![body, typings],
                    )
                    .unwrap();
            }

            /// Consumes every message pending for the member, as its `message poll` does.
            pub(crate) fn poll_all(&self) {
                self.fixture
                    .conn
                    .execute(
                        "UPDATE messages SET status_state='completed' WHERE to_member_id=?1",
                        [self.fixture.run.member_id],
                    )
                    .unwrap();
            }

            /// Switches how the synthetic child paints text it receives from now on.
            pub(crate) fn set_paint(&self, paint: Paint) {
                self.paint
                    .as_ref()
                    .expect("a synthetic runner paints")
                    .set(paint);
            }

            pub(crate) fn parked_until(&self, body: &str) -> Option<String> {
                self.fixture
                    .conn
                    .query_row(
                        "SELECT preview_parked_until FROM messages WHERE text=?1",
                        [body],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            /// Sets the message's `preview_parked_until` `offset` from the wall clock, as
            /// another runner's park leaves it.
            pub(crate) fn park_elsewhere(&self, body: &str, offset: jiff::SignedDuration) {
                self.fixture
                    .conn
                    .execute(
                        "UPDATE messages SET preview_parked_until=?2 WHERE text=?1",
                        rusqlite::params![
                            body,
                            crate::time::format_utc(
                                self.clock.wall_now().checked_add(offset).unwrap()
                            )
                        ],
                    )
                    .unwrap();
            }

            /// The cause kinds of the delivery results that name the message with this body.
            pub(crate) fn result_causes(&self, body: &str) -> Vec<Option<String>> {
                let message_id = self.message(body).message_id;
                self.payloads("input_delivery_result")
                    .into_iter()
                    .filter(|payload| payload["message_id"] == message_id)
                    .map(|payload| payload["cause"]["kind"].as_str().map(str::to_owned))
                    .collect()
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

            pub(crate) fn event_kinds(&self) -> Vec<String> {
                self.fixture
                    .conn
                    .prepare(
                        "SELECT kind FROM member_runtime_events WHERE run_id=?1 ORDER BY event_seq",
                    )
                    .unwrap()
                    .query_map([self.fixture.run.run_id], |row| row.get(0))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap()
            }

            /// When the run-wide sweep backoff next allows a sweep, once a failed attempt armed it.
            pub(crate) fn sweep_backoff_until(&self) -> Option<Instant> {
                self.turns.preview_sweep.backoff_until
            }

            pub(crate) fn eligibility(&self) -> InputEligibility {
                self.controller.health(&self.writer).eligibility
            }

            /// Stops the writer at the shutdown storage deadline and returns its unsaved
            /// `(pending, gap)` counts; a writer that cannot persist is abandoned at that deadline.
            pub(crate) fn finish(&mut self) -> (u64, u64) {
                self.finished = true;
                self.await_writer();
                let until = ShutdownDeadlines::starting_now(self.clock.as_ref()).storage_deadline();
                self.writer.begin_shutdown(until);
                if self.writer.status().pending_count > 0 {
                    self.clock
                        .advance(until.saturating_duration_since(self.clock.now()));
                }
                self.writer.finish(until)
            }
        }

        impl Drop for Runner {
            fn drop(&mut self) {
                if !self.finished && !std::thread::panicking() {
                    self.finish();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::Shutdown;
    use std::panic::AssertUnwindSafe;
    use std::panic::catch_unwind;
    use std::panic::resume_unwind;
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
                crate::runtime::service::test_support::input_service::native(Path::new(&config));
                std::process::exit(0);
            }
            let Some(descriptor) = std::env::var_os(DESCRIPTOR_ENV) else {
                return;
            };
            if let Some(configured) = std::env::var_os(SERVICES_ENV) {
                let directory = Path::new(&configured).parent().unwrap();
                if directory.join("service-input-native.json").exists() {
                    crate::runtime::service::test_support::input_service::install_panic_record(
                        directory, "runner",
                    );
                }
            }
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
        fn control_health_reports_the_native_output_sequence() {
            let mut fixture = ServiceFixture::new(false);
            fixture.start_running();
            fixture.read_until("review-native-ready\r\n");
            let record = fixture._artifacts.paths.run_dir.join(HEALTH_SNAPSHOTS);
            let health_sequence = |fixture: &mut ServiceFixture| {
                std::fs::write(&record, b"pending").unwrap();
                let sequence = fixture.health().output_seq;
                assert_eq!(std::fs::read_to_string(&record).unwrap(), "0");
                sequence
            };
            let initial_sequence = health_sequence(&mut fixture);
            let initial_bytes = fixture.output.len();
            fixture.assert_manual_io();
            fixture.read_until("review-answer=literal '$x' `bytes`\r\n");
            let new_bytes = u64::try_from(fixture.output.len() - initial_bytes).unwrap();
            assert!(new_bytes > 0);
            let sequence = initial_sequence + new_bytes;
            assert_eq!(health_sequence(&mut fixture), sequence);
            assert_eq!(health_sequence(&mut fixture), sequence);
            fixture.finish();
        }

        #[test]
        fn control_client_exchanges_health_over_the_private_runner_socket() {
            let mut fixture = ServiceFixture::new(false);
            let started = fixture.start_running();
            let run = storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
            let health = crate::runtime::control::probe_health(
                &run,
                Instant::now() + Duration::from_secs(2),
                &crate::time::SystemClock,
            )
            .unwrap();
            assert_eq!(health.child, Some(started.child));
            fixture.finish();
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
        fn control_invalid_protocol_versions_leave_the_running_child_available() {
            let mut fixture = ServiceFixture::new(false);
            let started = fixture.start_running();
            for version in [None, Some(json!(2)), Some(json!("1")), Some(json!(1.0))] {
                let mut request = fixture.request("health", fixture.prepared.as_ref().unwrap());
                if let Some(version) = version {
                    request["protocol_version"] = version;
                } else {
                    request.as_object_mut().unwrap().remove("protocol_version");
                }
                let mut client = fixture.connect("invalid protocol");
                assert_rejected(&client.exchange(&request));
                assert_eq!(fixture.health().child, Some(started.child.clone()));
            }
            for stale in ["nonce", "epoch"] {
                let mut identity = fixture.prepared.as_ref().unwrap().clone();
                if stale == "nonce" {
                    identity.launch_nonce = "b".repeat(64);
                } else {
                    identity.owner_epoch += 1;
                }
                let mut request = fixture.request("start", &identity);
                request["pane_id"] = json!("%9");
                let mut client = fixture.connect("stale start");
                assert_rejected(&client.exchange(&request));
                assert_eq!(
                    fixture.health().child,
                    Some(started.child.clone()),
                    "{stale}"
                );
            }
            assert_rejected(&fixture.start());
            assert_eq!(fixture.health().child, Some(started.child));
            fixture.assert_manual_io();
            fixture.finish();
        }

        #[test]
        fn control_noncreator_start_is_isolated_before_and_after_spawn() {
            let mut fixture = ServiceFixture::new(false);
            fixture.prepare();
            fixture.publish();
            let mut request = fixture.request("start", fixture.prepared.as_ref().unwrap());
            request["pane_id"] = json!("%9");
            let mut noncreator = fixture.connect("noncreator before start");
            assert_rejected(&noncreator.exchange(&request));
            assert_eq!(fixture.health().child, None);
            let reply = fixture.start().unwrap();
            assert!(reply.get("error").is_none(), "{reply}");
            let started: Started = serde_json::from_value(reply["result"].clone()).unwrap();
            fixture.read_until("review-native-ready");
            let mut second = fixture.connect("noncreator after start");
            assert_rejected(&second.exchange(&request));
            assert_eq!(fixture.health().child, Some(started.child));
            fixture.assert_manual_io();
            fixture.finish();
        }

        #[test]
        fn control_disconnected_reply_preserves_health_and_manual_io() {
            let mut fixture = ServiceFixture::new(false);
            let started = fixture.start_running();
            fixture.stop_for_disconnect();
            let mut disconnected = fixture.connect("disconnected health peer");
            disconnected
                .0
                .write_all(&wire_frame(
                    &fixture.request("health", fixture.prepared.as_ref().unwrap()),
                ))
                .unwrap();
            disconnected.0.shutdown(Shutdown::Both).unwrap();
            drop(disconnected);
            fixture.resume();
            assert_eq!(fixture.health().child, Some(started.child));
            fixture.assert_manual_io();
            fixture.finish();
        }

        #[test]
        fn control_creator_disconnect_before_start_exits_without_spawning() {
            let mut fixture = ServiceFixture::new(false);
            fixture.prepare();
            drop(fixture.creator.take());
            assert_eq!(fixture.wait().code(), Some(1));
            let run = storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
            assert_eq!(run.child_pid, None);
            assert_eq!(run.status, RunStatus::Failed);
            assert!(run.ended_at.is_some());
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
                    assert_shutdown_diagnostics(&fixture.fixture.conn, &run);
                }
                assert!(!fixture._artifacts.paths.descriptor.exists());
                assert!(
                    RunLock::acquire_released(&fixture.fixture.conn, &run.owner())
                        .unwrap()
                        .is_some()
                );
            }
        }

        fn assert_shutdown_diagnostics(conn: &rusqlite::Connection, run: &RunRecord) {
            let outcome: Vec<String> =
                serde_json::from_value(run.cleanup_diagnostics_json.clone().unwrap()).unwrap();
            assert!(!outcome.is_empty(), "the failed start reports its cause");
            let rows: Vec<(String, i64)> = conn
                .prepare("SELECT message,count FROM member_runner_diagnostics WHERE run_id=?1 AND source='shutdown' ORDER BY diagnostic_id")
                .unwrap()
                .query_map([run.run_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            for diagnostic in &outcome {
                let sanitized = crate::broker::runtime::diagnostic_text(diagnostic);
                assert!(
                    rows.iter()
                        .any(|(message, count)| message.contains(&sanitized) && *count > 0),
                    "{diagnostic:?} has a shutdown row: {rows:?}"
                );
            }
        }

        const SEEDED: u64 = 40;

        fn seeded_unflushable(
            fixture: &mut crate::runtime::test_support::Fixture,
            spec: &mut crate::runtime::SpawnSpec,
        ) {
            crate::runtime::service::test_support::observation_services::synthetic(fixture, spec);
            let path = fixture._dir.path().join("observation-services.json");
            let mut config: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            config["seed_diagnostics"] = serde_json::json!(SEEDED);
            std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
            crate::runtime::service::test_support::observation_services::private_write(
                &fixture._dir.path().join("fail-flush"),
                b"owned test gate",
            );
        }

        #[test]
        fn control_shutdown_writes_still_buffered_diagnostics_and_the_overflow_row() {
            let mut fixture = ServiceFixture::configured(false, seeded_unflushable);
            fixture.prepare();
            fixture.publish();
            fixture.fixture.conn.execute_batch("CREATE TRIGGER reject_review_running BEFORE UPDATE OF status ON member_runs WHEN NEW.status='running' BEGIN SELECT RAISE(ABORT,'fixture running persistence blocked'); END").unwrap();
            assert_rejected(&fixture.start());
            assert_eq!(fixture.wait().code(), Some(1));
            let run_id = fixture.fixture.run.run_id;
            let rows: Vec<(String, String, i64)> = fixture
                .fixture
                .conn
                .prepare("SELECT source,message,count FROM member_runner_diagnostics WHERE run_id=?1 ORDER BY diagnostic_id")
                .unwrap()
                .query_map([run_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let seeded = |index: u64| format!("label: seeded {index:02}");
            assert!(
                rows.iter()
                    .any(|(source, message, _)| source == "queue_housekeeping"
                        && *message == seeded(SEEDED - 1)),
                "the newest buffered entry is written at shutdown: {rows:?}"
            );
            for evicted in 0..8 {
                assert!(
                    !rows
                        .iter()
                        .any(|(_, message, _)| *message == seeded(evicted)),
                    "seeded entry {evicted} was evicted from the 32-entry buffer: {rows:?}"
                );
            }
            let overflow: Vec<u64> = rows
                .iter()
                .filter(|(source, _, _)| source == "event_writer")
                .filter_map(|(_, message, _)| {
                    message
                        .strip_prefix("diagnostic buffer overflow: ")?
                        .strip_suffix(" entries dropped")?
                        .parse()
                        .ok()
                })
                .collect();
            let [dropped] = overflow.as_slice() else {
                panic!("one overflow row: {rows:?}");
            };
            assert!(*dropped >= 8, "{rows:?}");
            assert!(
                rows.iter().any(|(source, _, _)| source == "shutdown"),
                "the outcome diagnostics are written alongside: {rows:?}"
            );
            assert!(rows.len() <= 256);
        }
    }

    mod input_service {
        use crate::runtime::service::test_support::input_service::*;
        use crate::runtime::service::tests::*;
        #[test]
        fn service_input_socket_submission_persists_typed_outcome_and_matching_key_never_replays() {
            with_input_service(|fixture, until| {
                let key = "prompt:service:single";
                let literal = "socket prompt λ";
                let value = request(
                    fixture,
                    key,
                    literal,
                    InputKind::Prompt,
                    until.min(Instant::now() + Duration::from_secs(3)),
                );
                let result = submission(exchange(fixture, &value, until));
                let id = result.input_id.expect("actual durable service input ID");
                let row = storage::get_input(&fixture.fixture.conn, id).unwrap();
                assert_eq!(row.state, InputState::Accepted);
                assert_eq!(row.operation_key, key);
                wait_input_service_record(fixture, literal, until);
                let replay = submission(exchange(fixture, &value, until));
                assert_eq!(replay.input_id, Some(id));
                input_service_barrier(fixture, until);
                assert_eq!(
                    input_service_records(fixture)
                        .iter()
                        .filter(|record| record["line"] == literal)
                        .count(),
                    1
                );
                assert_eq!(storage::get_input(&fixture.fixture.conn, id).unwrap(), row);
                let received = input_service_records(fixture)
                    .into_iter()
                    .find(|record| record["line"] == literal)
                    .unwrap();
                assert!(
                    received["inputs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|input| input["input_id"] == id)
                );
            });
        }

        #[test]
        fn service_input_queued_expiration_keeps_manual_progress_and_uses_fresh_output_for_exec() {
            with_input_service(|fixture, until| {
                let before = input_service_composer(fixture, until).output_seq;
                let expires = Instant::now() + Duration::from_millis(800);
                let value = request(
                    fixture,
                    "exec:service:expired",
                    "expired command",
                    InputKind::Exec,
                    expires,
                );
                let frame = encode_control_frame(&value).unwrap();
                let mut queued = Peer::connect(fixture);
                queued.send(&frame[..4], until);
                manual(fixture, b"manual progress\r", until);
                wait_input_service_record(fixture, "manual progress", expires.min(until));
                let observed = loop {
                    let sample = input_service_composer(fixture, expires.min(until));
                    if sample.output_seq > before {
                        break sample;
                    }
                    pause(expires.min(until));
                };
                while Instant::now() <= expires {
                    pause(until);
                }
                queued.send(&frame[4..], until);
                let rejected = queued.reply(until);
                assert!(
                    rejected["error"]
                        .as_str()
                        .is_some_and(|message| message.contains("deadline")),
                    "{rejected}"
                );
                let repeated = exchange(fixture, &value, until);
                assert!(
                    repeated["error"]
                        .as_str()
                        .is_some_and(|message| message.contains("deadline")),
                    "{repeated}"
                );
                assert!(
                    storage::find_input(
                        &fixture.fixture.conn,
                        fixture.fixture.run.run_id,
                        "exec:service:expired"
                    )
                    .unwrap()
                    .is_none()
                );
                let fresh = request(
                    fixture,
                    "exec:service:fresh",
                    "queued command λ",
                    InputKind::Exec,
                    until.min(Instant::now() + Duration::from_secs(3)),
                );
                let reply = submission(exchange(fixture, &fresh, until));
                assert!(reply.output_seq.unwrap() >= observed.output_seq);
                wait_input_service_record(fixture, "! queued command λ", until);
                input_service_barrier(fixture, until);
                assert_eq!(
                    input_service_records(fixture)
                        .iter()
                        .map(|record| record["line"].as_str().unwrap().to_owned())
                        .collect::<Vec<_>>(),
                    ["manual progress", "! queued command λ", "barrier"]
                );
            });
        }

        #[test]
        fn service_input_expired_unreserved_attempt_releases_pending_work_for_a_fresh_key() {
            const EXPIRATION_TOLERANCE: Duration = Duration::from_millis(100);

            with_input_service(|fixture, until| {
                input_service_composer(fixture, until);
                let journal: String = fixture
                    .fixture
                    .conn
                    .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(journal, "wal");
                let blocker = crate::db::connect(&format!(
                    "sqlite:///{}",
                    fixture.fixture.conn.path().unwrap()
                ))
                .unwrap();
                blocker.busy_timeout(Duration::ZERO).unwrap();
                blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
                assert!(!blocker.is_autocommit());
                let expired_key = "prompt:service:reservation-expired";
                let expires = Instant::now() + Duration::from_millis(400);
                assert!(expires < until);
                let expired = request(
                    fixture,
                    expired_key,
                    "expired reservation must stay unwritten",
                    InputKind::Prompt,
                    expires,
                );
                let started = Instant::now();
                let failure = exchange(fixture, &expired, until);
                let returned = Instant::now();
                let elapsed = returned.duration_since(started);
                assert!(!blocker.is_autocommit());
                assert!(
                    returned >= expires - EXPIRATION_TOLERANCE
                        && returned <= expires + EXPIRATION_TOLERANCE,
                    "original expiration bounds the SQL wait with conservative conversion and scheduling tolerance: elapsed={elapsed:?}; returned={returned:?}; expires={expires:?}"
                );
                assert!(
                    failure["error"]
                        .as_str()
                        .is_some_and(|message| message.contains("deadline")
                            || message.contains("database is locked")),
                    "{failure}"
                );
                assert!(
                    storage::find_input(
                        &fixture.fixture.conn,
                        fixture.fixture.run.run_id,
                        expired_key
                    )
                    .unwrap()
                    .is_none()
                );
                assert!(input_service_records(fixture).is_empty());
                blocker.execute_batch("ROLLBACK").unwrap();
                assert!(blocker.is_autocommit());
                input_service_composer(fixture, until);
                let fresh_key = "prompt:service:after-expired-reservation";
                let literal = "fresh after expired reservation";
                let fresh = request(
                    fixture,
                    fresh_key,
                    literal,
                    InputKind::Prompt,
                    until.min(Instant::now() + Duration::from_secs(3)),
                );
                let reply = exchange(fixture, &fresh, until);
                let accepted = submission(reply);
                let row =
                    storage::get_input(&fixture.fixture.conn, accepted.input_id.unwrap()).unwrap();
                assert_eq!(row.operation_key, fresh_key);
                assert_eq!(row.state, InputState::Accepted);
                wait_input_service_record(fixture, literal, until);
                input_service_barrier(fixture, until);
                assert_eq!(
                    input_service_records(fixture)
                        .iter()
                        .map(|record| record["line"].as_str().unwrap().to_owned())
                        .collect::<Vec<_>>(),
                    [literal, "barrier"]
                );
                assert!(
                    storage::find_input(
                        &fixture.fixture.conn,
                        fixture.fixture.run.run_id,
                        expired_key
                    )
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
                let value = request(
                    fixture,
                    key,
                    literal,
                    InputKind::Prompt,
                    until.min(Instant::now() + Duration::from_secs(3)),
                );
                let attempt = catch_unwind(AssertUnwindSafe(|| exchange(fixture, &value, until)));
                let removed = fixture
                    .fixture
                    .conn
                    .execute_batch("DROP TRIGGER owned_input_accept_failure");
                let reply = match attempt {
                    Ok(reply) => {
                        removed.unwrap();
                        reply
                    }
                    Err(primary) => {
                        if let Err(cleanup) = removed {
                            eprintln!("owned SQL trigger removal also failed: {cleanup}");
                        }
                        resume_unwind(primary);
                    }
                };
                let cause = reply["error"]
                    .as_str()
                    .expect("actual Accepted-persistence failure envelope");
                assert!(cause.contains("owned accepted update failure"), "{reply}");
                assert!(
                    !cause.contains(literal),
                    "safe identities replace literal payloads in errors"
                );
                let original =
                    storage::find_input(&fixture.fixture.conn, fixture.fixture.run.run_id, key)
                        .unwrap()
                        .expect("independent durable reservation after the actual write");
                assert_eq!(original.run_id, fixture.fixture.run.run_id);
                assert_eq!(original.operation_key, key);
                assert_eq!(original.state, InputState::Uncertain);
                assert_eq!(original.stop_cause, Some(StopCause::WriteFailed));
                wait_input_service_record(fixture, literal, until);
                let history = exchange(fixture, &value, until);
                assert!(history.get("error").is_none(), "{history}");
                assert_eq!(history["result"]["kind"], "submission");
                let retained: SubmissionResult =
                    serde_json::from_value(history["result"]["submission"].clone()).unwrap();
                assert_eq!(retained.input_id, Some(original.input_id));
                assert_eq!(retained.status, SubmissionStatus::Uncertain);
                assert_eq!(retained.stage, SubmissionStage::Submitted);
                input_service_barrier(fixture, until);
                let count = input_service_records(fixture)
                    .iter()
                    .filter(|record| record["line"] == literal)
                    .count();
                assert_eq!(count, 1);
                assert_eq!(
                    storage::get_input(&fixture.fixture.conn, original.input_id).unwrap(),
                    original
                );
                assert!(
                    cause.contains(&format!("input_id={}", original.input_id))
                        && cause.contains(&format!("run_id={}", original.run_id))
                        && cause.contains(&format!(
                            "operation_key={}",
                            serde_json::to_string(&original.operation_key).unwrap()
                        )),
                    "actual bookkeeping failure retains the independently observed safe input identities: {cause}"
                );
            });
        }

        fn queue_behind_the_form(fixture: &mut ServiceFixture, until: Instant) -> i64 {
            let run = storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
            manual(fixture, format!("{FORM_LINE}\r").as_bytes(), until);
            loop {
                assert!(Instant::now() < until, "the detected interaction opens");
                let health = NativeInputHost.health(&run, until).unwrap();
                let observation = health.observation.as_ref().unwrap();
                if observation.eligibility == InputEligibility::Hold(GateReason::Interaction)
                    && observation.pending_count == 0
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let value = request(
                fixture,
                "prompt:service:stopped",
                "queued at shutdown",
                InputKind::Prompt,
                until.min(Instant::now() + Duration::from_secs(3)),
            );
            let reply = exchange(fixture, &value, until);
            assert!(reply.get("error").is_none(), "{reply}");
            let result: SubmissionResult =
                serde_json::from_value(reply["result"]["submission"].clone()).unwrap();
            assert_eq!(result.status, SubmissionStatus::Queued);
            assert_eq!(result.stage, SubmissionStage::ZeroBytes);
            result.input_id.expect("queued work has a durable input ID")
        }

        /// The run's result events for `input_id` and its exit event, in event order.
        fn results_then_exit(
            fixture: &ServiceFixture,
            input_id: i64,
        ) -> Vec<(String, Option<String>)> {
            fixture
                .fixture
                .conn
                .prepare(
                    "SELECT kind,json_extract(payload_json,'$.delivery.reason') FROM member_runtime_events WHERE run_id=?1 AND (kind='runner_exited' OR (kind='input_delivery_result' AND json_extract(payload_json,'$.input_id')=?2)) ORDER BY event_seq",
                )
                .unwrap()
                .query_map(
                    rusqlite::params![fixture.fixture.run.run_id, input_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }

        fn assert_stopped_result_before_exit(fixture: &ServiceFixture, input_id: i64) {
            assert_eq!(
                results_then_exit(fixture, input_id),
                [
                    (
                        "input_delivery_result".to_owned(),
                        Some("runner_stopped".to_owned())
                    ),
                    ("runner_exited".to_owned(), None),
                ]
            );
            let input = storage::get_input(&fixture.fixture.conn, input_id).unwrap();
            assert_eq!(input.disposition, Some(InputDisposition::NotSubmitted));
            assert_eq!(input.delivery_reason.as_deref(), Some("runner_stopped"));
            assert_eq!(input.stop_cause, None);
            let published_cause: Option<String> = fixture
                .fixture
                .conn
                .query_row(
                    "SELECT json_extract(payload_json,'$.cause') FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_result' AND json_extract(payload_json,'$.input_id')=?2",
                    rusqlite::params![fixture.fixture.run.run_id, input_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                published_cause, None,
                "a not-submitted result publishes no uncertain cause"
            );
            let run = storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
            assert_eq!(run.status, RunStatus::Exited);
            assert_eq!(
                run.cleanup_state,
                CleanupState::Complete,
                "{:?}",
                run.cleanup_diagnostics_json
            );
        }

        #[test]
        fn service_native_exit_publishes_queued_results_as_runner_stopped_before_runner_exited() {
            with_detecting_input_service(|fixture, until| {
                let id = queue_behind_the_form(fixture, until);
                manual(fixture, b"finish\r", until);
                assert_eq!(fixture.wait().code(), Some(0));
                assert_stopped_result_before_exit(fixture, id);
            });
        }

        #[test]
        fn service_shutdown_publishes_queued_results_as_runner_stopped_before_runner_exited() {
            with_detecting_input_service_exiting(143, |fixture, until| {
                let id = queue_behind_the_form(fixture, until);
                let outcome =
                    crate::runtime::service::test_support::injected_failures::shutdown_reply(
                        fixture,
                    );
                assert_eq!(
                    outcome.cleanup_state,
                    CleanupState::Complete,
                    "{:?}",
                    outcome.diagnostics
                );
                assert_eq!(
                    fixture.wait().code(),
                    Some(143),
                    "the terminated native exit is preserved"
                );
                assert_stopped_result_before_exit(fixture, id);
            });
        }
    }

    mod preview_sweep {
        use crate::broker::MessageRecord;
        use crate::runtime::service::SweepBackoff;
        use crate::runtime::service::test_support::input_service::*;
        use crate::runtime::service::tests::*;

        #[test]
        fn the_run_wide_backoff_starts_at_one_second_doubles_to_thirty_and_resets() {
            let mut backoff = SweepBackoff::default();
            assert_eq!(backoff.delay(), Duration::ZERO);
            let mut delays = Vec::new();
            for _ in 0..8 {
                backoff.transient();
                delays.push(backoff.delay().as_secs());
            }
            assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30]);
            backoff.reset();
            assert_eq!(backoff.delay(), Duration::ZERO);
            backoff.transient();
            assert_eq!(backoff.delay(), Duration::from_secs(1));
        }

        #[test]
        fn the_sweep_interval_is_one_second() {
            assert_eq!(
                crate::runtime::service::PREVIEW_SWEEP_INTERVAL,
                Duration::from_secs(1)
            );
        }

        /// Longer than two sweep intervals, so a sweep that could deliver would have done so.
        const SWEEP_WINDOW: Duration = Duration::from_millis(2500);

        fn send(fixture: &mut ServiceFixture, body: &str) -> MessageRecord {
            let run = &fixture.fixture.run;
            let (director, member) = (run.director_member_id, run.member_id);
            crate::broker::send_message(&mut fixture.fixture.conn, director, member, body).unwrap()
        }

        fn fallback_line(message: &MessageRecord) -> String {
            crate::runtime::preview::fallback_preview_line(
                &crate::runtime::preview::canonical_preview_line(message),
            )
        }

        fn notified_at(fixture: &ServiceFixture, message_id: i64) -> Option<String> {
            fixture
                .fixture
                .conn
                .query_row(
                    "SELECT notified_at FROM messages WHERE message_id=?1",
                    [message_id],
                    |row| row.get(0),
                )
                .unwrap()
        }

        fn lines(fixture: &ServiceFixture) -> Vec<String> {
            input_service_records(fixture)
                .iter()
                .map(|record| record["line"].as_str().unwrap().to_owned())
                .collect()
        }

        fn wait_for(until: Instant, what: &str, mut done: impl FnMut() -> bool) {
            while !done() {
                assert!(Instant::now() < until, "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// Types `barrier` and waits for its journal line, which also carries any literal the
        /// native child still holds unsubmitted; the child then restores the empty composer.
        fn clear_with_barrier(fixture: &mut ServiceFixture, until: Instant) {
            manual(fixture, b"barrier\r", until);
            wait_for(until, "the barrier line is journaled", || {
                lines(fixture)
                    .iter()
                    .any(|typed| typed.ends_with("barrier"))
            });
            input_service_settled(fixture, until);
        }

        fn submit(
            fixture: &ServiceFixture,
            key: &str,
            literal: &str,
            kind: InputKind,
            until: Instant,
        ) -> (SubmissionResult, Value) {
            let value = request(fixture, key, literal, kind, until);
            let reply = exchange(fixture, &value, until);
            assert!(reply.get("error").is_none(), "{reply}");
            let result = serde_json::from_value(reply["result"]["submission"].clone()).unwrap();
            (result, reply)
        }

        fn reconcile(fixture: &ServiceFixture, input_id: i64, until: Instant) {
            let value = json!({"protocol_version":1,"kind":"receipt",
                "identity":fixture.prepared.as_ref().unwrap(),"expires_at_mono_ns":expiration(until),
                "action":"reconcile","input_id":input_id,"expected_state":"uncertain",
                "disposition":"submitted","evidence_ref":"audit:pane-shows-the-input"});
            let reply = exchange(fixture, &value, until);
            assert!(reply.get("error").is_none(), "{reply}");
        }

        fn without_composer_verification(catalog: &mut Value) {
            catalog["codex"]["profile"]["capabilities"]["composer"] = Value::Null;
        }

        #[test]
        fn an_unverified_run_stamps_an_uncertain_preview_before_publishing_it_and_never_retypes_it()
        {
            use crate::runtime::service::test_support::scenario::{Runner, Step};

            const BODY: &str = FORM_MID_WRITE;
            let mut runner = Runner::unverified(Some(FORM_MID_WRITE));
            runner
                .fixture
                .conn
                .execute_batch(
                    "CREATE TRIGGER require_preview_stamp BEFORE UPDATE OF payload_json ON member_runtime_events
                 WHEN NEW.kind = 'input_delivery_result' AND (
                     SELECT notified_at FROM messages
                     WHERE message_id = json_extract(NEW.payload_json, '$.message_id')
                 ) IS NULL
                 BEGIN SELECT RAISE(ABORT, 'preview result requires an existing stamp'); END;",
                )
                .unwrap();
            runner.settle();
            runner.step(Step::Message(BODY));
            runner.run_for(SWEEP_WINDOW);
            assert!(
                runner.notified(BODY),
                "the stamp precedes the published result"
            );
            assert_eq!(
                runner.status(BODY),
                ("input_required".into(), false),
                "a run without composer verification never consumes"
            );
            let results = runner.payloads("input_delivery_result");
            assert_eq!(results.len(), 1);
            assert_eq!(results[0]["message_id"], runner.message(BODY).message_id);
            assert_eq!(results[0]["input_id"], Value::Null);
            assert_eq!(results[0]["delivery"]["status"], "uncertain");
            runner.clear_synthetic_screen();
            runner.run_for(SWEEP_WINDOW);
            assert_eq!(
                runner.typed(&crate::runtime::preview::fallback_preview_line(
                    &runner.preview_line(BODY)
                )),
                1
            );
            assert_eq!(runner.typings(BODY), 1);
            assert_eq!(runner.payloads("input_delivery_result"), results);
            runner.finish();
        }

        /// Stops a prompt mid-write with a detected form, clears the form, then checks that
        /// neither a queued exec nor a sweep preview writes a byte until the prompt is
        /// reconciled.
        fn uncertain_prompt_stops_the_fifo_and_the_sweep(
            fixture: &mut ServiceFixture,
            until: Instant,
        ) {
            let (stopped, stopped_reply) = submit(
                fixture,
                "prompt:stopped-mid-write",
                &format!("stopped prompt {FORM_MID_WRITE}"),
                InputKind::Prompt,
                until.min(Instant::now() + Duration::from_secs(10)),
            );
            assert_eq!(
                stopped.status,
                SubmissionStatus::Uncertain,
                "{stopped_reply}"
            );
            clear_with_barrier(fixture, until);
            let (queued, queued_reply) = submit(
                fixture,
                "exec:behind-the-uncertain-prompt",
                "printf behind",
                InputKind::Exec,
                until.min(Instant::now() + Duration::from_secs(10)),
            );
            assert_eq!(queued.status, SubmissionStatus::Queued, "{queued_reply}");
            let message = send(fixture, "preview behind the uncertain prompt");
            std::thread::sleep(SWEEP_WINDOW);
            let before = lines(fixture);
            assert_eq!(
                before.len(),
                1,
                "only the stopped prompt's line: {before:?}"
            );
            assert_eq!(notified_at(fixture, message.message_id), None);
            reconcile(
                fixture,
                stopped.input_id.expect("the stopped prompt has a receipt"),
                until,
            );
            wait_for(until, "the queued exec and the preview drain", || {
                let typed = lines(fixture);
                typed.iter().any(|typed| typed.ends_with("printf behind"))
                    && typed
                        .iter()
                        .any(|typed| typed.contains(&fallback_line(&message)))
            });
            let typed = lines(fixture);
            let exec = typed
                .iter()
                .position(|typed| typed.ends_with("printf behind"))
                .unwrap();
            let preview = typed
                .iter()
                .position(|typed| typed.contains(&fallback_line(&message)))
                .unwrap();
            assert!(
                exec < preview,
                "the FIFO drains before the sweep: {typed:?}"
            );
        }

        #[test]
        fn an_uncertain_prompt_stops_queued_input_and_the_sweep_until_reconciled_on_an_unverified_run()
         {
            with_sweeping_input_service_catalog(
                Duration::from_secs(40),
                true,
                without_composer_verification,
                uncertain_prompt_stops_the_fifo_and_the_sweep,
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
                assert_eq!(status["observation"]["eligibility"]["state"], "hold");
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
                let run =
                    storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
                assert!(run.child_pid.is_none());
                assert!(!fixture.fixture._dir.path().join("native-started").exists());
                assert_eq!(count(&fixture, "coverage_unknown"), i64::from(!interaction));
                let interactions: i64 = fixture
                    .fixture
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM member_interactions WHERE run_id=?1",
                        [run.run_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(interactions, i64::from(interaction));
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
    }

    mod injected_failures {
        use crate::runtime::service::test_support::injected_failures::*;
        use crate::runtime::service::test_support::observation_services::count;
        use crate::runtime::service::test_support::observation_services::synthetic;
        use crate::runtime::service::tests::*;
        #[test]
        fn runner_failure_with_a_live_native_child_persists_degraded_before_owned_cleanup_confirms_exit()
         {
            let mut fixture = ServiceFixture::configured(false, |fixture, spec| {
                synthetic(fixture, spec);
                install_trap(spec, "");
            });
            let started = fixture.start_running();
            assert!(started.child.matches().unwrap());
            assert!(fixture.process.as_ref().unwrap().matches().unwrap());
            let before =
                storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
            assert_eq!(before.status, RunStatus::Running);
            fixture.resize(0, 0);
            let until = Instant::now() + Duration::from_secs(5);
            let during = loop {
                let run =
                    storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
                if run.status != RunStatus::Running {
                    break run;
                }
                assert!(
                    Instant::now() < until,
                    "runner failure left the run running"
                );
                std::thread::sleep(Duration::from_millis(2));
            };
            assert_eq!(during.status, RunStatus::Degraded);
            assert_eq!(during.child_pid, Some(started.child.pid));
            assert!(
                started.child.matches().unwrap(),
                "the TERM-immune native child is still live while the run is degraded"
            );
            let exit = fixture.wait();
            let run = storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
            let diagnostics = run
                .cleanup_diagnostics_json
                .as_ref()
                .and_then(Value::as_array)
                .expect("runner failure records cleanup diagnostics");
            assert!(
                diagnostics.iter().any(|diagnostic| diagnostic
                    .as_str()
                    .is_some_and(|text| text.contains("terminal dimensions must be positive"))),
                "{diagnostics:?}"
            );
            assert_eq!(run.status, RunStatus::Exited, "{diagnostics:?}");
            assert_eq!(run.child_pid, Some(started.child.pid));
            assert_eq!(
                run.child_start_identity.as_deref(),
                Some(started.child.start_identity.as_str())
            );
            assert_eq!(run.owner_epoch, before.owner_epoch);
            assert_eq!(run.cleanup_state, CleanupState::Incomplete);
            assert_eq!(exit.code(), Some(137));
            assert!(!started.child.matches().unwrap());
        }
        #[test]
        fn shutdown_detector_failure_records_gap_before_truthful_native_exit() {
            let mut fixture = ServiceFixture::configured(false, |fixture, spec| {
                configure(fixture, spec, "shutdown_drain", "detector");
                install_trap(
                    spec,
                    "printf \"\\033[2J\\033[19;1HSynthetic permission request\\r\\nOperation: write shutdown-failure.txt\\r\\n> Allow once\\r\\n  Deny once\\r\\nRequest form: synthetic-only\\r\\nSelection: \"; sleep 0.2; exit 0",
                );
            });
            fixture.start_running();
            arm(&fixture);
            let begin = Instant::now();
            let outcome = shutdown_reply(&mut fixture);
            assert!(begin.elapsed() < Duration::from_secs(3));
            assert_fired(&fixture, "ShutdownDrain/Detector");
            assert_eq!(outcome.native_exit, Some(ChildExit::Code(0)));
            assert_eq!(
                outcome.cleanup_state,
                CleanupState::Complete,
                "{:?}",
                outcome.diagnostics
            );
            assert_durable_gap(&fixture);
            assert_eq!(fixture.wait().code(), Some(0));
            assert_eq!(count(&fixture, "runner_exited"), 1);
            assert_private_cause_stays_local(&fixture);
        }
    }
    mod pacing_tests {
        use crate::runtime::service::*;
        use crate::runtime::transport::TransportProgress;

        fn progress(human_bytes: usize, forwarded_bytes: usize) -> TransportProgress {
            TransportProgress {
                human_bytes,
                forwarded_bytes,
                ..TransportProgress::default()
            }
        }

        #[test]
        fn pacing_starts_the_next_tick_at_once_while_outer_input_moves() {
            let now = Instant::now();
            for (case, human_bytes, forwarded_bytes) in [
                ("outer bytes read", 4096, 0),
                ("positive master write", 0, 2696),
                ("both", 1, 1),
            ] {
                for next_deadline in [None, Some(now + Duration::from_secs(1))] {
                    assert_eq!(
                        tick_sleep(&progress(human_bytes, forwarded_bytes), next_deadline, now),
                        Duration::ZERO,
                        "{case}"
                    );
                }
            }
        }

        #[test]
        fn pacing_keeps_the_idle_sleep_without_outer_input() {
            let now = Instant::now();
            let idle = progress(0, 0);
            assert_eq!(tick_sleep(&idle, None, now), Duration::from_millis(2));
            assert_eq!(
                tick_sleep(&idle, Some(now + Duration::from_secs(1)), now),
                Duration::from_millis(2)
            );
            assert_eq!(
                tick_sleep(&idle, Some(now + Duration::from_micros(500)), now),
                Duration::from_micros(500),
                "an earlier observation deadline still shortens the idle sleep"
            );
            assert_eq!(
                tick_sleep(&idle, Some(now - Duration::from_millis(1)), now),
                Duration::ZERO
            );
        }
    }
    mod input_admission_tests {
        use crate::runtime::control::AdmittedControlFrame;
        use crate::runtime::input::receive_input_expiration;
        use crate::runtime::service::*;
        use std::net::Shutdown;

        use crate::runtime::control::test_support::independent_frame as frame;
        fn pair() -> (Client, UnixStream) {
            let (stream, peer) = UnixStream::pair().unwrap();
            stream.set_nonblocking(true).unwrap();
            peer.set_nonblocking(true).unwrap();
            (
                Client {
                    id: 1,
                    stream,
                    decoder: ControlDecoder::new(),
                    output: VecDeque::new(),
                    closed: false,
                },
                peer,
            )
        }
        use crate::runtime::test_support::write_fixture_bytes as send;
        fn after(previous: Instant, deadline: Instant) {
            while Instant::now() <= previous {
                assert!(
                    Instant::now() < deadline,
                    "fixture clock advances within its bound"
                );
                std::thread::yield_now();
            }
        }
        fn collect(
            client: &mut Client,
            count: usize,
            deadline: Instant,
        ) -> Vec<AdmittedControlFrame> {
            let mut frames = Vec::new();
            while frames.len() < count {
                assert!(Instant::now() < deadline, "bounded actual client polling");
                frames.extend(client.poll(&crate::time::SystemClock).unwrap());
                std::thread::yield_now();
            }
            assert_eq!(frames.len(), count);
            frames
        }
        fn first(
            client: &mut Client,
            peer: &mut UnixStream,
            byte: u8,
            deadline: Instant,
        ) -> (Instant, Instant) {
            client.decoder.finish().unwrap();
            send(peer, &[byte], deadline);
            let before = Instant::now();
            assert!(client.poll(&crate::time::SystemClock).unwrap().is_empty());
            let after = Instant::now();
            assert!(
                client.decoder.finish().is_err(),
                "this actual poll consumed the first header byte"
            );
            (before, after)
        }
        #[test]
        fn client_empty_poll_supplies_no_admission_time() {
            let (mut client, mut peer) = pair();
            let deadline = Instant::now() + Duration::from_secs(1);
            client.decoder.finish().unwrap();
            let empty_at = Instant::now();
            assert!(client.poll(&crate::time::SystemClock).unwrap().is_empty());
            client.decoder.finish().unwrap();
            after(empty_at, deadline);
            let body = br#"{"protocol_version":1,"kind":"health"}"#;
            let bytes = frame(body);
            let (before, end) = first(&mut client, &mut peer, bytes[0], deadline);
            after(end, deadline);
            send(&mut peer, &bytes[1..], deadline);
            let frames = collect(&mut client, 1, deadline);
            assert!(frames[0].admitted_at() > empty_at);
            assert!(before <= frames[0].admitted_at() && frames[0].admitted_at() <= end);
            assert_eq!(frames[0].body(), body);
            client.decoder.finish().unwrap();
        }
        #[test]
        fn client_frames_keep_first_time_through_coalescence_queue_and_conversion() {
            let (mut client, mut peer) = pair();
            let deadline = Instant::now() + Duration::from_secs(1);
            let first_body = br#"{"protocol_version":1,"kind":"health"}"#;
            let second_body = br#"{"protocol_version":1,"kind":"shutdown"}"#;
            let bytes = frame(first_body);
            let (before, first_after) = first(&mut client, &mut peer, bytes[0], deadline);
            after(first_after, deadline);
            let later_before = Instant::now();
            let mut rest = bytes[1..].to_vec();
            rest.extend(frame(second_body));
            send(&mut peer, &rest, deadline);
            let frames = collect(&mut client, 2, deadline);
            let later_after = Instant::now();
            assert_eq!(frames[0].body(), first_body);
            assert_eq!(frames[1].body(), second_body);
            let times = [frames[0].admitted_at(), frames[1].admitted_at()];
            assert!(before <= times[0] && times[0] <= first_after);
            assert!(later_before <= times[1] && times[1] <= later_after);
            let mut queue: VecDeque<_> = frames.into();
            after(later_after, deadline);
            for expected in times {
                let actual = queue.pop_front().unwrap();
                assert_eq!(actual.admitted_at(), expected);
                let now = Instant::now();
                let clock = crate::runtime::input::test_support::ScriptClock::one(
                    crate::time::MonotonicSample {
                        before: now,
                        monotonic_ns: 1_000_000_000,
                        after: now,
                    },
                );
                let converted =
                    receive_input_expiration(11_000_000_000, actual.admitted_at(), &clock).unwrap();
                assert_eq!(converted, actual.admitted_at() + Duration::from_secs(5));
                clock.consumed(1, 0);
            }
            assert!(queue.is_empty());
            client.decoder.finish().unwrap();
        }
        #[test]
        fn client_rejects_partial_eof() {
            let deadline = Instant::now() + Duration::from_secs(1);
            let (mut partial, mut peer) = pair();
            first(&mut partial, &mut peer, 0, deadline);
            peer.shutdown(Shutdown::Write).unwrap();
            assert!(partial.poll(&crate::time::SystemClock).is_err());
        }
    }

    mod late_submission_scenarios {
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::Duration;

        use crate::runtime::service::test_support::scenario::*;

        const BODY: &str = "a preview the pane first clips";
        const NEWER: &str = "a preview behind the parked head";

        fn submitted_last(runner: &Runner) -> bool {
            runner.child.written.ends_with(b"\r")
        }

        /// A synthetic runner whose child paints written text as `paint`, after its sweep has
        /// typed `BODY` once and parked it at the close of the pre-submit window.
        fn parked(paint: Paint) -> Runner {
            let mut runner = Runner::synthetic(Rc::new(Cell::new(paint)));
            runner.settle();
            runner.step(Step::Message(BODY));
            runner.run_for(Duration::from_secs(5));
            let line = runner.preview_line(BODY);
            assert_eq!(runner.typed(&line), 1, "the preview is typed once");
            assert!(!submitted_last(&runner), "no submit key at the park");
            assert!(!runner.notified(BODY));
            assert!(
                runner.parked_until(BODY).is_some(),
                "the attempt parks: {:?}",
                runner.result_causes(BODY)
            );
            assert!(
                runner.result_causes(BODY).is_empty(),
                "a park publishes no outcome"
            );
            runner
        }

        #[test]
        fn a_parked_preview_revealed_whole_is_submitted_late_without_retyping() {
            let mut runner = parked(Paint::Clipped);
            runner.run_for(Duration::from_secs(3));
            assert!(
                runner.parked_until(BODY).is_some(),
                "a clipped composer stays parked"
            );
            runner.repaint(Paint::Whole);
            runner.run_for(Duration::from_secs(3));
            assert!(runner.notified(BODY), "the late submission is confirmed");
            assert_eq!(
                runner.status(BODY),
                ("completed".into(), true),
                "the parked full preview consumes"
            );
            assert_eq!(runner.parked_until(BODY), None);
            assert!(submitted_last(&runner), "the submit key follows the reveal");
            assert_eq!(
                runner.typed(&runner.preview_line(BODY)),
                1,
                "the literal is not retyped"
            );
            assert!(runner.result_causes(BODY).iter().all(Option::is_none));
        }

        #[test]
        fn a_parked_preview_ends_uncertain_on_contradicting_text_or_an_emptied_composer() {
            for (paint, cause) in [
                (Paint::Contradicting, "literal_mismatch"),
                (Paint::Empty, "composer_clipped"),
            ] {
                let mut runner = parked(Paint::Clipped);
                let written = runner.child.written.len();
                runner.repaint(paint);
                runner.run_for(Duration::from_secs(2));
                assert_eq!(runner.parked_until(BODY), None, "{paint:?}");
                assert!(!runner.notified(BODY), "{paint:?}");
                assert!(
                    runner.result_causes(BODY).contains(&Some(cause.into())),
                    "{paint:?}: {:?}",
                    runner.result_causes(BODY)
                );
                assert!(
                    !runner.child.written[..written].ends_with(b"\r"),
                    "{paint:?}: no submit key before the outcome"
                );
            }
        }

        #[test]
        fn a_parked_preview_consumed_by_a_poll_ends_without_an_outcome() {
            let mut runner = parked(Paint::Clipped);
            let id = runner.message(BODY).message_id;
            runner
                .fixture
                .conn
                .execute(
                    "UPDATE messages SET status_state='completed' WHERE message_id=?1",
                    [id],
                )
                .unwrap();
            runner.run_for(Duration::from_secs(3));
            assert_eq!(runner.parked_until(BODY), None);
            assert!(
                runner.result_causes(BODY).is_empty(),
                "no uncertain outcome"
            );
            assert!(!submitted_last(&runner), "no submit key");
            assert_eq!(runner.typed(&runner.preview_line(BODY)), 1);
        }

        #[test]
        fn a_park_that_outlasts_the_window_ends_uncertain_with_its_cause() {
            for (paint, cause) in [
                (Paint::Clipped, "composer_clipped"),
                (Paint::Unrelated, "composer_unreadable"),
            ] {
                let mut runner = parked(paint);
                runner.run_for(Duration::from_secs(110));
                assert!(
                    runner.parked_until(BODY).is_some(),
                    "{paint:?}: inside the window"
                );
                assert!(runner.result_causes(BODY).is_empty(), "{paint:?}");
                runner.run_for(Duration::from_secs(15));
                assert_eq!(runner.parked_until(BODY), None, "{paint:?}");
                assert!(
                    runner.result_causes(BODY).contains(&Some(cause.into())),
                    "{paint:?}: {:?}",
                    runner.result_causes(BODY)
                );
                assert!(!submitted_last(&runner), "{paint:?}: no submit key");
                assert_eq!(runner.typed(&runner.preview_line(BODY)), 1, "{paint:?}");
            }
        }

        #[test]
        fn a_head_another_runner_parked_holds_the_sweep_in_order() {
            let mut runner = Runner::synthetic(Rc::new(Cell::new(Paint::Whole)));
            runner.settle();
            runner.step(Step::Message(BODY));
            runner.park_elsewhere(BODY, jiff::SignedDuration::from_secs(60));
            runner.step(Step::Message(NEWER));
            runner.run_for(Duration::from_secs(10));
            assert_eq!(
                runner.typed(&runner.preview_line(BODY)),
                0,
                "the parked head"
            );
            assert_eq!(
                runner.typed(&runner.preview_line(NEWER)),
                0,
                "a newer message waits behind it"
            );
            assert!(runner.parked_until(BODY).is_some());
        }

        #[test]
        fn park_release_retries_an_expired_member_stamp_before_advancing_the_head() {
            let mut runner = Runner::synthetic(Rc::new(Cell::new(Paint::Whole)));
            let diagnostics = crate::runtime::diagnostics::RunnerDiagnostics::default();
            runner.coordinator.share_diagnostics(diagnostics.clone());
            runner.settle();
            runner.step(Step::Message(BODY));
            runner.set_typings(BODY, 2);
            runner.park_elsewhere(BODY, jiff::SignedDuration::from_secs(-1));
            let expired = runner.parked_until(BODY).expect("expired second park");
            let head = runner.message(BODY).message_id;
            runner.step(Step::Message(NEWER));
            runner
                .fixture
                .conn
                .execute_batch(
                    "CREATE TEMP TRIGGER refuse_stamp BEFORE UPDATE OF notified_at ON messages
                 BEGIN SELECT RAISE(ABORT,'owned stamp failure'); END;",
                )
                .unwrap();
            runner.run_for(Duration::from_secs(2));
            assert!(
                diagnostics
                    .snapshot()
                    .0
                    .iter()
                    .any(|row| row.message.contains("owned stamp failure"))
            );
            assert_eq!(runner.parked_until(BODY), Some(expired));
            assert_eq!(runner.typings(BODY), 2);
            assert!(!runner.notified(BODY));
            assert!(runner.child.written.is_empty());
            runner
                .fixture
                .conn
                .execute_batch("DROP TRIGGER refuse_stamp")
                .unwrap();
            runner.run_for(Duration::from_secs(15));
            assert!(runner.notified(BODY));
            assert_eq!(runner.parked_until(BODY), None);
            assert_eq!(runner.typings(BODY), 2);
            assert!(diagnostics.snapshot().0.iter().any(|row| row.message
                == format!(
                    "preview delivery: message {head} abandoned after pointer retry: runner_stopped"
                )));
            assert!(runner.notified(NEWER));
            assert_eq!(runner.typings(NEWER), 1);
            let mut expected = runner.preview_line(NEWER).into_bytes();
            expected.push(b'\r');
            assert_eq!(runner.child.written, expected);
        }

        #[test]
        fn a_lapsed_park_of_a_lost_runner_is_cleared_as_runner_stopped_before_typing() {
            let mut runner = Runner::synthetic(Rc::new(Cell::new(Paint::Whole)));
            runner.settle();
            runner.step(Step::Message(BODY));
            runner.set_typings(BODY, 1);
            runner.park_elsewhere(BODY, jiff::SignedDuration::from_secs(-1));
            runner.run_for(Duration::from_secs(5));
            assert_eq!(runner.parked_until(BODY), None, "the lapsed park clears");
            assert!(
                runner
                    .result_causes(BODY)
                    .contains(&Some("runner_stopped".into())),
                "{:?}",
                runner.result_causes(BODY)
            );
            let pointer = crate::runtime::preview::pointer_preview_line(&runner.message(BODY));
            assert_eq!(runner.typed(&pointer), 1);
            assert_eq!(runner.typings(BODY), 2);
            assert!(runner.notified(BODY));
        }
    }

    mod pane_geometry_scenarios {
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::Duration;

        use crate::runtime::TerminalSize;
        use crate::runtime::service::test_support::scenario::*;
        use serde_json::json;

        fn geometry(runner: &Runner) -> (u16, u16, u16, u16, bool) {
            let geometry = runner
                .controller
                .health(&runner.writer)
                .geometry
                .expect("a profile with geometry reports the live pane");
            (
                geometry.rows,
                geometry.columns,
                geometry.min_rows,
                geometry.min_columns,
                geometry.below_minimum,
            )
        }

        fn resize(runner: &mut Runner, rows: u16) {
            runner
                .transport
                .resize(&mut runner.child, TerminalSize { rows, cols: 80 })
                .unwrap();
            runner.run_for(Duration::from_secs(1));
        }

        #[test]
        fn observation_geometry_follows_the_live_pane_and_clears_without_operator_action() {
            let mut runner = Runner::synthetic_with(Rc::new(Cell::new(Paint::Whole)), |composer| {
                composer["geometry"]["min_rows"] = json!(20);
            });
            runner.settle();
            assert_eq!(geometry(&runner), (24, 80, 20, 18, false), "at start");
            resize(&mut runner, 18);
            assert_eq!(geometry(&runner), (18, 80, 20, 18, true), "after a shrink");
            resize(&mut runner, 24);
            assert_eq!(geometry(&runner), (24, 80, 20, 18, false), "after a grow");
        }
    }

    mod pointer_retry_scenarios {
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::Duration;

        use crate::runtime::service::test_support::scenario::*;

        const BODY: &str = "a preview typed at most twice";
        const NEWER: &str = "a preview queued behind it";

        fn synthetic(paint: Paint) -> Runner {
            let mut runner = Runner::synthetic(Rc::new(Cell::new(paint)));
            runner.settle();
            runner
        }

        fn pointer(runner: &Runner, body: &str) -> String {
            crate::runtime::preview::pointer_preview_line(&runner.message(body))
        }

        /// A runner whose first typing of `BODY` ended uncertain on contradicting text, with the
        /// composer emptied again and the child painting `second` from now on.
        fn after_one_uncertain_typing(second: Paint) -> Runner {
            let mut runner = synthetic(Paint::Contradicting);
            runner.step(Step::Message(BODY));
            runner.run_for(Duration::from_secs(5));
            assert_eq!(
                runner.typed(&runner.preview_line(BODY)),
                1,
                "the first typing"
            );
            assert_eq!(runner.typings(BODY), 1);
            assert!(
                !runner.notified(BODY),
                "one uncertain outcome leaves it unnotified"
            );
            assert!(
                runner
                    .result_causes(BODY)
                    .contains(&Some("literal_mismatch".into()))
            );
            runner.repaint(Paint::Empty);
            runner.set_paint(second);
            runner
        }

        fn input_required() -> (String, bool) {
            ("input_required".into(), false)
        }

        #[test]
        fn a_confirmed_full_preview_consumes_its_message() {
            let mut runner = synthetic(Paint::Whole);
            runner.step(Step::Message(BODY));
            runner.run_for(Duration::from_secs(5));
            assert_eq!(runner.typed(&runner.preview_line(BODY)), 1, "the full rung");
            assert_eq!(runner.status(BODY), ("completed".into(), true));
            assert!(runner.poll().is_empty(), "a later poll does not return it");
        }

        #[test]
        fn a_confirmed_compact_preview_leaves_its_message_for_the_poll() {
            let body: &'static str = "w ".repeat(1500).leak();
            let mut runner = synthetic(Paint::Whole);
            runner.step(Step::Message(body));
            runner.run_for(Duration::from_secs(5));
            let message = runner.message(body);
            assert!(
                (1..body.len()).any(|prefix| runner.typed(
                    &crate::runtime::preview::compact_preview_line(&message, prefix)
                ) == 1),
                "the compact rung"
            );
            assert!(runner.notified(body));
            assert_eq!(runner.status(body), input_required());
            assert_eq!(runner.poll().len(), 1, "the poll returns it");
        }

        #[test]
        fn the_second_typing_is_the_pointer_rung_and_can_deliver() {
            let mut runner = after_one_uncertain_typing(Paint::Whole);
            assert_eq!(
                runner.status(BODY),
                input_required(),
                "an uncertain full typing does not consume"
            );
            runner.run_for(Duration::from_secs(5));
            assert_eq!(runner.typed(&pointer(&runner, BODY)), 1, "the pointer rung");
            assert_eq!(
                runner.typed(&runner.preview_line(BODY)),
                1,
                "no full retype"
            );
            assert_eq!(runner.typings(BODY), 2);
            assert!(runner.notified(BODY));
            assert_eq!(
                runner.status(BODY),
                input_required(),
                "a confirmed pointer does not consume"
            );
        }

        #[test]
        fn a_second_uncertain_typing_stamps_the_message_and_ends_its_delivery() {
            let mut runner = after_one_uncertain_typing(Paint::Contradicting);
            runner.run_for(Duration::from_secs(5));
            assert_eq!(runner.typed(&pointer(&runner, BODY)), 1);
            assert_eq!(runner.typings(BODY), 2);
            assert!(
                runner.notified(BODY),
                "the second outcome stamps notified_at"
            );
            let pending: String = runner
                .fixture
                .conn
                .query_row(
                    "SELECT status_state FROM messages WHERE text=?1",
                    [BODY],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(pending, "input_required", "a later poll still reads it");
            runner.repaint(Paint::Empty);
            runner.set_paint(Paint::Whole);
            runner.run_for(Duration::from_secs(5));
            assert_eq!(runner.typed(&pointer(&runner, BODY)), 1, "no third typing");
            assert_eq!(runner.typed(&runner.preview_line(BODY)), 1);
            assert_eq!(runner.typings(BODY), 2);
        }

        #[test]
        fn a_reservation_held_with_zero_bytes_counts_no_typing() {
            let mut runner = synthetic(Paint::Whole);
            runner.step(Step::HoldPane);
            runner.step(Step::Message(BODY));
            runner.run_for(Duration::from_secs(5));
            assert_eq!(runner.typed(&runner.preview_line(BODY)), 0, "zero bytes");
            assert_eq!(runner.typings(BODY), 0, "a held reservation counts nothing");
            runner.step(Step::ReleasePane);
            runner.run_for(Duration::from_secs(5));
            assert!(runner.notified(BODY));
            assert_eq!(runner.typings(BODY), 1);
        }

        #[test]
        fn an_exhausted_head_is_stamped_and_the_next_message_is_delivered() {
            let mut runner = synthetic(Paint::Whole);
            runner.step(Step::Message(BODY));
            runner.set_typings(BODY, 2);
            runner.step(Step::Message(NEWER));
            runner.run_for(Duration::from_secs(5));
            assert!(runner.notified(BODY), "the exhausted head is stamped");
            let head = runner.message(BODY);
            assert_eq!(
                head.status,
                crate::broker::MessageStatus::InputRequired,
                "abandonment leaves the head for a poll"
            );
            for literal in [
                crate::runtime::preview::canonical_preview_line(&head),
                crate::runtime::preview::pointer_preview_line(&head),
                crate::runtime::preview::cue_preview_line(&head),
                crate::runtime::preview::minimal_preview_line(&head),
            ] {
                assert_eq!(runner.typed(&literal), 0, "{literal}");
            }
            assert!(runner.notified(NEWER), "the next message is delivered");
            assert_eq!(runner.typed(&runner.preview_line(NEWER)), 1);
        }

        #[test]
        fn the_pointer_retry_poll_delivers_the_newer_messages() {
            let mut runner = after_one_uncertain_typing(Paint::Whole);
            runner.step(Step::Message(NEWER));
            for _ in 0..100 {
                if runner.notified(BODY) {
                    break;
                }
                runner.run_for(Duration::from_millis(50));
            }
            assert!(runner.notified(BODY), "the pointer rung is submitted");
            runner.poll_all();
            runner.run_for(Duration::from_secs(5));
            assert_eq!(
                runner.typed(&runner.preview_line(NEWER)),
                0,
                "the newer message reached the member through the pointer's poll"
            );
            assert_eq!(runner.typings(NEWER), 0);
        }
    }

    mod scenarios {
        use std::time::Duration;

        use crate::time::Clock;

        use crate::coding_agent::ComposerOperation;
        use crate::coding_agent::ProfileCatalog;
        use crate::coding_agent::catalog::LiteralFraming;
        use crate::db::test_support::FaultPlan;
        use crate::runtime::service::test_support::scenario::*;
        use crate::runtime::*;

        const IDLE: &str = "codex-0.177.3-composer-259-tmux-member-clear-120";
        const APPROVAL: &str = "codex-0.167.0-allow-pre-stage-tmux-120-1";
        const REJECT_OPENING: FaultPlan = FaultPlan::Abort {
            trigger: "scenario_reject_opening",
            on: "BEFORE INSERT ON member_runtime_events WHEN NEW.kind='interaction_opened'",
            message: "scenario opening rejection",
        };

        fn prompt_program(literal: &str) -> Vec<u8> {
            ProfileCatalog::bundled()
                .composer_plan(
                    crate::coding_agent::CodingAgent::Codex,
                    ComposerOperation::Prompt,
                )
                .unwrap()
                .stages(literal, LiteralFraming::Plain)
                .unwrap()
                .concat()
        }

        #[test]
        fn screen_scenarios_record_their_event_sequences() {
            const SCENARIOS: &[Scenario] = &[
                Scenario {
                    name: "an idle composer records nothing",
                    screen: IDLE,
                    redraw: None,
                    interrupt: None,
                    steps: &[Step::Run(Duration::from_secs(2))],
                    events: &[],
                },
                Scenario {
                    name: "an approval form opens an interaction that a later screen closes",
                    screen: IDLE,
                    redraw: None,
                    interrupt: None,
                    steps: &[
                        Step::Screen(APPROVAL),
                        Step::Run(Duration::from_secs(1)),
                        Step::Screen(IDLE),
                        Step::Run(Duration::from_secs(1)),
                    ],
                    events: &["interaction_opened", "interaction_closed"],
                },
            ];
            for scenario in SCENARIOS {
                let mut runner = scenario.run();
                assert_eq!(runner.finish(), (0, 0), "{}", scenario.name);
            }
        }

        #[test]
        fn human_typing_reaches_the_child_and_the_child_screen_reaches_the_display() {
            const TYPING: Scenario = Scenario {
                name: "typing",
                screen: IDLE,
                redraw: None,
                interrupt: None,
                steps: &[Step::Type(b"typed by hand")],
                events: &[],
            };
            let mut runner = TYPING.run();
            assert_eq!(runner.child.written, b"typed by hand");
            assert_eq!(runner.display.bytes, screen_bytes(IDLE));
            assert_eq!(runner.finish(), (0, 0));
        }

        #[test]
        fn a_prompt_into_a_verified_empty_composer_writes_its_plan_and_is_accepted() {
            const LITERAL: &str = "scenario prompt";
            let mut runner = Runner::new(IDLE, Some(IDLE));
            runner.settle();
            runner.step(Step::Prompt {
                key: "scenario:prompt",
                literal: LITERAL,
            });
            runner.run_for(Duration::from_millis(999));
            assert_eq!(runner.child.written, LITERAL.as_bytes());
            assert!(runner.replies.is_empty());

            runner.run_for(Duration::from_millis(100));
            assert_eq!(runner.child.written, prompt_program(LITERAL));
            let [Ok(InputControlReply::Submission(reply))] = runner.replies.as_slice() else {
                panic!("one submission reply, got {}", runner.replies.len());
            };
            assert_eq!(reply.status, SubmissionStatus::Accepted);
            assert_eq!(reply.stage, SubmissionStage::Submitted);
            assert!(runner.event_kinds().is_empty());
            assert_eq!(runner.finish(), (0, 0));
        }

        const DRAFT: &str = "codex-0.177.3-composer-259-tmux-member-draft-120";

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
            fn turn_until(runner: &mut Runner, done: impl Fn(&Runner) -> bool) {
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

            fn native(follower: bool, redraw: Option<&str>) -> (Runner, Instant) {
                let mut runner = Runner::new(DRAFT, redraw);
                runner.settle();
                queue(&mut runner, HEAD, LITERAL);
                if follower {
                    queue(&mut runner, FOLLOWER, "following");
                }
                runner.step(Step::Screen(IDLE));
                let deadline = start(&mut runner);
                (runner, deadline)
            }

            fn redraws(runner: &mut Runner) {
                for _ in 0..9 {
                    runner.child.draw(b"\x1b[0m".to_vec());
                }
            }

            fn advance_to(runner: &Runner, at: Instant) {
                runner
                    .clock
                    .advance(at.checked_duration_since(runner.clock.now()).unwrap());
            }

            fn assert_result(runner: &Runner, stage: &str, cause: Option<&str>) {
                let row = receipt(runner, HEAD);
                let results = runner
                    .payloads("input_delivery_result")
                    .into_iter()
                    .filter(|payload| payload["input_id"] == row.input_id)
                    .collect::<Vec<_>>();
                assert_eq!(results.len(), 1, "{results:?}");
                assert_eq!(results[0]["stage"], stage);
                assert_eq!(results[0]["delivery"], row.delivery().to_json());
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

                let conn = &mut runner.fixture.conn;
                let mode: String = conn
                    .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(mode, "wal");
                let input_id = storage::find_input(conn, runner.fixture.run.run_id, HEAD)
                    .unwrap()
                    .unwrap()
                    .input_id;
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

            #[derive(Clone, Copy, Debug, Eq, PartialEq)]
            enum Change {
                Begin,
                Requeue,
                Settle,
            }

            #[test]
            fn a_committed_deferred_transition_survives_a_late_deadline_response() {
                use std::sync::atomic::Ordering;
                for (change, expire_attempt) in [
                    (Change::Begin, true),
                    (Change::Requeue, false),
                    (Change::Requeue, true),
                    (Change::Settle, true),
                ] {
                    let mut runner = Runner::with_clock_lead(DRAFT, Some(IDLE), Duration::ZERO);
                    runner.settle();
                    queue(&mut runner, HEAD, LITERAL);
                    queue(&mut runner, FOLLOWER, "following");
                    runner.step(Step::Screen(IDLE));
                    if change != Change::Begin {
                        let deadline = start(&mut runner);
                        if change == Change::Requeue {
                            runner.step(Step::Screen(DRAFT));
                        } else {
                            advance_to(&runner, deadline);
                        }
                    }
                    let clock = runner.clock.clone();
                    let fired = after_receipt_commit(&mut runner, move || {
                        let deadline = crate::time::Deadline::inherited_or_new().instant();
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        assert!(remaining < Duration::from_secs(10));
                        std::thread::sleep(remaining + Duration::from_millis(5));
                        clock.advance(Instant::now().saturating_duration_since(clock.now()));
                        if expire_attempt && change != Change::Settle {
                            clock.advance(Duration::from_secs(5));
                        }
                    });
                    turn_until(&mut runner, |_| fired.load(Ordering::SeqCst));
                    assert!(runner.child.written.is_empty(), "{change:?}");
                    if change == Change::Requeue {
                        runner.step(Step::Screen(IDLE));
                    }
                    runner.run_for(Duration::from_secs(8));
                    let expected = if !expire_attempt {
                        assert_eq!(
                            receipt(&runner, HEAD).state,
                            storage::InputState::Accepted,
                            "{change:?}"
                        );
                        assert_result(&runner, "submitted", None);
                        [prompt_program(LITERAL), prompt_program("following")].concat()
                    } else {
                        assert_eq!(
                            receipt(&runner, HEAD).disposition,
                            Some(storage::InputDisposition::NotSubmitted),
                            "{change:?}"
                        );
                        assert_result(&runner, "zero_bytes", None);
                        prompt_program("following")
                    };
                    assert_eq!(runner.child.written, expected, "{change:?}");
                    assert_eq!(
                        receipt(&runner, FOLLOWER).state,
                        storage::InputState::Accepted,
                        "{change:?}"
                    );
                }
            }

            #[test]
            fn a_concurrent_receipt_change_prevents_zero_byte_settlement_for_the_old_identity() {
                let (mut runner, deadline) = native(false, Some(IDLE));
                let prior = receipt(&runner, HEAD);
                let writer =
                    rusqlite::Connection::open(runner.fixture.conn.path().unwrap()).unwrap();
                let mode: String = writer
                    .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(mode, "wal");
                writer.execute_batch("BEGIN IMMEDIATE").unwrap();
                let changed_digest = crate::digest::sha256_hex(b"another payload");
                assert_eq!(writer.execute(
                    "UPDATE member_input_operations SET payload_digest=?1 WHERE input_id=?2",
                    rusqlite::params![changed_digest, prior.input_id]).unwrap(), 1);
                assert_eq!(receipt(&runner, HEAD), prior);
                crate::db::test_support::DATABASE_BUSY.with(|hook| {
                    assert!(
                        hook.replace(Some(Box::new(move || writer
                            .execute_batch("COMMIT")
                            .unwrap())))
                            .is_none()
                    );
                });
                advance_to(&runner, deadline);
                let outcome = runner.try_turn();
                assert!(
                    crate::db::test_support::DATABASE_BUSY.take().is_none(),
                    "the runner waited for the competing writer"
                );
                let current = receipt(&runner, HEAD);
                assert_eq!(current.payload_digest, changed_digest);
                assert_eq!(current.state, storage::InputState::InProgress);
                assert_eq!(current.disposition, None);
                assert!(
                    outcome.is_err(),
                    "the conflicting receipt fences the runner"
                );
                assert!(runner.coordinator.deferred_failed());
                assert!(runner.child.written.is_empty());
                assert!(runner.payloads("input_delivery_result").is_empty());
            }

            #[test]
            fn an_ambiguous_deferred_begin_fences_a_conflicting_committed_selection() {
                let mut runner = Runner::new(DRAFT, Some(IDLE));
                runner.settle();
                queue(&mut runner, HEAD, LITERAL);
                let id = receipt(&runner, HEAD).input_id;
                let writer = hold_database_writer(&mut runner);
                runner.step(Step::Screen(IDLE));
                turn_until(&mut runner, |r| r.coordinator.pending_deadline().is_some());
                assert_eq!(
                    writer
                        .execute(
                            "UPDATE member_input_operations SET state='in_progress',
                     delivery_method='fallback',delivery_reason='submission_plan_unavailable'
                     WHERE input_id=?1 AND state='ready'",
                            [id]
                        )
                        .unwrap(),
                    1
                );
                writer.execute_batch("COMMIT").unwrap();
                let mut failure = None;
                for _ in 0..1500 {
                    if let Err(cause) = runner.try_turn() {
                        failure = Some(cause);
                        break;
                    }
                }
                let error = failure.expect("a conflicting durable selection stops the runner");
                assert!(error.message().contains("deferred receipt"), "{error}");
                assert!(runner.coordinator.deferred_failed());
                assert!(runner.child.written.is_empty());
            }

            #[test]
            fn an_ambiguous_deferred_commit_waits_for_a_readable_receipt_before_resuming() {
                for change in [Change::Begin, Change::Requeue, Change::Settle] {
                    let mut runner = Runner::new(DRAFT, Some(IDLE));
                    runner.settle();
                    queue(&mut runner, HEAD, LITERAL);
                    queue(&mut runner, FOLLOWER, "following");
                    runner.step(Step::Message("behind the receipts"));
                    runner.step(Step::Screen(IDLE));
                    if change != Change::Begin {
                        let deadline = start(&mut runner);
                        if change == Change::Requeue {
                            runner.step(Step::Screen(DRAFT));
                        } else {
                            advance_to(&runner, deadline);
                        }
                    }
                    let id = receipt(&runner, HEAD).input_id;
                    let writer = hold_database_writer(&mut runner);
                    runner.run_for(Duration::from_millis(350));
                    let update = match change {
                        Change::Begin => {
                            "UPDATE member_input_operations SET state='in_progress',delivery_method='profile' WHERE input_id=?1 AND state='ready'"
                        }
                        Change::Requeue => {
                            "UPDATE member_input_operations SET state='ready',delivery_method=NULL WHERE input_id=?1 AND state='in_progress'"
                        }
                        Change::Settle => {
                            "UPDATE member_input_operations SET state='settled',disposition='not_submitted',delivery_reason='delivery_budget_exhausted',delivery_method=NULL WHERE input_id=?1 AND state='in_progress'"
                        }
                    };
                    assert_eq!(writer.execute(update, [id]).unwrap(), 1, "{change:?}");
                    runner.step(Step::Screen(IDLE));
                    runner.run_for(Duration::from_millis(400));
                    assert!(runner.child.written.is_empty(), "{change:?}");
                    writer.execute_batch("COMMIT").unwrap();
                    runner.run_for(Duration::from_secs(8));
                    let mut expected = Vec::new();
                    if change == Change::Settle {
                        assert_eq!(
                            receipt(&runner, HEAD).disposition,
                            Some(storage::InputDisposition::NotSubmitted),
                            "{change:?}"
                        );
                        assert_result(&runner, "zero_bytes", None);
                    } else {
                        expected.extend(prompt_program(LITERAL));
                        assert_eq!(
                            receipt(&runner, HEAD).state,
                            storage::InputState::Accepted,
                            "{change:?}"
                        );
                        assert_result(&runner, "submitted", None);
                    }
                    expected.extend(prompt_program("following"));
                    expected.extend(prompt_program(&runner.preview_line("behind the receipts")));
                    assert_eq!(runner.child.written, expected, "{change:?}");
                }
            }

            #[test]
            fn a_blocked_zero_byte_requeue_releases_the_pane_and_expires_before_the_following_head()
            {
                let (mut runner, deadline) = native(true, Some(IDLE));
                let writer = hold_database_writer(&mut runner);
                runner.step(Step::Screen(DRAFT));
                runner.run_for(Duration::from_millis(350));
                assert_eq!(
                    receipt(&runner, HEAD).state,
                    storage::InputState::InProgress
                );
                runner.step(Step::HoldPane);
                runner.step(Step::ReleasePane);
                runner.step(Step::Screen(IDLE));
                runner.run_for(Duration::from_millis(350));
                advance_to(&runner, deadline);
                runner.turn();
                assert_eq!(receipt(&runner, FOLLOWER).state, storage::InputState::Ready);
                assert!(runner.child.written.is_empty());
                writer.execute_batch("ROLLBACK").unwrap();
                runner.run_for(Duration::from_millis(100));
                assert_eq!(
                    receipt(&runner, HEAD).delivery_reason.as_deref(),
                    Some("storage_unavailable")
                );
                runner.run_for(Duration::from_secs(4));
                assert_eq!(runner.child.written, prompt_program("following"));
                assert_eq!(
                    receipt(&runner, FOLLOWER).state,
                    storage::InputState::Accepted
                );
                assert_result(&runner, "zero_bytes", None);
            }

            #[test]
            fn the_last_zero_byte_expiry_retries_with_an_empty_fifo_and_failed_drains() {
                let (mut runner, deadline) = native(false, Some(IDLE));
                let writer = hold_database_writer(&mut runner);
                runner.drain_probe = Some(DrainProbe {
                    fail: true,
                    ..Default::default()
                });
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

            fn synthetic(
                change: impl FnOnce(&mut serde_json::Value),
                literal: &'static str,
            ) -> (Runner, Instant) {
                let mut runner = Runner::synthetic_with(
                    std::rc::Rc::new(std::cell::Cell::new(Paint::Whole)),
                    change,
                );
                runner.repaint(Paint::Contradicting);
                runner.child.draw(b"\x1b[?2004h".to_vec());
                runner.settle();
                queue(&mut runner, HEAD, literal);
                runner.repaint(Paint::Empty);
                runner.set_paint(Paint::Whole);
                let deadline = start(&mut runner);
                (runner, deadline)
            }

            #[test]
            fn a_write_returning_at_the_literal_cutoff_preserves_its_stop_cause_after_paste_close()
            {
                use std::io::ErrorKind;

                let cases = [
                    (ErrorKind::WouldBlock, "deadline_expired"),
                    (ErrorKind::Interrupted, "deadline_expired"),
                    (ErrorKind::BrokenPipe, "write_failed"),
                ];
                for (error, cause) in cases {
                    let (mut runner, deadline) = synthetic(
                        |composer| {
                            composer["submission"]["prompt"]["literal_framing"] =
                                "bracketed_paste".into();
                        },
                        "éclair",
                    );
                    let prefix = b"\x1b[200~\xc3\xa9";
                    runner.child.write_limit = Some(prefix.len());
                    turn_until(&mut runner, |r| !r.child.written.is_empty());
                    assert_eq!(runner.child.written, prefix, "{error:?}");
                    runner.child.write_limit = None;
                    let clock = runner.clock.clone();
                    let cutoff = deadline - Duration::from_millis(250);
                    runner.child.before_next_write = Some(Box::new(move || {
                        assert!(clock.now() < cutoff, "{error:?}");
                        clock
                            .advance(cutoff.duration_since(clock.now()) + Duration::from_millis(1));
                        Err(error.into())
                    }));
                    turn_until(&mut runner, |r| r.child.before_next_write.is_none());
                    runner.run_for(Duration::from_millis(500));
                    assert_eq!(
                        runner.child.written,
                        [prefix.as_slice(), b"\x1b[201~"].concat(),
                        "{error:?}"
                    );
                    assert_eq!(
                        receipt(&runner, HEAD).state,
                        storage::InputState::Uncertain,
                        "{error:?}"
                    );
                    assert_result(&runner, "partial", Some(cause));
                }
            }

            #[test]
            fn deferred_paste_cleanup_at_the_literal_cutoff_preserves_the_written_prefix() {
                const OPEN: &[u8] = b"\x1b[200~";
                const CLOSE: &[u8] = b"\x1b[201~";
                #[derive(Clone, Copy, PartialEq)]
                enum Close {
                    Writable,
                    Blocked,
                    Short,
                    Retry,
                    Moved,
                }
                use Close::*;
                type Case = (&'static str, usize, Close, &'static [u8], &'static str);
                const CASES: &[Case] = &[
                    ("incomplete opening", 3, Writable, b"", "short_write"),
                    ("complete open", 6, Writable, CLOSE, "deadline_expired"),
                    ("inside UTF-8", 7, Writable, CLOSE, "short_write"),
                    (
                        "close becomes writable within reserve",
                        8,
                        Retry,
                        CLOSE,
                        "deadline_expired",
                    ),
                    ("target moved", 8, Moved, b"", "write_failed"),
                    (
                        "close blocked until expiry",
                        8,
                        Blocked,
                        b"",
                        "write_failed",
                    ),
                    ("short close", 8, Short, b"\x1b[", "write_failed"),
                ];
                for &(name, prefix, close, closed, cause) in CASES {
                    let (mut runner, deadline) = synthetic(
                        |composer| {
                            composer["submission"]["prompt"]["literal_framing"] =
                                "bracketed_paste".into();
                        },
                        "éclair",
                    );
                    runner.child.write_limit = Some(prefix);
                    turn_until(&mut runner, |r| !r.child.written.is_empty());
                    let program = [OPEN, "éclair".as_bytes(), CLOSE].concat();
                    assert_eq!(runner.child.written, program[..prefix], "{name}");
                    runner.child.write_limit = match close {
                        Blocked | Retry => Some(0),
                        Short => Some(2),
                        Writable | Moved => None,
                    };
                    if close == Moved {
                        assert_eq!(runner.fixture.conn.execute(
                            "UPDATE member_placements SET mux_pane_id='%1234' WHERE member_id=?1",
                            [runner.fixture.run.member_id]).unwrap(), 1);
                    }
                    runner.drain_probe = Some(DrainProbe {
                        fail: true,
                        ..Default::default()
                    });
                    advance_to(&runner, deadline - Duration::from_millis(250));
                    if close == Retry {
                        runner.run_for(Duration::from_millis(100));
                        assert_eq!(runner.child.written, program[..prefix], "{name}");
                        assert_eq!(
                            receipt(&runner, HEAD).state,
                            storage::InputState::InProgress,
                            "{name}"
                        );
                        runner.child.write_limit = None;
                    }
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
            fn a_deferred_short_submit_key_preserves_the_positive_prefix() {
                let (mut runner, _) = synthetic(
                    |composer| {
                        composer["submission"]["prompt"]["submit_hex"] = "0d0a".into();
                    },
                    LITERAL,
                );
                turn_until(&mut runner, |r| r.child.written == LITERAL.as_bytes());
                runner.child.write_limit = Some(1);
                turn_until(&mut runner, |r| {
                    receipt(r, HEAD).state == storage::InputState::Uncertain
                });
                assert_eq!(runner.child.written, [LITERAL.as_bytes(), b"\r"].concat());
                runner.run_for(Duration::from_millis(150));
                assert_result(&runner, "partial", Some("write_failed"));
            }

            #[test]
            fn an_unverified_deferred_complete_submit_accepts_even_when_further_drains_fail() {
                let mut runner = Runner::unverified(None);
                runner
                    .child
                    .draw(crate::runtime::service::test_support::input_service::FORM.to_vec());
                runner.settle();
                queue(&mut runner, HEAD, LITERAL);
                runner.clear_synthetic_screen();
                start(&mut runner);
                turn_until(&mut runner, |r| r.child.written.ends_with(b"\r"));
                runner.drain_probe = Some(DrainProbe {
                    fail: true,
                    ..Default::default()
                });
                runner.run_for(Duration::from_millis(200));
                assert_eq!(receipt(&runner, HEAD).state, storage::InputState::Accepted);
                assert_eq!(
                    runner.child.written,
                    [b"\x1b", LITERAL.as_bytes(), b"\r"].concat()
                );
                assert_result(&runner, "submitted", None);
            }

            #[test]
            fn a_deferred_zero_byte_attempt_expires_during_continuously_pending_drains() {
                let (mut runner, _) = native(false, Some(IDLE));
                runner.drain_probe = Some(DrainProbe::default());
                for _ in 0..14 {
                    let attempts = runner.drain_probe.as_ref().unwrap().deadlines.len();
                    runner.clock.advance(Duration::from_millis(500));
                    redraws(&mut runner);
                    runner.turn();
                    if runner.drain_probe.as_ref().unwrap().deadlines.len() > attempts {
                        assert_eq!(
                            runner.transport.drain_blocker(),
                            Some("terminal output still arriving")
                        );
                    }
                }
                assert!(!runner.drain_probe.as_ref().unwrap().deadlines.is_empty());
                assert_zero_byte_settlement(&runner, "delivery_budget_exhausted");
                runner.step(Step::HoldPane);
                runner.run_for(Duration::from_secs(1));
                assert_result(&runner, "zero_bytes", None);
            }

            #[test]
            fn a_deferred_partial_literal_stops_at_the_write_cutoff_on_retryable_drain_errors() {
                let (mut runner, deadline) = native(true, Some(IDLE));
                runner.child.write_limit = Some(2);
                turn_until(&mut runner, |r| !r.child.written.is_empty());
                assert_eq!(runner.child.written, b"qu");
                runner.child.write_limit = None;
                runner.drain_probe = Some(DrainProbe {
                    fail: true,
                    ..Default::default()
                });
                let cutoff = deadline - Duration::from_millis(250);
                advance_to(&runner, cutoff - Duration::from_millis(150));
                runner.turn();
                assert_eq!(
                    receipt(&runner, HEAD).state,
                    storage::InputState::InProgress
                );
                let drains = &runner.drain_probe.as_ref().unwrap().deadlines;
                assert!(!drains.is_empty());
                assert!(drains.iter().all(|d| *d <= cutoff), "{drains:?}");
                advance_to(&runner, cutoff);
                runner.turn();
                assert_eq!(receipt(&runner, HEAD).state, storage::InputState::Uncertain);
                runner.step(Step::HoldPane);
                runner.step(Step::ReleasePane);
                runner.run_for(Duration::from_secs(1));
                assert_eq!(runner.child.written, b"qu");
                assert_eq!(receipt(&runner, FOLLOWER).state, storage::InputState::Ready);
                assert_result(&runner, "partial", Some("deadline_expired"));
            }

            #[test]
            fn a_deferred_literal_without_a_fresh_comparison_stops_at_the_comparison_deadline() {
                let (mut runner, _) = native(false, Some(IDLE));
                turn_until(&mut runner, |r| r.child.written == LITERAL.as_bytes());
                runner.drain_probe = Some(DrainProbe {
                    fail: true,
                    ..Default::default()
                });
                runner.run_for(Duration::from_millis(2150));
                assert_eq!(receipt(&runner, HEAD).state, storage::InputState::Uncertain);
                assert_eq!(runner.child.written, LITERAL.as_bytes());
                assert_result(&runner, "partial", Some("composer_unreadable"));
            }

            #[test]
            fn a_deferred_verified_submit_preserves_its_margin_when_drainage_stalls() {
                let (mut runner, deadline) = native(false, Some(IDLE));
                advance_to(&runner, deadline - Duration::from_secs(3));
                turn_until(&mut runner, |r| r.child.written == LITERAL.as_bytes());
                runner.drain_probe = Some(DrainProbe {
                    fail: true,
                    ..Default::default()
                });
                let margin = deadline - Duration::from_millis(2250);
                advance_to(&runner, margin - Duration::from_millis(100));
                runner.turn();
                assert_eq!(
                    receipt(&runner, HEAD).state,
                    storage::InputState::InProgress
                );
                let drains = &runner.drain_probe.as_ref().unwrap().deadlines;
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
            fn a_deferred_comparison_timeout_keeps_the_last_observed_mismatch() {
                let (mut runner, _) = synthetic(|_| {}, LITERAL);
                runner.set_paint(Paint::Contradicting);
                turn_until(&mut runner, |r| r.child.written == LITERAL.as_bytes());
                runner.run_for(Duration::from_millis(1400));
                assert_eq!(
                    receipt(&runner, HEAD).state,
                    storage::InputState::InProgress
                );
                runner.drain_probe = Some(DrainProbe {
                    fail: true,
                    ..Default::default()
                });
                runner.run_for(Duration::from_secs(1));
                assert_eq!(runner.child.written, LITERAL.as_bytes());
                assert_result(&runner, "partial", Some("literal_mismatch"));
            }

            #[test]
            fn a_deferred_complete_submit_expires_at_its_verification_deadline() {
                let (mut runner, _) = native(false, None);
                let expected = prompt_program(LITERAL);
                turn_until(&mut runner, |r| r.child.written == expected);
                runner.drain_probe = Some(DrainProbe {
                    fail: true,
                    ..Default::default()
                });
                runner.run_for(Duration::from_millis(2150));
                assert_eq!(receipt(&runner, HEAD).state, storage::InputState::Uncertain);
                assert_eq!(runner.child.written, expected);
                assert_result(&runner, "submitted", Some("submit_unconfirmed"));
            }
        }

        const MID_WRITE: Interrupt = Interrupt {
            marker: "FORM_MID_WRITE",
            screen: APPROVAL,
        };
        /// Longer than two sweep intervals, so a sweep that could deliver would have done so.
        const SWEEP_WINDOW: Duration = Duration::from_millis(2500);

        fn submission(reply: &Result<InputControlReply>) -> &SubmissionResult {
            match reply {
                Ok(InputControlReply::Submission(submission)) => submission,
                Ok(_) => panic!("a submission reply"),
                Err(cause) => panic!("a submission reply, got {cause}"),
            }
        }

        #[test]
        fn the_sweep_types_each_pending_preview_once_oldest_first_and_stamps_it() {
            const SWEEP: Scenario = Scenario {
                name: "oldest first",
                screen: IDLE,
                redraw: Some(IDLE),
                interrupt: None,
                steps: &[
                    Step::Consumed("consumed before any sweep"),
                    Step::Message("first swept preview"),
                    Step::Message("second swept preview"),
                    Step::Run(Duration::from_secs(3)),
                ],
                events: &[],
            };
            let mut runner = SWEEP.run();
            let first = runner.preview_line("first swept preview");
            let second = runner.preview_line("second swept preview");
            assert_eq!(runner.typed(&first), 1);
            assert_eq!(runner.typed(&second), 1);
            assert!(runner.typed_at(&first) < runner.typed_at(&second));
            assert!(runner.notified("first swept preview"));
            assert!(runner.notified("second swept preview"));
            assert_eq!(runner.typed("consumed before any sweep"), 0);
            assert!(!runner.notified("consumed before any sweep"));
            assert_eq!(runner.finish(), (0, 0));
        }

        #[test]
        fn an_obstacle_defers_the_sweep_with_zero_bytes_until_it_clears() {
            const CASES: &[Scenario] = &[
                Scenario {
                    name: "a non-empty composer blocks delivery until it verifies empty",
                    screen: IDLE,
                    redraw: Some(IDLE),
                    interrupt: None,
                    steps: &[
                        Step::Screen(DRAFT),
                        Step::Run(Duration::from_millis(100)),
                        Step::Message("blocked preview"),
                        Step::Run(SWEEP_WINDOW),
                    ],
                    events: &[],
                },
                Scenario {
                    name: "a held pane lock defers the sweep until it is free",
                    screen: IDLE,
                    redraw: Some(IDLE),
                    interrupt: None,
                    steps: &[
                        Step::HoldPane,
                        Step::Message("blocked preview"),
                        Step::Run(SWEEP_WINDOW),
                    ],
                    events: &[],
                },
            ];
            for scenario in CASES {
                let name = scenario.name;
                let mut runner = scenario.run();
                assert!(runner.child.written.is_empty(), "{name}");
                assert!(!runner.notified("blocked preview"), "{name}");
                match runner.held_pane {
                    Some(_) => runner.step(Step::ReleasePane),
                    None => runner.step(Step::Screen(IDLE)),
                }
                runner.step(Step::Run(Duration::from_secs(10)));
                let line = runner.preview_line("blocked preview");
                assert_eq!(runner.typed(&line), 1, "{name}");
                assert!(runner.notified("blocked preview"), "{name}");
                assert_eq!(runner.finish(), (0, 0), "{name}");
            }
        }

        #[test]
        fn a_retried_head_waits_out_the_run_wide_backoff_and_precedes_a_newer_message() {
            const RETRY: Scenario = Scenario {
                name: "retried head",
                screen: IDLE,
                redraw: Some(IDLE),
                interrupt: None,
                steps: &[
                    Step::HoldPane,
                    Step::Message("head behind a busy pane"),
                    Step::Message("newer message"),
                    Step::Run(SWEEP_WINDOW),
                    Step::ReleasePane,
                ],
                events: &[],
            };
            let mut runner = RETRY.run();
            let released = runner.clock.now();
            let backoff = runner
                .sweep_backoff_until()
                .expect("a pane_input_busy hold arms the run-wide backoff");
            assert!(
                backoff >= released,
                "the backoff outlasts the release: {:?}",
                backoff.duration_since(released)
            );
            runner.step(Step::Run(
                backoff
                    .duration_since(released)
                    .saturating_sub(Duration::from_millis(10)),
            ));
            assert!(
                runner.child.written.is_empty(),
                "no preview byte is written while the backoff is armed"
            );
            runner.step(Step::Run(Duration::from_secs(10)));
            let head = runner.preview_line("head behind a busy pane");
            let newer = runner.preview_line("newer message");
            assert_eq!(runner.typed(&head), 1);
            assert_eq!(runner.typed(&newer), 1);
            assert!(runner.typed_at(&head) < runner.typed_at(&newer));
            assert!(
                runner.payloads("input_delivery_result").is_empty(),
                "a held and retried preview publishes no delivery result"
            );
            assert_eq!(runner.finish(), (0, 0));
        }

        #[test]
        fn a_control_prompt_queues_behind_an_in_flight_sweep_or_an_open_interaction() {
            const CASES: &[Scenario] = &[
                Scenario {
                    name: "a prompt arriving during a sweep attempt queues behind it",
                    screen: IDLE,
                    redraw: Some(IDLE),
                    interrupt: None,
                    steps: &[
                        Step::Message("ahead of the prompt"),
                        Step::Run(Duration::from_millis(1250)),
                        Step::Prompt {
                            key: "prompt:queued",
                            literal: "queued control prompt",
                        },
                    ],
                    events: &[],
                },
                Scenario {
                    name: "a prompt queued behind a form is written before the sweep",
                    screen: IDLE,
                    redraw: Some(IDLE),
                    interrupt: None,
                    steps: &[
                        Step::Screen(APPROVAL),
                        Step::Run(Duration::from_secs(1)),
                        Step::Prompt {
                            key: "prompt:queued",
                            literal: "queued control prompt",
                        },
                        Step::Message("behind the prompt"),
                        Step::Run(SWEEP_WINDOW),
                    ],
                    events: &["interaction_opened"],
                },
            ];
            for (index, scenario) in CASES.iter().enumerate() {
                let name = scenario.name;
                let mut runner = scenario.run();
                let reply = runner.replies.last().expect("the prompt replies");
                assert_eq!(submission(reply).status, SubmissionStatus::Queued, "{name}");
                assert_eq!(runner.typed("queued control prompt"), 0, "{name}");
                if index == 1 {
                    runner.step(Step::Screen(IDLE));
                }
                runner.step(Step::Run(Duration::from_secs(5)));
                assert_eq!(runner.typed("queued control prompt"), 1, "{name}");
                let (first, second) = if index == 0 {
                    (
                        runner.preview_line("ahead of the prompt"),
                        "queued control prompt".to_owned(),
                    )
                } else {
                    (
                        "queued control prompt".to_owned(),
                        runner.preview_line("behind the prompt"),
                    )
                };
                assert_eq!(runner.typed(&first), 1, "{name}");
                assert_eq!(runner.typed(&second), 1, "{name}");
                assert!(runner.typed_at(&first) < runner.typed_at(&second), "{name}");
                runner.finish();
            }
        }

        #[test]
        fn preview_result_replay_at_native_exit_publishes_the_queued_receipt_once() {
            const REPLAY: Scenario = Scenario {
                name: "queued prompt after an uncertain preview",
                screen: IDLE,
                redraw: Some(IDLE),
                interrupt: Some(MID_WRITE),
                steps: &[
                    Step::Message("interrupted preview FORM_MID_WRITE"),
                    Step::Run(Duration::from_secs(3)),
                    Step::Prompt {
                        key: "prompt:stopped",
                        literal: "queued at exit",
                    },
                ],
                events: &["input_delivery_result", "interaction_opened"],
            };
            let mut runner = REPLAY.run();
            let [Ok(InputControlReply::Submission(reply))] = runner.replies.as_slice() else {
                panic!("expected a single prompt receipt");
            };
            assert_eq!(reply.status, SubmissionStatus::Queued);
            let input_id = reply.input_id.unwrap();
            for _ in 0..2 {
                crate::runtime::service::publish_stopped_results(
                    &mut runner.coordinator,
                    &mut runner.fixture.conn,
                    runner.fixture.run.run_id,
                    &runner.controller,
                    runner.clock.as_ref(),
                )
                .unwrap();
                runner.settle();
                crate::broker::runtime::test_support::assert_one_inbox_result(
                    &runner.fixture.conn,
                    &runner.fixture.run,
                    input_id,
                );
            }
        }

        #[test]
        fn an_uncertain_preview_publishes_one_receipt_free_result_and_is_retyped_as_its_pointer_once_verified_empty()
         {
            const UNCERTAIN: Scenario = Scenario {
                name: "uncertain preview",
                screen: IDLE,
                redraw: Some(IDLE),
                interrupt: Some(MID_WRITE),
                steps: &[
                    Step::Message("retried preview FORM_MID_WRITE"),
                    Step::Run(Duration::from_secs(3)),
                ],
                events: &["input_delivery_result", "interaction_opened"],
            };
            let mut runner = UNCERTAIN.run();
            let body = "retried preview FORM_MID_WRITE";
            let line = runner.preview_line(body);
            let message_id = runner.message(body).message_id;
            let results: Vec<_> = runner
                .payloads("input_delivery_result")
                .into_iter()
                .filter(|result| result["message_id"] == message_id)
                .collect();
            assert_eq!(results.len(), 1, "{results:?}");
            assert_eq!(results[0]["input_id"], serde_json::Value::Null);
            assert_eq!(results[0]["delivery"]["status"], "uncertain");
            assert_eq!(results[0]["director_action"], serde_json::Value::Null);
            assert!(!runner.notified(body));
            runner.step(Step::Screen(IDLE));
            runner.step(Step::Run(Duration::from_secs(5)));
            assert_eq!(runner.typed(&line), 1, "the stopped literal");
            assert_eq!(
                runner.typed(&crate::runtime::preview::pointer_preview_line(
                    &runner.message(body)
                )),
                1,
                "the single retry is the pointer rung"
            );
            assert!(runner.notified(body));
            assert_eq!(
                runner
                    .payloads("input_delivery_result")
                    .iter()
                    .filter(|result| result["message_id"] == message_id)
                    .count(),
                1,
                "the retry publishes no further result"
            );
            runner.finish();
        }

        #[test]
        fn a_preview_behind_a_non_empty_composer_publishes_one_stall_event_at_the_stall_bound() {
            const BOUND: Duration = Duration::from_secs(2);
            const STALLED: Scenario = Scenario {
                name: "stalled preview",
                screen: IDLE,
                redraw: Some(IDLE),
                interrupt: None,
                steps: &[
                    Step::Screen(DRAFT),
                    Step::Run(Duration::from_millis(100)),
                    Step::Message("stalled behind a human draft"),
                    Step::Run(Duration::from_secs(1)),
                ],
                events: &[],
            };
            let mut runner = STALLED.run_with(|runner| runner.coordinator.set_stall_bound(BOUND));
            assert!(runner.payloads("input_delivery_stalled").is_empty());
            runner.step(Step::Run(BOUND + SWEEP_WINDOW));
            let stalls = runner.payloads("input_delivery_stalled");
            assert_eq!(
                stalls.len(),
                1,
                "published once per run and message: {stalls:?}"
            );
            let stall = &stalls[0];
            assert_eq!(
                stall["message_id"],
                runner.message("stalled behind a human draft").message_id
            );
            assert_eq!(
                stall["blocked_by_input_id"],
                serde_json::Value::Null,
                "{stall}"
            );
            assert!(stall["waiting_since"].as_str().is_some(), "{stall}");
            assert!(
                stall["director_action"]["instruction"]
                    .as_str()
                    .is_some_and(|instruction| !instruction.trim().is_empty()),
                "one instruction: {stall}"
            );
            assert!(runner.child.written.is_empty());
            runner.step(Step::Screen(IDLE));
            runner.step(Step::Run(Duration::from_secs(5)));
            assert!(runner.notified("stalled behind a human draft"));
            assert_eq!(runner.payloads("input_delivery_stalled").len(), 1);
            runner.finish();
        }

        #[test]
        fn a_head_that_stalls_again_after_an_interaction_archives_the_repeat_and_later_events_persist()
         {
            const BOUND: Duration = Duration::from_secs(2);
            const RESTARTED: Scenario = Scenario {
                name: "restarted head stall",
                screen: IDLE,
                redraw: Some(IDLE),
                interrupt: None,
                steps: &[
                    Step::Screen(APPROVAL),
                    Step::Run(Duration::from_secs(1)),
                    Step::Prompt {
                        key: "prompt:restarted-stall",
                        literal: "head that stalls twice",
                    },
                    Step::HoldPane,
                    Step::Screen(IDLE),
                    Step::Run(Duration::from_secs(1)),
                    Step::Screen(DRAFT),
                    Step::Run(Duration::from_millis(500)),
                    Step::ReleasePane,
                    Step::Run(Duration::from_secs(4)),
                    Step::Screen(APPROVAL),
                    Step::Run(Duration::from_secs(1)),
                    Step::HoldPane,
                    Step::Screen(IDLE),
                    Step::Run(Duration::from_secs(1)),
                    Step::Screen(DRAFT),
                    Step::Run(Duration::from_millis(500)),
                    Step::ReleasePane,
                    Step::Run(Duration::from_secs(4)),
                    Step::Screen(APPROVAL),
                    Step::Run(Duration::from_secs(1)),
                ],
                events: &[
                    "interaction_opened",
                    "interaction_closed",
                    "input_delivery_stalled",
                    "interaction_opened",
                    "interaction_closed",
                    "input_delivery_stalled",
                    "interaction_opened",
                ],
            };
            let mut runner = RESTARTED.run_with(|runner| runner.coordinator.set_stall_bound(BOUND));
            assert_eq!(runner.typed("head that stalls twice"), 0);
            let head = crate::broker::runtime::find_input(
                &runner.fixture.conn,
                runner.fixture.run.run_id,
                "prompt:restarted-stall",
            )
            .unwrap()
            .expect("the queued head has a receipt");
            let rows: Vec<(String, Option<i64>, Option<String>, serde_json::Value)> = runner
                .fixture
                .conn
                .prepare(
                    "SELECT notification_state,message_id,archive_reason,payload_json FROM member_runtime_events WHERE run_id=?1 AND kind='input_delivery_stalled' ORDER BY event_seq",
                )
                .unwrap()
                .query_map([runner.fixture.run.run_id], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        serde_json::from_str(&row.get::<_, String>(3)?).unwrap(),
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let [first, repeat] = rows.as_slice() else {
                panic!("two stalled records, got {rows:?}");
            };
            assert_eq!(first.0, "inbox", "{first:?}");
            assert!(first.1.is_some(), "{first:?}");
            assert_eq!(first.2, None, "{first:?}");
            assert_eq!(repeat.0, "archived", "{repeat:?}");
            assert_eq!(repeat.1, None, "{repeat:?}");
            assert_eq!(
                repeat.2.as_deref(),
                Some("duplicate_delivery"),
                "{repeat:?}"
            );
            for (_, _, _, payload) in &rows {
                assert_eq!(payload["input_id"], head.input_id, "{payload}");
            }
            assert!(
                first.3["waiting_since"] != repeat.3["waiting_since"],
                "the restarted watch carries its own wait start: {rows:?}"
            );
            let status = runner.writer.status();
            assert_eq!(status.diagnostic, None, "{status:?}");
            runner.finish();
        }

        #[test]
        fn an_uncertain_prompt_stops_queued_input_and_the_sweep_until_reconciled() {
            const STOPPED: Scenario = Scenario {
                name: "uncertain prompt",
                screen: IDLE,
                redraw: Some(IDLE),
                interrupt: Some(MID_WRITE),
                steps: &[
                    Step::Prompt {
                        key: "prompt:stopped-mid-write",
                        literal: "stopped prompt FORM_MID_WRITE",
                    },
                    Step::Run(Duration::from_secs(3)),
                    Step::Screen(IDLE),
                    Step::Run(Duration::from_secs(1)),
                    Step::Exec {
                        key: "exec:behind-the-uncertain-prompt",
                        literal: "printf behind",
                    },
                    Step::Message("preview behind the uncertain prompt"),
                    Step::Run(SWEEP_WINDOW),
                ],
                events: &[
                    "input_delivery_result",
                    "interaction_opened",
                    "interaction_closed",
                ],
            };
            let mut runner = STOPPED.run();
            assert_eq!(
                submission(&runner.replies[0]).status,
                SubmissionStatus::Uncertain
            );
            assert_eq!(
                submission(&runner.replies[1]).status,
                SubmissionStatus::Queued
            );
            assert_eq!(runner.typed("printf behind"), 0);
            let line = runner.preview_line("preview behind the uncertain prompt");
            assert_eq!(runner.typed(&line), 0);
            assert!(!runner.notified("preview behind the uncertain prompt"));
            runner.step(Step::Reconcile("prompt:stopped-mid-write"));
            runner.step(Step::Run(Duration::from_secs(10)));
            assert_eq!(runner.typed("printf behind"), 1);
            assert_eq!(runner.typed(&line), 1);
            assert!(
                runner.typed_at("printf behind") < runner.typed_at(&line),
                "the FIFO drains before the sweep"
            );
            runner.finish();
        }

        #[test]
        fn an_event_storage_fault_holds_input_until_the_writer_persists_again() {
            const FAULTED: Scenario = Scenario {
                name: "event fault",
                screen: IDLE,
                redraw: None,
                interrupt: None,
                steps: &[
                    Step::FailPersist(true),
                    Step::Screen(APPROVAL),
                    Step::Run(Duration::from_secs(1)),
                ],
                events: &[],
            };
            let mut runner = FAULTED.run();
            assert!(runner.writer.status().diagnostic.is_some());
            assert_eq!(
                runner.eligibility(),
                InputEligibility::Hold(GateReason::Gap)
            );
            runner.step(Step::FailPersist(false));
            runner.step(Step::Run(Duration::from_secs(5)));
            assert!(
                runner
                    .event_kinds()
                    .contains(&"interaction_opened".to_owned()),
                "{:?}",
                runner.event_kinds()
            );
            runner.finish();
        }

        #[test]
        fn a_rejected_event_degrades_without_a_gap_and_the_held_preview_is_delivered() {
            const REJECTED: Scenario = Scenario {
                name: "rejected opening",
                screen: IDLE,
                redraw: Some(IDLE),
                interrupt: None,
                steps: &[
                    Step::Arm(REJECT_OPENING),
                    Step::Screen(APPROVAL),
                    Step::Run(Duration::from_secs(1)),
                    Step::Message("preview held by the rejected form"),
                    Step::Run(Duration::from_secs(1)),
                    Step::Screen(IDLE),
                    Step::Run(Duration::from_secs(5)),
                ],
                events: &["runner_degraded", "runner_degraded"],
            };
            let mut runner = REJECTED.run();
            let body = "preview held by the rejected form";
            let line = runner.preview_line(body);
            let rejected: Vec<_> = runner
                .payloads("runner_degraded")
                .into_iter()
                .map(|payload| {
                    assert_eq!(payload["cause"]["kind"], "event_rejected", "{payload}");
                    payload["cause"]["rejected_kind"].clone()
                })
                .collect();
            assert_eq!(rejected, ["interaction_opened", "interaction_closed"]);
            let status = runner.writer.status();
            assert_eq!(status.diagnostic, None, "{status:?}");
            assert_eq!(status.gap_count, 0, "{status:?}");
            assert_eq!(runner.controller.status().gap_count, 0);
            assert_eq!(runner.typed(&line), 1, "the held preview is typed once");
            assert!(runner.notified(body));
            runner.finish();
        }
    }

    mod director_sweep {
        use std::cell::RefCell;
        use std::rc::Rc;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        use std::time::Instant;

        use serde_json::Value;
        use serde_json::json;

        use crate::broker::runtime as storage;
        use crate::coding_agent::ProfileCatalog;
        use crate::coding_agent::catalog::test_support as profiles;
        use crate::multiplexer::CommandRunner;
        use crate::multiplexer::RunError;
        use crate::runtime::diagnostics::RunnerDiagnostics;
        use crate::runtime::service::DirectorSweep;
        use crate::runtime::service::director_sweep_snapshot;
        use crate::runtime::test_support::Fixture;
        use crate::time::Clock;
        use crate::time::test_support::TestClock;

        const ROWS: u16 = 24;
        const COLS: u16 = 80;
        const HERDR_PANE: &str = "w1:p2";

        const PASTE_START: &str = "\x1b[200~";
        const PASTE_END: &str = "\x1b[201~";

        #[derive(Clone, Debug, PartialEq)]
        enum PaneEvent {
            Capture,
            Type(String),
            /// One bracketed write, its paste markers included.
            Paste(String),
            Submit(Vec<u8>),
        }

        #[derive(Clone, Copy, PartialEq)]
        enum Shown {
            Composer,
            Permission,
            Plain,
        }

        #[derive(Clone, Copy, PartialEq)]
        enum StopAt {
            Capture,
            FirstType,
            /// The first `set-buffer`, while no pane byte has been written.
            SetBuffer,
        }

        type SubmitProbe = Box<dyn FnOnce(Duration) -> Result<(), RunError>>;

        /// The Director's tmux pane behind a fake `tmux` binary: it answers the capture
        /// commands from its modelled screen, appends literal keys to its composer and empties
        /// the composer on the submit key.
        struct PaneState {
            height: u16,
            cols: u16,
            /// The pane is a herdr pane whose layout `rect` is this wide; its PTY stays `cols`
            /// wide and draws a full-width border row above its content.
            herdr_rect: Option<u16>,
            shown: Shown,
            native: Option<scoped_delivery::NativePane>,
            typed: String,
            submit_clears: bool,
            capture_failure: Option<String>,
            type_not_started: bool,
            poll_on_capture: Option<(String, i64)>,
            after_capture: Option<Box<dyn FnOnce()>>,
            before_submit: Option<SubmitProbe>,
            human_key_after_type: Option<&'static str>,
            /// A database the pane locks exclusively when the submit key arrives, as a
            /// concurrent writer that takes the lock between submission and the stamp.
            lock_on_submit: Option<String>,
            held_lock: Option<rusqlite::Connection>,
            /// How many captures after each typed chunk still show the composer without it, as
            /// a native composer that renders its input late.
            render_delay: usize,
            unrendered: usize,
            /// How many typed scalars the composer shows, as a composer whose window hides the
            /// rest; `None` shows them all.
            visible_prefix: Option<usize>,
            /// The typed composer shows its scroll marker when only part of the input is visible.
            clip_footer: bool,
            /// The first typed chunk replaces the composer with plain output.
            plain_after_type: bool,
            stop_at: Option<(StopAt, Arc<AtomicBool>)>,
            /// The tmux server's paste buffers by name.
            buffers: std::collections::HashMap<String, String>,
            events: Vec<PaneEvent>,
            calls: usize,
        }

        impl PaneState {
            /// Delivers one pane write to the composer; a bracketed paste types the text
            /// between its markers.
            fn write(&mut self, written: &str) -> Result<String, RunError> {
                if self.type_not_started {
                    return Err(RunError::NotStarted(
                        "literal subprocess did not spawn".into(),
                    ));
                }
                let first = !self
                    .events
                    .iter()
                    .any(|event| matches!(event, PaneEvent::Type(_) | PaneEvent::Paste(_)));
                let text = match written.strip_prefix(PASTE_START) {
                    Some(framed) => {
                        self.events.push(PaneEvent::Paste(written.to_owned()));
                        framed
                            .strip_suffix(PASTE_END)
                            .unwrap_or_else(|| panic!("an unclosed paste frame: {written:?}"))
                    }
                    None => {
                        assert!(
                            !written.contains('\x1b'),
                            "a plain write carries no ESC: {written:?}"
                        );
                        self.events.push(PaneEvent::Type(written.to_owned()));
                        written
                    }
                };
                self.typed.push_str(text);
                if let Some(native) = &mut self.native {
                    native.type_started();
                }
                self.unrendered = self.render_delay;
                if self.plain_after_type {
                    self.shown = Shown::Plain;
                }
                if let Some(key) = self.human_key_after_type.take() {
                    self.typed.push_str(key);
                }
                if first {
                    self.stop(StopAt::FirstType);
                }
                Ok(String::new())
            }

            /// The modelled pane as tmux shows it, including the Codex editor's painted chrome.
            fn rows(&self) -> Vec<String> {
                let logical: Vec<String> = match self.shown {
                    Shown::Composer => return self.codex_rows(),
                    Shown::Permission => [
                        "Synthetic permission request",
                        "Operation: rm -rf build",
                        "> Allow once",
                        "  Deny once",
                        "Request form: synthetic-only",
                        "Selection: ",
                    ]
                    .map(String::from)
                    .to_vec(),
                    Shown::Plain => vec!["plain output".into()],
                };
                let width = usize::from(self.cols);
                let mut rows: Vec<String> = logical
                    .iter()
                    .flat_map(|line| {
                        let chars: Vec<char> = line.chars().collect();
                        if chars.is_empty() {
                            return vec![String::new()];
                        }
                        chars
                            .chunks(width)
                            .map(|chunk| chunk.iter().collect())
                            .collect::<Vec<String>>()
                    })
                    .collect();
                let blank = usize::from(self.height).saturating_sub(rows.len());
                let mut screen = vec![String::new(); blank];
                screen.append(&mut rows);
                if self.herdr_rect.is_some() && blank > 0 {
                    screen[0] = "─".repeat(width);
                }
                screen
            }

            fn codex_rows(&self) -> Vec<String> {
                use unicode_width::UnicodeWidthChar;

                let rows = usize::from(self.height);
                let cols = usize::from(self.cols);
                let mut screen = vec![String::new(); rows];
                if rows < 4 || cols < 10 {
                    return screen;
                }
                let first = if self.typed.is_empty() {
                    "\x1b[1m›\x1b[0m \x1b[2mAsk Codex\x1b[0m".to_owned()
                } else {
                    "\x1b[1m›\x1b[0m \x1b[38;5;252m".to_owned()
                };
                let mut editor = vec![first];
                let mut col = 2;
                let displayed = self
                    .visible_prefix
                    .unwrap_or_else(|| self.typed.chars().count());
                for ch in self.typed.chars().take(displayed) {
                    let width = ch.width().unwrap_or(0);
                    if col + width >= cols {
                        editor.push("  \x1b[38;5;252m".into());
                        col = 2;
                    }
                    editor
                        .last_mut()
                        .expect("the composer has a prompt")
                        .push(ch);
                    col += width;
                }
                if self.clip_footer && !self.typed.is_empty() {
                    let padding = cols.saturating_sub(col + 1);
                    editor
                        .last_mut()
                        .expect("the composer has a prompt")
                        .push_str(&format!("\x1b[0;2m{:padding$}↑\x1b[0m", ""));
                }
                let bottom = rows - 2;
                let start = bottom.saturating_sub(editor.len()).max(1);
                for (row, line) in screen[start..bottom].iter_mut().zip(editor) {
                    *row = format!("{line}\x1b[0m");
                }
                screen[rows - 1] = "  GPT-6".into();
                if self.herdr_rect.is_some() && start > 1 {
                    screen[0] = "─".repeat(cols);
                }
                screen
            }

            fn metadata(&self) -> String {
                if let Some(native) = &self.native {
                    return native.metadata(self.height, self.cols);
                }
                let screen = self.rows();
                if self.shown == Shown::Composer
                    && let Some(row) = screen.iter().position(|row| row.starts_with("\x1b[1m›"))
                {
                    return format!("{} {} {row} 2 1\n", self.height, self.cols);
                }
                let last = screen.len() - 1;
                let cursor_col = screen[last].chars().count().min(usize::from(self.cols));
                format!("{} {} {last} {cursor_col} 1\n", self.height, self.cols)
            }

            fn stop(&self, stage: StopAt) {
                if let Some((at, flag)) = &self.stop_at
                    && *at == stage
                {
                    flag.store(true, Ordering::Release);
                }
            }
        }

        #[derive(Clone)]
        struct FakePane(Rc<RefCell<PaneState>>);

        impl FakePane {
            fn new() -> Self {
                Self(Rc::new(RefCell::new(PaneState {
                    height: ROWS,
                    cols: COLS,
                    herdr_rect: None,
                    shown: Shown::Composer,
                    native: None,
                    typed: String::new(),
                    submit_clears: true,
                    capture_failure: None,
                    type_not_started: false,
                    poll_on_capture: None,
                    after_capture: None,
                    before_submit: None,
                    human_key_after_type: None,
                    lock_on_submit: None,
                    held_lock: None,
                    render_delay: 0,
                    unrendered: 0,
                    visible_prefix: None,
                    clip_footer: false,
                    plain_after_type: false,
                    stop_at: None,
                    buffers: std::collections::HashMap::new(),
                    events: Vec::new(),
                    calls: 0,
                })))
            }

            fn state(&self) -> std::cell::RefMut<'_, PaneState> {
                self.0.borrow_mut()
            }

            fn events(&self) -> Vec<PaneEvent> {
                self.0.borrow().events.clone()
            }

            /// Answers a herdr `api snapshot` from the pane's rect width and viewport rows, and
            /// serves its reads and keys as the tmux pane does.
            fn run_herdr(&self, argv: &[String]) -> Result<String, RunError> {
                let command: Vec<&str> = argv[3..].iter().map(String::as_str).collect();
                let tmux = |parts: &[&str]| {
                    ["tmux", "-L", "herdr-fake"]
                        .iter()
                        .chain(parts)
                        .map(|part| (*part).to_owned())
                        .collect::<Vec<String>>()
                };
                match command.as_slice() {
                    ["api", "snapshot"] => {
                        let mut state = self.0.borrow_mut();
                        state.calls += 1;
                        let width = state.herdr_rect.expect("a herdr Director pane");
                        Ok(crate::multiplexer::test_support::herdr_envelope(json!({
                            "snapshot": {
                                "layouts": [{"panes": [{
                                    "focused": false,"pane_id": HERDR_PANE,
                                    "rect": {"height": state.height, "width": width, "x": 0, "y": 0}
                                }], "tab_id": "w1:t1"}],
                                "panes": [{
                                    "agent_status": "unknown","focused": false,"pane_id": HERDR_PANE,
                                    "scroll": {"max_offset_from_bottom": 0, "offset_from_bottom": 0, "viewport_rows": state.height},
                                    "workspace_id": "w1"
                                }],
                                "version": 1
                            }
                        })))
                    }
                    ["pane", "read", pane, ..] => {
                        self.run(&tmux(&["capture-pane", "-p", "-e", "-N", "-t", pane]))
                    }
                    ["pane", "send-text", pane, literal] => {
                        self.run(&tmux(&["send-keys", "-t", pane, "-l", "--", literal]))
                    }
                    ["pane", "send-keys", pane, "enter"] => {
                        self.run(&tmux(&["send-keys", "-t", pane, "-H", "0d"]))
                    }
                    other => panic!("unexpected herdr command for the Director pane: {other:?}"),
                }
            }

            /// Every byte written to the pane: plain chunks and bracketed pastes with their markers.
            fn typed_literals(&self) -> String {
                self.events()
                    .into_iter()
                    .filter_map(|event| match event {
                        PaneEvent::Type(chunk) | PaneEvent::Paste(chunk) => Some(chunk),
                        _ => None,
                    })
                    .collect()
            }

            fn submits(&self) -> usize {
                self.events()
                    .iter()
                    .filter(|event| matches!(event, PaneEvent::Submit(_)))
                    .count()
            }

            fn captures(&self) -> usize {
                self.events()
                    .iter()
                    .filter(|event| **event == PaneEvent::Capture)
                    .count()
            }
        }

        impl CommandRunner for FakePane {
            fn binary_exists(&self, name: &str) -> bool {
                name == "tmux" || name == "herdr"
            }

            fn run(&self, argv: &[String]) -> Result<String, RunError> {
                if argv[0] == "herdr" {
                    return self.run_herdr(argv);
                }
                let mut state = self.0.borrow_mut();
                state.calls += 1;
                assert_eq!(
                    argv[0], "tmux",
                    "the Director pane is a tmux pane: {argv:?}"
                );
                let command: Vec<&str> = argv[3..].iter().map(String::as_str).collect();
                match command.as_slice() {
                    ["display-message", "-p", "-t", _, format] => {
                        assert!(format.contains("#{pane_height}"), "{argv:?}");
                        if let Some(cause) = &state.capture_failure {
                            return Err(RunError::Failed {
                                stderr: cause.clone(),
                            });
                        }
                        Ok(state.metadata())
                    }
                    ["capture-pane", "-p", "-e", "-N", options @ ..] => {
                        let bounds = match options {
                            ["-t", _] => 0..state.height,
                            ["-S", start, "-E", end, "-t", _] => {
                                let start = start.parse::<u16>().unwrap();
                                let end = end.parse::<u16>().unwrap() + 1;
                                assert_eq!(end, state.height, "{argv:?}");
                                assert!(start < end, "{argv:?}");
                                start..end
                            }
                            _ => panic!("unexpected capture bounds: {argv:?}"),
                        };
                        state.events.push(PaneEvent::Capture);
                        state.stop(StopAt::Capture);
                        if let Some((path, director)) = state.poll_on_capture.take() {
                            let conn = rusqlite::Connection::open(path).unwrap();
                            assert_eq!(
                                crate::broker::messaging::poll_messages(&conn, director)
                                    .unwrap()
                                    .len(),
                                1
                            );
                        }
                        let PaneState {
                            native,
                            height,
                            cols,
                            typed,
                            herdr_rect,
                            ..
                        } = &mut *state;
                        if let Some(native) = native {
                            return Ok(native.capture(
                                bounds,
                                *height,
                                *cols,
                                typed,
                                herdr_rect.is_some(),
                            ));
                        }
                        let rows = if state.unrendered > 0 {
                            state.unrendered -= 1;
                            let typed = std::mem::take(&mut state.typed);
                            let rows = state.rows();
                            state.typed = typed;
                            rows
                        } else {
                            state.rows()
                        };
                        let mut body =
                            rows[usize::from(bounds.start)..usize::from(bounds.end)].join("\n");
                        body.push('\n');
                        Ok(body)
                    }
                    ["send-keys", "-t", _, "-l", "--", chunk] => {
                        assert!(
                            argv[2] == "herdr-fake" || !chunk.starts_with(PASTE_START),
                            "tmux pastes a bracketed literal through a buffer: {argv:?}"
                        );
                        state.write(chunk)
                    }
                    ["set-buffer", "-b", name, "--", chunk] => {
                        state
                            .buffers
                            .insert((*name).to_owned(), tmux_argument(chunk));
                        state.stop(StopAt::SetBuffer);
                        Ok(String::new())
                    }
                    ["set-buffer", "-a", "-b", name, "--", chunk] => {
                        state
                            .buffers
                            .get_mut(*name)
                            .unwrap_or_else(|| panic!("an appended buffer exists: {argv:?}"))
                            .push_str(&tmux_argument(chunk));
                        Ok(String::new())
                    }
                    ["paste-buffer", "-d", "-r", "-S", "-b", name, "-t", _] => {
                        let content = state.buffers[*name].clone();
                        let written = state.write(&content)?;
                        state.buffers.remove(*name);
                        Ok(written)
                    }
                    ["delete-buffer", "-b", name] => {
                        state.buffers.remove(*name);
                        Ok(String::new())
                    }
                    ["send-keys", "-t", _, "-H", hex @ ..] => {
                        let bytes = hex
                            .iter()
                            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
                            .collect();
                        state.events.push(PaneEvent::Submit(bytes));
                        let PaneState { native, typed, .. } = &mut *state;
                        if let Some(native) = native {
                            native.submitted(typed);
                        }
                        if state.submit_clears {
                            state.typed.clear();
                        }
                        if let Some(path) = state.lock_on_submit.take() {
                            state.held_lock = Some(exclusive_lock(&path));
                        }
                        Ok(String::new())
                    }
                    other => panic!("unexpected tmux command for the Director pane: {other:?}"),
                }
            }

            fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError> {
                if argv[0] == "tmux"
                    && argv.get(3).is_some_and(|arg| arg == "send-keys")
                    && argv.get(6).is_some_and(|arg| arg == "-H")
                {
                    let before_submit = self.state().before_submit.take();
                    if let Some(probe) = before_submit {
                        probe(timeout)?;
                    }
                }
                let response = self.run(argv);
                if argv[3] == "capture-pane" && response.is_ok() {
                    let after_capture = self.state().after_capture.take();
                    if let Some(after_capture) = after_capture {
                        after_capture();
                    }
                }
                response
            }
        }

        /// A tmux command argument as tmux reads it: a trailing `\;` is an escaped semicolon.
        fn tmux_argument(argument: &str) -> String {
            match argument.strip_suffix("\\;") {
                Some(head) => format!("{head};"),
                None => argument.to_owned(),
            }
        }

        /// The Codex layout with test geometry, a test permission rule and a plain delivery limit.
        fn catalog(multiplexers: Option<&[&str]>, max: u64) -> ProfileCatalog {
            catalog_with(multiplexers, max, |_| {})
        }

        /// The Director-delivering catalog with its composer capability adjusted by `change`.
        fn delivering_with(change: impl FnOnce(&mut Value)) -> ProfileCatalog {
            catalog_with(Some(&["tmux", "herdr"]), 1024, change)
        }

        fn catalog_with(
            multiplexers: Option<&[&str]>,
            max: u64,
            change: impl FnOnce(&mut Value),
        ) -> ProfileCatalog {
            let mut value = profiles::bundled_files();
            let composer = &mut value["codex"]["profile"]["capabilities"]["composer"];
            composer["geometry"] = profiles::synthetic_geometry();
            composer["geometry"]["margin_columns"] = json!(3);
            composer["geometry"]["reserved_rows"] = json!(3);
            composer["geometry"]["text_window"] = Value::Null;
            composer["text"]["wrap"] = json!("char");
            change(composer);
            let permission =
                profiles::synthetic_definitions()["codex"]["profile"]["rules"][0].clone();
            value["codex"]["profile"]["rules"]
                .as_array_mut()
                .unwrap()
                .push(permission);
            value["codex"]["profile"]["capabilities"]["detection"] =
                json!({"rule_ids":[profiles::RULE],"fixture_ids":[profiles::FIXTURE]});
            if let Some(multiplexers) = multiplexers {
                let delivery = &mut value["codex"]["profile"]["capabilities"]["director_delivery"];
                delivery["multiplexers"] = json!(multiplexers);
                delivery["literal_framing"] = json!("plain");
                delivery["plain_limit"] = json!({"unit":"scalars","max":max});
            } else {
                value["codex"]["profile"]["capabilities"]
                    .as_object_mut()
                    .expect("the Codex capability registry is an object")
                    .remove("director_delivery");
            }
            ProfileCatalog::from_files(&value).unwrap_or_else(|error| panic!("{}", error.message()))
        }

        fn delivering() -> ProfileCatalog {
            catalog(Some(&["tmux", "herdr"]), 1024)
        }

        /// A running member run whose fleet's root Director runs codex in a tmux pane.
        struct DirectorRun {
            fixture: Fixture,
            clock: Arc<TestClock>,
            pane: FakePane,
            diagnostics: RunnerDiagnostics,
            stop: Arc<AtomicBool>,
        }

        impl DirectorRun {
            fn new() -> Self {
                let mut fixture = Fixture::new();
                fixture
                    .conn
                    .execute(
                        "UPDATE member_runs SET status='running',owner_kind='runner' WHERE run_id=?1",
                        [fixture.run.run_id],
                    )
                    .unwrap();
                fixture
                    .conn
                    .execute(
                        "UPDATE member_placements SET coding_agent='codex' WHERE member_id=?1",
                        [fixture.run.director_member_id],
                    )
                    .unwrap();
                fixture.run = storage::get_run(&fixture.conn, fixture.run.run_id).unwrap();
                Self {
                    fixture,
                    clock: Arc::new(TestClock::starting_at(
                        Instant::now() + crate::runtime::test_support::VIRTUAL_LEAD,
                    )),
                    pane: FakePane::new(),
                    diagnostics: RunnerDiagnostics::default(),
                    stop: Arc::new(AtomicBool::new(false)),
                }
            }

            fn sweep(&self, catalog: ProfileCatalog) -> DirectorSweep {
                DirectorSweep::new(
                    self.fixture.run.clone(),
                    catalog,
                    Rc::new(self.pane.clone()) as Rc<dyn CommandRunner>,
                    self.clock.clone() as Arc<dyn Clock>,
                    self.diagnostics.clone(),
                )
            }

            fn tick(&mut self, sweep: &mut DirectorSweep) {
                sweep
                    .tick(&mut self.fixture.conn, &self.stop, None)
                    .unwrap();
            }

            /// Ticks once per second for `seconds` of virtual time.
            fn tick_for(&mut self, sweep: &mut DirectorSweep, seconds: u64) {
                for _ in 0..seconds {
                    self.tick(sweep);
                    self.clock.advance(Duration::from_secs(1));
                }
            }

            fn send(&mut self, from: i64, body: &str) -> crate::broker::MessageRecord {
                let director = self.fixture.run.director_member_id;
                crate::broker::send_message(&mut self.fixture.conn, from, director, body).unwrap()
            }

            fn report(&mut self, body: &str) -> crate::broker::MessageRecord {
                self.send(self.fixture.run.member_id, body)
            }

            /// Moves the Director to a herdr pane whose PTY is `pty_cols` wide inside a layout
            /// `rect` `rect_width` wide, `rows` high.
            fn on_herdr(&mut self, rows: u16, pty_cols: u16, rect_width: u16) {
                self.fixture
                    .conn
                    .execute(
                        "UPDATE member_placements SET backend='herdr',mux_server='herdr-fake',mux_session='w1',mux_window_id='w1:t1',mux_pane_id=?2 WHERE member_id=?1",
                        rusqlite::params![self.fixture.run.director_member_id, HERDR_PANE],
                    )
                    .unwrap();
                let mut state = self.pane.state();
                state.height = rows;
                state.cols = pty_cols;
                state.herdr_rect = Some(rect_width);
            }

            fn typings(&self, message_id: i64) -> i64 {
                self.fixture
                    .conn
                    .query_row(
                        "SELECT preview_typings FROM messages WHERE message_id=?1",
                        [message_id],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            fn set_typings(&self, message_id: i64, typings: i64) {
                self.fixture
                    .conn
                    .execute(
                        "UPDATE messages SET preview_typings=?2 WHERE message_id=?1",
                        [message_id, typings],
                    )
                    .unwrap();
            }

            fn parked_until(&self, message_id: i64) -> Option<String> {
                self.fixture
                    .conn
                    .query_row(
                        "SELECT preview_parked_until FROM messages WHERE message_id=?1",
                        [message_id],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            fn notified(&self, message_id: i64) -> bool {
                self.fixture
                    .conn
                    .query_row(
                        "SELECT notified_at IS NOT NULL FROM messages WHERE message_id=?1",
                        [message_id],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            fn director_placement(&self) -> crate::broker::Placement {
                crate::broker::get_member(
                    &self.fixture.conn,
                    self.fixture.run.director_member_id,
                    self.fixture.run.fleet_id,
                )
                .unwrap()
                .unwrap()
                .placement
            }

            fn url(&self) -> String {
                format!("sqlite:///{}", self.fixture.conn.path().unwrap())
            }

            fn director_diagnostics(&self) -> Vec<(String, i64)> {
                self.diagnostics
                    .snapshot()
                    .0
                    .into_iter()
                    .filter(|entry| {
                        entry.source == storage::RunnerDiagnosticSource::DirectorDelivery
                    })
                    .map(|entry| (entry.message, entry.count))
                    .collect()
            }

            fn director_delivery_reports(&self) -> Vec<(String, i64)> {
                self.director_diagnostics()
                    .into_iter()
                    .filter(|(text, _)| text.starts_with("director delivery: "))
                    .collect()
            }

            fn runtime_events(&self) -> i64 {
                self.fixture
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM member_runtime_events WHERE run_id=?1",
                        [self.fixture.run.run_id],
                        |row| row.get(0),
                    )
                    .unwrap()
            }

            fn second_member(&mut self) -> i64 {
                crate::broker::members::test_support::register(
                    &mut self.fixture.conn,
                    self.fixture.run.fleet_id,
                    "second",
                    Some("%7"),
                )
            }

            /// Moves the message's creation time and returns the stored message.
            fn set_created_at(
                &self,
                message_id: i64,
                created_at: &str,
            ) -> crate::broker::MessageRecord {
                self.fixture
                    .conn
                    .execute(
                        "UPDATE messages SET created_at=?1 WHERE message_id=?2",
                        rusqlite::params![created_at, message_id],
                    )
                    .unwrap();
                crate::broker::get_message(&self.fixture.conn, message_id).unwrap()
            }
        }

        fn line(message: &crate::broker::MessageRecord) -> String {
            crate::runtime::preview::canonical_preview_line(message)
        }

        /// The message is `completed` at its `notified_at`, as a consuming stamp leaves it.
        fn consumed(run: &DirectorRun, message_id: i64) -> bool {
            run.fixture
                .conn
                .query_row(
                    "SELECT status_state='completed' AND status_timestamp IS notified_at FROM messages WHERE message_id=?1",
                    [message_id],
                    |row| row.get(0),
                )
                .unwrap()
        }

        /// A second connection holding the exclusive SQLite lock, as a concurrent writer does.
        fn exclusive_lock(path: &str) -> rusqlite::Connection {
            let holder = rusqlite::Connection::open(path).unwrap();
            holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
            holder
        }

        fn database_path(run: &DirectorRun) -> String {
            run.fixture
                .conn
                .path()
                .expect("the fixture database is a file")
                .to_owned()
        }

        /// Every stored Director diagnostic takes one of the specified forms.
        fn assert_contract_diagnostics(run: &DirectorRun) {
            for (message, _) in run.director_diagnostics() {
                assert!(
                    ["held: ", "uncertain: ", "unavailable: "]
                        .iter()
                        .any(|form| message.contains(form)),
                    "{message}"
                );
            }
        }

        #[test]
        fn a_stop_after_the_first_tmux_literal_chunk_writes_no_further_chunk() {
            let mut run = DirectorRun::new();
            let message = run.report(&"c".repeat(400));
            let preview = line(&message);
            assert!(
                preview.chars().count() > 256,
                "the literal spans two chunks"
            );
            run.pane.state().stop_at = Some((StopAt::FirstType, run.stop.clone()));
            let mut sweep = run.sweep(delivering());
            run.tick(&mut sweep);
            let chunks: Vec<String> = run
                .pane
                .events()
                .into_iter()
                .filter_map(|event| match event {
                    PaneEvent::Type(chunk) => Some(chunk),
                    _ => None,
                })
                .collect();
            assert_eq!(chunks, [preview.chars().take(256).collect::<String>()]);
            assert_eq!(run.pane.submits(), 0, "no submit key");
            assert!(!run.notified(message.message_id));
            assert!(
                run.director_diagnostics().contains(&(
                    format!(
                        "director delivery: message {} uncertain: runner_stopped",
                        message.message_id
                    ),
                    1
                )),
                "{:?}",
                run.director_diagnostics()
            );
        }

        mod storage_busy {
            use super::*;

            #[test]
            fn a_busy_snapshot_holds_under_the_doubling_backoff_and_writes_nothing() {
                let mut run = DirectorRun::new();
                let message = run.report("waits for storage");
                let mut sweep = run.sweep(delivering());
                let lock = exclusive_lock(&database_path(&run));
                for backoff in [1, 2] {
                    let now = run.clock.now();
                    run.tick(&mut sweep);
                    assert_eq!(
                        sweep.backoff_until(),
                        Some(now + Duration::from_secs(backoff)),
                        "a {backoff} s backoff"
                    );
                    assert!(
                        run.pane.events().is_empty(),
                        "no capture and no byte while storage is busy"
                    );
                    run.clock.advance(Duration::from_secs(backoff));
                }
                drop(lock);
                run.tick(&mut sweep);
                assert_eq!(run.pane.typed_literals(), line(&message));
                assert_eq!(run.pane.submits(), 1);
                assert!(run.notified(message.message_id));
                assert_eq!(
                    sweep.backoff_until(),
                    None,
                    "a confirmed submission resets the backoff"
                );
                assert_contract_diagnostics(&run);
            }

            #[test]
            fn a_hold_continued_by_busy_storage_reports_storage_unavailable_after_three_minutes() {
                let mut run = DirectorRun::new();
                let message = run.report("held behind a draft, then by busy storage");
                run.pane.state().typed = "a draft".into();
                let mut sweep = run.sweep(delivering());
                run.tick(&mut sweep);
                assert_eq!(run.pane.submits(), 0, "the draft holds the preview");
                run.clock.advance(Duration::from_secs(180));
                let lock = exclusive_lock(&database_path(&run));
                run.tick(&mut sweep);
                drop(lock);
                assert_eq!(
                    run.director_diagnostics(),
                    [(
                        format!(
                            "director delivery: message {} held: storage_unavailable",
                            message.message_id
                        ),
                        1
                    )]
                );
                assert!(!run.notified(message.message_id));
                assert_eq!(run.pane.state().typed, "a draft", "nothing is typed");
            }

            #[test]
            fn busy_storage_at_the_stamp_after_submission_is_an_uncertain_preview() {
                let mut run = DirectorRun::new();
                let message = run.report("stamped while storage is busy");
                run.pane.state().lock_on_submit = Some(database_path(&run));
                let mut sweep = run.sweep(delivering());
                let now = run.clock.now();
                run.tick(&mut sweep);
                assert_eq!(run.pane.submits(), 1, "the preview was submitted");
                drop(run.pane.state().held_lock.take());
                assert!(
                    !run.notified(message.message_id),
                    "the stamp did not commit"
                );
                assert_eq!(
                    run.director_diagnostics(),
                    [(
                        format!(
                            "director delivery: message {} uncertain: storage_unavailable",
                            message.message_id
                        ),
                        1
                    )]
                );
                assert!(
                    sweep.backoff_until().is_some_and(|until| until > now),
                    "the storage failure backs off"
                );
            }
        }

        mod sweep_thread {
            use std::cell::RefCell;
            use std::sync::Mutex;
            use std::sync::mpsc;

            use super::*;
            use crate::runtime::service::AFTER_PARK_WRITE;
            use crate::runtime::service::DIRECTOR_SWEEP_INTERVAL;
            use crate::runtime::service::DirectorSweepThread;

            /// The Director pane whose first metadata read blocks until released and whose
            /// capture then hangs for its whole timeout, as a stuck tmux client does.
            struct HungPane {
                pane: FakePane,
                entered: RefCell<Option<mpsc::Sender<()>>>,
                release: mpsc::Receiver<()>,
                capture_timeout: Arc<Mutex<Option<Duration>>>,
                clock: Arc<TestClock>,
            }

            impl CommandRunner for HungPane {
                fn binary_exists(&self, name: &str) -> bool {
                    self.pane.binary_exists(name)
                }

                fn run(&self, argv: &[String]) -> Result<String, RunError> {
                    self.pane.run(argv)
                }

                fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError> {
                    match argv[3].as_str() {
                        "display-message" => {
                            if let Some(entered) = self.entered.borrow_mut().take() {
                                entered.send(()).unwrap();
                                self.release.recv().unwrap();
                            }
                            self.pane.run(argv)
                        }
                        "capture-pane" => {
                            assert!(
                                self.capture_timeout
                                    .lock()
                                    .unwrap()
                                    .replace(timeout)
                                    .is_none()
                            );
                            self.clock.advance(timeout);
                            Err(RunError::Timeout)
                        }
                        _ => self.pane.run(argv),
                    }
                }
            }

            /// Joins `thread` on another thread so a sweep that never stops fails the test
            /// instead of hanging it.
            fn join_within(thread: DirectorSweepThread, shutdown: Instant, limit: Duration) {
                let (joined, done) = mpsc::channel();
                std::thread::spawn(move || {
                    thread.stop_and_join(shutdown);
                    joined.send(()).unwrap();
                });
                done.recv_timeout(limit)
                    .expect("the sweep thread stops and joins");
            }

            fn stop_paused_worker(
                thread: DirectorSweepThread,
                shutdown: Instant,
                release: mpsc::Sender<()>,
            ) {
                let stopping = thread.stop.clone();
                std::thread::scope(|scope| {
                    scope.spawn(move || {
                        let limit = Instant::now() + Duration::from_secs(10);
                        while !stopping.load(Ordering::Acquire) {
                            assert!(Instant::now() < limit, "stop is published");
                            std::thread::yield_now();
                        }
                        release.send(()).unwrap();
                    });
                    join_within(thread, shutdown, Duration::from_secs(2));
                });
            }

            struct BetweenPasses {
                clock: Arc<TestClock>,
                path: String,
                message_id: i64,
                parked: mpsc::Sender<()>,
                resume: Mutex<mpsc::Receiver<()>>,
            }

            impl Clock for BetweenPasses {
                fn now(&self) -> Instant {
                    self.clock.now()
                }

                fn wall_now(&self) -> jiff::Timestamp {
                    self.clock.wall_now()
                }

                fn monotonic_sample(&self) -> crate::error::Result<crate::time::MonotonicSample> {
                    self.clock.monotonic_sample()
                }

                fn sleep(&self, duration: Duration) {
                    if duration == crate::runtime::service::DIRECTOR_SWEEP_IDLE {
                        let conn = rusqlite::Connection::open(&self.path).unwrap();
                        if storage::preview_parked_until(&conn, self.message_id)
                            .unwrap()
                            .is_some()
                        {
                            self.parked.send(()).unwrap();
                            self.resume
                                .lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(10))
                                .unwrap();
                        }
                    }
                    self.clock.sleep(duration);
                }

                fn shutdown_unit(&self) -> Duration {
                    self.clock.shutdown_unit()
                }

                fn kind(&self) -> crate::time::ClockKind {
                    self.clock.kind()
                }
            }

            struct ThreadPane {
                pane: FakePane,
                events: mpsc::Sender<Vec<PaneEvent>>,
                draft_on_capture: Option<Arc<AtomicBool>>,
            }

            impl Drop for ThreadPane {
                fn drop(&mut self) {
                    let _ = self.events.send(self.pane.events());
                }
            }

            impl CommandRunner for ThreadPane {
                fn binary_exists(&self, name: &str) -> bool {
                    self.pane.binary_exists(name)
                }

                fn run(&self, argv: &[String]) -> Result<String, RunError> {
                    self.pane.run(argv)
                }

                fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError> {
                    if argv[3] == "capture-pane"
                        && self
                            .draft_on_capture
                            .as_ref()
                            .is_some_and(|draft| draft.load(Ordering::Acquire))
                    {
                        let mut state = self.pane.state();
                        state.typed = "an unrelated draft".into();
                        state.visible_prefix = None;
                        state.clip_footer = false;
                    }
                    self.pane.run_for(argv, timeout)
                }
            }

            struct ParkWorker {
                thread: DirectorSweepThread,
                persisted: mpsc::Receiver<()>,
                release: mpsc::Sender<()>,
                recorded: mpsc::Receiver<Vec<PaneEvent>>,
            }

            fn start_park_worker(
                body: &str,
                prior: i64,
                draft_on_capture: Option<Arc<AtomicBool>>,
                install_hooks: impl FnOnce() + Send + 'static,
            ) -> (DirectorRun, crate::broker::MessageRecord, ParkWorker) {
                let mut run = DirectorRun::new();
                let message = run.report(body);
                run.set_typings(message.message_id, prior);
                let (parked, persisted) = mpsc::channel();
                let (release, resume) = mpsc::channel();
                let (events, recorded) = mpsc::channel();
                let clock = Arc::new(BetweenPasses {
                    clock: run.clock.clone(),
                    path: database_path(&run),
                    message_id: message.message_id,
                    parked,
                    resume: Mutex::new(resume),
                });
                let thread = DirectorSweepThread::start_with_runner(
                    run.url(),
                    run.fixture.run.clone(),
                    delivering(),
                    clock,
                    run.diagnostics.clone(),
                    move || {
                        install_hooks();
                        let pane = FakePane::new();
                        pane.state().visible_prefix = Some(20);
                        pane.state().clip_footer = true;
                        Rc::new(ThreadPane {
                            pane,
                            events,
                            draft_on_capture,
                        })
                    },
                );
                (
                    run,
                    message,
                    ParkWorker {
                        thread,
                        persisted,
                        release,
                        recorded,
                    },
                )
            }

            fn input_events(recorded: mpsc::Receiver<Vec<PaneEvent>>) -> Vec<PaneEvent> {
                recorded
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap()
                    .into_iter()
                    .filter(|event| !matches!(event, PaneEvent::Capture))
                    .collect()
            }

            fn stop_between_passes(prior: i64, blocked: bool) {
                let (mut run, message, worker) =
                    start_park_worker("shutdown between park passes", prior, None, || {});
                let id = message.message_id;
                worker
                    .persisted
                    .recv_timeout(Duration::from_secs(10))
                    .expect("worker pauses after persisting the park");
                let deadline = run.parked_until(id).expect("live park");
                assert_eq!(run.typings(id), prior + 1);
                let holder = blocked.then(|| exclusive_lock(&database_path(&run)));
                let shutdown = run.clock.now() + Duration::from_millis(300);
                stop_paused_worker(worker.thread, shutdown, worker.release);
                drop(holder);
                let events = worker
                    .recorded
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap();
                let literal: String = events
                    .iter()
                    .filter_map(|event| match event {
                        PaneEvent::Type(chunk) => Some(chunk.as_str()),
                        _ => None,
                    })
                    .collect();
                let expected = if prior == 0 {
                    line(&message)
                } else {
                    crate::runtime::preview::pointer_preview_line(&message)
                };
                assert_eq!(literal, expected);
                assert!(
                    events
                        .iter()
                        .all(|event| !matches!(event, PaneEvent::Submit(_)))
                );
                assert_eq!(run.typings(id), prior + 1);
                assert_eq!(run.notified(id), prior == 1 && !blocked);
                assert_eq!(run.parked_until(id), blocked.then_some(deadline));
                if blocked {
                    run.clock
                        .advance(crate::runtime::input::LATE_SUBMISSION_WINDOW);
                    let mut successor = run.sweep(delivering());
                    run.tick(&mut successor);
                    assert!(run.notified(id));
                    assert_eq!(run.parked_until(id), None);
                    assert_eq!(run.typings(id), 2);
                    assert!(run.pane.events().is_empty());
                }
            }

            #[test]
            fn park_release_stops_the_thread_between_passes_after_the_first_typing() {
                stop_between_passes(0, false);
            }

            #[test]
            fn park_release_stops_the_thread_between_passes_after_the_second_typing() {
                stop_between_passes(1, false);
            }

            #[test]
            fn park_release_preserves_the_second_typing_when_shutdown_storage_is_blocked() {
                stop_between_passes(1, true);
            }

            #[test]
            fn stop_and_join_settles_a_committed_park_after_its_write_deadline() {
                let (expired, expiration) = mpsc::channel();
                let (run, message, worker) = start_park_worker(
                    "park committed before the write deadline",
                    1,
                    None,
                    move || {
                        AFTER_PARK_WRITE.with(|hook| {
                            assert!(
                                hook.replace(Some(Box::new(move |deadline| {
                                    std::thread::sleep(
                                        deadline.saturating_duration_since(Instant::now()),
                                    );
                                    assert!(Instant::now() >= deadline);
                                    expired.send(()).unwrap();
                                })))
                                .is_none()
                            );
                        });
                    },
                );
                let id = message.message_id;
                worker
                    .persisted
                    .recv_timeout(Duration::from_secs(10))
                    .expect("worker pauses after the park write's postcheck");
                expiration.try_recv().expect("the write deadline elapsed");
                let deadline = run.parked_until(id).expect("the second typing is parked");
                assert!(run.clock.wall_stamp() < deadline);
                assert_eq!(run.typings(id), 2);
                assert!(!run.notified(id));

                stop_paused_worker(
                    worker.thread,
                    run.clock.now() + Duration::from_secs(1),
                    worker.release,
                );

                assert_eq!(run.parked_until(id), None);
                assert_eq!(run.typings(id), 2);
                assert!(run.notified(id));
                let keys = input_events(worker.recorded);
                let pointer = crate::runtime::preview::pointer_preview_line(&message);
                assert_eq!(keys, [PaneEvent::Type(pointer)]);
            }

            #[test]
            fn stop_and_join_retries_a_failed_second_typing_stamp() {
                let draft = Arc::new(AtomicBool::new(false));
                let (run, message, worker) = start_park_worker(
                    "shutdown after a failed park settlement",
                    1,
                    Some(draft.clone()),
                    || {},
                );
                let id = message.message_id;
                worker
                    .persisted
                    .recv_timeout(Duration::from_secs(10))
                    .expect("worker pauses after persisting the second typing");
                let deadline = run.parked_until(id).expect("live park");
                run.fixture
                    .conn
                    .execute_batch(
                        "CREATE TRIGGER refuse_shutdown_stamp BEFORE UPDATE OF notified_at ON messages
                         BEGIN SELECT RAISE(ABORT, 'shutdown fixture refused the stamp'); END;",
                    )
                    .unwrap();
                draft.store(true, Ordering::Release);
                run.clock.advance(DIRECTOR_SWEEP_INTERVAL);
                worker.release.send(()).unwrap();
                worker
                    .persisted
                    .recv_timeout(Duration::from_secs(10))
                    .expect("worker pauses after the failed stamp");
                assert!(run.clock.wall_stamp() < deadline);
                assert_eq!(run.parked_until(id).as_deref(), Some(deadline.as_str()));
                assert_eq!(run.typings(id), 2);
                assert!(!run.notified(id));
                let diagnostics = run.director_diagnostics();
                assert!(
                    diagnostics
                        .iter()
                        .any(|(text, _)| text.contains("shutdown fixture refused the stamp")),
                    "the contradicting composer reached the stamp: {diagnostics:?}"
                );

                run.fixture
                    .conn
                    .execute_batch("DROP TRIGGER refuse_shutdown_stamp")
                    .unwrap();
                stop_paused_worker(
                    worker.thread,
                    run.clock.now() + Duration::from_secs(1),
                    worker.release,
                );

                assert_eq!(run.parked_until(id), None);
                assert_eq!(run.typings(id), 2);
                assert!(run.notified(id));
                assert_eq!(
                    crate::broker::get_message(&run.fixture.conn, id)
                        .unwrap()
                        .status,
                    crate::broker::MessageStatus::InputRequired
                );
                let keys = input_events(worker.recorded);
                let pointer = crate::runtime::preview::pointer_preview_line(&message);
                assert_eq!(keys, [PaneEvent::Type(pointer)]);
            }

            fn stop_during_park_storage_wait(settlement: bool) {
                let (busy, waiting) = mpsc::channel();
                let (run, message, worker) =
                    start_park_worker("shutdown during a park storage wait", 1, None, move || {
                        crate::db::test_support::DATABASE_BUSY.with(|hook| {
                            assert!(
                                hook.replace(Some(Box::new(move || busy.send(()).unwrap())))
                                    .is_none()
                            );
                        });
                    });
                let id = message.message_id;
                worker
                    .persisted
                    .recv_timeout(Duration::from_secs(10))
                    .expect("worker pauses after persisting the park");
                let deadline = run.parked_until(id).expect("live park");
                let holder = if settlement {
                    let holder = rusqlite::Connection::open(database_path(&run)).unwrap();
                    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
                    run.clock
                        .advance(crate::runtime::input::LATE_SUBMISSION_WINDOW);
                    holder
                } else {
                    run.clock.advance(DIRECTOR_SWEEP_INTERVAL);
                    assert!(run.clock.wall_stamp() < deadline);
                    exclusive_lock(&database_path(&run))
                };
                worker.release.send(()).unwrap();
                waiting
                    .recv_timeout(Duration::from_secs(2))
                    .expect("the parked sweep reaches SQLite's busy handler");

                let shutdown = run.clock.now() + Duration::from_millis(300);
                join_within(worker.thread, shutdown, Duration::from_secs(2));
                drop(holder);

                assert_eq!(run.parked_until(id), Some(deadline));
                assert_eq!(run.typings(id), 2);
                assert!(!run.notified(id));
                let keys = input_events(worker.recorded);
                let pointer = crate::runtime::preview::pointer_preview_line(&message);
                assert_eq!(keys, [PaneEvent::Type(pointer)]);
            }

            #[test]
            fn stop_and_join_clips_an_active_park_settlement_wait() {
                stop_during_park_storage_wait(true);
            }

            #[test]
            fn stop_and_join_clips_an_active_park_read_wait() {
                stop_during_park_storage_wait(false);
            }

            #[test]
            fn stop_and_join_returns_by_the_shutdown_deadline_with_the_in_flight_attempt_clipped() {
                let mut run = DirectorRun::new();
                let message = run.report("in flight at shutdown");
                let clock = run.clock.clone();
                let (entered_tx, entered) = mpsc::channel();
                let (release, release_rx) = mpsc::channel();
                let capture_timeout = Arc::new(Mutex::new(None));
                let recorded = capture_timeout.clone();
                let pane_clock = clock.clone();
                let thread = DirectorSweepThread::start_with_runner(
                    format!("sqlite:///{}", database_path(&run)),
                    run.fixture.run.clone(),
                    delivering(),
                    clock.clone(),
                    run.diagnostics.clone(),
                    move || {
                        Rc::new(HungPane {
                            pane: FakePane::new(),
                            entered: RefCell::new(Some(entered_tx)),
                            release: release_rx,
                            capture_timeout: recorded,
                            clock: pane_clock,
                        }) as Rc<dyn CommandRunner>
                    },
                );
                entered
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the attempt reaches its first capture");
                let shutdown = clock.now() + Duration::from_millis(600);
                let stopping = thread.stop.clone();
                let (joined, done) = mpsc::channel();
                std::thread::spawn(move || {
                    thread.stop_and_join(shutdown);
                    joined.send(()).unwrap();
                });
                let handoff_limit = Instant::now() + Duration::from_secs(10);
                while !stopping.load(Ordering::Acquire) {
                    assert!(
                        Instant::now() < handoff_limit,
                        "the stop request is published"
                    );
                    std::thread::yield_now();
                }
                clock.advance(Duration::from_millis(100));
                release.send(()).unwrap();
                done.recv_timeout(Duration::from_secs(10))
                    .expect("the sweep thread stops and joins");
                assert_eq!(
                    *capture_timeout.lock().unwrap(),
                    Some(Duration::from_millis(500))
                );
                assert_eq!(
                    clock.now(),
                    shutdown,
                    "the timed-out sweep joins at the deadline without an idle sleep"
                );
                assert!(!run.notified(message.message_id));
            }

            #[test]
            fn a_connect_failure_retries_under_the_doubling_backoff_and_stores_a_diagnostic() {
                let run = DirectorRun::new();
                let blocker = run.fixture._dir.path().join("blocker");
                std::fs::write(&blocker, b"").unwrap();
                let clock = Arc::new(TestClock::starting_at(Instant::now()));
                let thread = DirectorSweepThread::start(
                    format!("sqlite:///{}/cafleet.db", blocker.display()),
                    run.fixture.run.clone(),
                    delivering(),
                    clock.clone() as Arc<dyn Clock>,
                    run.diagnostics.clone(),
                );
                let waited = Instant::now() + Duration::from_secs(10);
                while clock.elapsed() < Duration::from_secs(62) {
                    assert!(
                        Instant::now() < waited,
                        "the sweep thread keeps running: {:?}",
                        clock.elapsed()
                    );
                    std::thread::yield_now();
                }
                join_within(
                    thread,
                    clock.now() + Duration::from_secs(1),
                    Duration::from_secs(10),
                );
                let attempts_by = |elapsed: Duration| {
                    let (mut at, mut backoff, mut attempts) =
                        (Duration::ZERO, Duration::from_secs(1), 0);
                    while at <= elapsed {
                        attempts += 1;
                        at += backoff;
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    }
                    attempts
                };
                let elapsed = clock.elapsed();
                let expected = [
                    attempts_by(elapsed.saturating_sub(Duration::from_millis(100))),
                    attempts_by(elapsed),
                ];
                let diagnostics = run.director_diagnostics();
                assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
                assert!(
                    diagnostics[0]
                        .0
                        .starts_with("director delivery: storage unavailable: "),
                    "{diagnostics:?}"
                );
                assert!(
                    expected.contains(&diagnostics[0].1),
                    "one connect attempt at 0, 1, 3, 7, 15, 31, 61 s and every 30 s after, \
                     {expected:?} by {elapsed:?}: {diagnostics:?}"
                );
            }
        }

        mod snapshot {
            use crate::runtime::service::tests::director_sweep::*;

            #[test]
            fn the_snapshot_selects_the_oldest_unnotified_pending_director_message_across_senders()
            {
                let mut run = DirectorRun::new();
                let second = run.second_member();
                let newer = run.report("newer report");
                let older = run.send(second, "older report from another member");
                run.set_created_at(newer.message_id, "2026-11-23T10:00:02+00:00");
                run.set_created_at(older.message_id, "2026-11-23T10:00:01+00:00");
                let consumed = run.report("consumed report");
                run.set_created_at(consumed.message_id, "2026-11-23T09:00:00+00:00");
                run.fixture
                    .conn
                    .execute(
                        "UPDATE messages SET status_state='completed' WHERE message_id=?1",
                        [consumed.message_id],
                    )
                    .unwrap();
                let stamped = run.report("stamped report");
                run.set_created_at(stamped.message_id, "2026-11-23T09:00:01+00:00");
                run.fixture
                    .conn
                    .execute(
                        "UPDATE messages SET notified_at='2026-11-23T09:00:02+00:00' WHERE message_id=?1",
                        [stamped.message_id],
                    )
                    .unwrap();
                let target =
                    director_sweep_snapshot(&mut run.fixture.conn, &run.fixture.run, &delivering())
                        .unwrap()
                        .expect("an eligible run selects the Director head");
                assert_eq!(target.message.message_id, older.message_id);
                assert_eq!(target.placement, run.director_placement());
            }

            #[test]
            fn the_snapshot_selects_nothing_without_an_eligible_run_director_or_coverage() {
                type Change = fn(&mut DirectorRun);
                let cases: [(&str, Change, Option<&[&str]>); 5] = [
                    (
                        "the member is inactive",
                        |run| {
                            run.fixture
                                .conn
                                .execute(
                                    "UPDATE members SET status='deregistered' WHERE member_id=?1",
                                    [run.fixture.run.member_id],
                                )
                                .unwrap();
                        },
                        Some(&["tmux", "herdr"]),
                    ),
                    (
                        "the member records another run",
                        |run| {
                            run.fixture.run.run_id += 1000;
                        },
                        Some(&["tmux", "herdr"]),
                    ),
                    (
                        "the Director has no concrete pane",
                        |run| {
                            run.fixture
                                .conn
                                .execute(
                                    "UPDATE member_placements SET mux_pane_id=NULL,mux_window_id=NULL,mux_window_name=NULL WHERE member_id=?1",
                                    [run.fixture.run.director_member_id],
                                )
                                .unwrap();
                        },
                        Some(&["tmux", "herdr"]),
                    ),
                    (
                        "the Director backend has no Director delivery",
                        |_| {},
                        None,
                    ),
                    (
                        "the Director multiplexer is not listed",
                        |_| {},
                        Some(&["herdr"]),
                    ),
                ];
                for (name, change, multiplexers) in cases {
                    let mut run = DirectorRun::new();
                    run.report("pending report");
                    change(&mut run);
                    let catalog = catalog(multiplexers, 1024);
                    let target =
                        director_sweep_snapshot(&mut run.fixture.conn, &run.fixture.run, &catalog);
                    assert!(!matches!(target, Ok(Some(_))), "{name}: no Director target");
                }
            }
        }

        mod scoped_delivery {
            use super::*;
            use crate::coding_agent::CodingAgent;
            use std::ops::Range;

            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            enum Paint {
                Composer,
                CodexGoal,
                CodexPadded { suffix: &'static str, paired: bool },
                ClaudeEffort,
                ClaudeTranscript,
                ClaudeAssistantLookalike,
                ClaudeStatusLookalike,
                OpencodeCompact,
                OpencodeRetained { blank_rows: usize },
                MissingAnchor,
                ModelSelector,
                CompetingClaudeFrame,
                ForgedClaudeModeFooter,
                ShellInput,
                CollapsedPaste(i64),
                ClippedPaste,
                ForeignPaste,
                ClippedQueueBaseline,
                QueueAbove,
                QueueInStatus,
            }

            #[derive(Debug, PartialEq, Eq)]
            struct Read {
                rows: Range<u16>,
                bytes: usize,
                typed: bool,
                submitted: bool,
                lock_held: Option<bool>,
            }

            pub(super) struct NativePane {
                backend: CodingAgent,
                paint: Paint,
                on_type: Option<Paint>,
                on_submit: Option<Paint>,
                after_first_submit_read: Option<Paint>,
                post_submit_capture_delay: Option<(Arc<TestClock>, Duration)>,
                after_read: Option<Paint>,
                submitted_literal: Option<String>,
                submitted_literals: Vec<String>,
                transcript_history: bool,
                /// The Claude footer omits `esc to interrupt`, so a running-turn bare editor
                /// cannot certify empty and confirmation rests on queue or transcript evidence.
                hidden_interrupt_hint: bool,
                /// An idle spaces-only draft the operator left, which typed text follows.
                spaces_draft: bool,
                lock_probe: Option<(String, crate::broker::Placement)>,
                reads: Vec<Read>,
            }

            impl NativePane {
                fn new(backend: CodingAgent) -> Self {
                    Self {
                        backend,
                        paint: Paint::Composer,
                        on_type: None,
                        on_submit: None,
                        after_first_submit_read: None,
                        post_submit_capture_delay: None,
                        after_read: None,
                        submitted_literal: None,
                        submitted_literals: Vec::new(),
                        transcript_history: false,
                        hidden_interrupt_hint: false,
                        spaces_draft: false,
                        lock_probe: None,
                        reads: Vec::new(),
                    }
                }

                pub(super) fn metadata(&self, height: u16, cols: u16) -> String {
                    let (cursor_row, cursor_column) = match self.backend {
                        CodingAgent::Claude => (height - 17, 2),
                        CodingAgent::Codex => (height - 3, 2),
                        CodingAgent::Opencode => {
                            return format!("{height} {cols} {} 2 0\n", height - 12);
                        }
                    };
                    format!("{height} {cols} {cursor_row} {cursor_column} 1\n")
                }

                pub(super) fn type_started(&mut self) {
                    if let Some(paint) = self.on_type.take() {
                        self.paint = paint;
                    }
                }

                pub(super) fn submitted(&mut self, typed: &str) {
                    self.submitted_literal = Some(typed.to_owned());
                    self.submitted_literals.push(typed.to_owned());
                    self.paint = self.on_submit.unwrap_or(Paint::Composer);
                    if let Some(paint) = self.after_first_submit_read.take() {
                        self.after_read = Some(paint);
                    }
                }

                pub(super) fn capture(
                    &mut self,
                    bounds: Range<u16>,
                    height: u16,
                    cols: u16,
                    typed: &str,
                    cursor_free: bool,
                ) -> String {
                    if self.submitted_literal.is_some()
                        && let Some((clock, delay)) = self.post_submit_capture_delay.take()
                    {
                        clock.advance(delay);
                    }
                    let mut rows = vec![String::new(); usize::from(height)];
                    match self.backend {
                        CodingAgent::Claude => {
                            self.claude(&mut rows, usize::from(cols), typed, cursor_free)
                        }
                        CodingAgent::Codex => self.codex(&mut rows, usize::from(cols), typed),
                        CodingAgent::Opencode => self.opencode(&mut rows, usize::from(cols), typed),
                    }
                    let body = format!(
                        "{}\n",
                        rows[usize::from(bounds.start)..usize::from(bounds.end)].join("\n")
                    );
                    let lock_held = self.lock_probe.as_ref().map(|(url, placement)| {
                        crate::pane_lock::PaneLock::try_acquire(url, placement)
                            .unwrap()
                            .is_none()
                    });
                    self.reads.push(Read {
                        rows: bounds,
                        bytes: body.len(),
                        typed: !typed.is_empty(),
                        submitted: self.submitted_literal.is_some(),
                        lock_held,
                    });
                    if let Some(paint) = self.after_read.take() {
                        self.paint = paint;
                    }
                    body
                }

                fn codex(&self, rows: &mut [String], cols: usize, typed: &str) {
                    let height = rows.len();
                    if let Paint::CodexPadded { suffix, paired } = self.paint {
                        let bg = "\x1b[48;2;53;53;53m";
                        let inset = format!("{bg}{:cols$}\x1b[0m", "");
                        let pad = cols - 2 - unicode_width::UnicodeWidthStr::width(typed);
                        rows[height - 5] = inset.clone();
                        rows[height - 4] = format!(
                            "{bg}\x1b[1m›\x1b[22m {typed}{suffix} \x1b[0m{bg}{}\x1b[0m",
                            " ".repeat(pad - 1)
                        );
                        if paired {
                            rows[height - 3] = inset;
                        }
                        rows[height - 2] = "  GPT-6 · ~/work · main · Context 35% used".into();
                        rows[height - 1] = "  \x1b[1mtab\x1b[0m to queue message".into();
                        return;
                    }
                    if self.paint == Paint::ModelSelector {
                        let menu = [
                            "  \x1b[1mSelect Model and Effort\x1b[0m",
                            "",
                            "",
                            "\x1b[1;7m› 1. GPT-6.2-Sol (current)  Fast, go-to model for coding and everyday work.\x1b[0m",
                            "  2. GPT-6.2-Astra          Our most capable model for complex coding and professional work.",
                            "  3. GPT-6.1 Terra          Efficient model that excels at visual understanding and computer use.",
                            "  4. GPT-6.1-Sol            Previous generation model for coding and everyday work.",
                            "  5. GPT-6-Astra            Previous generation model for complex coding and professional work.",
                            "  6. GPT-6-Sol              Legacy model for coding and everyday work.",
                            "  7. GPT-6-Luna             Fast and affordable model for easier tasks.",
                            "  8. GPT-5.6-Sol            Legacy model for coding and everyday work.",
                            "↓",
                            "  \x1b[1menter\x1b[0;2m select · \x1b[0;1mesc\x1b[0;2m back\x1b[0m",
                        ];
                        for (row, line) in rows[height - menu.len()..].iter_mut().zip(menu) {
                            *row = line.into();
                        }
                        return;
                    }
                    let placeholder = match self.paint {
                        Paint::CollapsedPaste(adjustment) => {
                            let scalars =
                                i64::try_from(typed.chars().count()).unwrap() + adjustment;
                            format!("[Pasted Content {scalars} chars]")
                        }
                        Paint::ClippedPaste => {
                            format!("[Pasted Content {} chars]", typed.chars().count())
                        }
                        Paint::ForeignPaste => {
                            format!("[Other Paste {} chars]", typed.chars().count())
                        }
                        _ => String::new(),
                    };
                    let content = if typed.is_empty() {
                        vec!["\x1b[2mAsk Codex to do anything\x1b[0m"]
                    } else {
                        let literal = if placeholder.is_empty() {
                            typed
                        } else {
                            &placeholder
                        };
                        wrapped(literal, cols.saturating_sub(3).max(1))
                    };
                    let editor_end = height - 2;
                    let first = editor_end - content.len();
                    let prompt = if self.paint == Paint::ShellInput {
                        "\x1b[1m!\x1b[0m "
                    } else {
                        "\x1b[1m›\x1b[0m "
                    };
                    paint_editor(rows, first, prompt, "  ", &content);
                    if self.paint == Paint::ClippedPaste {
                        let padding = cols - placeholder.chars().count() - 3;
                        rows[first].push_str(&format!("{:padding$}\x1b[2m↑\x1b[0m", ""));
                    }
                    if self.paint != Paint::MissingAnchor {
                        rows[height - 1] =
                            "  \x1b[1m←\x1b[0m for agents · \x1b[1m?\x1b[0m for shortcuts".into();
                    }
                    if self.paint == Paint::CodexGoal && !typed.is_empty() {
                        let goal = if self.submitted_literal.is_some() {
                            "Goal achieved (6s)"
                        } else {
                            "Pursuing goal (1s)"
                        };
                        let padding = cols - "  tab to queue message".len() - goal.len() - 1;
                        rows[height - 1] =
                            format!("  \x1b[1mtab\x1b[0m to queue message{:padding$}{goal} ", "");
                    }
                    rows[0] = "Earlier transcript retained in the full viewport.".repeat(2);
                }

                fn claude(&self, rows: &mut [String], cols: usize, typed: &str, cursor_free: bool) {
                    if self.transcript_history {
                        rows[29] = "Claude Code transcript from the previous turn".into();
                    }
                    let mode_style = if cursor_free {
                        "38;2;255;193;7"
                    } else {
                        "38;5;220"
                    };
                    let transcript_style = if cursor_free {
                        "38;2;153;153;153"
                    } else {
                        "38;5;246"
                    };
                    let border_style = if cursor_free {
                        "38;2;136;136;136"
                    } else {
                        "38;5;244"
                    };
                    let border = format!("\x1b[{border_style}m{}\x1b[0m", "─".repeat(cols));
                    let queue_keys = if cursor_free {
                        "ctrl+enter"
                    } else {
                        "ctrl+x ctrl+s"
                    };
                    let drafted = format!("    {typed}");
                    let content = if self.paint == Paint::ForgedClaudeModeFooter {
                        vec!["    "]
                    } else if self.spaces_draft && self.submitted_literal.is_none() {
                        wrapped(&drafted, cols - 3)
                    } else if !typed.is_empty() {
                        wrapped(typed, cols - 3)
                    } else if self.submitted_literal.is_some()
                        && self.paint != Paint::CompetingClaudeFrame
                    {
                        vec![""]
                    } else {
                        vec!["\x1b[2mTry \"fix a test\"\x1b[0m"]
                    };
                    let first = match self.paint {
                        Paint::ClippedQueueBaseline => 1,
                        Paint::ForgedClaudeModeFooter => rows.len() - 3,
                        _ => rows.len() - 16 - content.len(),
                    };
                    let editor_end = first + content.len();
                    rows[first - 1] = border.clone();
                    rows[editor_end] = border.clone();
                    let prompt = if self.paint == Paint::ShellInput {
                        "!\u{a0}".to_owned()
                    } else if self.submitted_literal.is_some()
                        || self.paint == Paint::ForgedClaudeModeFooter
                    {
                        format!("\x1b[{transcript_style}m❯\u{a0}\x1b[0m")
                    } else {
                        "❯\u{a0}".to_owned()
                    };
                    paint_editor(rows, first, &prompt, "  ", &content);
                    if first > 1 {
                        rows[first - 2] = if self.paint == Paint::ClaudeEffort {
                            let status = "◐ medium · /effort";
                            let padding = cols - status.chars().count() - 2;
                            let trailing_spaces = if cursor_free { "" } else { "  " };
                            format!(
                                "{:padding$}\x1b[{transcript_style}m{status}\x1b[0m{trailing_spaces}",
                                ""
                            )
                        } else {
                            format!(
                                "{:76}\x1b[{mode_style}mUpdate available · run mise upgrade claude\x1b[0m",
                                ""
                            )
                        };
                    }
                    let mode_hint = if self.paint == Paint::ForgedClaudeModeFooter {
                        " · ← for agents"
                    } else if self.hidden_interrupt_hint {
                        ""
                    } else {
                        " · esc to interrupt"
                    };
                    *rows.last_mut().unwrap() = format!(
                        "  \x1b[{mode_style}m⏵⏵ auto mode on\x1b[{transcript_style}m (shift+tab to cycle){mode_hint}\x1b[0m"
                    );
                    if self.paint == Paint::CompetingClaudeFrame {
                        rows[46] = border.clone();
                        rows[47] = "❯\u{a0}\x1b[2mTry \"fix another test\"\x1b[0m".into();
                        rows[48] = border;
                    }
                    if matches!(
                        self.paint,
                        Paint::ClaudeTranscript
                            | Paint::ClaudeAssistantLookalike
                            | Paint::ClaudeStatusLookalike
                    ) {
                        let (text, background) = if cursor_free {
                            ("38;2;255;255;255", "48;2;55;55;55")
                        } else {
                            ("38;5;231", "48;5;237")
                        };
                        let (first, background) = match self.paint {
                            Paint::ClaudeAssistantLookalike => (32, ""),
                            Paint::ClaudeStatusLookalike => (editor_end + 2, background),
                            _ => (32, background),
                        };
                        let literal = self.submitted_literal.as_deref().unwrap_or(typed);
                        assert!(!literal.is_empty());
                        let marker = if background.is_empty() {
                            format!("\x1b[{transcript_style}m❯ \x1b[{text}m")
                        } else {
                            format!("\x1b[{transcript_style};{background}m❯ \x1b[{text}m")
                        };
                        let continuation = if background.is_empty() {
                            format!("  \x1b[{text}m")
                        } else {
                            format!("\x1b[{text};{background}m  ")
                        };
                        paint_editor(
                            rows,
                            first,
                            &marker,
                            &continuation,
                            &wrapped(literal, cols - 3),
                        );
                        return;
                    }
                    let literal = self.submitted_literal.as_deref().unwrap_or(typed);
                    let echo = wrapped(literal, cols - 4);
                    let queue = match self.paint {
                        Paint::QueueAbove => 29 - echo.len(),
                        Paint::QueueInStatus => editor_end + 2,
                        _ => return,
                    };
                    paint_editor(
                        rows,
                        queue,
                        &format!("\x1b[{transcript_style}m❯ "),
                        &format!("  \x1b[{transcript_style}m"),
                        &echo,
                    );
                    rows[queue + echo.len()] = format!(
                        "  \x1b[{transcript_style}m⎿  Queued · {queue_keys} to send now\x1b[0m"
                    );
                }

                fn opencode(&self, rows: &mut [String], cols: usize, typed: &str) {
                    let gutter = "\x1b[38;2;92;156;245m┃";
                    let padding = "\x1b[38;2;255;255;255m";
                    let text = "\x1b[38;2;238;238;238m";
                    let secondary = "\x1b[38;2;128;128;128m";
                    let top = rows.len() - 12;
                    rows[top - 1] = format!("{padding}{}\x1b[0m", " ".repeat(cols));
                    let contents = match self.paint {
                        Paint::OpencodeRetained { blank_rows } => {
                            let retained = self
                                .submitted_literal
                                .as_deref()
                                .expect("the retained frame follows a submit");
                            let mut contents = wrapped(retained, cols - 3);
                            contents.extend(std::iter::repeat_n("", blank_rows));
                            contents
                        }
                        _ => wrapped(typed, cols - 3),
                    };
                    for (offset, content) in contents.iter().enumerate() {
                        let pad = cols - 2 - unicode_width::UnicodeWidthStr::width(*content);
                        rows[top + offset] = format!(
                            "{gutter}{padding} {text}{content}{padding}{:pad$}\x1b[0m",
                            ""
                        );
                    }
                    let bottom = top + contents.len();
                    rows[bottom] = format!("{padding}{}\x1b[0m", " ".repeat(cols));
                    let pending = if self.paint == Paint::OpencodeCompact {
                        format!(
                            "{text}ctrl+x q{secondary} {} pending · ",
                            self.submitted_literals.len()
                        )
                    } else {
                        String::new()
                    };
                    let menu = if self.paint == Paint::OpencodeCompact {
                        String::new()
                    } else {
                        format!("{secondary} · {text}ctrl+p{secondary} menu")
                    };
                    rows[bottom + 1] = format!(
                        "\x1b[38;2;55;90;139m🯦{padding} {text}esc stop{secondary} · {pending}\x1b[38;2;92;156;245mBuild{secondary} · {text}Seaglass{secondary} · OpenCode{menu}\x1b[0m"
                    );
                }
            }

            fn paint_editor(
                rows: &mut [String],
                first: usize,
                prompt: &str,
                continuation: &str,
                content: &[&str],
            ) {
                let (head, tail) = content
                    .split_first()
                    .expect("the editor has at least one row");
                rows[first] = format!("{prompt}{head}\x1b[0m");
                for (offset, line) in tail.iter().enumerate() {
                    rows[first + offset + 1] = format!("{continuation}{line}\x1b[0m");
                }
            }

            fn wrapped(mut text: &str, width: usize) -> Vec<&str> {
                let mut lines = Vec::new();
                while let Some((end, _)) = text.char_indices().nth(width) {
                    let boundary = text[..end]
                        .rfind(' ')
                        .expect("test literal has a word break");
                    lines.push(&text[..boundary]);
                    text = &text[boundary + 1..];
                }
                lines.push(text);
                lines
            }

            fn native_run(backend: CodingAgent) -> DirectorRun {
                let run = DirectorRun::new();
                run.fixture
                    .conn
                    .execute(
                        "UPDATE member_placements SET coding_agent=?2 WHERE member_id=?1",
                        rusqlite::params![run.fixture.run.director_member_id, backend.name()],
                    )
                    .unwrap();
                let mut state = run.pane.state();
                state.height = 60;
                state.cols = 120;
                state.native = Some(NativePane::new(backend));
                drop(state);
                run
            }

            fn with_native(run: &DirectorRun, change: impl FnOnce(&mut NativePane)) {
                let mut state = run.pane.state();
                change(state.native.as_mut().expect("a native Director pane"));
            }

            /// The pane bytes a Director preview of `message` writes on `backend`: one bracketed
            /// paste for Codex, the plain line for every other backend.
            fn director_write(
                backend: CodingAgent,
                message: &crate::broker::MessageRecord,
            ) -> String {
                match backend {
                    CodingAgent::Codex => bracketed(&line(message)),
                    CodingAgent::Claude | CodingAgent::Opencode => line(message),
                }
            }

            fn assert_written(
                run: &DirectorRun,
                backend: CodingAgent,
                message: &crate::broker::MessageRecord,
                label: &str,
            ) {
                let expected = director_write(backend, message);
                assert_eq!(run.pane.typed_literals(), expected, "{label}");
                if backend == CodingAgent::Codex {
                    assert_eq!(pastes(run), [expected], "{label}: one bracketed paste");
                } else {
                    assert!(pastes(run).is_empty(), "{label}: a plain write");
                }
            }

            fn assert_delivered(run: &DirectorRun, message: &crate::broker::MessageRecord) {
                assert_written(run, CodingAgent::Codex, message, "Codex");
                assert_eq!(run.pane.submits(), 1);
                assert_eq!(run.typings(message.message_id), 1);
                assert!(
                    run.notified(message.message_id),
                    "{:?}",
                    run.director_diagnostics()
                );
            }

            #[test]
            fn codex_herdr_preview_distinguishes_inset_padding_from_an_extra_space() {
                let cases = [
                    ("matching background", "", true, true),
                    ("distinct background", "\x1b[41m", true, false),
                    ("underlined space", "\x1b[4m", true, false),
                    ("unpainted lower inset", "", false, false),
                ];
                for (name, suffix, paired, submit) in cases {
                    let mut run = native_run(CodingAgent::Codex);
                    run.on_herdr(81, 146, 148);
                    with_native(&run, |pane| {
                        pane.on_type = Some(Paint::CodexPadded { suffix, paired });
                    });
                    let message = run.report("complete (doc) — 2 issues");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);
                    assert_written(&run, CodingAgent::Codex, &message, name);
                    assert_eq!(
                        run.pane.submits(),
                        usize::from(submit),
                        "{name}: {:?}",
                        run.director_diagnostics()
                    );
                    assert_eq!(run.notified(message.message_id), submit, "{name}");
                }
            }

            #[test]
            fn codex_goal_previews_write_and_confirm_once_in_broker_order() {
                for mux in ["tmux", "herdr"] {
                    let mut run = native_run(CodingAgent::Codex);
                    if mux == "herdr" {
                        run.on_herdr(60, 120, 120);
                    }
                    with_native(&run, |pane| pane.on_type = Some(Paint::CodexGoal));
                    let first = run.report("goal preview one");
                    let second = run.report("goal preview two");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);
                    assert!(
                        run.notified(first.message_id),
                        "{mux}: {:?}",
                        run.director_diagnostics()
                    );
                    assert!(!run.notified(second.message_id), "{mux}");
                    with_native(&run, |pane| pane.on_type = Some(Paint::CodexGoal));
                    run.clock.advance(Duration::from_secs(1));
                    run.tick(&mut sweep);
                    assert!(
                        run.notified(second.message_id),
                        "{mux}: {:?}",
                        run.director_diagnostics()
                    );
                    for message in [&first, &second] {
                        assert_eq!(run.typings(message.message_id), 1, "{mux}");
                        assert_eq!(run.parked_until(message.message_id), None, "{mux}");
                    }
                    let writes: Vec<_> = run
                        .pane
                        .events()
                        .into_iter()
                        .filter(|event| {
                            matches!(
                                event,
                                PaneEvent::Type(_) | PaneEvent::Paste(_) | PaneEvent::Submit(_)
                            )
                        })
                        .collect();
                    assert_eq!(
                        writes,
                        [
                            PaneEvent::Paste(bracketed(&line(&first))),
                            PaneEvent::Submit(vec![13]),
                            PaneEvent::Paste(bracketed(&line(&second))),
                            PaneEvent::Submit(vec![13]),
                        ],
                        "{mux}"
                    );
                    with_native(&run, |pane| {
                        assert_eq!(
                            pane.submitted_literals,
                            [line(&first), line(&second)],
                            "{mux}"
                        );
                    });
                    assert!(
                        run.director_diagnostics().is_empty(),
                        "{mux}: {:?}",
                        run.director_diagnostics()
                    );
                }
            }

            #[test]
            fn claude_bare_editor_confirms_only_fresh_native_transcript_input() {
                let cases = [
                    ("fresh input", None, Paint::ClaudeTranscript, true),
                    (
                        "fresh input after the effort status clears",
                        Some(Paint::ClaudeEffort),
                        Paint::ClaudeTranscript,
                        true,
                    ),
                    (
                        "stale input",
                        Some(Paint::ClaudeTranscript),
                        Paint::ClaudeTranscript,
                        false,
                    ),
                    (
                        "assistant lookalike",
                        None,
                        Paint::ClaudeAssistantLookalike,
                        false,
                    ),
                    (
                        "status lookalike",
                        None,
                        Paint::ClaudeStatusLookalike,
                        false,
                    ),
                ];
                for mux in ["tmux", "herdr"] {
                    for (name, pre_submit, post_submit, confirmed) in cases {
                        let mut run = native_run(CodingAgent::Claude);
                        if mux == "herdr" {
                            run.on_herdr(60, 120, 120);
                        }
                        with_native(&run, |pane| {
                            pane.transcript_history = true;
                            pane.hidden_interrupt_hint = true;
                            pane.on_type = pre_submit;
                            pane.on_submit = Some(post_submit);
                        });
                        let message = run.report("fresh native input");
                        let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                        run.tick(&mut sweep);
                        assert_eq!(run.pane.typed_literals(), line(&message), "{mux}: {name}");
                        assert_eq!(run.typings(message.message_id), 1, "{mux}: {name}");
                        assert_eq!(run.pane.submits(), 1, "{mux}: {name}");
                        assert_eq!(
                            run.notified(message.message_id),
                            confirmed,
                            "{mux}: {name}: {:?}",
                            run.director_diagnostics()
                        );
                        let uncertain = run
                            .director_diagnostics()
                            .iter()
                            .any(|(diagnostic, _)| diagnostic.ends_with("submit_unconfirmed"));
                        assert_eq!(uncertain, !confirmed, "{mux}: {name}");
                    }
                }
            }

            #[test]
            fn opencode_director_preview_is_consumed_only_after_a_clear() {
                use crate::broker::{MessageStatus, get_message, messaging::poll_messages};

                let cases = [
                    (
                        "retained literal",
                        Paint::OpencodeRetained { blank_rows: 0 },
                        None,
                        false,
                    ),
                    (
                        "retained literal plus a blank row",
                        Paint::OpencodeRetained { blank_rows: 1 },
                        None,
                        false,
                    ),
                    (
                        "retained literal plus two blank rows",
                        Paint::OpencodeRetained { blank_rows: 2 },
                        None,
                        false,
                    ),
                    ("cleared editor", Paint::Composer, None, true),
                    (
                        "erase followed by a retained literal and blank row",
                        Paint::Composer,
                        Some(Paint::OpencodeRetained { blank_rows: 1 }),
                        false,
                    ),
                ];
                for mux in ["tmux", "herdr"] {
                    for (name, post_submit, next_paint, confirmed) in cases {
                        let label = format!("{mux}: {name}");
                        let mut run = native_run(CodingAgent::Opencode);
                        if mux == "herdr" {
                            run.on_herdr(60, 120, 120);
                        }
                        with_native(&run, |pane| {
                            pane.on_submit = Some(post_submit);
                            pane.after_first_submit_read = next_paint;
                        });
                        let body = "a full preview for the OpenCode Director";
                        let message = run.report(body);
                        let id = message.message_id;
                        let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                        run.tick(&mut sweep);

                        assert_written(&run, CodingAgent::Opencode, &message, &label);
                        assert_eq!(run.pane.submits(), 1, "{label}");
                        assert_eq!(run.typings(id), 1, "{label}");
                        assert_eq!(run.parked_until(id), None, "{label}");
                        assert_eq!(run.notified(id), confirmed, "{label}");
                        let stored = get_message(&run.fixture.conn, id).unwrap();
                        let diagnostics = run.director_diagnostics();
                        if confirmed {
                            assert_eq!(stored.status, MessageStatus::Completed, "{label}");
                            assert!(diagnostics.is_empty(), "{label}: {diagnostics:?}");
                        } else {
                            assert_eq!(stored.status, MessageStatus::InputRequired, "{label}");
                            assert!(diagnostics.contains(&(
                                format!("director delivery: message {id} uncertain: submit_unconfirmed"),
                                1
                            )), "{label}: {diagnostics:?}");
                            let polled =
                                poll_messages(&run.fixture.conn, message.to_member_id).unwrap();
                            assert_eq!(polled.len(), 1, "{label}");
                            assert_eq!(polled[0].message_id, id, "{label}");
                            assert_eq!(polled[0].text, body, "{label}");
                        }
                        assert!(
                            poll_messages(&run.fixture.conn, message.to_member_id)
                                .unwrap()
                                .is_empty(),
                            "{label}: a subsequent poll returns nothing"
                        );
                    }
                }
            }

            #[test]
            fn opencode_director_rejects_a_clear_captured_at_or_after_verification_expiry() {
                use crate::runtime::service::DIRECTOR_VERIFICATION;

                let cases = [
                    ("at expiry", DIRECTOR_VERIFICATION),
                    (
                        "after expiry",
                        DIRECTOR_VERIFICATION + Duration::from_millis(1),
                    ),
                ];
                for (name, delay) in cases {
                    let mut run = native_run(CodingAgent::Opencode);
                    run.on_herdr(60, 120, 120);
                    with_native(&run, |pane| {
                        pane.post_submit_capture_delay = Some((run.clock.clone(), delay));
                    });
                    let message = run.report("a preview with a late clear");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);

                    assert_written(&run, CodingAgent::Opencode, &message, name);
                    assert_eq!(run.pane.submits(), 1, "{name}");
                    assert_eq!(run.typings(message.message_id), 1, "{name}");
                    assert!(!run.notified(message.message_id), "{name}");
                    assert!(
                        run.director_diagnostics().contains(&(
                            format!(
                                "director delivery: message {} uncertain: submit_unconfirmed",
                                message.message_id
                            ),
                            1
                        )),
                        "{name}: {:?}",
                        run.director_diagnostics()
                    );
                    let polled = crate::broker::messaging::poll_messages(
                        &run.fixture.conn,
                        message.to_member_id,
                    )
                    .unwrap();
                    assert_eq!(polled.len(), 1, "{name}");
                    assert_eq!(polled[0].message_id, message.message_id, "{name}");
                    assert_eq!(polled[0].text, message.text, "{name}");
                }
            }

            #[test]
            fn opencode_director_uncertainty_emits_one_payload_free_composer_diagnostic() {
                let mut run = native_run(CodingAgent::Opencode);
                run.on_herdr(60, 120, 120);
                with_native(&run, |pane| {
                    pane.on_submit = Some(Paint::OpencodeRetained { blank_rows: 1 });
                });
                let body = "sensitive regression marker café";
                let message = run.report(body);
                let literal = line(&message);
                let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                run.tick(&mut sweep);
                let diagnostics = run.director_diagnostics();
                let mut composer = diagnostics
                    .iter()
                    .filter(|(text, _)| text.starts_with("composer "));
                let (record, count) = composer.next().unwrap_or_else(|| {
                    panic!("the uncertain result has a companion: {diagnostics:?}")
                });
                assert!(composer.next().is_none(), "{diagnostics:?}");
                assert_eq!(*count, 1);
                assert!(!record.contains(body), "{record}");
                assert!(!record.contains(&literal), "{record}");
                assert!(record.len() <= 512, "{record}");
                for field in [
                    format!("message={}", message.message_id),
                    "role=director".into(),
                    "backend=opencode".into(),
                    "mux=herdr".into(),
                    "phase=verify".into(),
                    "stage=submitted".into(),
                    "before=literal_complete".into(),
                    "after=literal_with_trailing_newline".into(),
                    "framing=plain".into(),
                    format!("bytes={}", literal.len()),
                    format!("scalars={}", literal.chars().count()),
                    "cause=submit_unconfirmed".into(),
                ] {
                    assert!(
                        record.split_ascii_whitespace().any(|part| part == field),
                        "missing {field}: {record}"
                    );
                }
                assert_eq!(run.pane.submits(), 1);
                assert!(!run.notified(message.message_id));
            }

            #[test]
            fn director_admission_diagnostics_follow_the_existing_stall_and_classify_the_hold() {
                let cases = [
                    (
                        CodingAgent::Codex,
                        Paint::MissingAnchor,
                        "unsupported_layout",
                    ),
                    (
                        CodingAgent::Claude,
                        Paint::CompetingClaudeFrame,
                        "ambiguous_layout",
                    ),
                ];
                for (backend, paint, after) in cases {
                    let mut run = native_run(backend);
                    run.on_herdr(60, 120, 120);
                    with_native(&run, |pane| pane.paint = paint);
                    let message = run.report("a stalled preview must keep this body private");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick_for(&mut sweep, 180);
                    assert!(
                        run.director_diagnostics().is_empty(),
                        "{after}: before the stall"
                    );
                    run.tick_for(&mut sweep, 62);

                    let diagnostics = run.director_diagnostics();
                    assert!(
                        diagnostics.contains(&(
                            format!(
                                "director delivery: message {} held: composer_busy",
                                message.message_id
                            ),
                            1
                        )),
                        "{after}: {diagnostics:?}"
                    );
                    let companions: Vec<_> = diagnostics
                        .iter()
                        .filter(|(text, _)| text.starts_with("composer "))
                        .collect();
                    assert_eq!(companions.len(), 1, "{after}: {diagnostics:?}");
                    let (record, count) = companions[0];
                    assert_eq!(*count, 1, "{after}: one companion per stalled head");
                    for field in [
                        format!("message={}", message.message_id),
                        "phase=admission".into(),
                        "stage=zero_bytes".into(),
                        format!("after={after}"),
                        "cause=composer_busy".into(),
                    ] {
                        assert!(
                            record.split_ascii_whitespace().any(|part| part == field),
                            "{after}: missing {field}: {record}"
                        );
                    }
                    for field in ["bytes=", "scalars=", &message.text] {
                        assert!(
                            !record.contains(field),
                            "{after}: unexpected {field}: {record}"
                        );
                    }
                    assert!(run.pane.typed_literals().is_empty(), "{after}");
                    assert_eq!(run.pane.submits(), 0, "{after}");
                    assert_eq!(run.typings(message.message_id), 0, "{after}");
                }
            }

            #[test]
            fn opencode_confirms_after_the_pending_footer_compacts_and_delivers_the_next_preview() {
                for mux in ["tmux", "herdr"] {
                    let mut run = native_run(CodingAgent::Opencode);
                    if mux == "herdr" {
                        run.on_herdr(60, 78, 78);
                    } else {
                        run.pane.state().cols = 80;
                    }
                    with_native(&run, |pane| pane.on_submit = Some(Paint::OpencodeCompact));
                    let first = run.report("first inbox preview");
                    let second = run.report("second inbox preview");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);
                    assert!(
                        run.notified(first.message_id),
                        "{mux}: {:?}",
                        run.director_diagnostics()
                    );
                    assert!(!run.notified(second.message_id), "{mux}");
                    run.clock.advance(Duration::from_secs(1));
                    run.tick(&mut sweep);
                    assert!(
                        run.notified(second.message_id),
                        "{mux}: {:?}",
                        run.director_diagnostics()
                    );
                    assert_eq!(
                        run.pane.typed_literals(),
                        format!("{}{}", line(&first), line(&second)),
                        "{mux}"
                    );
                    assert_eq!(run.pane.submits(), 2, "{mux}");
                    for message in [&first, &second] {
                        assert_eq!(run.typings(message.message_id), 1, "{mux}");
                        assert_eq!(run.parked_until(message.message_id), None, "{mux}");
                    }
                    with_native(&run, |pane| {
                        assert_eq!(
                            pane.submitted_literals,
                            [line(&first), line(&second)],
                            "{mux}"
                        );
                    });
                    assert!(
                        run.director_diagnostics().is_empty(),
                        "{mux}: {:?}",
                        run.director_diagnostics()
                    );
                }
            }

            #[test]
            fn codex_uses_a_conclusive_suffix_for_each_phase_on_a_stable_sixty_row_pane() {
                let mut run = native_run(CodingAgent::Codex);
                let message = run.report("the check passed");
                let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                run.tick(&mut sweep);
                assert_delivered(&run, &message);
                with_native(&run, |pane| {
                    assert_eq!(pane.reads.len(), 4, "{:?}", pane.reads);
                    let phases = pane
                        .reads
                        .iter()
                        .map(|read| (read.typed, read.submitted))
                        .collect::<Vec<_>>();
                    assert_eq!(
                        phases,
                        [(false, false), (true, false), (true, false), (false, true)]
                    );
                    for read in &pane.reads {
                        assert!(read.rows.start > 0, "{read:?}");
                        assert_eq!(read.rows.end, 60, "{read:?}");
                    }
                });
            }

            #[test]
            fn an_inconclusive_codex_suffix_expands_once_and_recomputes_before_writing() {
                let mut run = native_run(CodingAgent::Codex);
                with_native(&run, |pane| {
                    pane.paint = Paint::MissingAnchor;
                    pane.after_read = Some(Paint::Composer);
                });
                let message = run.report("status repainted at the same size");
                let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                run.tick(&mut sweep);
                assert_delivered(&run, &message);
                with_native(&run, |pane| {
                    let initial = pane
                        .reads
                        .iter()
                        .take_while(|read| !read.typed && !read.submitted)
                        .collect::<Vec<_>>();
                    assert_eq!(initial.len(), 2, "{:?}", pane.reads);
                    assert!(initial[0].rows.start > 0, "{initial:?}");
                    assert_eq!(initial[0].rows.end, 60);
                    assert_eq!(initial[1].rows, 0..60);
                    assert!(initial[0].bytes < initial[1].bytes, "{initial:?}");
                });
            }

            #[test]
            fn scoped_initial_draft_modal_and_ambiguous_editor_leave_both_messages_pending() {
                for (name, backend, paint, existing_draft) in [
                    (
                        "Codex goal draft",
                        CodingAgent::Codex,
                        Paint::CodexGoal,
                        "operator draft",
                    ),
                    (
                        "Claude draft",
                        CodingAgent::Claude,
                        Paint::Composer,
                        "operator draft",
                    ),
                    (
                        "OpenCode compact draft",
                        CodingAgent::Opencode,
                        Paint::OpencodeCompact,
                        "operator draft",
                    ),
                    ("modal", CodingAgent::Codex, Paint::ModelSelector, ""),
                    (
                        "ambiguous editor",
                        CodingAgent::Claude,
                        Paint::CompetingClaudeFrame,
                        "",
                    ),
                ] {
                    let mut run = native_run(backend);
                    run.on_herdr(60, 120, 122);
                    run.pane.state().typed = existing_draft.into();
                    with_native(&run, |pane| {
                        pane.paint = paint;
                        if paint == Paint::OpencodeCompact {
                            pane.submitted_literals.push("earlier pending input".into());
                        }
                    });
                    let head = run.report("head");
                    let newer = run.report("newer");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);
                    assert!(run.pane.typed_literals().is_empty(), "{name}");
                    assert_eq!(run.pane.submits(), 0, "{name}");
                    for message in [head, newer] {
                        assert_eq!(run.typings(message.message_id), 0, "{name}");
                        assert!(!run.notified(message.message_id), "{name}");
                    }
                    with_native(&run, |pane| {
                        assert_eq!(pane.reads.len(), 1, "{name}");
                        assert_eq!(pane.reads[0].rows, 0..60, "{name}");
                    });
                }
            }

            #[test]
            fn a_codex_model_selector_after_typing_prevents_submit_and_stamp() {
                let mut run = native_run(CodingAgent::Codex);
                with_native(&run, |pane| pane.on_type = Some(Paint::ModelSelector));
                let message = run.report("selector opened after writing");
                let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                run.tick(&mut sweep);
                assert_written(&run, CodingAgent::Codex, &message, "model selector");
                assert_eq!(run.typings(message.message_id), 1);
                assert_eq!(run.pane.submits(), 0);
                assert!(!run.notified(message.message_id));
            }

            #[test]
            fn the_locked_parked_recheck_uses_a_fresh_frame_before_submit() {
                for (name, locked_paint, submits) in [
                    (
                        "modal after the unlocked observation",
                        Paint::ModelSelector,
                        0,
                    ),
                    (
                        "matching native paste after the unlocked observation",
                        Paint::CollapsedPaste(0),
                        1,
                    ),
                    ("clipped native paste", Paint::ClippedPaste, 0),
                    ("wrong-count native paste", Paint::CollapsedPaste(-1), 0),
                    ("foreign paste marker", Paint::ForeignPaste, 0),
                    (
                        "shell mode after the unlocked observation",
                        Paint::ShellInput,
                        0,
                    ),
                ] {
                    let mut run = native_run(CodingAgent::Codex);
                    run.on_herdr(60, 120, 122);
                    with_native(&run, |pane| pane.on_type = Some(Paint::MissingAnchor));
                    let message = run.report("the locked retry needs a fresh frame");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);
                    assert!(
                        run.parked_until(message.message_id).is_some(),
                        "{name}: {:?}",
                        run.director_diagnostics()
                    );
                    assert_eq!(run.pane.submits(), 0, "{name}");
                    with_native(&run, |pane| pane.paint = Paint::Composer);
                    run.clock.advance(Duration::from_secs(1));
                    run.tick(&mut sweep);
                    assert_eq!(run.pane.submits(), 0, "{name}: first complete read");
                    let captures_before = run.pane.captures();
                    with_native(&run, |pane| {
                        pane.after_read = Some(locked_paint);
                        pane.lock_probe = Some((run.url(), run.director_placement()));
                    });
                    run.clock.advance(Duration::from_secs(1));
                    run.tick(&mut sweep);
                    with_native(&run, |pane| {
                        let reads = &pane.reads[captures_before..];
                        assert_eq!(reads[0].lock_held, Some(false), "{name}: {reads:?}");
                        assert_eq!(reads[1].lock_held, Some(true), "{name}: {reads:?}");
                    });
                    assert_written(&run, CodingAgent::Codex, &message, name);
                    assert_eq!(run.typings(message.message_id), 1, "{name}");
                    assert_eq!(run.pane.submits(), submits, "{name}");
                    assert_eq!(run.notified(message.message_id), submits == 1, "{name}");
                }
            }

            #[test]
            fn shell_mode_after_typing_prevents_the_director_submit() {
                let writes = [CodingAgent::Claude, CodingAgent::Codex].map(|backend| {
                    let mut run = native_run(backend);
                    with_native(&run, |pane| pane.on_type = Some(Paint::ShellInput));
                    let message = run.report("a staged chat preview");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);
                    assert_written(&run, backend, &message, &format!("{backend:?}"));
                    assert_eq!(run.typings(message.message_id), 1, "{backend:?}");
                    (run.pane.submits(), run.notified(message.message_id))
                });
                assert_eq!(writes, [(0, false); 2], "Claude and Codex");
            }

            #[test]
            fn a_changed_staged_preview_gets_no_automatic_enter() {
                for (backend, paint) in [
                    (CodingAgent::Codex, Paint::CodexGoal),
                    (CodingAgent::Claude, Paint::Composer),
                    (CodingAgent::Opencode, Paint::OpencodeCompact),
                ] {
                    let mut run = native_run(backend);
                    run.pane.state().human_key_after_type = Some("x");
                    with_native(&run, |pane| {
                        pane.on_type = Some(paint);
                        if paint == Paint::OpencodeCompact {
                            pane.submitted_literals.push("earlier pending input".into());
                        }
                    });
                    let message = run.report("the operator edits this staged preview");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);
                    assert_written(&run, backend, &message, &format!("{backend:?}"));
                    assert_eq!(run.typings(message.message_id), 1, "{backend:?}");
                    assert_eq!(run.pane.submits(), 0, "{backend:?}");
                    assert!(!run.notified(message.message_id), "{backend:?}");
                }
            }

            #[test]
            fn a_clipped_custom_status_hint_causes_zero_preview_writes() {
                let mut run = native_run(CodingAgent::Claude);
                run.on_herdr(11, 120, 122);
                with_native(&run, |pane| pane.paint = Paint::ForgedClaudeModeFooter);
                let message = run.report("keep this message pending");
                let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                run.tick(&mut sweep);
                assert!(run.pane.typed_literals().is_empty());
                assert_eq!(run.typings(message.message_id), 0);
                assert_eq!(run.pane.submits(), 0);
                assert!(!run.notified(message.message_id));
            }

            #[test]
            fn a_queue_echo_reappearing_after_a_clipped_baseline_does_not_confirm_submit() {
                let mut run = native_run(CodingAgent::Claude);
                run.on_herdr(60, 120, 122);
                with_native(&run, |pane| {
                    pane.hidden_interrupt_hint = true;
                    pane.on_type = Some(Paint::ClippedQueueBaseline);
                    pane.on_submit = Some(Paint::QueueAbove);
                });
                let message = run.report("an echo hidden above the editor");
                let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                run.tick(&mut sweep);
                assert_eq!(run.pane.typed_literals(), line(&message));
                assert_eq!(run.typings(message.message_id), 1);
                assert_eq!(run.pane.submits(), 1);
                assert!(!run.notified(message.message_id));
                assert!(run.director_diagnostics().contains(&(
                    format!(
                        "director delivery: message {} uncertain: submit_unconfirmed",
                        message.message_id
                    ),
                    1
                )));
            }

            #[test]
            fn codex_native_collapsed_paste_requires_the_exact_scalar_count() {
                for (name, paint, submits) in [
                    ("matching count", Paint::CollapsedPaste(0), 1),
                    ("wrong count", Paint::CollapsedPaste(-1), 0),
                    ("foreign placeholder", Paint::ForeignPaste, 0),
                ] {
                    let mut run = native_run(CodingAgent::Codex);
                    with_native(&run, |pane| pane.on_type = Some(paint));
                    let message = run.report("résumé ready");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);
                    assert_written(&run, CodingAgent::Codex, &message, name);
                    assert_eq!(run.typings(message.message_id), 1, "{name}");
                    assert_eq!(run.pane.submits(), submits, "{name}");
                    assert_eq!(run.notified(message.message_id), submits == 1, "{name}");
                }
            }

            fn bracketed(literal: &str) -> String {
                format!("{PASTE_START}{literal}{PASTE_END}")
            }

            fn pastes(run: &DirectorRun) -> Vec<String> {
                run.pane
                    .events()
                    .into_iter()
                    .filter_map(|event| match event {
                        PaneEvent::Paste(written) => Some(written),
                        _ => None,
                    })
                    .collect()
            }

            /// A body whose full preview line is about 1100 bytes of ASCII with word breaks.
            fn long_body() -> String {
                "lorem ipsum ".repeat(87).trim_end().to_owned()
            }

            /// A 40×120 native Codex Director pane on `mux`.
            fn codex_40x120(mux: &str) -> DirectorRun {
                let mut run = native_run(CodingAgent::Codex);
                if mux == "herdr" {
                    run.on_herdr(40, 120, 120);
                } else {
                    run.pane.state().height = 40;
                }
                run
            }

            #[test]
            fn a_bracketed_codex_preview_above_1024_bytes_takes_the_full_rung_in_one_paste() {
                for mux in ["tmux", "herdr"] {
                    for (render, paint) in [
                        ("wrapped", None),
                        ("collapsed", Some(Paint::CollapsedPaste(0))),
                    ] {
                        let name = format!("{mux}: {render}");
                        let mut run = codex_40x120(mux);
                        with_native(&run, |pane| pane.on_type = paint);
                        let message = run.report(&long_body());
                        let full = line(&message);
                        assert!(
                            full.len() > 1024 && full.len() < 1200,
                            "{name}: the full rung is about 1100 bytes: {}",
                            full.len()
                        );
                        let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                        run.tick(&mut sweep);
                        assert_eq!(pastes(&run), [bracketed(&full)], "{name}");
                        assert_eq!(run.pane.typed_literals(), bracketed(&full), "{name}");
                        assert_eq!(run.pane.submits(), 1, "{name}");
                        assert_eq!(run.typings(message.message_id), 1, "{name}");
                        assert!(
                            run.notified(message.message_id),
                            "{name}: {:?}",
                            run.director_diagnostics()
                        );
                        with_native(&run, |pane| {
                            assert_eq!(
                                pane.submitted_literals,
                                std::slice::from_ref(&full),
                                "{name}"
                            );
                        });
                        assert!(run.pane.state().buffers.is_empty(), "{name}");
                    }
                }
            }

            #[test]
            fn a_bracketed_codex_paste_placeholder_submits_only_with_the_exact_scalar_count() {
                for mux in ["tmux", "herdr"] {
                    for (render, paint, submits) in [
                        ("matching count", Paint::CollapsedPaste(0), 1),
                        ("wrong count", Paint::CollapsedPaste(-1), 0),
                        ("foreign placeholder", Paint::ForeignPaste, 0),
                    ] {
                        let name = format!("{mux}: {render}");
                        let mut run = codex_40x120(mux);
                        with_native(&run, |pane| pane.on_type = Some(paint));
                        let message = run.report(&long_body());
                        let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                        run.tick(&mut sweep);
                        assert_eq!(pastes(&run), [bracketed(&line(&message))], "{name}");
                        assert_eq!(run.typings(message.message_id), 1, "{name}");
                        assert_eq!(run.pane.submits(), submits, "{name}");
                        assert_eq!(run.notified(message.message_id), submits == 1, "{name}");
                    }
                }
            }

            #[test]
            fn a_stop_while_the_tmux_buffer_is_built_writes_no_pane_byte_and_releases_the_typing() {
                let mut run = codex_40x120("tmux");
                let message = run.report(&long_body());
                run.pane.state().stop_at = Some((StopAt::SetBuffer, run.stop.clone()));
                let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                run.tick(&mut sweep);
                assert!(run.stop.load(Ordering::Acquire), "the stop fired");
                assert!(run.pane.typed_literals().is_empty(), "zero pane bytes");
                assert_eq!(run.pane.submits(), 0);
                assert_eq!(run.typings(message.message_id), 0, "the typing is released");
                assert!(!run.notified(message.message_id));
                assert!(
                    run.pane.state().buffers.is_empty(),
                    "the built buffer is deleted"
                );
                assert!(
                    !run.director_diagnostics()
                        .iter()
                        .any(|(diagnostic, _)| diagnostic.contains("uncertain")),
                    "{:?}",
                    run.director_diagnostics()
                );
            }

            #[test]
            fn a_bundled_claude_director_preview_stays_plain_and_within_its_limit() {
                let catalog = ProfileCatalog::bundled();
                let delivery = catalog
                    .director_delivery(CodingAgent::Claude)
                    .expect("the bundled Claude profile offers Director delivery");
                for mux in ["tmux", "herdr"] {
                    let mut run = native_run(CodingAgent::Claude);
                    if mux == "herdr" {
                        run.on_herdr(60, 120, 120);
                    }
                    with_native(&run, |pane| {
                        pane.transcript_history = true;
                        pane.on_submit = Some(Paint::ClaudeTranscript);
                    });
                    let message = run.report(&"lorem ipsum ".repeat(60));
                    assert!(
                        !delivery.plain_literal_allowed(&line(&message)),
                        "{mux}: the full rung exceeds the Claude plain limit"
                    );
                    let mut sweep = run.sweep(catalog.clone());
                    run.tick(&mut sweep);
                    let typed = run.pane.typed_literals();
                    assert!(pastes(&run).is_empty(), "{mux}: no bracketed paste");
                    assert!(!typed.contains('\x1b'), "{mux}: no paste marker");
                    assert!(!typed.is_empty(), "{mux}: a rung is typed");
                    assert_ne!(typed, line(&message), "{mux}: not the full rung");
                    assert!(
                        delivery.plain_literal_allowed(&typed),
                        "{mux}: the typed rung fits the plain limit"
                    );
                    assert!(
                        run.notified(message.message_id),
                        "{mux}: {:?}",
                        run.director_diagnostics()
                    );
                }
            }

            #[test]
            fn a_scoped_attempt_obeys_shutdown_during_capture_and_before_writing() {
                for (name, stop_on_capture) in [
                    ("stop during range read", true),
                    ("short shutdown deadline", false),
                ] {
                    let mut run = native_run(CodingAgent::Codex);
                    let message = run.report("leave this preview pending");
                    let shutdown = if stop_on_capture {
                        run.pane.state().stop_at = Some((StopAt::Capture, run.stop.clone()));
                        None
                    } else {
                        Some(run.clock.now() + Duration::from_millis(200))
                    };
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    sweep
                        .tick(&mut run.fixture.conn, &run.stop, shutdown)
                        .unwrap();
                    if let Some(deadline) = shutdown {
                        assert!(run.clock.now() <= deadline, "{name}");
                    } else {
                        assert!(run.pane.captures() > 0, "{name}");
                    }
                    assert!(run.pane.typed_literals().is_empty(), "{name}");
                    assert_eq!(run.pane.submits(), 0, "{name}");
                    assert_eq!(run.typings(message.message_id), 0, "{name}");
                    assert!(!run.notified(message.message_id), "{name}");
                }
            }

            #[test]
            fn an_ambiguous_post_submit_frame_leaves_the_preview_unconfirmed() {
                let mut run = native_run(CodingAgent::Claude);
                run.on_herdr(60, 120, 122);
                with_native(&run, |pane| {
                    pane.on_submit = Some(Paint::CompetingClaudeFrame)
                });
                let message = run.report("waits for verified confirmation");
                let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                run.tick(&mut sweep);

                assert_eq!(run.pane.typed_literals(), line(&message));
                assert_eq!(run.typings(message.message_id), 1);
                assert_eq!(run.pane.submits(), 1);
                assert!(!run.notified(message.message_id));
                assert_eq!(
                    crate::broker::get_message(&run.fixture.conn, message.message_id)
                        .unwrap()
                        .status,
                    crate::broker::MessageStatus::InputRequired
                );
                assert!(run.director_diagnostics().contains(&(
                    format!(
                        "director delivery: message {} uncertain: submit_unconfirmed",
                        message.message_id
                    ),
                    1
                )));
            }

            #[test]
            fn claude_idle_spaces_draft_leaves_the_typed_preview_unsubmitted_as_a_mismatch() {
                let mut run = native_run(CodingAgent::Claude);
                run.on_herdr(60, 120, 120);
                with_native(&run, |pane| pane.spaces_draft = true);
                let message = run.report("a preview typed after an idle spaces draft");
                let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                run.tick(&mut sweep);
                assert_eq!(run.pane.typed_literals(), line(&message));
                assert_eq!(run.pane.submits(), 0, "no submit key");
                assert!(!run.notified(message.message_id), "the head is held");
                assert_eq!(
                    run.director_delivery_reports(),
                    [(
                        format!(
                            "director delivery: message {} uncertain: literal_mismatch",
                            message.message_id
                        ),
                        1
                    )]
                );
                run.clock
                    .advance(crate::runtime::service::DIRECTOR_SWEEP_INTERVAL);
                run.tick(&mut sweep);
                assert_eq!(
                    run.pane.typed_literals(),
                    line(&message),
                    "the leftover literal holds delivery"
                );
                assert_eq!(run.typings(message.message_id), 1);
            }

            #[test]
            fn claude_confirms_only_a_new_echo_in_the_native_queue() {
                for (name, pre_submit, post_submit, confirmed) in [
                    ("new native echo", None, Paint::QueueAbove, true),
                    (
                        "existing native echo",
                        Some(Paint::QueueAbove),
                        Paint::QueueAbove,
                        false,
                    ),
                    ("new echo in status", None, Paint::QueueInStatus, false),
                ] {
                    let mut run = native_run(CodingAgent::Claude);
                    with_native(&run, |pane| {
                        pane.hidden_interrupt_hint = true;
                        pane.on_type = pre_submit;
                        pane.on_submit = Some(post_submit);
                    });
                    let message = run.report("a message delivered during a native turn");
                    let mut sweep = run.sweep(ProfileCatalog::bundled().clone());
                    run.tick(&mut sweep);
                    assert_eq!(run.pane.typed_literals(), line(&message), "{name}");
                    assert_eq!(run.typings(message.message_id), 1, "{name}");
                    assert_eq!(
                        run.pane.submits(),
                        1,
                        "{name}: {:?}",
                        run.director_diagnostics()
                    );
                    assert_eq!(
                        run.notified(message.message_id),
                        confirmed,
                        "{name}: {:?}",
                        run.director_diagnostics()
                    );
                    let unconfirmed = run
                        .director_diagnostics()
                        .iter()
                        .any(|(diagnostic, _)| diagnostic.ends_with("submit_unconfirmed"));
                    assert_eq!(unconfirmed, !confirmed, "{name}");
                }
            }
        }

        #[test]
        fn a_verified_empty_composer_receives_the_canonical_preview_then_its_message_is_stamped() {
            let mut run = DirectorRun::new();
            let message = run.report("results are ready");
            run.clock.advance(Duration::from_secs(60));
            assert!(!run.notified(message.message_id));
            assert!(run.pane.events().is_empty());
            let mut sweep = run.sweep(delivering());
            run.tick(&mut sweep);
            assert_eq!(run.pane.typed_literals(), line(&message));
            assert_eq!(run.pane.submits(), 1);
            assert!(
                run.pane.events().contains(&PaneEvent::Submit(vec![0x0d])),
                "the prompt plan's submit bytes"
            );
            assert!(run.notified(message.message_id));
            assert!(
                consumed(&run, message.message_id),
                "the full preview consumes"
            );
            assert!(run.director_diagnostics().is_empty());
        }

        #[test]
        fn director_messages_are_delivered_strictly_oldest_first_across_senders() {
            let mut run = DirectorRun::new();
            let second = run.second_member();
            let newer = run.report("newer report");
            let older = run.send(second, "older report");
            let newer = run.set_created_at(newer.message_id, "2026-11-23T10:00:02+00:00");
            let older = run.set_created_at(older.message_id, "2026-11-23T10:00:01+00:00");
            let mut sweep = run.sweep(delivering());
            run.tick(&mut sweep);
            assert!(run.notified(older.message_id));
            assert!(!run.notified(newer.message_id));
            run.clock.advance(Duration::from_secs(1));
            run.tick(&mut sweep);
            assert!(run.notified(newer.message_id));
            let typed = run.pane.typed_literals();
            assert!(typed.find(&line(&older)).unwrap() < typed.find(&line(&newer)).unwrap());
        }

        #[test]
        fn the_sweep_runs_at_most_once_per_interval() {
            let mut run = DirectorRun::new();
            run.pane.state().typed = "draft".into();
            run.report("held report");
            let mut sweep = run.sweep(delivering());
            run.tick(&mut sweep);
            let captures = run.pane.captures();
            assert!(captures > 0);
            run.clock.advance(Duration::from_millis(500));
            run.tick(&mut sweep);
            assert_eq!(
                run.pane.captures(),
                captures,
                "no second pass within the interval"
            );
            run.clock.advance(Duration::from_millis(500));
            run.tick(&mut sweep);
            assert!(run.pane.captures() > captures);
        }

        #[test]
        fn a_busy_director_pane_lock_ends_the_tick_without_capture_or_backoff() {
            let mut run = DirectorRun::new();
            let message = run.report("waits for the lock");
            let held =
                crate::pane_lock::PaneLock::try_acquire(&run.url(), &run.director_placement())
                    .unwrap()
                    .expect("the Director pane lock is free");
            let mut sweep = run.sweep(delivering());
            run.tick(&mut sweep);
            assert!(run.pane.events().is_empty());
            assert_eq!(sweep.backoff_until(), None);
            assert!(!run.notified(message.message_id));
            drop(held);
            run.clock.advance(Duration::from_secs(1));
            run.tick(&mut sweep);
            assert!(run.notified(message.message_id));
        }

        #[test]
        fn a_consumed_or_already_stamped_message_is_never_typed() {
            for state in ["consumed", "stamped"] {
                let mut run = DirectorRun::new();
                let message = run.report("read before delivery");
                let update = if state == "consumed" {
                    "UPDATE messages SET status_state='completed' WHERE message_id=?1"
                } else {
                    "UPDATE messages SET notified_at='2026-11-23T10:00:00+00:00' WHERE message_id=?1"
                };
                run.fixture
                    .conn
                    .execute(update, [message.message_id])
                    .unwrap();
                let mut sweep = run.sweep(delivering());
                run.tick(&mut sweep);
                assert!(run.pane.events().is_empty(), "{state}");
            }
        }

        #[test]
        fn a_draft_an_interaction_or_a_narrow_pane_holds_the_preview_until_the_composer_clears() {
            type Hold = fn(&mut PaneState);
            let cases: [(&str, Hold); 4] = [
                ("a draft", |pane| pane.typed = "draft".into()),
                ("an open approval", |pane| pane.shown = Shown::Permission),
                ("an unrecognized screen", |pane| pane.shown = Shown::Plain),
                ("a narrow pane", |pane| pane.cols = 10),
            ];
            for (name, hold) in cases {
                let mut run = DirectorRun::new();
                let message = run.report("held while the pane is busy");
                hold(&mut run.pane.state());
                let mut sweep = run.sweep(delivering());
                run.tick_for(&mut sweep, 5);
                assert!(run.pane.captures() > 0, "{name}: the sweep captures");
                assert_eq!(run.pane.typed_literals(), "", "{name}: nothing is typed");
                assert_eq!(
                    sweep.backoff_until(),
                    None,
                    "{name}: a hold arms no backoff"
                );
                assert!(!run.notified(message.message_id), "{name}");
                {
                    let mut pane = run.pane.state();
                    pane.typed.clear();
                    pane.shown = Shown::Composer;
                    pane.cols = COLS;
                }
                run.tick(&mut sweep);
                assert_eq!(run.pane.typed_literals(), line(&message), "{name}");
                assert!(run.notified(message.message_id), "{name}");
            }
        }

        #[test]
        fn a_held_head_blocks_newer_director_messages() {
            let mut run = DirectorRun::new();
            run.pane.state().typed = "draft".into();
            let head = run.report("held head");
            let newer = run.report("newer report");
            run.set_created_at(head.message_id, "2026-11-23T10:00:01+00:00");
            run.set_created_at(newer.message_id, "2026-11-23T10:00:02+00:00");
            let mut sweep = run.sweep(delivering());
            run.tick_for(&mut sweep, 3);
            assert!(!run.notified(head.message_id));
            assert!(!run.notified(newer.message_id));
            assert_eq!(run.pane.typed_literals(), "");
        }

        #[test]
        fn a_capture_failure_holds_with_a_doubling_backoff_capped_at_thirty_seconds() {
            let mut run = DirectorRun::new();
            let message = run.report("waits for the pane");
            run.pane.state().capture_failure = Some("can't find pane: %0".into());
            let mut sweep = run.sweep(delivering());
            let mut expected = Duration::from_secs(1);
            for _ in 0..7 {
                let now = run.clock.now();
                run.tick(&mut sweep);
                assert_eq!(sweep.backoff_until(), Some(now + expected));
                run.clock.advance(expected - Duration::from_millis(1));
                let before = run.pane.state().calls;
                run.tick(&mut sweep);
                assert_eq!(
                    run.pane.state().calls,
                    before,
                    "no pass before the backoff expires"
                );
                run.clock.advance(Duration::from_millis(1));
                expected = (expected * 2).min(Duration::from_secs(30));
            }
            assert_eq!(expected, Duration::from_secs(30));
            assert!(!run.notified(message.message_id));
            let unavailable = run.director_diagnostics();
            assert!(
                unavailable
                    .iter()
                    .any(|(text, _)| text.starts_with("director delivery: pane ")
                        && text.contains(" unavailable: ")),
                "{unavailable:?}"
            );
            run.pane.state().capture_failure = None;
            run.tick(&mut sweep);
            assert!(run.notified(message.message_id));
            run.clock.advance(Duration::from_secs(1));
            let next = run.report("after the recovery");
            run.tick(&mut sweep);
            assert!(
                run.notified(next.message_id),
                "a confirmed submission resets the backoff"
            );
        }

        #[test]
        fn director_delivery_creates_no_input_receipt_and_publishes_no_runtime_event() {
            let mut run = DirectorRun::new();
            let events = run.runtime_events();
            run.report("delivered silently");
            let mut sweep = run.sweep(delivering());
            run.tick(&mut sweep);
            run.pane.state().typed = "draft".into();
            run.report("held silently");
            run.clock.advance(Duration::from_secs(1));
            run.tick_for(&mut sweep, 200);
            assert_eq!(run.runtime_events(), events);
            let receipts: i64 = run
                .fixture
                .conn
                .query_row("SELECT COUNT(*) FROM member_input_operations", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(receipts, 0);
        }

        /// A 30-row Director minimum, which the 24-row pane is below.
        fn tall_minimum() -> ProfileCatalog {
            delivering_with(|composer| composer["geometry"]["min_rows"] = json!(30))
        }

        /// Ten text columns and, at 24 rows, one visible text row: every rung needs two, which
        /// a 27-row pane gives.
        fn narrow() -> ProfileCatalog {
            delivering_with(|composer| {
                composer["geometry"]["margin_columns"] = json!(70);
                composer["geometry"]["reserved_rows"] = json!(23);
            })
        }

        fn too_small(message: &crate::broker::MessageRecord) -> Vec<(String, i64)> {
            vec![(
                format!(
                    "director delivery: message {} held: composer_too_small",
                    message.message_id
                ),
                1,
            )]
        }

        #[test]
        fn an_unmatched_capture_below_the_minimum_holds_at_once_and_a_grow_delivers() {
            let mut run = DirectorRun::new();
            run.pane.state().shown = Shown::Plain;
            let message = run.report("held by a short Director pane");
            let mut sweep = run.sweep(tall_minimum());
            run.tick(&mut sweep);
            assert_eq!(
                run.director_diagnostics(),
                too_small(&message),
                "the hold is diagnosed at once"
            );
            run.clock.advance(Duration::from_secs(1));
            run.tick_for(&mut sweep, 200);
            assert_eq!(
                run.director_diagnostics(),
                too_small(&message),
                "one diagnostic per continuous hold"
            );
            assert!(run.pane.typed_literals().is_empty(), "zero bytes");
            assert!(!run.notified(message.message_id));
            {
                let mut state = run.pane.state();
                state.shown = Shown::Composer;
                state.height = 30;
            }
            run.tick(&mut sweep);
            assert_eq!(
                run.pane.submits(),
                1,
                "a grow delivers without Director action"
            );
            assert!(run.notified(message.message_id));
        }

        #[test]
        fn a_capture_the_minimum_does_not_hold_stays_composer_busy_for_three_minutes() {
            type Setup = fn(&mut PaneState);
            type Case = (&'static str, fn() -> ProfileCatalog, Setup);
            let cases: [Case; 2] = [
                ("an unmatched capture at the minimum", delivering, |state| {
                    state.shown = Shown::Plain
                }),
                ("a draft below the minimum", tall_minimum, |state| {
                    state.typed = "draft".into()
                }),
            ];
            for (name, catalog, setup) in cases {
                let mut run = DirectorRun::new();
                setup(&mut run.pane.state());
                let message = run.report(name);
                let mut sweep = run.sweep(catalog());
                run.tick_for(&mut sweep, 179);
                assert!(
                    run.director_diagnostics().is_empty(),
                    "{name}: no hold diagnostic before three minutes"
                );
                run.tick_for(&mut sweep, 360);
                assert_eq!(
                    run.director_delivery_reports(),
                    [(
                        format!(
                            "director delivery: message {} held: composer_busy",
                            message.message_id
                        ),
                        1
                    )],
                    "{name}"
                );
                assert!(run.pane.typed_literals().is_empty(), "{name}: zero bytes");
            }
        }

        #[test]
        fn a_verified_empty_composer_that_fits_no_rung_holds_until_the_pane_grows() {
            let mut run = DirectorRun::new();
            let message = run.report("held by a narrow composer");
            let mut sweep = run.sweep(narrow());
            run.tick(&mut sweep);
            assert_eq!(run.director_diagnostics(), too_small(&message));
            assert!(run.pane.typed_literals().is_empty(), "zero bytes");
            run.pane.state().height = 27;
            run.clock.advance(Duration::from_secs(1));
            run.tick(&mut sweep);
            assert_eq!(
                run.pane.typed_literals(),
                crate::runtime::preview::minimal_preview_line(&message),
                "the grown pane fits the minimal rung"
            );
            assert_eq!(run.pane.submits(), 1);
            assert!(run.notified(message.message_id));
        }

        #[test]
        fn a_director_profile_without_a_composer_locator_holds_even_a_native_empty_editor() {
            let mut run = DirectorRun::new();
            let message = run.report("held by an undescribed Director screen");
            let mut value = profiles::bundled_files();
            value["codex"]["profile"]["capabilities"]["director_delivery"]
                .as_object_mut()
                .expect("the Codex Director delivery declaration is an object")
                .remove("composer_locator");
            let mut sweep = run.sweep(ProfileCatalog::from_files(&value).unwrap());
            run.tick_for(&mut sweep, 5);
            assert!(run.pane.typed_literals().is_empty(), "zero bytes");
            assert_eq!(run.typings(message.message_id), 0);
            assert_eq!(run.pane.submits(), 0);
            assert!(!run.notified(message.message_id));
        }

        #[test]
        fn a_held_message_records_one_diagnostic_when_its_hold_reaches_three_minutes() {
            let mut run = DirectorRun::new();
            run.pane.state().typed = "draft".into();
            let message = run.report("held for minutes");
            let mut sweep = run.sweep(delivering());
            run.tick_for(&mut sweep, 179);
            assert!(
                run.director_diagnostics().is_empty(),
                "no diagnostic before three minutes"
            );
            run.tick_for(&mut sweep, 360);
            assert_eq!(
                run.director_delivery_reports(),
                [(
                    format!(
                        "director delivery: message {} held: composer_busy",
                        message.message_id
                    ),
                    1
                )],
                "one diagnostic per runner and held message"
            );
            run.pane.state().typed.clear();
            run.tick(&mut sweep);
            assert!(run.notified(message.message_id));
            run.pane.state().shown = Shown::Permission;
            let next = run.report("held behind an approval");
            run.clock.advance(Duration::from_secs(1));
            run.tick_for(&mut sweep, 181);
            assert!(
                run.director_diagnostics().contains(&(
                    format!(
                        "director delivery: message {} held: interaction_open",
                        next.message_id
                    ),
                    1
                )),
                "{:?}",
                run.director_diagnostics()
            );
        }

        #[test]
        fn a_director_without_coverage_or_on_an_unlisted_multiplexer_gets_no_capture() {
            for (name, catalog) in [
                ("no Director delivery", catalog(None, 1024)),
                ("tmux is not listed", catalog(Some(&["herdr"]), 1024)),
            ] {
                let mut run = DirectorRun::new();
                let message = run.report("never typed");
                let mut sweep = run.sweep(catalog);
                run.tick_for(&mut sweep, 3);
                assert!(run.pane.events().is_empty(), "{name}");
                assert!(!run.notified(message.message_id), "{name}");
            }
        }

        #[test]
        fn a_preview_whose_pointer_exceeds_the_director_plain_limit_types_the_cue_without_a_paste()
        {
            let mut run = DirectorRun::new();
            let message = run.report(&"a".repeat(300));
            let limit = crate::runtime::preview::pointer_preview_line(&message)
                .chars()
                .count()
                - 1;
            assert!(
                crate::runtime::preview::cue_preview_line(&message)
                    .chars()
                    .count()
                    <= limit,
                "the cue fits the limit the pointer exceeds"
            );
            let mut sweep = run.sweep(catalog(
                Some(&["tmux", "herdr"]),
                u64::try_from(limit).unwrap(),
            ));
            run.tick(&mut sweep);
            let typed = run.pane.typed_literals();
            assert_eq!(
                typed,
                crate::runtime::preview::cue_preview_line(&message),
                "the first rung the plain limit allows"
            );
            assert!(!typed.contains("\x1b[200~"), "no bracketed paste");
            assert!(run.notified(message.message_id));
        }

        #[test]
        fn a_preview_at_the_director_plain_limit_types_inline() {
            let mut run = DirectorRun::new();
            let probe = run.report("x");
            let overhead = line(&probe).chars().count() - 1;
            run.fixture
                .conn
                .execute(
                    "UPDATE messages SET notified_at='2026-11-23T10:00:00+00:00' WHERE message_id=?1",
                    [probe.message_id],
                )
                .unwrap();
            let message = run.report(&"b".repeat(200 - overhead));
            assert_eq!(line(&message).chars().count(), 200);
            let mut sweep = run.sweep(catalog(Some(&["tmux", "herdr"]), 200));
            run.tick(&mut sweep);
            assert_eq!(run.pane.typed_literals(), line(&message));
        }

        /// The captures taken between the first typed chunk and the submit key.
        fn pre_submit_captures(pane: &FakePane) -> usize {
            pane.events()
                .into_iter()
                .skip_while(|event| !matches!(event, PaneEvent::Type(_)))
                .take_while(|event| !matches!(event, PaneEvent::Submit(_)))
                .filter(|event| matches!(event, PaneEvent::Capture))
                .count()
        }

        #[test]
        fn a_preview_rendering_within_the_pre_submit_window_is_submitted_and_notified() {
            let mut run = DirectorRun::new();
            let message = run.report("renders after the settle");
            run.pane.state().render_delay = 12;
            let mut sweep = run.sweep(delivering());
            run.tick(&mut sweep);
            assert_eq!(run.pane.typed_literals(), line(&message));
            assert_eq!(
                pre_submit_captures(&run.pane),
                14,
                "twelve incomplete frames, one complete frame and one recheck"
            );
            let sleeps = run.clock.sleeps();
            assert_eq!(sleeps[..12], [Duration::from_millis(100); 12]);
            assert_eq!(sleeps[12..], [Duration::from_secs(1)]);
            assert_eq!(run.pane.submits(), 1, "the submit key follows the render");
            assert!(run.notified(message.message_id));
            assert!(
                !run.director_diagnostics()
                    .iter()
                    .any(|(text, _)| text.contains("literal_mismatch")),
                "{:?}",
                run.director_diagnostics()
            );
        }

        #[test]
        fn a_whole_composer_missing_the_preview_tail_records_literal_mismatch_without_parking() {
            let mut run = DirectorRun::new();
            let message = run.report("a preview the pane never shows whole");
            run.pane.state().visible_prefix = Some(20);
            let mut sweep = run.sweep(delivering());
            run.tick(&mut sweep);
            assert_eq!(run.pane.submits(), 0, "no submit key");
            assert!(!run.notified(message.message_id));
            assert_eq!(run.parked_until(message.message_id), None, "no park");
            assert!(
                run.director_diagnostics().contains(&(
                    format!(
                        "director delivery: message {} uncertain: literal_mismatch",
                        message.message_id
                    ),
                    1
                )),
                "{:?}",
                run.director_diagnostics()
            );
        }

        mod director_fit {
            use super::*;
            use crate::runtime::preview::canonical_preview_line;
            use crate::runtime::preview::compact_preview_line;
            use crate::runtime::preview::cue_preview_line;
            use crate::runtime::preview::minimal_preview_line;
            use crate::runtime::preview::pointer_preview_line;

            /// Char-wrapped text with native horizontal margins, two insets and a status row.
            fn fitted() -> ProfileCatalog {
                delivering_with(|composer| {
                    composer["geometry"] = json!({
                        "margin_columns":3,"first_row_margin_columns":0,"text_window":null,
                        "reserved_rows":3,"transient_rows":0,"wrap_slack_rows":0,"carried_space":false,"fit_wrap":"char",
                        "collapsed_paste":null,"min_rows":4,"min_columns":10
                    });
                })
            }

            #[derive(Debug, Clone, Copy, PartialEq, Eq)]
            enum Rung {
                Full,
                Compact,
                Pointer,
                Cue,
                Minimal,
                Hold,
            }

            /// The §4 rung an ASCII preview of `message` takes at `rows` x `cols` under
            /// [`fitted`].
            fn expected(message: &crate::broker::MessageRecord, rows: u16, cols: u16) -> Rung {
                let rows = usize::from(rows);
                let native_window = (rows * 2 / 3).max(8).min(rows).saturating_sub(2);
                let visible = rows.saturating_sub(3).min(native_window);
                let fits = |literal: &str| {
                    literal.chars().count().div_ceil(usize::from(cols - 3)) <= visible
                };
                [
                    (Rung::Full, canonical_preview_line(message)),
                    (Rung::Compact, compact_preview_line(message, 1)),
                    (Rung::Pointer, pointer_preview_line(message)),
                    (Rung::Cue, cue_preview_line(message)),
                    (Rung::Minimal, minimal_preview_line(message)),
                ]
                .into_iter()
                .find(|(_, literal)| fits(literal))
                .map_or(Rung::Hold, |(rung, _)| rung)
            }

            /// The rung of the literal the pane received for `message`.
            fn typed_rung(typed: &str, message: &crate::broker::MessageRecord) -> Rung {
                if typed.is_empty() {
                    Rung::Hold
                } else if typed == canonical_preview_line(message) {
                    Rung::Full
                } else if typed == pointer_preview_line(message) {
                    Rung::Pointer
                } else if typed == cue_preview_line(message) {
                    Rung::Cue
                } else if typed == minimal_preview_line(message) {
                    Rung::Minimal
                } else if (1..message.text.chars().count())
                    .any(|prefix| typed == compact_preview_line(message, prefix))
                {
                    Rung::Compact
                } else {
                    panic!("an unknown rung: {typed:?}")
                }
            }

            fn body() -> String {
                "w".repeat(749)
            }

            #[test]
            fn a_tmux_director_capture_at_every_size_chooses_the_rung_that_fits() {
                let mut seen = std::collections::BTreeSet::new();
                let mut confirmed_rungs = std::collections::BTreeSet::new();
                for (rows, cols) in [
                    (9, 80),
                    (9, 120),
                    (12, 80),
                    (12, 120),
                    (15, 120),
                    (3, 20),
                    (5, 40),
                    (2, 10),
                ] {
                    let mut run = DirectorRun::new();
                    {
                        let mut state = run.pane.state();
                        state.height = rows;
                        state.cols = cols;
                    }
                    let message = run.report(&body());
                    let mut sweep = run.sweep(fitted());
                    run.tick(&mut sweep);
                    let want = expected(&message, rows, cols);
                    assert_eq!(
                        typed_rung(&run.pane.typed_literals(), &message),
                        want,
                        "{rows}x{cols}"
                    );
                    let confirmed = run.notified(message.message_id);
                    assert_eq!(
                        consumed(&run, message.message_id),
                        want == Rung::Full && confirmed,
                        "{rows}x{cols}: only a confirmed full rung consumes"
                    );
                    seen.insert(format!("{want:?}"));
                    if confirmed {
                        confirmed_rungs.insert(format!("{want:?}"));
                    }
                }
                assert!(
                    seen.len() >= 4,
                    "the sizes exercise several rungs: {seen:?}"
                );
                for rung in ["Full", "Compact"] {
                    assert!(
                        confirmed_rungs.contains(rung),
                        "a confirmed {rung} rung: {confirmed_rungs:?}"
                    );
                }
            }

            #[test]
            fn a_herdr_director_capture_fits_the_narrower_of_its_rect_and_its_widest_row() {
                for (name, pty_cols, rect_width, effective) in [
                    ("a PTY narrower than its rect", 80, 122, 80),
                    ("a PTY wider than its rect", 120, 82, 80),
                ] {
                    let mut run = DirectorRun::new();
                    let height = 15;
                    run.on_herdr(height, pty_cols, rect_width);
                    let message = run.report(&body());
                    let mut sweep = run.sweep(fitted());
                    run.tick(&mut sweep);
                    assert_eq!(
                        typed_rung(&run.pane.typed_literals(), &message),
                        expected(&message, height, effective),
                        "{name}: fitted to {effective} columns"
                    );
                    assert_ne!(
                        expected(&message, height, effective),
                        expected(&message, height, pty_cols.max(rect_width - 2)),
                        "{name}: the wider reading would choose another rung"
                    );
                }
            }
        }

        mod pointer_retry {
            use super::*;
            use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

            #[test]
            fn a_director_literal_that_never_starts_preserves_the_original_rung() {
                for prior in [0, 1] {
                    let mut run = DirectorRun::new();
                    let message = run.report("a preview after a failed process spawn");
                    run.set_typings(message.message_id, prior);
                    run.pane.state().type_not_started = true;
                    let mut sweep = run.sweep(delivering());
                    for _ in 0..2 {
                        run.tick(&mut sweep);
                        run.clock.advance(Duration::from_secs(10));
                        assert_eq!(run.typings(message.message_id), prior);
                        assert!(!run.notified(message.message_id));
                    }
                    assert!(run.pane.typed_literals().is_empty());
                    assert_eq!(run.pane.submits(), 0);

                    run.pane.state().type_not_started = false;
                    run.tick(&mut sweep);
                    assert_eq!(run.typings(message.message_id), prior + 1);
                    assert!(run.notified(message.message_id));
                    let expected = if prior == 0 {
                        line(&message)
                    } else {
                        crate::runtime::preview::pointer_preview_line(&message)
                    };
                    assert_eq!(run.pane.typed_literals(), expected);
                    assert_eq!(run.pane.submits(), 1);
                }
            }

            #[test]
            fn a_director_poll_during_capture_prevents_the_typing_reservation() {
                let mut run = DirectorRun::new();
                let message = run.report("polled before the first byte");
                let path = run.fixture.conn.path().unwrap().to_owned();
                run.pane.state().poll_on_capture = Some((path, message.to_member_id));
                let mut sweep = run.sweep(delivering());
                run.tick(&mut sweep);

                let polled =
                    crate::broker::messaging::get_message(&run.fixture.conn, message.message_id)
                        .unwrap();
                assert_eq!(polled.status, crate::broker::MessageStatus::Completed);
                assert_eq!(run.typings(message.message_id), 0);
                assert!(!run.notified(message.message_id));
                assert!(run.pane.typed_literals().is_empty());
                assert_eq!(run.pane.submits(), 0);
            }

            fn abandoned(message: &crate::broker::MessageRecord, cause: &str) -> (String, i64) {
                (
                    format!(
                        "director delivery: message {} abandoned after pointer retry: {cause}",
                        message.message_id
                    ),
                    1,
                )
            }

            #[test]
            fn a_delivered_preview_counts_its_one_typing() {
                let mut run = DirectorRun::new();
                let message = run.report("delivered on the first typing");
                let mut sweep = run.sweep(delivering());
                run.tick(&mut sweep);
                assert!(run.notified(message.message_id));
                assert_eq!(run.typings(message.message_id), 1);
            }

            #[test]
            fn a_director_retry_reads_preview_state_under_the_pane_lock() {
                let mut run = DirectorRun::new();
                let message = run.report("retry after another runner typed");
                run.set_typings(message.message_id, 1);
                let url = run.url();
                let placement = run.director_placement();
                run.fixture
                    .conn
                    .authorizer(Some(move |context: AuthContext<'_>| {
                        if matches!(
                            context.action,
                            AuthAction::Read {
                                table_name: "messages",
                                column_name: "preview_typings" | "preview_parked_until",
                            }
                        ) && !matches!(
                            crate::pane_lock::PaneLock::try_acquire(&url, &placement),
                            Ok(None)
                        ) {
                            return Authorization::Deny;
                        }
                        Authorization::Allow
                    }))
                    .unwrap();
                run.pane.state().human_key_after_type = Some("x");
                let mut sweep = run.sweep(delivering());
                run.tick(&mut sweep);
                run.fixture
                    .conn
                    .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
                    .unwrap();

                assert_eq!(
                    run.pane.typed_literals(),
                    crate::runtime::preview::pointer_preview_line(&message)
                );
                assert_eq!(run.typings(message.message_id), 2);
                assert!(run.notified(message.message_id));
                assert!(
                    run.director_diagnostics()
                        .contains(&abandoned(&message, "literal_mismatch"))
                );
            }

            #[test]
            fn two_runners_type_a_message_at_most_twice_and_the_second_outcome_stamps_it() {
                let mut run = DirectorRun::new();
                let message = run.report("typed at most twice");
                let mut first = run.sweep(delivering());
                let mut second = run.sweep(delivering());
                run.pane.state().human_key_after_type = Some("x");
                run.tick(&mut first);
                assert_eq!(run.typings(message.message_id), 1, "the first typing");
                assert!(!run.notified(message.message_id), "one uncertain outcome");
                {
                    let mut state = run.pane.state();
                    state.typed.clear();
                    state.human_key_after_type = Some("x");
                }
                run.clock.advance(Duration::from_secs(1));
                run.tick(&mut second);
                assert_eq!(run.typings(message.message_id), 2, "the second typing");
                assert_eq!(
                    run.pane.typed_literals(),
                    format!(
                        "{}{}",
                        line(&message),
                        crate::runtime::preview::pointer_preview_line(&message)
                    ),
                    "the second runner types the pointer rung"
                );
                assert!(
                    run.notified(message.message_id),
                    "the second uncertain outcome stamps the message"
                );
                assert!(
                    run.director_diagnostics()
                        .contains(&abandoned(&message, "literal_mismatch")),
                    "{:?}",
                    run.director_diagnostics()
                );
                run.pane.state().typed.clear();
                let typed = run.pane.typed_literals();
                for _ in 0..3 {
                    run.clock.advance(Duration::from_secs(1));
                    run.tick(&mut first);
                    run.tick(&mut second);
                }
                assert_eq!(run.pane.typed_literals(), typed, "no third typing");
                assert_eq!(run.typings(message.message_id), 2);
            }

            #[test]
            fn zero_byte_director_ticks_leave_the_typing_count_unchanged() {
                type Setup = fn(&mut DirectorRun, &crate::broker::MessageRecord);
                type Case = (&'static str, fn() -> ProfileCatalog, Setup);
                let cases: [Case; 3] = [
                    ("a draft in the composer", delivering, |run, _| {
                        run.pane.state().typed = "draft".into()
                    }),
                    ("a composer that fits no rung", narrow, |_, _| {}),
                    (
                        "a head parked by another runner",
                        delivering,
                        |run, message| {
                            run.fixture
                            .conn
                            .execute(
                                "UPDATE messages SET preview_parked_until=?2 WHERE message_id=?1",
                                rusqlite::params![
                                    message.message_id,
                                    crate::time::format_utc(
                                        run.clock
                                            .wall_now()
                                            .checked_add(Duration::from_secs(60))
                                            .unwrap()
                                    )
                                ],
                            )
                            .unwrap();
                        },
                    ),
                ];
                for (name, catalog, setup) in cases {
                    let mut run = DirectorRun::new();
                    let message = run.report(name);
                    setup(&mut run, &message);
                    let mut sweep = run.sweep(catalog());
                    run.tick_for(&mut sweep, 5);
                    assert!(run.pane.typed_literals().is_empty(), "{name}: zero bytes");
                    assert_eq!(run.typings(message.message_id), 0, "{name}");
                }
            }

            #[test]
            fn an_exhausted_head_is_stamped_and_the_next_message_is_delivered() {
                let mut run = DirectorRun::new();
                let head = run.report("typed twice by earlier runners");
                let next = run.report("delivered after the exhausted head");
                run.set_typings(head.message_id, 2);
                let mut sweep = run.sweep(delivering());
                run.tick_for(&mut sweep, 3);
                assert!(
                    run.notified(head.message_id),
                    "the exhausted head is stamped"
                );
                assert_eq!(run.typings(head.message_id), 2, "it is never typed again");
                assert!(
                    run.director_diagnostics()
                        .contains(&abandoned(&head, "typings_exhausted")),
                    "{:?}",
                    run.director_diagnostics()
                );
                assert!(
                    run.notified(next.message_id),
                    "the next message is delivered"
                );
                assert_eq!(run.pane.typed_literals(), line(&next));
            }
        }

        mod late_submission {
            use super::*;
            use crate::runtime::input::LATE_SUBMISSION_WINDOW;
            use crate::runtime::service::DIRECTOR_SWEEP_INTERVAL;

            fn clip(state: &mut PaneState) {
                state.visible_prefix = Some(20);
                state.clip_footer = true;
            }

            fn reveal(state: &mut PaneState) {
                state.visible_prefix = None;
                state.clip_footer = false;
            }

            fn uncertain(message: &crate::broker::MessageRecord, cause: &str) -> (String, i64) {
                (
                    format!(
                        "director delivery: message {} uncertain: {cause}",
                        message.message_id
                    ),
                    1,
                )
            }

            fn has_uncertain(run: &DirectorRun, message: &crate::broker::MessageRecord) -> bool {
                run.director_diagnostics().iter().any(|(text, _)| {
                    text.starts_with(&format!(
                        "director delivery: message {} uncertain:",
                        message.message_id
                    ))
                })
            }

            /// A run whose first tick types `body` into a pane that `setup` prepares, so the
            /// pre-submit window closes on a clipped or unreadable composer and parks it.
            fn parked(
                body: &str,
                setup: fn(&mut PaneState),
            ) -> (DirectorRun, DirectorSweep, crate::broker::MessageRecord) {
                let mut run = DirectorRun::new();
                let message = run.report(body);
                setup(&mut run.pane.state());
                let mut sweep = run.sweep(delivering());
                run.tick(&mut sweep);
                assert_eq!(run.pane.submits(), 0, "{body}: no submit key at the park");
                assert!(!run.notified(message.message_id), "{body}");
                assert!(
                    !has_uncertain(&run, &message),
                    "{body}: the park is not an outcome"
                );
                let until = run
                    .parked_until(message.message_id)
                    .unwrap_or_else(|| panic!("{body}: the attempt parks"));
                assert!(
                    until > crate::time::format_utc(run.clock.wall_now()),
                    "{body}: parked into the future: {until}"
                );
                (run, sweep, message)
            }

            #[test]
            fn park_release_keeps_the_new_typing_when_an_old_sweep_handles_expiry() {
                let (mut run, mut first, message) = parked("two sweeps", clip);
                let id = message.message_id;
                let previous = run.parked_until(id).unwrap();
                run.clock
                    .advance(crate::runtime::input::LATE_SUBMISSION_WINDOW);
                run.pane.state().typed.clear();
                let mut second = run.sweep(delivering());
                run.tick(&mut second);
                let replacement = run.parked_until(id).expect("the retry parks");
                assert_ne!(replacement, previous);
                assert_eq!(run.typings(id), 2);
                let diagnostics = run.director_diagnostics();
                run.tick(&mut first);
                assert_eq!(run.parked_until(id), Some(replacement));
                assert_eq!(run.typings(id), 2);
                assert!(!run.notified(id));
                assert_eq!(run.pane.submits(), 0);
                assert_eq!(run.director_diagnostics(), diagnostics);
            }

            #[test]
            fn park_release_only_the_new_sweep_submits_an_identical_pointer() {
                let (mut run, mut first, message) = parked(&"x".repeat(5000), clip);
                let id = message.message_id;
                let pointer = crate::runtime::preview::pointer_preview_line(&message);
                assert_eq!(run.pane.typed_literals(), pointer);
                run.clock.advance(
                    crate::runtime::input::LATE_SUBMISSION_WINDOW - Duration::from_millis(50),
                );
                reveal(&mut run.pane.state());

                let winner = Rc::new(RefCell::new(run.sweep(delivering())));
                let replacement = Rc::new(RefCell::new(None));
                let expected = replacement.clone();
                let second = winner.clone();
                let url = run.url();
                let placement = run.director_placement();
                let pane = run.pane.clone();
                let clock = run.clock.clone();
                let before = pointer.clone();
                run.pane.state().after_capture = Some(Box::new(move || {
                    let lock = crate::pane_lock::PaneLock::try_acquire(&url, &placement)
                        .unwrap()
                        .expect("the first observation precedes pane locking");
                    drop(lock);
                    clock.advance(Duration::from_millis(100));
                    pane.state().typed.clear();
                    clip(&mut pane.state());
                    let mut conn = crate::db::connect(&url).unwrap();
                    second
                        .borrow_mut()
                        .tick(&mut conn, &AtomicBool::new(false), None)
                        .unwrap();
                    let until = storage::preview_parked_until(&conn, id)
                        .unwrap()
                        .expect("the new pointer parks");
                    assert_eq!(storage::preview_typings(&conn, id).unwrap(), 2);
                    assert_eq!(pane.state().typed, before);
                    reveal(&mut pane.state());
                    *expected.borrow_mut() = Some(until);
                }));
                run.tick(&mut first);
                assert!(replacement.borrow().is_some());
                assert_eq!(run.pane.submits(), 0, "the superseded sweep sends no Enter");
                assert_eq!(run.parked_until(id), *replacement.borrow());
                assert!(!run.notified(id));
                let typed = run.pane.typed_literals();
                assert_eq!(typed, pointer.repeat(2));
                run.clock.advance(Duration::from_secs(1));
                run.tick(&mut winner.borrow_mut());
                assert_eq!(
                    run.pane.submits(),
                    0,
                    "the first complete read starts the wait"
                );
                run.clock.advance(Duration::from_secs(1));
                run.tick(&mut winner.borrow_mut());
                assert_eq!(run.pane.submits(), 1);
                assert_eq!(run.pane.typed_literals(), typed);
                assert_eq!(run.typings(id), 2);
                assert!(run.notified(id));
                assert_eq!(run.parked_until(id), None);
            }

            #[test]
            fn a_late_director_key_excludes_poll_until_verification_begins() {
                use crate::broker::messaging::{get_message, poll_messages};

                let (mut run, mut sweep, message) = parked("poll at the final Director key", clip);
                let id = message.message_id;
                let recipient = message.to_member_id;
                let path = run.fixture.conn.path().unwrap().to_owned();
                let polled = Rc::new(RefCell::new(None));
                let observed = polled.clone();
                let pane = run.pane.clone();
                run.pane.state().before_submit = Some(Box::new(move |_| {
                    let rival = rusqlite::Connection::open(path).unwrap();
                    rival.busy_timeout(Duration::ZERO).unwrap();
                    let outcome = poll_messages(&rival, recipient);
                    assert!(
                        matches!(outcome, Err(crate::error::CafleetError::DatabaseBusy(_))),
                        "the final reservation check excludes poll through the key: {outcome:?}"
                    );
                    pane.state().after_capture = Some(Box::new(move || {
                        let messages = poll_messages(&rival, recipient)
                            .expect("verification starts after the write transaction ends");
                        assert_eq!(messages.len(), 1);
                        assert_eq!(messages[0].message_id, id);
                        *observed.borrow_mut() = messages.into_iter().next();
                    }));
                    Ok(())
                }));
                reveal(&mut run.pane.state());
                run.tick_for(&mut sweep, 1);
                assert_eq!(run.pane.submits(), 0);
                run.tick(&mut sweep);

                let consumed = polled
                    .borrow_mut()
                    .take()
                    .expect("poll won during verification");
                assert_eq!(consumed.text, message.text);
                assert_eq!(get_message(&run.fixture.conn, id).unwrap(), consumed);
                assert!(
                    poll_messages(&run.fixture.conn, recipient)
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(run.pane.submits(), 1);
                assert_eq!(run.pane.typed_literals(), line(&message));
                assert_eq!(run.typings(id), 1);
                assert_eq!(run.parked_until(id), None);
            }

            #[test]
            fn a_slow_late_director_key_times_out_at_the_park_expiry() {
                use std::cell::Cell;

                let remaining = Duration::from_millis(600);
                let response_delay = Duration::from_millis(900);
                let cases = [
                    ("monotonic time after a backward wall shift", false),
                    ("stored UTC after a forward wall shift", true),
                ];
                for (name, utc_first) in cases {
                    let (mut run, mut sweep, message) = parked("a delayed late Director key", clip);
                    let id = message.message_id;
                    reveal(&mut run.pane.state());
                    run.tick_for(&mut sweep, 1);
                    assert_eq!(run.pane.submits(), 0, "{name}");
                    let park = sweep.parked.as_ref().expect("a live park");
                    let utc_expiry: jiff::Timestamp =
                        park.reservation.parked_until.parse().unwrap();
                    let (now, utc) = if utc_first {
                        (run.clock.now(), utc_expiry.checked_sub(remaining).unwrap())
                    } else {
                        (
                            park.until - remaining,
                            run.clock
                                .wall_now()
                                .checked_sub(Duration::from_secs(1))
                                .unwrap(),
                        )
                    };
                    run.clock = Arc::new(TestClock::starting_at(now).with_wall_origin(utc));
                    sweep.clock = run.clock.clone();

                    let called = Rc::new(Cell::new(false));
                    let invoked = called.clone();
                    let clock = run.clock.clone();
                    run.pane.state().before_submit = Some(Box::new(move |timeout| {
                        invoked.set(true);
                        clock.advance(timeout.min(response_delay));
                        if timeout < response_delay {
                            Err(RunError::Timeout)
                        } else {
                            Ok(())
                        }
                    }));
                    run.tick(&mut sweep);

                    assert!(
                        called.get(),
                        "{name}: the command runner receives a bounded key attempt"
                    );
                    assert_eq!(
                        run.pane.submits(),
                        0,
                        "{name}: the key times out before reaching the pane"
                    );
                    assert!(!run.notified(id), "{name}");
                    assert_eq!(run.typings(id), 1, "{name}");
                    assert_eq!(run.pane.typed_literals(), line(&message), "{name}");
                    let polled = crate::broker::messaging::poll_messages(
                        &run.fixture.conn,
                        message.to_member_id,
                    )
                    .unwrap();
                    assert_eq!(polled.len(), 1, "{name}");
                    assert_eq!(polled[0].message_id, id, "{name}");
                    assert_eq!(polled[0].text, message.text, "{name}");
                }
            }

            #[test]
            fn a_parked_preview_revealed_whole_is_submitted_without_retyping() {
                let (mut run, mut sweep, message) = parked("revealed after the park", clip);
                let typed = run.pane.typed_literals();
                run.tick_for(&mut sweep, 3);
                assert_eq!(run.pane.submits(), 0, "a clipped composer stays parked");
                assert!(run.parked_until(message.message_id).is_some());
                reveal(&mut run.pane.state());
                run.tick_for(&mut sweep, 1);
                assert_eq!(
                    run.pane.submits(),
                    0,
                    "the first complete read starts the wait"
                );
                run.tick(&mut sweep);
                assert_eq!(run.pane.submits(), 1, "the whole literal is submitted late");
                assert!(run.notified(message.message_id));
                assert_eq!(run.parked_until(message.message_id), None);
                assert_eq!(run.pane.typed_literals(), typed, "no byte is retyped");
                assert!(!has_uncertain(&run, &message));
            }

            #[test]
            fn a_late_complete_frame_carries_its_wait_into_the_park() {
                let (mut run, mut sweep, message) = parked("renders near the deadline", |state| {
                    state.render_delay = 19;
                });
                let typed = run.pane.typed_literals();
                run.tick_for(&mut sweep, 1);
                assert_eq!(run.pane.submits(), 0, "the wait is still in progress");
                run.tick(&mut sweep);
                assert_eq!(run.pane.submits(), 1);
                assert!(run.notified(message.message_id));
                assert_eq!(run.pane.typed_literals(), typed);
            }

            fn failed_late_stamp(
                remaining: Duration,
            ) -> (DirectorRun, DirectorSweep, crate::broker::MessageRecord) {
                let (mut run, mut sweep, message) = parked("late stamp failure", clip);
                let id = message.message_id;
                let deadline = run.parked_until(id).expect("live park");
                run.fixture
                    .conn
                    .execute_batch(
                        "CREATE TEMP TRIGGER refuse_late_stamp BEFORE UPDATE OF notified_at ON messages
                         BEGIN SELECT RAISE(ABORT, 'late stamp failed'); END;",
                    )
                    .unwrap();
                run.clock
                    .advance(LATE_SUBMISSION_WINDOW - remaining - DIRECTOR_SWEEP_INTERVAL);
                reveal(&mut run.pane.state());
                run.tick_for(&mut sweep, 1);
                run.tick(&mut sweep);

                assert_eq!(run.pane.submits(), 1);
                assert_eq!(run.pane.typed_literals(), line(&message));
                assert_eq!(run.typings(id), 1);
                assert!(!run.notified(id));
                assert_eq!(run.parked_until(id), Some(deadline));
                assert_eq!(
                    run.director_delivery_reports(),
                    [uncertain(&message, "storage_unavailable")]
                );
                assert_eq!(sweep.backoff_until(), None);

                run.fixture
                    .conn
                    .execute_batch("DROP TRIGGER refuse_late_stamp")
                    .unwrap();
                (run, sweep, message)
            }

            #[test]
            fn a_failed_late_stamp_reports_one_uncertainty_and_retries_at_the_next_pass() {
                let (mut run, mut sweep, message) = failed_late_stamp(DIRECTOR_SWEEP_INTERVAL);
                let id = message.message_id;
                run.clock.advance(DIRECTOR_SWEEP_INTERVAL);
                run.tick(&mut sweep);

                let pointer = crate::runtime::preview::pointer_preview_line(&message);
                assert_eq!(
                    run.pane.typed_literals(),
                    format!("{}{pointer}", line(&message))
                );
                assert_eq!(run.pane.submits(), 2);
                assert_eq!(run.typings(id), 2);
                assert!(run.notified(id));
                assert_eq!(run.parked_until(id), None);
            }

            #[test]
            fn a_poll_clears_the_park_after_a_failed_late_stamp_and_a_pending_probe() {
                let (mut run, mut sweep, message) = failed_late_stamp(DIRECTOR_SWEEP_INTERVAL * 4);
                let id = message.message_id;
                let deadline = run
                    .parked_until(id)
                    .expect("the failed stamp leaves a park");
                let typed = run.pane.typed_literals();
                let uncertainty = uncertain(&message, "storage_unavailable");

                run.clock.advance(DIRECTOR_SWEEP_INTERVAL);
                run.tick(&mut sweep);
                assert_eq!(
                    crate::broker::get_message(&run.fixture.conn, id)
                        .unwrap()
                        .status,
                    crate::broker::MessageStatus::InputRequired
                );
                assert_eq!(run.parked_until(id).as_deref(), Some(deadline.as_str()));
                assert_eq!(
                    run.director_delivery_reports().as_slice(),
                    std::slice::from_ref(&uncertainty)
                );

                let consumed = crate::broker::messaging::poll_messages(
                    &run.fixture.conn,
                    message.to_member_id,
                )
                .unwrap();
                assert_eq!(consumed.len(), 1);
                assert_eq!(consumed[0].message_id, id);
                assert_eq!(consumed[0].status, crate::broker::MessageStatus::Completed);
                assert_eq!(run.parked_until(id).as_deref(), Some(deadline.as_str()));

                for _ in 0..2 {
                    run.clock.advance(DIRECTOR_SWEEP_INTERVAL);
                    run.tick(&mut sweep);
                }
                assert!(run.clock.wall_stamp() < deadline);
                assert_eq!(run.parked_until(id), None);
                assert_eq!(
                    crate::broker::get_message(&run.fixture.conn, id).unwrap(),
                    consumed[0]
                );
                assert!(!run.notified(id));
                assert_eq!(run.typings(id), 1);
                assert_eq!(run.pane.typed_literals(), typed);
                assert_eq!(run.pane.submits(), 1);
                let consumed_diagnostic =
                    format!("director delivery: message {id} park ended: consumed");
                assert_eq!(
                    run.director_delivery_reports(),
                    [uncertainty, (consumed_diagnostic, 1)]
                );
            }

            #[test]
            fn a_parked_preview_waits_through_an_unchanged_empty_composer() {
                let (mut run, mut sweep, message) = parked("slow native render", |state| {
                    state.render_delay = 40;
                });
                let typed = run.pane.typed_literals();
                assert_eq!(run.typings(message.message_id), 1);
                run.tick_for(&mut sweep, 2);
                assert_eq!(run.pane.submits(), 0);
                assert_eq!(run.pane.typed_literals(), typed);
                assert!(run.parked_until(message.message_id).is_some());
                run.pane.state().unrendered = 0;
                run.tick_for(&mut sweep, 2);
                assert_eq!(run.pane.submits(), 1);
                assert_eq!(run.pane.typed_literals(), typed);
                assert_eq!(typed, line(&message), "the parked preview is the full rung");
                assert_eq!(run.typings(message.message_id), 1);
                assert!(run.notified(message.message_id));
                assert!(
                    consumed(&run, message.message_id),
                    "a late-submitted full preview consumes"
                );
                assert_eq!(run.parked_until(message.message_id), None);
            }

            #[test]
            fn a_parked_preview_ends_uncertain_on_contradicting_text_or_an_emptied_composer() {
                type Change = fn(&mut PaneState);
                let cases: [(&str, Change, &str); 2] = [
                    (
                        "contradicting text",
                        |state| {
                            reveal(state);
                            state.typed = "an unrelated draft".into();
                        },
                        "literal_mismatch",
                    ),
                    (
                        "an emptied composer",
                        |state| {
                            reveal(state);
                            state.typed.clear();
                        },
                        "composer_clipped",
                    ),
                ];
                for (name, change, cause) in cases {
                    let (mut run, mut sweep, message) = parked(name, clip);
                    change(&mut run.pane.state());
                    for _ in 0..3 {
                        if has_uncertain(&run, &message) {
                            break;
                        }
                        run.clock.advance(Duration::from_secs(1));
                        run.tick(&mut sweep);
                    }
                    assert!(
                        run.director_diagnostics()
                            .contains(&uncertain(&message, cause)),
                        "{name}: {:?}",
                        run.director_diagnostics()
                    );
                    assert_eq!(
                        run.pane.submits(),
                        0,
                        "{name}: no submit key up to the park's outcome"
                    );
                    assert!(!run.notified(message.message_id), "{name}");
                    assert_eq!(run.parked_until(message.message_id), None, "{name}");
                }
            }

            #[test]
            fn a_parked_preview_consumed_by_a_poll_ends_without_an_outcome() {
                let (mut run, mut sweep, message) = parked("consumed while parked", clip);
                let consumed = crate::broker::messaging::poll_messages(
                    &run.fixture.conn,
                    message.to_member_id,
                )
                .unwrap();
                assert_eq!(consumed.len(), 1);
                assert_eq!(consumed[0].message_id, message.message_id);
                run.tick_for(&mut sweep, 2);
                assert_eq!(
                    crate::broker::get_message(&run.fixture.conn, message.message_id).unwrap(),
                    consumed[0]
                );
                assert_eq!(consumed[0].status, crate::broker::MessageStatus::Completed);
                assert!(!run.notified(message.message_id));
                assert_eq!(run.typings(message.message_id), 1);
                assert_eq!(run.pane.submits(), 0, "no submit key");
                assert_eq!(run.parked_until(message.message_id), None);
                assert!(!has_uncertain(&run, &message));
                assert!(
                    run.director_diagnostics().contains(&(
                        format!(
                            "director delivery: message {} park ended: consumed",
                            message.message_id
                        ),
                        1
                    )),
                    "{:?}",
                    run.director_diagnostics()
                );
            }

            #[test]
            fn a_consumed_park_is_cleared_after_a_transient_storage_failure() {
                let (mut run, mut sweep, message) = parked("retry consumed park cleanup", clip);
                let id = message.message_id;
                let deadline = run.parked_until(id).expect("live park");
                let pane_events = run.pane.events();
                let consumed = crate::broker::messaging::poll_messages(
                    &run.fixture.conn,
                    message.to_member_id,
                )
                .unwrap();
                assert_eq!(consumed.len(), 1);
                assert_eq!(consumed[0].message_id, id);
                assert_eq!(consumed[0].status, crate::broker::MessageStatus::Completed);

                run.fixture
                    .conn
                    .execute_batch(
                        "CREATE TEMP TRIGGER refuse_consumed_clear
                         BEFORE UPDATE OF preview_parked_until ON messages
                         WHEN OLD.status_state='completed'
                         BEGIN SELECT RAISE(ABORT, 'consumed park clear failed'); END;",
                    )
                    .unwrap();
                run.clock.advance(Duration::from_secs(1));
                run.tick(&mut sweep);
                assert_eq!(run.parked_until(id).as_deref(), Some(deadline.as_str()));
                let diagnostic = format!("director delivery: message {id} park ended: consumed");
                assert!(
                    run.director_diagnostics()
                        .iter()
                        .all(|(text, _)| text != &diagnostic)
                );

                run.fixture
                    .conn
                    .execute_batch("DROP TRIGGER refuse_consumed_clear")
                    .unwrap();
                run.clock.advance(Duration::from_secs(1));
                run.tick_for(&mut sweep, 3);
                assert_eq!(run.parked_until(id), None);
                assert_eq!(
                    crate::broker::get_message(&run.fixture.conn, id).unwrap(),
                    consumed[0]
                );
                assert_eq!(run.typings(id), 1);
                assert!(!run.notified(id));
                assert_eq!(run.pane.events(), pane_events);
                assert!(!has_uncertain(&run, &message));
                assert!(run.director_diagnostics().contains(&(diagnostic, 1)));
            }

            #[test]
            fn a_park_consumed_during_a_contradicting_capture_retries_its_failed_clear() {
                let (mut run, mut sweep, message) = parked("polled during capture", clip);
                let id = message.message_id;
                let deadline = run.parked_until(id).expect("live park");
                let typed = run.pane.typed_literals();
                run.fixture
                    .conn
                    .execute_batch(
                        "CREATE TEMP TRIGGER refuse_consumed_clear
                         BEFORE UPDATE OF preview_parked_until ON messages
                         WHEN OLD.status_state='completed'
                         BEGIN SELECT RAISE(ABORT, 'consumed park clear failed'); END;",
                    )
                    .unwrap();
                {
                    let path = run.fixture.conn.path().unwrap().to_owned();
                    let mut state = run.pane.state();
                    reveal(&mut state);
                    state.typed = "an unrelated draft".into();
                    state.poll_on_capture = Some((path, message.to_member_id));
                }
                run.clock.advance(Duration::from_secs(1));
                run.tick(&mut sweep);

                let consumed = crate::broker::get_message(&run.fixture.conn, id).unwrap();
                assert_eq!(consumed.status, crate::broker::MessageStatus::Completed);
                assert_eq!(run.parked_until(id).as_deref(), Some(deadline.as_str()));
                let diagnostic = format!("director delivery: message {id} park ended: consumed");
                let diagnostics = run.director_diagnostics();
                assert!(
                    diagnostics
                        .iter()
                        .any(|(text, _)| text.contains("consumed park clear failed")),
                    "the trigger rejected the capture's settlement: {diagnostics:?}"
                );
                assert!(diagnostics.iter().all(|(text, _)| text != &diagnostic));

                run.fixture
                    .conn
                    .execute_batch("DROP TRIGGER refuse_consumed_clear")
                    .unwrap();
                run.clock.advance(Duration::from_secs(1));
                run.tick_for(&mut sweep, 3);

                assert_eq!(run.parked_until(id), None);
                assert_eq!(
                    crate::broker::get_message(&run.fixture.conn, id).unwrap(),
                    consumed
                );
                assert_eq!(run.typings(id), 1);
                assert!(!run.notified(id));
                assert_eq!(run.pane.typed_literals(), typed);
                assert_eq!(run.pane.submits(), 0);
                assert!(!has_uncertain(&run, &message));
                assert!(run.director_diagnostics().contains(&(diagnostic, 1)));
            }

            #[test]
            fn a_park_that_outlasts_the_window_ends_uncertain_with_its_cause() {
                type Setup = fn(&mut PaneState);
                let cases: [(&str, Setup, &str); 2] = [
                    ("a clipped composer", clip, "composer_clipped"),
                    (
                        "an unreadable composer",
                        |state| state.plain_after_type = true,
                        "composer_unreadable",
                    ),
                ];
                for (name, setup, cause) in cases {
                    let (mut run, mut sweep, message) = parked(name, setup);
                    run.tick_for(&mut sweep, 110);
                    assert!(
                        run.parked_until(message.message_id).is_some(),
                        "{name}: parked inside the window"
                    );
                    assert!(!has_uncertain(&run, &message), "{name}");
                    run.tick_for(&mut sweep, 15);
                    assert_eq!(run.parked_until(message.message_id), None, "{name}");
                    assert_eq!(run.pane.submits(), 0, "{name}: no submit key");
                    assert!(
                        run.director_diagnostics()
                            .contains(&uncertain(&message, cause)),
                        "{name}: {:?}",
                        run.director_diagnostics()
                    );
                }
            }

            #[test]
            fn shutdown_ends_a_park_as_runner_stopped() {
                let (mut run, mut sweep, message) = parked("parked at shutdown", clip);
                run.stop.store(true, Ordering::Release);
                run.tick(&mut sweep);
                assert_eq!(run.pane.submits(), 0);
                assert_eq!(run.parked_until(message.message_id), None);
                assert!(
                    run.director_diagnostics()
                        .contains(&uncertain(&message, "runner_stopped")),
                    "{:?}",
                    run.director_diagnostics()
                );
            }

            /// Parks `message` as another runner would, until `offset` from the run's wall time.
            fn park_elsewhere(
                run: &DirectorRun,
                message: &crate::broker::MessageRecord,
                offset: jiff::SignedDuration,
            ) {
                run.fixture
                    .conn
                    .execute(
                        "UPDATE messages SET preview_parked_until=?2 WHERE message_id=?1",
                        rusqlite::params![
                            message.message_id,
                            crate::time::format_utc(
                                run.clock.wall_now().checked_add(offset).unwrap()
                            )
                        ],
                    )
                    .unwrap();
            }

            #[test]
            fn a_runner_never_types_a_head_another_runner_has_parked() {
                let mut run = DirectorRun::new();
                let head = run.report("parked by another runner");
                let newer = run.report("queued behind the parked head");
                park_elsewhere(&run, &head, jiff::SignedDuration::from_secs(60));
                let mut sweep = run.sweep(delivering());
                run.tick_for(&mut sweep, 10);
                assert!(
                    run.pane.typed_literals().is_empty(),
                    "neither the parked head nor a newer message is typed"
                );
                assert!(!run.notified(head.message_id));
                assert!(!run.notified(newer.message_id));
                assert!(
                    run.parked_until(head.message_id).is_some(),
                    "the park stays"
                );
            }

            #[test]
            fn a_lapsed_park_of_a_lost_runner_is_cleared_before_the_head_is_typed() {
                let mut run = DirectorRun::new();
                let head = run.report("parked by a lost runner");
                park_elsewhere(&run, &head, jiff::SignedDuration::from_secs(-1));
                let mut sweep = run.sweep(delivering());
                run.tick(&mut sweep);
                assert_eq!(
                    run.parked_until(head.message_id),
                    None,
                    "the lapsed park clears"
                );
                assert!(
                    run.director_diagnostics()
                        .contains(&uncertain(&head, "runner_stopped")),
                    "{:?}",
                    run.director_diagnostics()
                );
                run.clock.advance(Duration::from_secs(1));
                run.tick_for(&mut sweep, 2);
                assert_eq!(
                    run.pane.typed_literals(),
                    line(&head),
                    "the head is typed after the clear"
                );
            }

            #[test]
            fn a_second_typings_park_stays_set_when_the_uncertain_stamp_fails() {
                for lost_runner in [false, true] {
                    let mut run = DirectorRun::new();
                    let message = run.report("parked on the second typing");
                    let mut sweep = run.sweep(delivering());
                    if lost_runner {
                        run.set_typings(message.message_id, 2);
                        park_elsewhere(&run, &message, jiff::SignedDuration::from_secs(-1));
                    } else {
                        run.set_typings(message.message_id, 1);
                        clip(&mut run.pane.state());
                        run.tick(&mut sweep);
                        assert_eq!(run.typings(message.message_id), 2);
                        run.stop.store(true, Ordering::Release);
                    }
                    let deadline = run
                        .parked_until(message.message_id)
                        .expect("a parked retry");
                    run.fixture
                        .conn
                        .execute_batch(
                            "CREATE TEMP TRIGGER fail_stamp BEFORE UPDATE OF notified_at ON messages
                             BEGIN SELECT RAISE(ABORT, 'stamp failed'); END;",
                        )
                        .unwrap();
                    run.tick(&mut sweep);
                    assert!(!run.notified(message.message_id));
                    assert_eq!(run.parked_until(message.message_id), Some(deadline));

                    run.fixture
                        .conn
                        .execute_batch("DROP TRIGGER fail_stamp")
                        .unwrap();
                    run.stop.store(false, Ordering::Release);
                    run.clock
                        .advance(crate::runtime::input::LATE_SUBMISSION_WINDOW);
                    run.tick(&mut sweep);
                    assert!(run.notified(message.message_id));
                    assert_eq!(run.parked_until(message.message_id), None);
                    assert_eq!(run.typings(message.message_id), 2);
                    assert_eq!(run.pane.submits(), 0);
                }
            }
        }

        #[test]
        fn a_key_typed_during_the_settle_leaves_the_preview_unnotified_and_its_pointer_is_typed_next()
         {
            let mut run = DirectorRun::new();
            let message = run.report("races a human key");
            run.pane.state().human_key_after_type = Some("x");
            let mut sweep = run.sweep(delivering());
            let started = run.clock.elapsed();
            run.tick(&mut sweep);
            let waited = run.clock.elapsed() - started;
            let pre_submit_window = super::super::DIRECTOR_ATTEMPT
                - super::super::DIRECTOR_VERIFICATION
                - super::super::DIRECTOR_WRITE_MARGIN;
            assert!(
                waited >= pre_submit_window - super::super::DIRECTOR_VERIFICATION_POLL,
                "the mismatch waits for the window to close: {waited:?}"
            );
            assert!(
                pre_submit_captures(&run.pane) > 1,
                "the composer is re-observed inside the window"
            );
            assert_eq!(run.pane.submits(), 0, "no submit key after the mismatch");
            assert!(!run.notified(message.message_id));
            assert!(
                run.director_diagnostics().contains(&(
                    format!(
                        "director delivery: message {} uncertain: literal_mismatch",
                        message.message_id
                    ),
                    1
                )),
                "{:?}",
                run.director_diagnostics()
            );
            run.clock.advance(Duration::from_secs(1));
            run.tick(&mut sweep);
            assert_eq!(
                run.pane.submits(),
                0,
                "the leftover literal holds the composer"
            );
            run.pane.state().typed.clear();
            run.clock.advance(Duration::from_secs(1));
            run.tick(&mut sweep);
            assert_eq!(run.pane.submits(), 1);
            assert!(run.notified(message.message_id));
            assert!(
                run.pane
                    .typed_literals()
                    .ends_with(&crate::runtime::preview::pointer_preview_line(&message)),
                "the retry types the pointer rung"
            );
        }

        #[test]
        fn an_unconfirmed_submission_is_never_stamped() {
            let mut run = DirectorRun::new();
            let message = run.report("submitted but not confirmed");
            run.pane.state().submit_clears = false;
            let mut sweep = run.sweep(delivering());
            run.tick(&mut sweep);
            assert_eq!(run.pane.submits(), 1);
            assert!(!run.notified(message.message_id));
            assert!(
                run.director_diagnostics().contains(&(
                    format!(
                        "director delivery: message {} uncertain: submit_unconfirmed",
                        message.message_id
                    ),
                    1
                )),
                "{:?}",
                run.director_diagnostics()
            );
        }

        #[test]
        fn a_stop_signal_starts_no_new_writing_stage() {
            for (name, stop_at, typed) in [
                ("a stop at the capture", StopAt::Capture, false),
                (
                    "a stop after the first literal chunk",
                    StopAt::FirstType,
                    true,
                ),
            ] {
                let mut run = DirectorRun::new();
                let message = run.report("stopped mid-delivery");
                run.pane.state().stop_at = Some((stop_at, run.stop.clone()));
                let mut sweep = run.sweep(delivering());
                run.tick(&mut sweep);
                assert_eq!(!run.pane.typed_literals().is_empty(), typed, "{name}");
                assert_eq!(run.pane.submits(), 0, "{name}: no submit key");
                assert!(!run.notified(message.message_id), "{name}");
                if typed {
                    assert!(
                        run.director_diagnostics().contains(&(
                            format!(
                                "director delivery: message {} uncertain: runner_stopped",
                                message.message_id
                            ),
                            1
                        )),
                        "{name}: {:?}",
                        run.director_diagnostics()
                    );
                }
            }
        }

        #[test]
        fn the_attempt_ends_within_the_clipped_shutdown_deadline() {
            let mut run = DirectorRun::new();
            let message = run.report("delivered past the shutdown deadline");
            let mut sweep = run.sweep(delivering());
            let shutdown = run.clock.now() + Duration::from_millis(200);
            sweep
                .tick(&mut run.fixture.conn, &run.stop, Some(shutdown))
                .unwrap();
            assert!(
                run.clock.now() <= shutdown,
                "the attempt never outlives the shutdown deadline"
            );
            assert_eq!(run.pane.submits(), 0, "the settle cannot finish in time");
            assert!(!run.notified(message.message_id));
        }
    }
}
