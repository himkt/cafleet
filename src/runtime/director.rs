use super::director_session::{Binding, Sample, Session};
use super::marker::Marker;
use super::service::{NonblockingFile, SignalGuards};
use super::*;
use crate::broker::{self, runtime as storage};
use crate::coding_agent::catalog::{CompareOutcome, DirectorPty, LiteralFraming};
use crate::coding_agent::detector::{
    ComposerContext, ComposerGuard, ComposerInspection, ComposerOccupancy, ComposerPhase,
    ComposerSource, DirectorQueueEvidence, ExpectedComposer,
};
use crate::coding_agent::{CodingAgent, ComposerOperation, Detector, ProfileCatalog, SpawnProbe};
use crate::config::Settings;
use crate::pane_lock::PaneLock;
use crate::time::{Clock, SystemClock};
use filedescriptor::FileDescriptor;
use rusqlite::{Connection, TransactionBehavior};
use std::io::IsTerminal;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub(crate) fn native_argv(agent: CodingAgent, args: &[String]) -> Result<Vec<String>> {
    let usage = || {
        CafleetError::Usage(format!(
            "unsupported interactive arguments for {} (use --model MODEL or a native resume selector)",
            agent.name()
        ))
    };
    let mut argv = vec![agent.name().to_owned()];
    match agent {
        CodingAgent::Claude => {}
        CodingAgent::Codex => argv.push("--no-daemon".into()),
        CodingAgent::Opencode => argv.extend(["mini".into(), "--standalone".into()]),
    }
    let mut model = false;
    let mut resume = false;
    let mut tokens = args.iter().map(String::as_str);
    let value = |s: &&str| !s.is_empty() && !s.starts_with('-');
    while let Some(option) = tokens.next() {
        match (agent, option) {
            (_, "--model") if !model => {
                agent.validate_model(Some(tokens.next().filter(value).ok_or_else(usage)?))?;
                model = true;
            }
            (CodingAgent::Codex, "resume") if !model && !resume => {
                let selector = tokens.next().ok_or_else(usage)?;
                if selector != "--last" && !value(&selector) {
                    return Err(usage());
                }
                resume = true;
            }
            (CodingAgent::Claude, "--resume") | (CodingAgent::Opencode, "--session") if !resume => {
                tokens.next().filter(value).ok_or_else(usage)?;
                resume = true;
            }
            (CodingAgent::Claude | CodingAgent::Opencode, "--continue") if !resume => resume = true,
            _ => return Err(usage()),
        }
    }
    argv.extend_from_slice(args);
    Ok(argv)
}

const SWEEP: Duration = Duration::from_millis(250);
const SAMPLE: Duration = Duration::from_secs(1);
const VERIFY: Duration = Duration::from_secs(2);
const DRAFT_WAIT: Duration = Duration::from_secs(10 * 60);

pub(crate) fn run(
    settings: &Settings,
    conn: &mut Connection,
    agent: CodingAgent,
    mut argv: Vec<String>,
) -> Result<i32> {
    ensure(
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        "cafleet launch requires interactive stdin and stdout",
    )?;
    let clock = Arc::new(SystemClock);
    let executable = system::SystemProbe
        .resolve_binary(agent.name())
        .ok_or_else(|| error(format!("binary {} not found on PATH", agent.name())))?;
    argv[0] = executable
        .to_str()
        .ok_or_else(|| error("native executable path is not UTF-8"))?
        .into();
    let catalog = ProfileCatalog::bundled();
    let version = crate::coding_agent::native_launch_identity(
        agent,
        agent.probe_native_version(&executable, clock.now() + Duration::from_secs(3)),
        catalog,
    );
    if let Some(warning) = &version.warning {
        eprintln!("{warning}");
    }
    let terminal = FileDescriptor::dup(&std::io::stdin())
        .map_err(io_error)?
        .as_file()
        .map_err(io_error)?;
    let size = terminal_size(&terminal)?;
    let spec = SpawnSpec {
        argv,
        cwd: std::env::current_dir().map_err(io_error)?,
        environment: Vec::new(),
        size,
    };
    let session = Session::register(conn, agent)?;
    let mut director = Director::new(
        &session,
        settings,
        agent,
        version.native_version.as_deref(),
        clock.now(),
    );
    if director.profile.is_none() {
        eprintln!(
            "Director delivery unavailable for this native version. Use cafleet message poll."
        );
    }
    let result = (|| {
        let mut relay = Relay::prepare(size, clock.clone())?;
        if let Some(plan) = catalog.composer_plan(agent, ComposerOperation::Prompt) {
            relay.transport.set_preview_submit(plan.submit());
        }
        let _signals = SignalGuards::new(relay.terminate.clone(), relay.resize.clone())?;
        let mut guard = RawTerminalGuard::enter(&terminal)?;
        let result = (|| {
            let child = relay.pty.spawn(&spec)?;
            if let Err(cause) = session.publish_child(conn, &child)
                && relay.pty.try_wait()?.is_none()
            {
                return Err(cause);
            }
            conn.busy_timeout(Duration::ZERO)?;
            director.serve(&mut relay, conn, &terminal)
        })();
        let cleanup = relay.shutdown();
        let result = CafleetError::merge_cleanup(result, cleanup);
        CafleetError::merge_cleanup(result, guard.restore())
    })();
    if let Err(cause) = session.remove(conn) {
        eprintln!("Director session cleanup failed: {cause}");
    }
    result
}

