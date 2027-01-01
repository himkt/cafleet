use crate::error::CafleetError;
pub(crate) use crate::multiplexer::herdr::HerdrMultiplexer;
pub(crate) use crate::multiplexer::tmux::TmuxMultiplexer;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

pub(crate) mod caller;
pub(crate) mod herdr;
pub(crate) mod layout;
pub(crate) mod tmux;

/// The concrete session, window and pane returned by context discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MultiplexerContext {
    pub(crate) session: String,
    pub(crate) window_id: String,
    pub(crate) pane_id: String,
}

/// An existing column of a window; `other_panes` holds the opposite column (the Director pane
/// for the Director window).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColumnTarget {
    pub(crate) session: String,
    pub(crate) window_id: String,
    pub(crate) managed_panes: Vec<String>,
    pub(crate) director_pane: Option<String>,
    pub(crate) split: ColumnSplit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ColumnSplit {
    RightOf(String),
    Below(String),
}

impl ColumnTarget {
    fn validate(&self, mux: &dyn Multiplexer, backend: MuxBackend) -> Result<(), MultiplexerError> {
        let result = mux
            .window_layout(&self.session, &self.window_id, &self.managed_panes)
            .and_then(|layout| {
                layout.validate_split(
                    &self.managed_panes,
                    self.director_pane.as_deref(),
                    &self.split,
                    backend,
                )
            });
        result.map_err(|error| MultiplexerError::new(format!(
            "window {} failed split revalidation: {error}. Check its registered panes and restore a supported layout, then retry",
            self.window_id
        )))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PaneTarget {
    Column(ColumnTarget),
    NewWindow {
        session: String,
        window_name: String,
    },
}

#[cfg(test)]
/// One screenful of a pane as the multiplexer renders it. `cursor` and `alternate_screen` are
/// `None` when the capture source exposes no cursor or screen-mode data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScreenCapture {
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    pub(crate) cursor: Option<(u16, u16)>,
    pub(crate) alternate_screen: Option<bool>,
    pub(crate) body: String,
}

#[cfg(test)]
impl ScreenCapture {
    pub(crate) fn widest_row_columns(&self) -> u16 {
        let widest = self
            .body
            .lines()
            .map(|line| {
                unicode_width::UnicodeWidthStr::width(
                    crate::output::strip_ansi(line).trim_end_matches('\r'),
                )
            })
            .max()
            .unwrap_or_default();
        u16::try_from(widest).unwrap_or(u16::MAX)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpawnedPane {
    pub(crate) pane_id: String,
    pub(crate) window_id: String,
}

/// The outcome of backend-owned pane compensation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PaneCleanup {
    Attempted {
        pane_id: String,
        error: Option<String>,
    },
    ClosedWithRestorationFailure {
        pane_id: String,
        error: String,
    },
    Unknown,
}

/// A backend failure with optional pane ownership information.
#[derive(Debug)]
pub(crate) struct MultiplexerError {
    message: String,
    pane_cleanup: Option<PaneCleanup>,
    submission_started: bool,
}

impl MultiplexerError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            pane_cleanup: None,
            submission_started: false,
        }
    }

    pub(crate) fn submission_started(&self) -> bool {
        self.submission_started
    }

    pub(crate) fn after_write(mut self) -> Self {
        self.submission_started = true;
        self
    }

    pub(crate) fn with_pane_cleanup(mut self, cleanup: PaneCleanup) -> Self {
        self.pane_cleanup = Some(cleanup);
        self
    }

    pub(crate) fn into_pane_cleanup(self) -> Option<PaneCleanup> {
        self.pane_cleanup
    }
}

#[cfg(test)]
impl MultiplexerError {
    pub(crate) fn pane_cleanup(&self) -> Option<&PaneCleanup> {
        self.pane_cleanup.as_ref()
    }
}

impl fmt::Display for MultiplexerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        match &self.pane_cleanup {
            Some(PaneCleanup::Attempted {
                pane_id,
                error: Some(error),
            }) => write!(f, "\ncleanup failed for pane {pane_id}: {error}"),
            Some(PaneCleanup::ClosedWithRestorationFailure { pane_id, error }) => {
                write!(
                    f,
                    "\npane {pane_id} was closed; layout restoration failed: {error}"
                )
            }
            Some(PaneCleanup::Unknown) => {
                f.write_str("\npane ID unknown; pane cleanup unconfirmed")
            }
            _ => Ok(()),
        }
    }
}

/// Owns a known pane until transfer or an explicit cleanup attempt. Drop is
/// only a last resort for unwinding before either operation.
pub(crate) struct PaneOwnership<F: Fn(&str) -> Result<Option<MultiplexerError>, MultiplexerError>> {
    pane_id: Option<String>,
    kill: F,
}