struct Relay<I = NonblockingFile, P = PtySession, D = NonblockingFile> {
    input: I,
    output: D,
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
    fn prepare(size: TerminalSize, clock: Arc<dyn Clock>) -> Result<Self> {
        let pty = PtySession::prepare(size, clock.clone())?;
        Self::new(
            size,
            clock,
            NonblockingFile::new(&std::io::stdin())?,
            pty,
            NonblockingFile::new(&std::io::stdout())?,
        )
    }
    fn shutdown(&mut self) -> Result<()> {
        let deadlines = ShutdownDeadlines::starting_now(self.clock.as_ref());
        let cleanup = self.pty.shutdown(deadlines);
        let result = (|| {
            while self.transport.pending_display_bytes() > 0
                && self.clock.now() < deadlines.storage_deadline()
            {
                self.transport.flush_display(&mut self.output)?;
                if self.transport.pending_display_bytes() > 0 {
                    nap_until(self.clock.as_ref(), deadlines.storage_deadline());
                }
            }
            ensure(
                cleanup.diagnostics.is_empty(),
                &cleanup.diagnostics.join(", "),
            )
        })();
        let result = CafleetError::merge_cleanup(result, self.output.restore());
        CafleetError::merge_cleanup(result, self.input.restore())
    }
}

impl<I: ByteInput, P: PtyIo, D: Display> Relay<I, P, D> {
    fn new(size: TerminalSize, clock: Arc<dyn Clock>, input: I, pty: P, output: D) -> Result<Self> {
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
            input,
            output,
            terminate: Arc::default(),
            resize: Arc::default(),
            observer: RelayObserver::default(),
        })
    }
    fn stopping(&self) -> bool {
        self.terminate.load(Ordering::Acquire)
    }
    fn tick(&mut self) -> Result<TransportProgress> {
        self.transport.tick(
            &mut self.input,
            &mut self.pty,
            &mut self.output,
            &mut self.observer,
        )
    }
    fn drain(&mut self, deadline: Instant) -> Result<Option<DrainedInput>> {
        match self.transport.quiesce_for_input(
            &mut self.input,
            &mut self.pty,
            &mut self.output,
            &mut self.observer,
            deadline,
        )? {
            InputDrain::Pending => Ok(None),
            InputDrain::Quiescent => Ok(Some(
                self.transport
                    .take_input_drain()
                    .expect("quiescent drain supplies proof"),
            )),
        }
    }
    fn write(
        &mut self,
        proof: &DrainedInput,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<Option<ProgrammaticWrite>> {
        if !self
            .transport
            .preview_ready(proof, &mut self.input, &mut self.pty, deadline)?
            || self.stopping()
            || self.resize.load(Ordering::Acquire)
        {
            return Ok(None);
        }
        self.transport
            .write_preview(proof, &mut self.pty, bytes, deadline)
            .map(Some)
    }
}