impl<F: Fn(&str) -> Result<Option<MultiplexerError>, MultiplexerError>> PaneOwnership<F> {
    pub(crate) fn new(pane_id: String, kill: F) -> Self {
        Self {
            pane_id: Some(pane_id),
            kill,
        }
    }

    pub(crate) fn rollback(&mut self) -> PaneCleanup {
        let pane_id = self.pane_id.take().expect("pane is still owned");
        match (self.kill)(&pane_id) {
            Ok(Some(error)) => PaneCleanup::ClosedWithRestorationFailure {
                pane_id,
                error: error.to_string(),
            },
            outcome => PaneCleanup::Attempted {
                pane_id,
                error: outcome.err().map(|error| error.to_string()),
            },
        }
    }

    pub(crate) fn finish(mut self) -> String {
        self.pane_id.take().expect("pane is still owned")
    }
}

impl<F: Fn(&str) -> Result<Option<MultiplexerError>, MultiplexerError>> Drop for PaneOwnership<F> {
    fn drop(&mut self) {
        if let Some(pane_id) = self.pane_id.take() {
            let _ = (self.kill)(&pane_id);
        }
    }
}

impl From<MultiplexerError> for CafleetError {
    fn from(error: MultiplexerError) -> Self {
        CafleetError::App(error.to_string())
    }
}

/// A subprocess failure below the backend's message mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunError {
    BinaryNotFound(String),
    NotStarted(String),
    Timeout,
    Failed { stderr: String },
}

impl RunError {
    fn command_started(&self) -> bool {
        matches!(self, Self::Failed { .. } | Self::Timeout)
    }

    pub(crate) fn deadline_expired() -> Self {
        Self::NotStarted("command deadline expired before launch".into())
    }
}

pub(crate) trait CommandRunner {
    fn binary_exists(&self, name: &str) -> bool;
    fn run(&self, argv: &[String]) -> Result<String, RunError>;
    fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError>;
}

const PLACEMENT_MISMATCH: &str = "press target context does not match the recorded placement";

fn map_run_error(name: &str, argv: &[String], error: RunError) -> MultiplexerError {
    let joined = argv.join(" ");
    match error {
        RunError::NotStarted(detail) => MultiplexerError::new(format!(
            "{name} command was not started: {detail}: {joined}"
        )),
        RunError::BinaryNotFound(detail) => {
            MultiplexerError::new(format!("{name} binary not found: {detail}"))
        }
        RunError::Timeout => MultiplexerError::new(format!(
            "{name} command timed out at the pane input deadline: {joined}"
        )),
        RunError::Failed { stderr } => MultiplexerError::new(format!(
            "{name} command failed: {joined}\nstderr: {}",
            stderr.trim()
        )),
    }
}

fn check_deadline(deadline: crate::time::Deadline) -> Result<(), MultiplexerError> {
    deadline
        .remaining()
        .map(|_| ())
        .map_err(|error| MultiplexerError::new(error.message()))
}

fn check_capture_lines(lines: i64) -> Result<(), MultiplexerError> {
    if lines <= 0 {
        return Err(MultiplexerError::new(format!(
            "capture_pane: lines must be positive, got {lines}"
        )));
    }
    Ok(())
}

pub(crate) fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

pub(crate) fn member_pane_name(member_id: i64, member_name: &str) -> String {
    format!("{member_id} - {member_name}")
}

/// The runner, server selector and error mapping shared by every backend; a
/// backend adds only its own argv construction and output parsing.
pub(crate) struct BackendCore {
    runner: Rc<dyn CommandRunner>,
    name: &'static str,
    pane_gone: fn(&str) -> bool,
    server_flag: &'static str,
    server: String,
}

impl BackendCore {
    fn bounded(&self, deadline: crate::time::Deadline) -> Self {
        Self {
            runner: DeadlineRunner::wrap(self.runner.clone(), deadline),
            name: self.name,
            pane_gone: self.pane_gone,
            server_flag: self.server_flag,
            server: self.server.clone(),
        }
    }

    /// `parts` with the server selector inserted after the binary.
    fn argv(&self, parts: &[&str]) -> Vec<String> {
        let (binary, rest) = parts.split_first().expect("an argv names its binary");
        let mut command = vec![
            binary.to_string(),
            self.server_flag.to_owned(),
            self.server.clone(),
        ];
        command.extend(argv(rest));
        command
    }

    fn map_error(&self, argv: &[String], error: RunError) -> MultiplexerError {
        map_run_error(self.name, argv, error)
    }

    fn run(&self, argv: &[String]) -> Result<String, MultiplexerError> {
        self.runner
            .run(argv)
            .map_err(|error| self.map_error(argv, error))
    }

    fn run_creating_pane(&self, argv: &[String]) -> Result<String, MultiplexerError> {
        self.runner.run(argv).map_err(|error| {
            let started = error.command_started();
            let cause = self.map_error(argv, error);
            if started {
                cause.with_pane_cleanup(PaneCleanup::Unknown)
            } else {
                cause
            }
        })
    }

    fn run_tolerating_missing(&self, argv: &[String]) -> Result<(), MultiplexerError> {
        match self.runner.run(argv) {
            Ok(_) => Ok(()),
            Err(RunError::Failed { ref stderr }) if (self.pane_gone)(stderr) => Ok(()),
            Err(error) => Err(self.map_error(argv, error)),
        }
    }

    fn ensure_available(&self) -> Result<(), MultiplexerError> {
        if !self.runner.binary_exists(self.name) {
            return Err(MultiplexerError::new(format!(
                "{} binary not found on PATH",
                self.name
            )));
        }
        Ok(())
    }

    fn press_run(
        &self,
        argv: &[String],
        deadline: crate::time::Deadline,
        writing: bool,
    ) -> Result<String, MultiplexerError> {
        let remaining = deadline
            .remaining()
            .map_err(|error| MultiplexerError::new(error.message()))?;
        self.runner.run_for(argv, remaining).map_err(|error| {
            if writing {
                self.write_error(argv, error)
            } else {
                self.map_error(argv, error)
            }
        })
    }

    /// A failed or timed-out writing process started, so its input may have reached the pane.
    fn write_error(&self, argv: &[String], error: RunError) -> MultiplexerError {
        let started = error.command_started();
        let mapped = self.map_error(argv, error);
        if started {
            mapped.after_write()
        } else {
            mapped
        }
    }

    fn send_keys(
        &self,
        argv: &[String],
        deadline: crate::time::Deadline,
    ) -> Result<(), MultiplexerError> {
        let output = self.press_run(argv, deadline, true)?;
        if output.trim().is_empty() {
            return Ok(());
        }
        Err(
            MultiplexerError::new(format!("{} key acknowledgment was unreadable", self.name))
                .after_write(),
        )
    }
}

pub(crate) struct DeadlineRunner {
    runner: Rc<dyn CommandRunner>,
    deadline: crate::time::Deadline,
}

impl DeadlineRunner {
    pub(crate) fn wrap(
        runner: Rc<dyn CommandRunner>,
        deadline: crate::time::Deadline,
    ) -> Rc<dyn CommandRunner> {
        Rc::new(Self { runner, deadline })
    }

    fn remaining(&self) -> Result<Duration, RunError> {
        self.deadline
            .remaining()
            .map_err(|_| RunError::deadline_expired())
    }
}

impl CommandRunner for DeadlineRunner {
    fn binary_exists(&self, name: &str) -> bool {
        self.runner.binary_exists(name)
    }

    fn run(&self, argv: &[String]) -> Result<String, RunError> {
        let remaining = self.remaining()?;
        self.run_for(argv, remaining)
    }

    fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError> {
        let remaining = self.remaining()?;
        self.runner.run_for(argv, timeout.min(remaining))
    }
}

/// The capture over-fetch margin: both backends fetch `lines + 1000` so a blank
/// tail deeper than the requested window still leaves drawn lines to keep.
const CAPTURE_OVER_FETCH_LINES: u64 = 1000;

fn capture_window(mut raw: String, lines: u64) -> String {
    let mut end = raw.len();
    for row in raw.rsplit('\n') {
        if !crate::output::is_visually_blank(row) {
            break;
        }
        end = end.saturating_sub(row.len() + 1);
    }
    raw.truncate(end);
    let keep = usize::try_from(lines)
        .unwrap_or(usize::MAX)
        .min(raw.len().max(1));
    if let Some((index, _)) = raw.rmatch_indices('\n').nth(keep - 1) {
        raw.drain(..=index);
    }
    raw
}

pub(crate) trait Multiplexer {
    fn core(&self) -> &BackendCore;

    fn bounded(&self, deadline: crate::time::Deadline) -> Box<dyn Multiplexer>;

    /// Confirms that the recorded `pane` still sits at `placement`'s session and window.
    fn check_key_target(
        &self,
        pane: &str,
        placement: &crate::broker::Placement,
        deadline: crate::time::Deadline,
    ) -> Result<(), MultiplexerError>;

    fn send_keys(
        &self,
        pane_id: &str,
        keys: &PressKeys,
        deadline: crate::time::Deadline,
    ) -> Result<(), MultiplexerError>;

    /// The session, window and pane of `pane` on the targeted server, or `None` when the server
    /// has no such pane.
    fn pane_context(&self, pane: &str) -> Result<Option<MultiplexerContext>, MultiplexerError>;

    /// The pid of `pane`'s process on the targeted server, or `None` when the server has no such
    /// pane.
    fn pane_process(&self, pane: &str) -> Result<Option<i64>, MultiplexerError>;

    /// The current name of `window_id` on the targeted server; an empty name is valid.
    fn window_name(&self, window_id: &str) -> Result<String, MultiplexerError>;