struct Director<'a> {
    session: &'a Session,
    settings: &'a Settings,
    agent: CodingAgent,
    catalog: &'a ProfileCatalog,
    profile: Option<&'a DirectorPty>,
    detector: Detector,
    binding: Option<Binding>,
    marker: Marker,
    held: Option<HeldDraft>,
    preview: Option<Preview>,
    unwritten: Option<(i64, u8)>,
    next_sweep: Instant,
    next_sample: Instant,
    next_check: Instant,
    reason: &'static str,
    last_error: Option<(&'static str, i64)>,
}

struct HeldDraft {
    message_id: i64,
    text: String,
    editor_input: u64,
    resize: u64,
    since: Instant,
}

struct Preview {
    id: i64,
    typing: u8,
    full: bool,
    editor_input: u64,
    state: Delivery,
}

enum Delivery {
    Staged,
    Submitted {
        until: Instant,
        before: Box<ComposerInspection>,
        output_seq: u64,
    },
    Settle(storage::PreviewStamp),
}
impl<'a> Director<'a> {
    fn new(
        session: &'a Session,
        settings: &'a Settings,
        agent: CodingAgent,
        version: Option<&str>,
        now: Instant,
    ) -> Self {
        let catalog = ProfileCatalog::bundled();
        let profile = version.and_then(|v| catalog.director_pty(agent, v));
        Self {
            session,
            settings,
            agent,
            catalog,
            profile,
            detector: Detector::new(catalog, agent, version),
            binding: None,
            marker: Marker::director(),
            held: None,
            preview: None,
            unwritten: None,
            next_sweep: now,
            next_sample: now,
            next_check: now,
            reason: "unbound",
            last_error: None,
        }
    }

    fn serve(
        &mut self,
        io: &mut Relay<impl ByteInput, PtySession, impl Display>,
        conn: &mut Connection,
        terminal: &std::fs::File,
    ) -> Result<i32> {
        let mut exit = None;
        let mut until = None;
        loop {
            if io.resize.swap(false, Ordering::AcqRel) && exit.is_none() {
                io.transport.resize(&mut io.pty, terminal_size(terminal)?)?;
            }
            let progress = io.tick()?;
            let now = io.clock.now();
            if exit.is_none() {
                exit = io.pty.try_wait()?;
            }
            if exit.is_some() {
                if progress.child_eof
                    || now >= *until.get_or_insert(now + Duration::from_millis(250))
                {
                    break;
                }
            } else if io.stopping() || progress.outer_eof {
                break;
            } else if now >= self.next_check && !progress.child_eof && !io.observer.failed {
                self.next_check = now + Duration::from_millis(50);
                if let Err(cause) = self.turn(io, conn, now) {
                    if let Some(status) = io.pty.try_wait()? {
                        exit = Some(status);
                        continue;
                    }
                    if !cause.transient_storage() {
                        return Err(cause);
                    }
                    self.next_check = now + SWEEP;
                    self.reason = "storage_unavailable";
                    self.held = None;
                    self.marker
                        .observe(now, &io.transport, &io.transport.snapshot(), None);
                }
            }
            if progress.forwarded_bytes == 0 && progress.human_bytes == 0 {
                io.clock.sleep(Duration::from_millis(2));
            }
        }
        if let Some(binding) = self.binding.clone() {
            let deadline = io.clock.now() + SWEEP;
            while let Err(cause) = self.settle(conn, &binding) {
                if !cause.transient_storage() || io.clock.now() >= deadline {
                    eprintln!("Director preview settlement failed: {cause}");
                    break;
                }
                nap_until(io.clock.as_ref(), deadline);
            }
        }
        Ok(match exit {
            Some(ChildExit::Code(code)) => code,
            Some(ChildExit::Signal(signal)) => 128 + signal,
            None => 1,
        })
    }