    fn window_layout(
        &self,
        session: &str,
        window_id: &str,
        anchors: &[String],
    ) -> Result<layout::WindowLayout, MultiplexerError>;

    /// Creates a member pane after revalidating an existing target, then names and balances it.
    fn spawn_member_pane(
        &self,
        target: &PaneTarget,
        pane_name: &str,
        cwd: &str,
        command: &[String],
    ) -> Result<SpawnedPane, MultiplexerError>;

    fn capture_pane(&self, target_pane_id: &str, lines: i64) -> Result<String, MultiplexerError> {
        check_capture_lines(lines)?;
        let lines = u64::try_from(lines).expect("capture lines were validated");
        let raw = self.read_pane(target_pane_id, lines + CAPTURE_OVER_FETCH_LINES)?;
        Ok(capture_window(raw, lines))
    }

    fn read_pane(&self, pane_id: &str, fetch_depth: u64) -> Result<String, MultiplexerError>;

    fn close_pane(&self, target_pane_id: &str) -> Result<(), MultiplexerError>;

    fn restore_after_close(
        &self,
        window_id: &str,
        managed_panes: &[String],
        director_pane: Option<&str>,
    ) -> Result<(), MultiplexerError>;

    fn require_pane_context(
        &self,
        pane: &str,
        session: &str,
        window_id: &str,
    ) -> Result<(), MultiplexerError> {
        if self.pane_context(pane)?.is_some_and(|actual| {
            actual.pane_id == pane && actual.session == session && actual.window_id == window_id
        }) {
            Ok(())
        } else {
            Err(MultiplexerError::new(format!(
                "pane {pane} is missing or has changed placement in window {window_id}"
            )))
        }
    }

    fn close_owned_pane(
        &self,
        pane: &str,
        session: &str,
        window_id: &str,
    ) -> Result<(), MultiplexerError> {
        match self.pane_context(pane)? {
            None => Ok(()),
            Some(actual)
                if actual.pane_id == pane
                    && actual.session == session
                    && actual.window_id == window_id =>
            {
                self.close_pane(pane)
            }
            Some(_) => Err(MultiplexerError::new(format!(
                "pane {pane} has changed placement in window {window_id}"
            ))),
        }
    }

    fn name(&self) -> &'static str {
        self.core().name
    }

    fn server(&self) -> &str {
        &self.core().server
    }

    fn ensure_available(&self) -> Result<(), MultiplexerError> {
        self.core().ensure_available()
    }

    fn validate_key_target(
        &self,
        placement: &crate::broker::Placement,
        deadline: crate::time::Deadline,
    ) -> Result<(), MultiplexerError> {
        check_deadline(deadline)?;
        let pane = placement
            .mux_pane_id
            .as_deref()
            .ok_or_else(|| MultiplexerError::new("press target has no pane"))?;
        self.check_key_target(pane, placement, deadline)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MuxBackend {
    Tmux,
    Herdr,
}

impl MuxBackend {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Tmux => "tmux",
            Self::Herdr => "herdr",
        }
    }

    pub(crate) fn parse(name: &str) -> Result<Self, MultiplexerError> {
        match name {
            "tmux" => Ok(Self::Tmux),
            "herdr" => Ok(Self::Herdr),
            other => Err(MultiplexerError::new(format!(
                "unsupported recorded multiplexer backend '{other}'"
            ))),
        }
    }

    /// The multiplexer that targets `server` on this backend explicitly.
    pub(crate) fn for_server(
        self,
        server: &str,
        runner: Rc<dyn CommandRunner>,
    ) -> Box<dyn Multiplexer> {
        match self {
            Self::Tmux => Box::new(TmuxMultiplexer::for_server(runner, server)),
            Self::Herdr => Box::new(HerdrMultiplexer::for_server(runner, server)),
        }
    }

    /// Auto-detects the backend from `HERDR_ENV` / `TMUX` (an empty value counts as unset);
    /// ambiguity and absence are hard errors.
    pub(crate) fn detect(env: &HashMap<String, String>) -> Result<Self, MultiplexerError> {
        let present = |name: &str| env.get(name).is_some_and(|value| !value.is_empty());
        match (present("HERDR_ENV"), present("TMUX")) {
            (true, true) => Err(MultiplexerError::new(
                "ambiguous multiplexer environment: both HERDR_ENV and TMUX are set; \
                 unset the one that does not belong to this session",
            )),
            (true, false) => Ok(Self::Herdr),
            (false, true) => Ok(Self::Tmux),
            (false, false) => Err(MultiplexerError::new(
                "no supported multiplexer detected: neither HERDR_ENV nor TMUX is set; \
                 run cafleet inside a tmux or herdr session",
            )),
        }
    }
}