    fn turn(
        &mut self,
        io: &mut Relay<impl ByteInput, impl PtyIo, impl Display>,
        conn: &mut Connection,
        now: Instant,
    ) -> Result<()> {
        let sweep = now >= self.next_sweep;
        if sweep {
            self.next_sweep = now + SWEEP;
            let tx = conn.transaction()?;
            let binding = self.session.binding(&tx)?;
            tx.commit()?;
            if binding != self.binding {
                self.binding = binding;
                self.marker = Marker::director();
                self.held = None;
                self.preview = None;
                self.unwritten = None;
                self.last_error = None;
            }
        }
        let Some(binding) = self.binding.clone() else {
            self.next_check = self.next_sweep;
            return Ok(());
        };
        if let Some(profile) = self.profile {
            self.drive(io, conn, &binding, profile, now, sweep)?;
        } else {
            self.reason = "unverified_version";
            self.next_check = self.next_sweep;
        }
        if now >= self.next_sample {
            self.next_sample = now + SAMPLE;
            let screen = io.transport.snapshot();
            let state = match self.reason {
                "ready" => "ready",
                "unverified_version" | "storage_unavailable" => "unavailable",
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
                            .profile
                            .and_then(|_| self.catalog.composer_minimum(self.agent))
                            .map(|(rows, cols)| TerminalSize { rows, cols }),
                        state,
                        reason: self.reason,
                        message_id: self.preview.as_ref().map(|p| p.id),
                        uncertainty: self.last_error,
                        submit_attempts: self.marker.attempts(),
                    },
                )
                .is_ok()
            {
                self.last_error = None;
            }
        }
        Ok(())
    }

    fn inspect(
        &self,
        screen: &ScreenSnapshot,
        profile: &DirectorPty,
    ) -> Result<ComposerInspection> {
        let mut chunks = [""];
        let expected = self.marker.expected().map(|literal| {
            chunks[0] = literal;
            ExpectedComposer {
                chunks: &chunks,
                require_visible_literal: true,
            }
        });
        let phase = match self.preview.as_ref().map(|p| &p.state) {
            Some(Delivery::Submitted { .. }) => ComposerPhase::Verify,
            _ if expected.is_some() => ComposerPhase::PreSubmit,
            _ => ComposerPhase::Admission,
        };
        self.detector.inspect_composer(
            screen,
            ComposerContext {
                source: ComposerSource::Director(profile),
                phase,
                operation: ComposerOperation::Prompt,
                fit_cols: screen.cols,
                expected,
            },
        )
    }

    fn stage_candidate(
        &mut self,
        conn: &Connection,
        binding: &Binding,
        transport: &Transport,
        draft: Option<&str>,
        now: Instant,
        sweep: bool,
    ) -> Result<Option<i64>> {
        let Some(text) = draft.filter(|_| !self.marker.busy() && self.preview.is_none()) else {
            self.held = None;
            return Ok(None);
        };
        let editor_input = transport.editor_input_generation();
        let resize = transport.resize_generation();
        if self.held.as_ref().is_some_and(|held| {
            held.text != text || held.editor_input != editor_input || held.resize != resize
        }) {
            self.held = None;
        }
        if !sweep {
            return Ok(None);
        }
        let Some(head) = broker::oldest_pending_preview(conn, binding.director_id)? else {
            self.held = None;
            return Ok(None);
        };
        if text.is_empty() {
            return Ok(Some(head.message_id));
        }
        if let Some(held) = &self.held
            && held.message_id == head.message_id
        {
            return Ok((now.duration_since(held.since) >= DRAFT_WAIT).then_some(head.message_id));
        }
        self.held = Some(HeldDraft {
            message_id: head.message_id,
            text: text.to_owned(),
            editor_input,
            resize,
            since: now,
        });
        Ok(None)
    }

    fn drive(
        &mut self,
        io: &mut Relay<impl ByteInput, impl PtyIo, impl Display>,
        conn: &mut Connection,
        binding: &Binding,
        profile: &DirectorPty,
        now: Instant,
        sweep: bool,
    ) -> Result<()> {
        if let Some((id, typing)) = self.unwritten {
            let Some(_lock) =
                PaneLock::try_acquire(&self.settings.database_url, &binding.placement)?
            else {
                return Ok(());
            };
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if self.session.binding(&tx)?.as_ref() == Some(binding)
                && storage::preview_typings(&tx, id)? == typing
            {
                storage::release_preview_typing(&tx, id, typing)?;
            }
            tx.commit()?;
            self.unwritten = None;
        }
        let deadline = now + Duration::from_millis(200);
        let Some(proof) = io.drain(deadline)? else {
            self.held = None;
            self.marker
                .observe(now, &io.transport, &io.transport.snapshot(), None);
            self.reason = "draining";
            return Ok(());
        };
        let screen = io.transport.snapshot();
        let inspection = self.inspect(&screen, profile)?;
        let paste = profile.literal_framing() != LiteralFraming::BracketedPaste
            || io.transport.bracketed_paste();
        let text = inspection.chat_text();
        let eligible = if paste
            && io.transport.preview_screen_current()
            && !io.transport.manual_input_pending()
        {
            text.as_deref()
        } else {
            None
        };
        let ready = self.marker.observe(now, &io.transport, &screen, eligible)
            && inspection.comparison == CompareOutcome::Complete;
        self.reason = match eligible {
            Some("") if !self.marker.busy() => "ready",
            _ if !paste => "paste_disabled",
            _ if self.marker.attempts() >= 2 => "attempts_exhausted",
            _ if self.marker.blocked() => "waiting_for_clear",
            _ => "composer_busy",
        };
        self.account(
            conn,
            binding,
            &io.transport,
            &inspection,
            &proof,
            io.clock.now(),
        )?;
        if self
            .preview
            .as_ref()
            .is_some_and(|p| !matches!(p.state, Delivery::Staged))
        {
            return Ok(());
        }
        let draft = eligible.filter(|s| {
            s.is_empty() || (inspection.cursor_at_end && !s.trim_start().starts_with(['!', '/']))
        });
        let candidate = self.stage_candidate(conn, binding, &io.transport, draft, now, sweep)?;
        if !ready && candidate.is_none() {
            return Ok(());
        }
        let Some(_lock) = PaneLock::try_acquire(&self.settings.database_url, &binding.placement)?
        else {
            return Ok(());
        };
        let plan = self
            .catalog
            .composer_plan(self.agent, ComposerOperation::Prompt)
            .expect("validated Director prompt plan");
        if ready {
            let key = plan.submit();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if self.session.binding(&tx)?.as_ref() != Some(binding) {
                return Ok(());
            }
            let Some(result) = io.write(&proof, key, deadline)? else {
                return Ok(());
            };
            self.marker
                .attempt(now, matches!(result, ProgrammaticWrite::Pending));
            if let Some(p) = self.preview.as_mut() {
                match result {
                    ProgrammaticWrite::Complete { .. } => {
                        p.state = Delivery::Submitted {
                            until: io.clock.now() + VERIFY,
                            before: Box::new(inspection),
                            output_seq: proof.output_seq(),
                        };
                    }
                    ProgrammaticWrite::Pending if !self.marker.blocked() => {}
                    _ => {
                        p.state = Delivery::Settle(storage::PreviewStamp::Notify);
                        self.last_error = Some(("uncertain", p.id));
                    }
                }
            }
            tx.commit()?;
            return Ok(());
        }

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if self.session.binding(&tx)?.as_ref() != Some(binding) {
            return Ok(());
        }
        let Some(message) = broker::oldest_pending_preview(&tx, binding.director_id)? else {
            return Ok(());
        };
        let id = message.message_id;
        if candidate != Some(id) {
            self.held = None;
            return Ok(());
        }
        let previous = storage::preview_typings(&tx, id)?;
        if previous > 0 {
            storage::stamp_pending_preview(&tx, id, previous, storage::PreviewStamp::Notify)?;
            self.last_error = Some(("abandoned", id));
            tx.commit()?;
            return Ok(());
        }
        let framing = profile.literal_framing();
        let draft = draft.expect("a staging candidate requires a verified editor");
        let separator = if draft.is_empty() { "" } else { " " };
        let prefix = format!("{draft}{separator}");
        let preview::RungSelection::Selected { rung, literal } = preview::select_rung_after(
            &message,
            &prefix,
            inspection.live_composer(),
            framing,
            true,
            &|s| {
                framing == LiteralFraming::BracketedPaste
                    || profile.plain_literal_allowed(&format!("{separator}{s}"))
            },
        ) else {
            self.reason = "composer_too_small";
            return Ok(());
        };
        let [bytes, _] = plan.stages(&format!("{separator}{literal}"), framing)?;
        let Some(typing) = storage::count_preview_typing(&tx, id)? else {
            return Ok(());
        };
        self.unwritten = Some((id, typing));
        tx.commit()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if self.session.binding(&tx)?.as_ref() != Some(binding)
            || !pending(&tx, binding, id, typing)?
        {
            return Ok(());
        }
        let result = match io.write(&proof, &bytes, deadline) {
            Err(CafleetError::DeadlineExceeded) => None,
            other => other?,
        };
        match result {
            None | Some(ProgrammaticWrite::Pending) => {
                storage::release_preview_typing(&tx, id, typing)?
            }
            Some(outcome) => {
                self.unwritten = None;
                self.held = None;
                self.marker.stage_after(&prefix, &literal, &io.transport);
                let mut state = Delivery::Staged;
                if let ProgrammaticWrite::Partial { .. } = outcome {
                    self.marker.suppress();
                    self.last_error = Some(("short_write", id));
                    state = Delivery::Settle(storage::PreviewStamp::Notify);
                }
                self.preview = Some(Preview {
                    id,
                    typing,
                    full: rung.consumes_on_delivery(),
                    editor_input: io.transport.editor_input_generation(),
                    state,
                });
                if let ProgrammaticWrite::Partial { bytes: written } = outcome {
                    drop(tx);
                    return super::marker::close_paste(
                        &mut io.pty,
                        io.clock.as_ref(),
                        &bytes,
                        written,
                    );
                }
            }
        }
        tx.commit()?;
        self.unwritten = None;
        Ok(())
    }

    fn account(
        &mut self,
        conn: &mut Connection,
        binding: &Binding,
        transport: &Transport,
        inspection: &ComposerInspection,
        proof: &DrainedInput,
        now: Instant,
    ) -> Result<()> {
        let Some(p) = self.preview.as_mut() else {
            return Ok(());
        };
        if !pending(conn, binding, p.id, p.typing)? {
            self.preview = None;
            return Ok(());
        }
        let manual = transport.editor_input_generation() != p.editor_input;
        match &p.state {
            Delivery::Settle(_) => {}
            _ if manual => {
                p.state = Delivery::Settle(storage::PreviewStamp::Notify);
                self.last_error = Some(("literal_mismatch", p.id));
            }
            Delivery::Submitted {
                until,
                before,
                output_seq,
            } => {
                if now < *until
                    && proof.observes_child_output_after(*output_seq)
                    && confirmed(before, inspection, !self.marker.busy())
                {
                    self.marker.released();
                    p.state = Delivery::Settle(if p.full {
                        storage::PreviewStamp::Consume
                    } else {
                        storage::PreviewStamp::Notify
                    });
                } else if now >= *until {
                    p.state = Delivery::Settle(storage::PreviewStamp::Notify);
                    self.last_error = Some(("submit_unconfirmed", p.id));
                }
            }
            Delivery::Staged if !self.marker.busy() || self.marker.blocked() => {
                p.state = Delivery::Settle(storage::PreviewStamp::Notify);
                self.last_error = Some(("uncertain", p.id));
            }
            Delivery::Staged => {}
        }
        self.settle(conn, binding)
    }

    fn settle(&mut self, conn: &mut Connection, binding: &Binding) -> Result<()> {
        if let Some(p) = &self.preview
            && let Delivery::Settle(stamp) = p.state
        {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if self.session.settlement_binding(&tx)?.as_ref() == Some(binding)
                && pending(&tx, binding, p.id, p.typing)?
            {
                storage::stamp_pending_preview(&tx, p.id, p.typing, stamp)?;
            }
            tx.commit()?;
            self.preview = None;
        }
        Ok(())
    }
}

fn pending(conn: &Connection, binding: &Binding, id: i64, typing: u8) -> Result<bool> {
    Ok(broker::oldest_pending_preview(conn, binding.director_id)?
        .is_some_and(|message| message.message_id == id)
        && storage::preview_typings(conn, id)? == typing)
}

fn confirmed(before: &ComposerInspection, after: &ComposerInspection, empty: bool) -> bool {
    if after.guard != ComposerGuard::Clear
        || after.occupancy == ComposerOccupancy::Draft
        || matches!(
            after.comparison,
            CompareOutcome::Complete | CompareOutcome::Partial | CompareOutcome::TrailingNewline
        )
    {
        return false;
    }
    let cleared = matches!(
        after.occupancy,
        ComposerOccupancy::Empty | ComposerOccupancy::Suggestion
    ) && after.live_composer().is_some();
    (cleared && (empty || after.occupancy == ComposerOccupancy::Suggestion))
        || ((cleared || after.structural_bare_clear())
            && ((before.queue == DirectorQueueEvidence::Absent
                && after.queue == DirectorQueueEvidence::Present)
                || after.transcript_confirms(before)))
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
    fn interactive_argv_preserves_selectors_and_enforces_frontends() {
        use CodingAgent::*;
        let launch = |backend, args: &str| {
            native_argv(
                backend,
                &args
                    .split_whitespace()
                    .map(String::from)
                    .collect::<Vec<_>>(),
            )
        };
        for (agent, base, resume) in [
            (Claude, "claude", "--resume my-session"),
            (Codex, "codex --no-daemon", "resume --last"),
            (
                Opencode,
                "opencode mini --standalone",
                "--session my-session",
            ),
        ] {
            for args in [
                "",
                "--model provider/model",
                resume,
                &format!("{resume} --model provider/model"),
            ] {
                let expected = format!("{base} {args}");
                assert_eq!(
                    launch(agent, args).unwrap(),
                    expected.split_whitespace().collect::<Vec<_>>()
                );
            }
            for args in [
                "prompt",
                "--model",
                "--model x --model y",
                "--model --help",
                "--model=x",
            ] {
                assert!(matches!(launch(agent, args), Err(CafleetError::Usage(_))));
            }
        }
        for (agent, args) in [
            (Claude, "--print"),
            (Claude, "--resume x --continue"),
            (Codex, "exec"),
            (Codex, "--remote"),
            (Codex, "resume"),
            (Codex, "--model x resume --last"),
            (Opencode, "--prompt"),
            (Opencode, "--server"),
            (Opencode, "--model x"),
            (Opencode, "--continue --session x"),
        ] {
            assert!(matches!(launch(agent, args), Err(CafleetError::Usage(_))));
        }
    }

    #[test]
    fn relay_forwards_native_output_and_preserves_exit_status_without_a_fleet() {
        for (argv, expected, code) in [
            (vec!["/usr/bin/printf", "native output"], "native output", 0),
            (vec!["/usr/bin/false"], "", 1),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            let settings =
                Settings::new(Some(format!("sqlite:///{}", conn.path().unwrap()))).unwrap();
            let clock = Arc::new(SystemClock);
            let size = TerminalSize { rows: 24, cols: 80 };
            let pty = PtySession::prepare(size, clock.clone()).unwrap();
            let mut io = Relay::new(
                size,
                clock.clone(),
                FakeInput::default(),
                pty,
                FakeDisplay::default(),
            )
            .unwrap();
            let session = Launch::starting(&conn);
            let mut director =
                Director::new(&session, &settings, CodingAgent::Codex, None, clock.now());
            let child = io
                .pty
                .spawn(&SpawnSpec {
                    argv: argv.into_iter().map(String::from).collect(),
                    size,
                    environment: Vec::new(),
                    cwd: dir.path().into(),
                })
                .unwrap();
            if let Err(error) = session.publish_child(&conn, &child) {
                assert!(io.pty.try_wait().unwrap().is_some(), "{error}");
            }
            let terminal = tempfile::tempfile().unwrap();
            assert_eq!(director.serve(&mut io, &mut conn, &terminal).unwrap(), code);
            assert_eq!(io.output.bytes, expected.as_bytes());
            assert!(director.binding.is_none());
            session.remove(&conn).unwrap();
        }
    }

    #[test]
    fn manual_director_markers_stay_unsent_and_leave_self_sends_pollable() {
        for version in ["0.177.3", "0.177.4"] {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            let settings =
                Settings::new(Some(format!("sqlite:///{}", conn.path().unwrap()))).unwrap();
            let launch = Launch::new(&conn);
            let to = launch.bind(&mut conn).director_id;
            let message = broker::send_message(&mut conn, to, to, "private").unwrap();
            let clock = virtual_clock();
            let size = TerminalSize {
                rows: 40,
                cols: 120,
            };
            let mut io = Relay::new(
                size,
                clock.clone(),
                FakeInput::default(),
                FakePty::new(b"\x1b[?2004h", 32),
                FakeDisplay::default(),
            )
            .unwrap();
            let mut director = Director::new(
                &launch.session,
                &settings,
                CodingAgent::Codex,
                Some(version),
                clock.now(),
            );
            for (text, ms) in [
                ("[cafleet #preexisting", 0),
                ("[cafleet #preexisting", 1100),
                ("", 100),
                ("> [cafleet #quoted", 100),
                ("> [cafleet #quoted", 1100),
                ("[cafleet #example", 50),
                ("[cafleet #example", 1000),
                ("[cafleet #retained", 100),
                ("[cafleet #retained", 2000),
            ] {
                clock.advance(Duration::from_millis(ms));
                io.pty
                    .output
                    .chunks
                    .push_back(codex_composer_frame(size, text));
                io.tick().unwrap();
                director.turn(&mut io, &mut conn, clock.now()).unwrap();
                assert!(io.pty.written.is_empty(), "{version} {text}");
            }
            assert_eq!(
                broker::poll_messages(&conn, to).unwrap()[0].message_id,
                message.message_id
            );
        }
    }

    const SIZE: TerminalSize = TerminalSize {
        rows: 40,
        cols: 120,
    };
    type TestRelay = Relay<FakeInput, FakePty, FakeDisplay>;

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
        let io = Relay::new(
            SIZE,
            clock.clone(),
            FakeInput::default(),
            FakePty::new(b"\x1b[?2004h", 32),
            FakeDisplay::default(),
        )
        .unwrap();
        let mut director = Director::new(
            &launch.session,
            &settings,
            CodingAgent::Codex,
            Some("0.177.3"),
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
            let second_literal = fixture.literal(&next, "body: next message");
            written.extend_from_slice(format!("\x1b[200~{second_literal}\x1b[201~").as_bytes());
            assert_eq!(fixture.io.pty.written, written);
            assert_eq!(fixture.read(&next).status, Sent);
            assert!(
                broker::poll_messages(&fixture.conn, fixture.to)
                    .unwrap()
                    .is_empty()
            );
        });
    }

    #[test]
    fn director_leaves_zero_byte_writes_queued_and_recovers_a_poll_winner() {
        use crate::broker::MessageStatus::{Completed, Queued};

        with_delivery(|fixture, director| {
            let message = fixture.send("poll wins");
            fixture.io.pty.blocked = true;
            fixture.step(director, Some(""), 0).unwrap();
            assert!(fixture.io.pty.written.is_empty());
            assert_eq!(fixture.read(&message).status, Queued);
            let polled = broker::poll_messages(&fixture.conn, fixture.to).unwrap();
            assert_eq!(polled[0].status, Completed);
            fixture.io.pty.blocked = false;
            fixture.step(director, None, 2000).unwrap();
            assert!(fixture.io.pty.written.is_empty());
            assert_eq!(fixture.read(&message), polled[0]);
        });
    }

    #[test]
    fn director_commits_a_short_write_before_paste_cleanup() {
        use crate::broker::MessageStatus::ManualOnly;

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
                assert_eq!(fixture.read(&message).status, ManualOnly, "{name}");
                let recovery = broker::poll_messages(&fixture.conn, fixture.to).unwrap();
                assert_eq!(recovery.len(), 1, "{name}");
                assert_eq!(recovery[0].text, message.text, "{name}");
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
    fn director_cancels_enter_when_the_draft_is_edited() {
        use crate::broker::MessageStatus::{Queued, Sent};

        with_delivery(|fixture, director| {
            let first = fixture.send("editable message");
            let next = fixture.send("waits behind the edit");
            let literal = fixture.literal(&first, "body: editable message");
            fixture.step(director, Some(""), 0).unwrap();
            let before = fixture.io.pty.written.clone();
            fixture.step(director, Some(&literal), 100).unwrap();
            fixture.io.input.chunks.push_back(b"x".to_vec());
            fixture.step(director, None, 100).unwrap();
            fixture
                .step(director, Some(&format!("{literal}x")), 1100)
                .unwrap();
            fixture.step(director, None, 3000).unwrap();
            assert_eq!(fixture.io.pty.written, [before.as_slice(), b"x"].concat());
            assert_eq!(fixture.read(&first).status, Sent);
            assert_eq!(fixture.read(&next).status, Queued);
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