/// The set caller-environment variables launch and doctor read; a
/// non-UTF-8 one fails with its name.
pub(crate) fn caller_env() -> Result<HashMap<String, String>, CafleetError> {
    let names = "TMUX TMUX_PANE HERDR_ENV HERDR_SESSION HERDR_SOCKET_PATH HERDR_PANE_ID";
    let set = |name: &str| Ok(crate::config::process_env(name)?.map(|value| (name.into(), value)));
    names
        .split(' ')
        .filter_map(|name| set(name).transpose())
        .collect()
}

/// The multiplexer that targets `server` on the recorded `backend` explicitly.
pub(crate) fn multiplexer_for_server(
    backend: &str,
    server: &str,
    runner: Rc<dyn CommandRunner>,
) -> Result<Box<dyn Multiplexer>, MultiplexerError> {
    Ok(MuxBackend::parse(backend)?.for_server(server, runner))
}

/// The caller's server on the detected backend.
pub(crate) fn caller_server(
    backend: MuxBackend,
    env: impl Fn(&str) -> Option<String>,
    runner: &dyn CommandRunner,
) -> Result<String, MultiplexerError> {
    let present = |name: &str| env(name).filter(|value| !value.is_empty());
    match backend {
        MuxBackend::Tmux => match present("TMUX") {
            Some(tmux) => Ok(tmux
                .rsplitn(3, ',')
                .last()
                .expect("rsplitn yields a first segment")
                .to_owned()),
            None => tmux_socket_reply(runner, &argv(DEFAULT_TMUX_SOCKET)),
        },
        MuxBackend::Herdr => {
            if let Some(session) = present("HERDR_SESSION") {
                return Ok(session);
            }
            match present("HERDR_SOCKET_PATH") {
                Some(socket) => herdr_session_for_socket(runner, &socket),
                None => Ok(DEFAULT_HERDR_SESSION.to_owned()),
            }
        }
    }
}

const DEFAULT_HERDR_SESSION: &str = "default";

/// `CommandRunner` passes the process environment to every child, so a stale `TMUX` would
/// select its server instead of the default one.
const DEFAULT_TMUX_SOCKET: &[&str] = &[
    "env",
    "-u",
    "TMUX",
    "tmux",
    "display-message",
    "-p",
    "#{socket_path}",
];

/// The default tmux server's socket path as `argv` prints it.
fn tmux_socket_reply(
    runner: &dyn CommandRunner,
    argv: &[String],
) -> Result<String, MultiplexerError> {
    let no_server = || {
        MultiplexerError::new(
            "no tmux server found; start cafleet launch from the intended Director pane",
        )
    };
    let socket = match runner.run(argv) {
        Ok(out) => out.trim().to_owned(),
        Err(RunError::Failed { .. }) => return Err(no_server()),
        Err(error) => return Err(map_run_error("tmux", argv, error)),
    };
    if socket.is_empty() {
        return Err(no_server());
    }
    Ok(socket)
}

fn herdr_session_for_socket(
    runner: &dyn CommandRunner,
    socket: &str,
) -> Result<String, MultiplexerError> {
    let argv = argv(&["herdr", "session", "list", "--json"]);
    let out = runner
        .run(&argv)
        .map_err(|error| map_run_error("herdr", &argv, error))?;
    let listing: serde_json::Value = serde_json::from_str(&out).map_err(|_| {
        MultiplexerError::new(format!(
            "herdr session list returned non-JSON output: {out:?}"
        ))
    })?;
    let sessions = listing["sessions"]
        .as_array()
        .ok_or_else(|| MultiplexerError::new("herdr session list missing 'sessions' field"))?;
    let Some(session) = sessions
        .iter()
        .find(|session| session["socket_path"].as_str() == Some(socket))
    else {
        return Ok(DEFAULT_HERDR_SESSION.to_owned());
    };
    session["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| MultiplexerError::new("herdr session list returned an invalid session name"))
}

const NAMED_KEYS: &[(&str, &str, &str)] = &[
    ("Space", "Space", "space"),
    ("Escape", "Escape", "esc"),
    ("Enter", "Enter", "enter"),
    ("Tab", "Tab", "tab"),
    ("Backspace", "BSpace", "backspace"),
    ("Up", "Up", "up"),
    ("Down", "Down", "down"),
    ("Left", "Left", "left"),
    ("Right", "Right", "right"),
];

#[derive(Debug)]
enum PressKey {
    Literal(u8),
    Named(&'static (&'static str, &'static str, &'static str)),
    Function(u8),
    Control(u8),
    ShiftTab,
}

#[derive(Debug)]
pub(crate) struct PressKeys(Vec<PressKey>);

impl PressKeys {
    pub(crate) fn parse(keys: &[String]) -> Result<Self, CafleetError> {
        if !(1..=64).contains(&keys.len()) {
            return Err(CafleetError::Usage(
                "press requires between 1 and 64 keys".into(),
            ));
        }
        let mut parsed = Vec::with_capacity(keys.len());
        for (index, token) in keys.iter().enumerate() {
            if token.len() > 32 {
                return Err(CafleetError::Usage(format!(
                    "press key at position {} exceeds 32 UTF-8 bytes",
                    index + 1
                )));
            }
            let key = if token.len() == 1 && (b'!'..=b'~').contains(&token.as_bytes()[0]) {
                Some(PressKey::Literal(token.as_bytes()[0]))
            } else if let Some(named) = NAMED_KEYS
                .iter()
                .find(|named| token.eq_ignore_ascii_case(named.0))
            {
                Some(PressKey::Named(named))
            } else if token.eq_ignore_ascii_case("Shift+Tab") {
                Some(PressKey::ShiftTab)
            } else if token.len() == 6
                && token
                    .get(..5)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Ctrl+"))
                && token.as_bytes()[5].is_ascii_alphabetic()
            {
                Some(PressKey::Control(token.as_bytes()[5].to_ascii_lowercase()))
            } else {
                (1..=12)
                    .find(|n| token.eq_ignore_ascii_case(&format!("F{n}")))
                    .map(PressKey::Function)
            };
            parsed.push(key.ok_or_else(|| {
                CafleetError::Usage(format!(
                    "invalid press key at position {}: {}",
                    index + 1,
                    serde_json::to_string(token).expect("strings serialize")
                ))
            })?);
        }
        Ok(Self(parsed))
    }

    pub(crate) fn canonical(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|key| match key {
                PressKey::Literal(byte) => char::from(*byte).to_string(),
                PressKey::Named(named) => named.0.into(),
                PressKey::Function(n) => format!("F{n}"),
                PressKey::Control(byte) => format!("Ctrl+{}", char::from(*byte)),
                PressKey::ShiftTab => "Shift+Tab".into(),
            })
            .collect()
    }

    pub(super) fn tmux_arguments(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|key| match key {
                PressKey::Literal(byte) => format!("0x{byte:02x}"),
                PressKey::Named(named) => named.1.into(),
                PressKey::Function(n) => format!("F{n}"),
                PressKey::Control(byte) => format!("C-{}", char::from(*byte)),
                PressKey::ShiftTab => "BTab".into(),
            })
            .collect()
    }

    pub(super) fn herdr_arguments(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|key| match key {
                PressKey::Literal(b'+') => "plus".into(),
                PressKey::Literal(b'-') => "minus".into(),
                PressKey::Literal(b';') => "semicolon".into(),
                PressKey::Literal(byte) => char::from(*byte).to_string(),
                PressKey::Named(named) => named.2.into(),
                PressKey::Function(n) => format!("f{n}"),
                PressKey::Control(byte) => format!("ctrl+{}", char::from(*byte)),
                PressKey::ShiftTab => "shift+tab".into(),
            })
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::{CommandRunner, Duration, HashMap, Rc, RunError};
    use std::cell::RefCell;
    use std::collections::VecDeque;

    #[derive(Default)]
    pub(crate) struct FakeRunner {
        binary: Option<String>,
        calls: RefCell<Vec<Vec<String>>>,
        pub(super) timeouts: RefCell<Vec<Duration>>,
        responses: RefCell<VecDeque<Result<String, RunError>>>,
    }

    impl FakeRunner {
        pub(crate) fn with_binary(name: &str) -> Rc<Self> {
            Rc::new(Self {
                binary: Some(name.into()),
                ..Self::default()
            })
        }

        pub(crate) fn without_binaries() -> Rc<Self> {
            Rc::default()
        }

        pub(crate) fn succeed(&self, calls: usize) {
            for _ in 0..calls {
                self.respond(Ok(String::new()));
            }
        }

        pub(crate) fn respond(&self, response: Result<String, RunError>) {
            self.responses.borrow_mut().push_back(response);
        }

        pub(crate) fn run_argvs(&self) -> Vec<Vec<String>> {
            self.calls.borrow().clone()
        }
    }

    impl CommandRunner for FakeRunner {
        fn binary_exists(&self, name: &str) -> bool {
            self.binary.as_deref() == Some(name)
        }

        fn run(&self, argv: &[String]) -> Result<String, RunError> {
            self.calls.borrow_mut().push(argv.to_vec());
            self.responses
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| panic!("unexpected process call: {argv:?}"))
        }

        fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError> {
            self.timeouts.borrow_mut().push(timeout);
            self.run(argv)
        }
    }

    pub(super) fn words(command: &str) -> Vec<String> {
        command
            .split_ascii_whitespace()
            .map(str::to_owned)
            .collect()
    }

    pub(crate) fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// A herdr success envelope wrapping `result`.
    pub(crate) fn herdr_envelope(result: serde_json::Value) -> String {
        serde_json::json!({"id": 1, "result": result, "type": "response"}).to_string()
    }

    /// A herdr error `stderr` body carrying `code`, for `RunError::Failed`.
    pub(crate) fn herdr_error_stderr(code: &str) -> String {
        serde_json::json!({"error": {"code": code, "message": "boom"}, "id": 1}).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::Placement;
    use crate::time::Deadline;
    use serde_json::json;
    use std::time::Instant;
    use test_support::{FakeRunner, env, herdr_envelope, herdr_error_stderr, words};

    #[test]
    fn press_preserves_key_order_and_requires_a_blank_acknowledgment() {
        let keys = PressKeys::parse(&words(
            "A a + - ; space ESCAPE Enter Tab backspace Up f12 CTRL+A Shift+Tab",
        ))
        .unwrap();
        let cases = [
            (
                "tmux",
                "%2",
                "tmux -S srv send-keys -t %2 0x41 0x61 0x2b 0x2d 0x3b Space Escape Enter Tab BSpace Up F12 C-a BTab",
            ),
            (
                "herdr",
                "w1:p2",
                "herdr --session srv pane send-keys w1:p2 A a plus minus semicolon space esc enter tab backspace up f12 ctrl+a shift+tab",
            ),
        ];
        for (backend, pane, expected) in cases {
            let runner = FakeRunner::with_binary(backend);
            let mux = multiplexer_for_server(backend, "srv", runner.clone()).unwrap();
            runner.respond(Ok(" \n\t".into()));
            mux.send_keys(pane, &keys, Deadline::new()).unwrap();
            runner.respond(Ok("unexpected".into()));
            let error = mux.send_keys(pane, &keys, Deadline::new()).unwrap_err();
            assert!(error.submission_started(), "{backend}");
            assert_eq!(
                runner.run_argvs(),
                [words(expected), words(expected)],
                "{backend}"
            );
        }
    }

    #[test]
    fn press_checks_count_and_utf8_bytes_through_the_last_key() {
        let count = "press requires between 1 and 64 keys";
        assert!(PressKeys::parse(&vec!["a".into(); 64]).is_ok());
        let cases = [
            ("empty", vec![], count),
            ("overflow", vec!["a".into(); 65], count),
            (
                "bytes",
                vec!["a".into(), "é".repeat(17)],
                "press key at position 2 exceeds 32 UTF-8 bytes",
            ),
            (
                "invalid tail",
                words("Enter F13"),
                "invalid press key at position 2: \"F13\"",
            ),
        ];
        for (name, tokens, expected) in cases {
            let error = PressKeys::parse(&tokens).unwrap_err();
            assert!(
                matches!(error, CafleetError::Usage(message) if message == expected),
                "{name}"
            );
        }
    }

    #[test]
    fn press_requires_one_matching_pane_on_the_recorded_server() {
        let pane = json!({"workspace_id":"main","tab_id":"@1","pane_id":"w1:p2"});
        let list = |panes: &[&serde_json::Value]| herdr_envelope(json!({"panes":panes}));
        let mut moved = pane.clone();
        moved["tab_id"] = json!("@2");
        let cases = [
            ("tmux", "%2|@1|main".into(), true),
            ("tmux", "%2|@2|main".into(), false),
            ("tmux", "%2|@1".into(), false),
            ("herdr", list(&[&pane]), true),
            ("herdr", list(&[&pane, &pane]), false),
            ("herdr", list(&[&moved]), false),
        ];
        for (backend, reply, valid) in cases {
            let runner = FakeRunner::with_binary(backend);
            let mux = multiplexer_for_server(backend, "srv", runner.clone()).unwrap();
            let placement = Placement {
                column_side: layout::ColumnSide::Left,
                backend: backend.into(),
                mux_session: "main".into(),
                mux_window_id: Some("@1".into()),
                mux_window_name: Some("main".into()),
                window_ordinal: 0,
                mux_pane_id: Some(if backend == "tmux" { "%2" } else { "w1:p2" }.into()),
                coding_agent: "codex".into(),
                created_at: "2026-10-27T10:33:00+00:00".into(),
                mux_server: "srv".into(),
            };
            runner.respond(Ok(reply.clone()));
            let result = mux.validate_key_target(&placement, Deadline::new());
            if valid {
                result.unwrap();
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    PLACEMENT_MISMATCH,
                    "{reply}"
                );
            }
            let command = if backend == "tmux" {
                "tmux -S srv display-message -p -t %2 #{pane_id}|#{window_id}|#{session_name}"
            } else {
                "herdr --session srv pane list"
            };
            assert_eq!(runner.run_argvs(), [words(command)], "{reply}");
        }
    }

    #[test]
    fn pane_context_distinguishes_recorded_and_missing_targets() {
        let pane = json!({"workspace_id":"main","tab_id":"@1","pane_id":"w1:p2"});
        let cases = [
            (
                "tmux",
                "%2",
                "main|@1|%2".to_owned(),
                Ok("||".into()),
                "tmux -S srv display-message -p -t %2 #{session_name}|#{window_id}|#{pane_id}",
            ),
            (
                "herdr",
                "w1:p2",
                herdr_envelope(json!({"pane":pane})),
                Err(RunError::Failed {
                    stderr: herdr_error_stderr("pane_not_found"),
                }),
                "herdr --session srv pane current --pane w1:p2",
            ),
        ];
        for (backend, id, reply, missing, command) in cases {
            let runner = FakeRunner::with_binary(backend);
            let mux = multiplexer_for_server(backend, "srv", runner.clone()).unwrap();
            runner.respond(Ok(reply));
            runner.respond(missing);
            let expected = MultiplexerContext {
                session: "main".into(),
                window_id: "@1".into(),
                pane_id: id.into(),
            };
            assert_eq!(mux.pane_context(id).unwrap(), Some(expected), "{backend}");
            assert_eq!(mux.pane_context(id).unwrap(), None, "{backend}");
            assert_eq!(
                runner.run_argvs(),
                [words(command), words(command)],
                "{backend}"
            );
        }
    }

    #[test]
    fn bounded_commands_use_the_shorter_of_timeout_and_remaining_time() {
        let runner = FakeRunner::without_binaries();
        runner.succeed(2);
        let limit = Duration::from_secs(20);
        let deadline = Deadline::until(Instant::now() + limit);
        let bounded = DeadlineRunner::wrap(runner.clone(), deadline);
        let short = Duration::from_millis(500);
        bounded.run_for(&[], Duration::from_secs(30)).unwrap();
        bounded.run_for(&[], short).unwrap();
        let recorded = runner.timeouts.borrow();
        assert!(recorded[0] >= deadline.remaining().unwrap() && recorded[0] <= limit);
        assert_eq!(recorded[1], short);
    }

    #[test]
    fn expired_deadlines_start_no_native_command_or_optional_layout_restore() {
        let runner = test_support::FakeRunner::without_binaries();
        let mux = HerdrMultiplexer::for_server(runner.clone(), "srv")
            .bounded(crate::time::Deadline::until(std::time::Instant::now()));
        assert!(mux.close_pane("w1:p2").is_err());
        assert!(
            mux.restore_after_close("w1:t1", &words("w1:p1"), None)
                .is_err()
        );
        assert!(runner.run_argvs().is_empty());
    }

    #[test]
    fn detection_requires_one_nonempty_backend_variable() {
        let vars = env(&[("TMUX", "s"), ("HERDR_ENV", "1")]);
        assert!(MuxBackend::detect(&vars).is_err());
        assert!(MuxBackend::detect(&env(&[("TMUX", "")])).is_err());
        assert_eq!(
            MuxBackend::detect(&env(&[("HERDR_ENV", "1")])).unwrap(),
            MuxBackend::Herdr
        );
    }

    #[test]
    fn default_tmux_discovery_clears_the_inherited_socket() {
        let runner = FakeRunner::with_binary("tmux");
        runner.respond(Ok("/socket\n".into()));
        let server = caller_server(MuxBackend::Tmux, |_| None, runner.as_ref()).unwrap();
        assert_eq!(server, "/socket");
        assert_eq!(
            runner.run_argvs(),
            [words("env -u TMUX tmux display-message -p #{socket_path}")]
        );
    }

    #[test]
    fn herdr_prefers_a_named_session_then_a_matching_socket_then_default() {
        let runner = FakeRunner::with_binary("herdr");
        let resolve = |vars: HashMap<String, String>| {
            caller_server(
                MuxBackend::Herdr,
                |key| vars.get(key).cloned(),
                runner.as_ref(),
            )
            .unwrap()
        };
        let mut vars = env(&[("HERDR_SESSION", "work"), ("HERDR_SOCKET_PATH", "/s")]);
        assert_eq!(resolve(vars.clone()), "work");
        vars.remove("HERDR_SESSION");
        runner.respond(Ok(
            json!({"sessions":[{"name":"other","socket_path":"/s"}]}).to_string(),
        ));
        assert_eq!(resolve(vars), "other");
        assert_eq!(resolve(HashMap::new()), "default");
        assert_eq!(runner.run_argvs(), [words("herdr session list --json")]);
    }

    #[test]
    fn herdr_defaults_only_when_the_socket_is_unmatched() {
        let runner = FakeRunner::with_binary("herdr");
        for name in [json!(null), json!(17), json!(""), json!(" \t")] {
            let listing = json!({"sessions":[{"name":name,"socket_path":"/s"}]});
            runner.respond(Ok(listing.to_string()));
            assert!(
                herdr_session_for_socket(runner.as_ref(), "/s").is_err(),
                "{name}"
            );
            runner.respond(Ok(listing.to_string()));
            assert_eq!(
                herdr_session_for_socket(runner.as_ref(), "/other").unwrap(),
                "default",
                "{name}"
            );
        }
    }
}
