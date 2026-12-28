mod claude;
mod codex;
pub(crate) mod detector;
mod dispatch;
pub(crate) mod geometry;
mod native_match;
mod native_plan;
mod opencode;
pub(crate) mod terminal;

pub(crate) use crate::coding_agent::claude::auto_check_marker_erased;
pub(crate) use crate::coding_agent::detector::AnswerMatch;
pub(crate) use crate::coding_agent::detector::Detector;
pub(crate) use crate::coding_agent::detector::MatchEvidence;
pub(crate) use crate::coding_agent::detector::ObservationKind;
pub(crate) use crate::coding_agent::detector::ScreenObservation;
pub(crate) use crate::coding_agent::detector::SemanticFingerprint;
pub(crate) use crate::coding_agent::terminal::AnswerPlan;
pub(crate) use crate::coding_agent::terminal::AnswerStage;
pub(crate) use crate::coding_agent::terminal::ComposerOperation;
pub(crate) use crate::coding_agent::terminal::StageGate;
use crate::config::EnvLookup;
use crate::error::CafleetError;
use clap::ValueEnum;
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

pub(crate) trait SpawnProbe {
    fn resolve_binary(&self, name: &str) -> Option<PathBuf>;
    fn home_dir(&self) -> Result<PathBuf, CafleetError>;
    fn env_var(&self, name: &str) -> Result<Option<String>, CafleetError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, serde::Deserialize)]
#[value(rename_all = "lower")]
#[serde(rename_all = "lowercase")]
pub(crate) enum CodingAgent {
    Claude,
    Codex,
    Opencode,
}

impl CodingAgent {
    pub(crate) fn all() -> &'static [Self] {
        Self::value_variants()
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }

    pub(crate) fn permission_opening_matches_live(self, opening: &str, live: &str) -> bool {
        opening == live
            || (self == Self::Opencode && opencode::equivalent_permission_layouts(opening, live))
    }

    pub(crate) fn config_variable(self) -> &'static str {
        match self {
            Self::Claude => "CLAUDE_CONFIG_DIR",
            Self::Codex => "CODEX_HOME",
            Self::Opencode => "OPENCODE_CONFIG_DIR",
        }
    }

    pub(crate) fn config_dir(
        self,
        env: EnvLookup<'_>,
        home: &Path,
    ) -> Result<PathBuf, CafleetError> {
        let default = match self {
            Self::Claude => home.join(".claude"),
            Self::Codex => home.join(".codex"),
            Self::Opencode => crate::config::opencode_skills_base(home),
        };
        crate::config::resolve(self.config_variable(), env, default)
    }

    pub(crate) fn forwarded_config(
        self,
        env: EnvLookup<'_>,
    ) -> Result<Option<(String, String)>, CafleetError> {
        env(self.config_variable())?
            .map(|value| {
                crate::config::require_absolute(self.config_variable(), &value)?;
                Ok((self.config_variable().to_owned(), value))
            })
            .transpose()
    }

    pub(crate) fn required_preset(self, config: &Path, mode: &str) -> Option<PathBuf> {
        (self == Self::Opencode).then(|| config.join(format!("agents/{mode}.md")))
    }

    pub(crate) fn validate_model(self, model: Option<&str>) -> Result<(), CafleetError> {
        if self == Self::Opencode
            && let Some(model) = model
            && !model
                .split_once('/')
                .is_some_and(|(provider, id)| !provider.is_empty() && !id.is_empty())
        {
            return Err(CafleetError::Usage(format!(
                "--model for the opencode backend must be '<provider-id>/<model-id>' (got '{model}')."
            )));
        }
        Ok(())
    }

    pub(crate) fn validate_effort(self, effort: Option<&str>) -> Result<(), CafleetError> {
        let Some(effort) = effort else { return Ok(()) };
        let choices = match self {
            Self::Claude => &["low", "medium", "high", "xhigh", "max"][..],
            Self::Codex => &["minimal", "low", "medium", "high", "xhigh"][..],
            Self::Opencode => {
                return Err(CafleetError::Usage(
                    "opencode does not support reasoning effort.".into(),
                ));
            }
        };
        if choices.contains(&effort) {
            Ok(())
        } else {
            Err(CafleetError::Usage(format!(
                "--effort for the {} backend must be one of {} (got '{effort}').",
                self.name(),
                choices.join(", ")
            )))
        }
    }

    pub(crate) fn ensure_available(
        self,
        probe: &dyn SpawnProbe,
        mode: &str,
    ) -> Result<PathBuf, CafleetError> {
        let config = self.config_dir(&|name| probe.env_var(name), &probe.home_dir()?)?;
        let executable = probe.resolve_binary(self.name()).ok_or_else(|| {
            CafleetError::App(format!("binary {} not found on PATH", self.name()))
        })?;
        if let Some(preset) = self.required_preset(&config, mode) {
            std::fs::read(&preset).map_err(|error| CafleetError::App(format!(
                "cannot read opencode agent preset at {}: {error}; run 'cafleet setup --coding-agent opencode' first", preset.display()
            )))?;
        }
        Ok(executable)
    }

    pub(crate) fn launch_argv(
        self,
        executable: &Path,
        prompt: &str,
        display_name: &str,
        model: Option<&str>,
        effort: Option<&str>,
        policy: &LaunchPolicySelection,
    ) -> Result<Vec<String>, CafleetError> {
        let program = executable
            .to_str()
            .filter(|_| executable.is_absolute())
            .ok_or_else(|| {
                CafleetError::App(format!(
                    "native executable must be an absolute UTF-8 path (got {})",
                    executable.display()
                ))
            })?;
        let mut argv =
            self.build_spawn_argv_with_policy(prompt, display_name, model, effort, policy)?;
        argv[0] = program.into();
        Ok(argv)
    }
}

/// A long-lived backend server whose tool commands carry the environment of the pane that
/// started it, not of the session they serve.
pub(crate) struct SharedServerSignature {
    /// Final path components that name the server's program token.
    pub(crate) programs: &'static [&'static str],
    /// Tokens that appear, contiguously and in order, after the program token.
    pub(crate) subcommand: &'static [&'static str],
}

impl SharedServerSignature {
    pub(crate) fn label(&self, agent: CodingAgent) -> String {
        std::iter::once(agent.name())
            .chain(self.subcommand.iter().copied())
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub(crate) fn matches(&self, argv: &[String]) -> bool {
        argv.iter().enumerate().any(|(index, token)| {
            let program = token
                .rsplit('/')
                .next()
                .expect("rsplit yields a last segment");
            self.programs.contains(&program)
                && argv[index + 1..]
                    .windows(self.subcommand.len())
                    .any(|run| run.iter().eq(self.subcommand.iter()))
        })
    }
}

const CODEX_SHARED_SERVERS: &[SharedServerSignature] = &[SharedServerSignature {
    programs: &["codex"],
    subcommand: &["app-server"],
}];

impl CodingAgent {
    pub(crate) fn shared_server_signatures(self) -> &'static [SharedServerSignature] {
        match self {
            Self::Codex => CODEX_SHARED_SERVERS,
            Self::Claude | Self::Opencode => &[],
        }
    }
}

pub(crate) fn coding_agent(name: &str) -> Option<CodingAgent> {
    CodingAgent::all()
        .iter()
        .copied()
        .find(|agent| agent.name() == name)
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LaunchPolicySelection {
    requested_mode: Option<String>,
    resolved_mode: &'static str,
    permission_argv: Vec<String>,
}

impl LaunchPolicySelection {
    pub(crate) fn requested_mode(&self) -> Option<&str> {
        self.requested_mode.as_deref()
    }
    pub(crate) fn resolved_mode(&self) -> &'static str {
        self.resolved_mode
    }
    pub(crate) fn permission_argv(&self) -> &[String] {
        &self.permission_argv
    }
}
impl CodingAgent {
    fn default_policy(self) -> &'static str {
        match self {
            Self::Claude => "auto",
            Self::Codex => "approve-for-me",
            Self::Opencode => "cafleet-ask",
        }
    }
    pub(crate) fn permission_mode_help() -> String {
        let catalog = Self::all()
            .iter()
            .map(|agent| {
                format!(
                    "{}: {} (default {})",
                    agent.name(),
                    agent.policy_choices().join(", "),
                    agent.default_policy()
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!("Launch-only native permission policy for the resolved backend — {catalog}")
    }
    pub(crate) fn policy_choices(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[
                "default",
                "manual",
                "dontAsk",
                "acceptEdits",
                "auto",
                "bypassPermissions",
                "plan",
            ],
            Self::Codex => &["on-request", "never", "approve-for-me"],
            Self::Opencode => &["cafleet", "cafleet-ask"],
        }
    }
    fn permission_arguments(self, mode: &str) -> Vec<String> {
        match self {
            Self::Claude => vec!["--permission-mode".into(), mode.into()],
            Self::Codex if mode == "approve-for-me" => vec!["--approve-for-me".into()],
            Self::Codex => vec![
                "--ask-for-approval".into(),
                mode.into(),
                "--sandbox".into(),
                "workspace-write".into(),
            ],
            Self::Opencode => vec!["--agent".into(), mode.into()],
        }
    }
    pub(crate) fn resolve_policy(
        self,
        requested: Option<&str>,
    ) -> Result<LaunchPolicySelection, CafleetError> {
        let choices = self.policy_choices();
        let mode = match requested {
            Some(value) => choices
                .iter()
                .copied()
                .find(|choice| *choice == value)
                .ok_or_else(|| {
                    CafleetError::Usage(format!(
                        "--permission-mode for {} must be one of {} (got '{value}')",
                        self.name(),
                        choices.join(", ")
                    ))
                })?,
            None => self.default_policy(),
        };
        Ok(LaunchPolicySelection {
            requested_mode: requested.map(str::to_owned),
            resolved_mode: mode,
            permission_argv: self.permission_arguments(mode),
        })
    }
    pub(crate) fn build_spawn_argv_with_policy(
        self,
        prompt: &str,
        display_name: &str,
        model: Option<&str>,
        effort: Option<&str>,
        policy: &LaunchPolicySelection,
    ) -> Result<Vec<String>, CafleetError> {
        assert!(
            self.validate_model(model).is_ok() && self.validate_effort(effort).is_ok(),
            "member create validates model and effort before argv construction"
        );
        let mut argv = vec![self.name().into()];
        argv.extend(
            self.native_argv_prefix()
                .iter()
                .map(|arg| (*arg).to_owned()),
        );
        argv.extend_from_slice(policy.permission_argv());
        if self == Self::Claude {
            argv.extend([
                "--prompt-suggestions".into(),
                "false".into(),
                "--allowedTools".into(),
                "Bash(cafleet message *)".into(),
                "--name".into(),
                display_name.into(),
            ]);
        }
        if let Some(model) = model {
            argv.extend(["--model".into(), model.into()]);
        }
        if let Some(effort) = effort {
            match self {
                Self::Claude => argv.extend(["--effort".into(), effort.into()]),
                Self::Codex => argv.push(format!("--config=model_reasoning_effort={effort}")),
                Self::Opencode => unreachable!("effort validated before argv construction"),
            }
        }
        match self {
            Self::Opencode => argv.push("--prompt".into()),
            Self::Claude | Self::Codex => {}
        }
        argv.push(prompt.into());
        Ok(argv)
    }
}

impl CodingAgent {
    pub(crate) fn spawn_permission_argv<'a>(
        self,
        argv: &'a [String],
        policy: &LaunchPolicySelection,
    ) -> Result<&'a [String], CafleetError> {
        let invalid = || {
            CafleetError::App(
                "native spawn argv does not match the registered permission policy".into(),
            )
        };
        let start = 1 + self.native_argv_prefix().len();
        let end = start + policy.permission_argv().len();
        let permission_argv = argv.get(start..end).ok_or_else(invalid)?;
        if permission_argv != policy.permission_argv() {
            return Err(invalid());
        }
        let flag_prompt = usize::from(self == Self::Opencode);
        let baseline = self.build_spawn_argv_with_policy("", "", None, None, policy)?;
        let name_index = (self == Self::Claude).then(|| {
            baseline
                .iter()
                .position(|value| value == "--name")
                .expect("Claude name option")
                + 1
        });
        let display_name = match name_index {
            Some(index) => argv.get(index).ok_or_else(invalid)?.as_str(),
            None => "",
        };
        let mut cursor = baseline.len() - 1 - flag_prompt;
        let model = if argv.get(cursor).is_some_and(|arg| arg == "--model") {
            let value = argv.get(cursor + 1).ok_or_else(invalid)?;
            cursor += 2;
            Some(value.as_str())
        } else {
            None
        };
        let effort = if let Some(arg) = argv.get(cursor) {
            match self {
                Self::Claude if arg == "--effort" => {
                    let value = argv.get(cursor + 1).ok_or_else(invalid)?;
                    cursor += 2;
                    Some(value.as_str())
                }
                Self::Codex => {
                    let value = arg.strip_prefix("--config=model_reasoning_effort=");
                    if value.is_some() {
                        cursor += 1;
                    }
                    value
                }
                _ => None,
            }
        } else {
            None
        };
        let tail = argv.get(cursor..).ok_or_else(invalid)?;
        let prompt = match (self, tail) {
            (_, []) => None,
            (Self::Opencode, [flag, prompt]) if flag == "--prompt" && !prompt.starts_with('-') => {
                Some(prompt.as_str())
            }
            (Self::Claude | Self::Codex, [prompt]) if !prompt.starts_with('-') => {
                Some(prompt.as_str())
            }
            _ => return Err(invalid()),
        };
        self.validate_model(model).map_err(|_| invalid())?;
        self.validate_effort(effort).map_err(|_| invalid())?;
        let mut expected = self.build_spawn_argv_with_policy(
            prompt.unwrap_or(""),
            display_name,
            model,
            effort,
            policy,
        )?;
        if prompt.is_none() {
            expected.truncate(expected.len() - 1 - flag_prompt);
        }
        if argv.len() != expected.len() || argv.get(1..) != expected.get(1..) {
            return Err(invalid());
        }
        Ok(permission_argv)
    }
}

const OUTPUT_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct NativeVersion(semver::Version);

impl TryFrom<String> for NativeVersion {
    type Error = &'static str;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text).ok_or("canonical SemVer version required")
    }
}

impl NativeVersion {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        semver::Version::parse(text).ok().map(Self)
    }
}

pub(crate) struct NativeLaunchIdentity {
    pub(crate) native_version: Option<String>,
    pub(crate) warning: Option<String>,
}

pub(crate) fn native_launch_identity(
    backend: CodingAgent,
    probe: Result<String, CafleetError>,
) -> NativeLaunchIdentity {
    match probe {
        Ok(version) => NativeLaunchIdentity {
            native_version: Some(version),
            warning: None,
        },
        Err(cause) => NativeLaunchIdentity {
            native_version: None,
            warning: Some(format!(
                "Warning: native version unavailable for {}: {}.",
                backend.name(),
                cause.message()
            )),
        },
    }
}

pub(crate) use crate::runtime::system::BoundedOutput;

/// Runs a native command with null stdin and bounded output, returning its
/// UTF-8 stdout or the failure detail that callers prefix with the command.
fn run_bounded(
    executable: &Path,
    args: &[&str],
    environment: &[(&str, &Path)],
    deadline: Instant,
) -> Result<String, String> {
    let BoundedOutput {
        status,
        stdout,
        stderr,
    } = run_bounded_output(executable, args, environment, deadline)?;
    if !status.success() {
        let first = String::from_utf8_lossy(&stderr)
            .lines()
            .next()
            .map(str::to_owned);
        return Err(match first {
            Some(line) if !line.trim().is_empty() => format!("exited with {status}: {line}"),
            _ => format!("exited with {status}"),
        });
    }
    String::from_utf8(stdout).map_err(|_| "printed non-UTF-8 output".to_owned())
}

/// Runs a native command like [`run_bounded`] and returns its exit status and
/// both output streams; only a start failure or the deadline is an error.
pub(crate) fn run_bounded_output(
    executable: &Path,
    args: &[&str],
    environment: &[(&str, &Path)],
    deadline: Instant,
) -> Result<BoundedOutput, String> {
    use crate::runtime::system::BoundedFailure;
    crate::runtime::system::run_until_exit(executable, args, environment, deadline, OUTPUT_BYTES)
        .map_err(|failure| match failure {
            BoundedFailure::NotStarted(cause) => format!("could not start: {cause}"),
            BoundedFailure::Deadline { exited: false } => {
                "did not finish within its deadline".into()
            }
            BoundedFailure::Deadline { exited: true } => {
                "output did not close within its deadline".into()
            }
            BoundedFailure::Io(cause) => format!("output could not be read: {cause}"),
        })
}

impl CodingAgent {
    pub(crate) fn native_argv_prefix(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[],
            Self::Codex => &["--no-daemon"],
            Self::Opencode => &["mini", "--standalone"],
        }
    }

    pub(crate) fn probe_native_version(
        self,
        executable: &Path,
        deadline: Instant,
    ) -> Result<String, CafleetError> {
        let fail =
            |detail: String| CafleetError::App(format!("{} --version {detail}", self.name()));
        let text = run_bounded(executable, &["--version"], &[], deadline).map_err(fail)?;
        let first = text
            .lines()
            .next()
            .ok_or_else(|| fail("printed no output".into()))?;
        version_token(first)
            .map(str::to_owned)
            .map_err(|cause| fail(cause.into()))
    }
}

pub(crate) fn version_token(line: &str) -> Result<&str, &'static str> {
    let tokens = line
        .split_whitespace()
        .map(|token| token.strip_prefix('v').unwrap_or(token))
        .filter(|token| NativeVersion::parse(token).is_some())
        .collect::<Vec<_>>();
    match tokens.as_slice() {
        [version] => Ok(version),
        [] => Err("printed no version token"),
        _ => Err("printed several version tokens"),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::native_match::{Bounds, FocusStyle, NativeMatch, ScreenLines, native_pattern};
    use super::{CodingAgent, ComposerOperation, native_plan};
    use crate::broker::runtime::{InteractionClass, PermissionDecision};
    use crate::coding_agent::detector::ObservationKind;
    use crate::coding_agent::geometry::{ComposerGeometry, ReservedRows, TextWindow};
    use crate::coding_agent::terminal::{
        AnswerKey, AnswerPlan, ChoiceScope, ComposerPlan, CursorRule, LiteralFraming,
        ScreenSelector, StageGate, TextWrap,
    };
    use crate::runtime::ScreenSnapshot;

    pub(crate) const SYNTHETIC_VERSION: &str = "0.0.1-synthetic";
    pub(crate) const RULE: &str = "synthetic-permission";
    const SYNTHETIC_EMPTY_RULE: &str = "synthetic-composer_empty";
    pub(crate) const SYNTHETIC_TEXT_RULE: &str = "synthetic-composer-text";
    const GATED_RULE: &str = "synthetic-gated";
    const GATED_REASON_RULE: &str = "synthetic-reason";
    const QUESTION_RULE: &str = "synthetic-question";
    const QUESTION_DECLINE_PLAN: &str = "synthetic-question-decline";
    const QUESTION_LATER_PLAN: &str = "synthetic-question-later";
    const ALTERNATE_RULE: &str = "inspection-alternate-request";

    const SYNTHETIC_INLINE_SCALARS: usize = 30;

    pub(crate) type ComposerPainter = Box<dyn Fn(&str) -> Vec<u8>>;

    pub(crate) fn synthetic_composer_line(typed: &str) -> String {
        let shown = if typed.chars().count() > SYNTHETIC_INLINE_SCALARS {
            format!("[Typed {} chars]", typed.chars().count())
        } else {
            typed.to_owned()
        };
        format!("Synthetic input: {shown}")
    }

    pub(crate) fn synthetic_composer_echo(typed: &str) -> Vec<u8> {
        let line = synthetic_composer_line(typed);
        format!("\x1b[23;1H\x1b[2K{line}\r\n\x1b[2KState end").into_bytes()
    }

    pub(crate) fn inspection_fixture_form(operation: &str, focus: &str) -> Vec<u8> {
        format!("\x1b[2J\x1b[19;1HSynthetic permission request\r\nOperation: {operation}\r\n> Allow once\r\n  Deny once\r\nRequest form: {focus}\r\nSelection: ").into_bytes()
    }

    pub(crate) fn gated_fixture_form(operation: &str, focused: &str) -> Vec<u8> {
        let label = match focused {
            "allow" => "Allow once",
            "deny" => "Deny once",
            "always" => "Always allow",
            _ => panic!("unexpected synthetic focus {focused}"),
        };
        let highlight = format!("\x1b[48;2;250;178;131m{label}\x1b[0m");
        let row = "  Allow once   Always allow   Deny once".replace(label, &highlight);
        format!("\x1b[0m\x1b[2J\x1b[19;1HSynthetic gated request\r\nOperation: {operation}\r\n\x1b[K{row}\x1b[0m\r\nSelection: ").into_bytes()
    }

    pub(crate) fn gated_reason_dialog(reason: Option<&str>) -> Vec<u8> {
        let reason = reason.unwrap_or("(empty)");
        format!(
            "\x1b[0m\x1b[2J\x1b[19;1HSynthetic reject reason\r\nReason: {reason}\r\nConfirm: enter"
        )
        .into_bytes()
    }

    pub(crate) fn question_fixture_form(focused: &[&str]) -> Vec<u8> {
        let marker = |choice| if focused.contains(&choice) { ">" } else { " " };
        format!(
            "\x1b[0m\x1b[2J\x1b[19;1HSynthetic question?\r\n{} Accept the change\r\n{} Keep current\r\n{} Ask later\r\nQuestion end",
            marker("accept"), marker("decline"), marker("later")
        )
        .into_bytes()
    }

    #[derive(Clone, Default)]
    pub(crate) struct BehaviorOverride {
        pub(crate) permission: Option<PermissionScenario>,
        pub(crate) composer: Option<ComposerCase>,
    }

    #[derive(Clone, Copy)]
    pub(crate) enum PermissionScenario {
        RequestOnly,
        Inspection,
        InspectionShortFinal,
        Gated,
        Question,
        QuestionWithPermissionLayout,
        VariableChoices,
    }

    #[derive(Clone)]
    pub(crate) struct ComposerCase {
        pub(crate) geometry: ComposerGeometry,
        pub(crate) prompt: SubmissionCase,
        pub(crate) exec: SubmissionCase,
    }

    #[derive(Clone)]
    pub(crate) struct SubmissionCase {
        pub(crate) submit: Vec<u8>,
        pub(crate) framing: LiteralFraming,
        pub(crate) plain_limit: Option<PlainLimitCase>,
    }

    #[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum PlainLimitCase {
        Bytes(u64),
        Scalars(u64),
    }

    impl Default for SubmissionCase {
        fn default() -> Self {
            Self {
                submit: vec![b'\r'],
                framing: LiteralFraming::Plain,
                plain_limit: None,
            }
        }
    }

    impl Default for ComposerCase {
        fn default() -> Self {
            Self {
                geometry: ComposerGeometry {
                    margin_columns: 0,
                    first_row_margin_columns: 0,
                    text_window: TextWindow::Fraction {
                        fraction: 1.0,
                        offset: 0,
                        min: 2,
                    },
                    reserved_rows: ReservedRows::Fixed(0),
                    transient_rows: 0,
                    wrap_slack_rows: 0,
                    carried_space: false,
                    fit_wrap: TextWrap::Char,
                    collapsed_paste: None,
                    min_rows: 2,
                    min_columns: 18,
                },
                prompt: SubmissionCase::default(),
                exec: SubmissionCase::default(),
            }
        }
    }

    impl BehaviorOverride {
        pub(crate) fn permission(permission: PermissionScenario) -> Self {
            Self {
                permission: Some(permission),
                composer: None,
            }
        }

        pub(crate) fn composer(composer: ComposerCase) -> Self {
            Self {
                permission: None,
                composer: Some(composer),
            }
        }

        pub(crate) fn composer_plan(&self, operation: ComposerOperation) -> Option<ComposerPlan> {
            let composer = self.composer.as_ref()?;
            let case = match operation {
                ComposerOperation::Prompt => &composer.prompt,
                ComposerOperation::Exec => &composer.exec,
            };
            assert!((1..=32).contains(&case.submit.len()));
            let plain_literal_limit = case.plain_limit.map(|limit| match limit {
                PlainLimitCase::Bytes(max) => native_plan::bytes(max),
                PlainLimitCase::Scalars(max) => native_plan::scalars(max),
            });
            Some(ComposerPlan {
                operation,
                submit: case.submit.clone(),
                literal_framing: case.framing,
                plain_literal_limit,
            })
        }

        pub(crate) fn composer_minimum(&self) -> Option<(u16, u16)> {
            self.composer
                .as_ref()
                .map(|composer| (composer.geometry.min_rows, composer.geometry.min_columns))
        }

        pub(super) fn interactions(
            &self,
            screen: &ScreenSnapshot,
        ) -> crate::error::Result<Vec<NativeMatch>> {
            use PermissionScenario::*;

            let Some(scenario) = self.permission else {
                return Ok(Vec::new());
            };
            let lines = ScreenLines::new(screen, None)?;
            let mut found = Vec::new();
            let form = |id, focus| permission_form(&lines, id, focus, scenario);
            match scenario {
                Gated => {
                    let focus = native_pattern!("^  Allow once   Always allow   Deny once$");
                    found.extend(form(GATED_RULE, focus));
                    found.extend(gated_continuation(&lines));
                }
                Inspection | InspectionShortFinal => {
                    let standard = native_pattern!("^Request form: (?P<focus>synthetic-only)$");
                    let alternate = native_pattern!("^Request form: (?P<focus>synthetic-alt)$");
                    found.extend(form(RULE, standard));
                    found.extend(form(ALTERNATE_RULE, alternate));
                }
                _ => {
                    found.extend(form(
                        RULE,
                        native_pattern!("^Request form: synthetic-only$"),
                    ));
                    if matches!(scenario, Question) {
                        found.extend(question_form(&lines));
                    }
                }
            }
            Ok(found)
        }

        pub(super) fn empty_matches(
            &self,
            screen: &ScreenSnapshot,
        ) -> crate::error::Result<Vec<NativeMatch>> {
            if self.composer.is_none() {
                return Ok(Vec::new());
            }
            let lines = ScreenLines::new(screen, None)?;
            let start = native_pattern!("^Synthetic state$");
            let mut bounds = form_bounds(start, native_pattern!("^State end$"), 8);
            bounds.cursor = CursorRule::AtEnd;
            let found = lines.composer(bounds, None, false, |region| {
                region.line(start)?;
                let kind = ObservationKind::ComposerEmpty;
                Some(NativeMatch::new(SYNTHETIC_EMPTY_RULE, 50, kind, region))
            });
            Ok(found.into_iter().collect())
        }

        pub(super) fn answer_plans(&self, backend: CodingAgent, request: &str) -> Vec<AnswerPlan> {
            use PermissionScenario::*;
            use StageGate::{Focus, Screen};

            let inspection = |name, decision, choice, byte| {
                let mut plan = native_plan::answer(
                    backend,
                    request,
                    name,
                    AnswerKey::Decision(decision),
                    choice,
                    ChoiceScope::SingleRequest,
                    &[(byte, None), (b'\r', None)],
                );
                plan.focus_matcher_id = "form".into();
                plan
            };
            let allow =
                |name, byte| inspection(name, PermissionDecision::Allow, "allow-once", byte);
            match (self.permission, request) {
                (Some(scenario @ (Inspection | InspectionShortFinal)), RULE) => {
                    let mut yes = allow("inspection-allow-plan", b'y');
                    if matches!(scenario, InspectionShortFinal) {
                        yes.stages[1].bytes = b"ok".to_vec();
                    }
                    let no = inspection(
                        "inspection-deny-plan",
                        PermissionDecision::Deny,
                        "deny-once",
                        b'n',
                    );
                    vec![yes, no]
                }
                (Some(Inspection | InspectionShortFinal), ALTERNATE_RULE) => {
                    vec![allow("inspection-alternate-allow", b'a')]
                }
                (Some(Gated), GATED_RULE) => native_plan::decision_answers(
                    backend,
                    request,
                    (
                        "synthetic-gated-allow",
                        &[(b'\r', Some(Focus("allow-once".into())))],
                    ),
                    (
                        "synthetic-gated-deny",
                        &[
                            (b'h', Some(Focus("allow-once".into()))),
                            (b'\r', Some(Focus("deny-once".into()))),
                            (b'\r', Some(Screen(GATED_REASON_RULE.into()))),
                        ],
                    ),
                )
                .to_vec(),
                (Some(Question), RULE) => vec![allow("synthetic-question-profile-allow", b'y')],
                (Some(Question), QUESTION_RULE) => vec![
                    native_plan::answer(
                        backend,
                        request,
                        QUESTION_DECLINE_PLAN,
                        AnswerKey::Choice("decline".into()),
                        "decline",
                        ChoiceScope::Persistent,
                        &[
                            (b'\x0e', Some(Focus("accept".into()))),
                            (b'\r', Some(Focus("decline".into()))),
                        ],
                    ),
                    native_plan::answer(
                        backend,
                        request,
                        QUESTION_LATER_PLAN,
                        AnswerKey::Choice("later".into()),
                        "later",
                        ChoiceScope::Persistent,
                        &[(b'3', None)],
                    ),
                ],
                _ => Vec::new(),
            }
        }
    }

    fn permission_form(
        lines: &ScreenLines<'_>,
        id: &'static str,
        form: &regex::Regex,
        scenario: PermissionScenario,
    ) -> Option<NativeMatch> {
        use PermissionScenario::{Gated, QuestionWithPermissionLayout, VariableChoices};

        let start = native_pattern!("^Synthetic permission request$");
        let mut bounds = form_bounds(start, native_pattern!("^Selection: $"), 8);
        bounds.cursor = CursorRule::AtEnd;
        let class = if matches!(scenario, QuestionWithPermissionLayout) {
            InteractionClass::Question
        } else {
            InteractionClass::PermissionRequest
        };
        let (allow, deny, style) = match scenario {
            Gated => {
                bounds.start = native_pattern!("^Synthetic gated request$");
                bounds.cursor = CursorRule::Any;
                (
                    native_pattern!("^  (?P<label>Allow once)   "),
                    native_pattern!("   (?P<label>Deny once)$"),
                    FocusStyle::Background,
                )
            }
            VariableChoices => (
                native_pattern!("^> (?P<label>Allow .+)$"),
                native_pattern!("^  (?P<label>Deny .+)$"),
                FocusStyle::Independent,
            ),
            _ => (
                native_pattern!("^> (?P<label>Allow once)$"),
                native_pattern!("^  (?P<label>Deny once)$"),
                FocusStyle::Independent,
            ),
        };
        lines.form(bounds, |region| {
            let operation = region
                .line(native_pattern!("^Operation: (?P<operation>.+)$"))?
                .operation()?
                .to_owned();
            let choices = vec![
                region.line(allow)?.choice("allow-once")?,
                region.line(deny)?.choice("deny-once")?,
            ];
            let focus = region.line(form)?.focus(style);
            let mut matched =
                NativeMatch::new(id, 100, ObservationKind::Interaction(class), region);
            matched.operation = Some(operation);
            matched.choices = choices;
            matched.focus = Some(focus);
            Some(matched)
        })
    }

    fn form_bounds<'a>(
        start: &'a regex::Regex,
        end: &'a regex::Regex,
        max_rows: u16,
    ) -> Bounds<'a> {
        Bounds {
            screen: ScreenSelector::Either,
            start,
            end,
            max_rows,
            cursor: CursorRule::Any,
        }
    }

    fn gated_continuation(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
        let start = native_pattern!("^Synthetic reject reason$");
        let end = native_pattern!("^Confirm: enter$");
        lines.form(form_bounds(start, end, 4), |region| {
            region.line(native_pattern!(r"^Reason: \(empty\)$"))?;
            let kind = ObservationKind::PermissionContinuation;
            let mut matched = NativeMatch::new(GATED_REASON_RULE, 100, kind, region);
            matched.continues = Some(GATED_RULE);
            Some(matched)
        })
    }

    fn question_form(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
        let start = native_pattern!(r"^Synthetic question\?$");
        let end = native_pattern!("^Question end$");
        lines.form(form_bounds(start, end, 8), |region| {
            let focus = region
                .line(native_pattern!(r"^> \S"))?
                .focus(FocusStyle::Marker);
            let choice = |id, pattern| region.line(pattern)?.choice(id);
            let choices = vec![
                choice(
                    "accept",
                    native_pattern!("^(?:> |  )(?P<label>Accept the change)$"),
                )?,
                choice(
                    "decline",
                    native_pattern!(r"^(?:> |  )(?P<label>Keep \S.*)$"),
                )?,
                choice("later", native_pattern!("^(?:> |  )(?P<label>Ask later)$"))?,
            ];
            let kind = ObservationKind::Interaction(InteractionClass::Question);
            let mut matched = NativeMatch::new(QUESTION_RULE, 100, kind, region);
            matched.choices = choices;
            matched.focus = Some(focus);
            Some(matched)
        })
    }

    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    pub(crate) fn executable_stub(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::CodingAgent::{Claude, Codex, Opencode};
    use super::test_support::executable_stub as stub;
    use super::*;
    use std::time::Duration;

    struct FakeProbe<'a> {
        home: &'a Path,
        binary: Option<(&'a str, &'a Path)>,
        config: Option<&'a Path>,
    }

    impl SpawnProbe for FakeProbe<'_> {
        fn resolve_binary(&self, name: &str) -> Option<PathBuf> {
            let (expected, path) = self.binary?;
            assert_eq!(name, expected);
            Some(path.to_owned())
        }
        fn home_dir(&self) -> Result<PathBuf, CafleetError> {
            Ok(self.home.to_owned())
        }
        fn env_var(&self, name: &str) -> Result<Option<String>, CafleetError> {
            Ok(self.config.map(|path| {
                assert_eq!(name, "OPENCODE_CONFIG_DIR");
                path.to_str().unwrap().to_owned()
            }))
        }
    }

    #[test]
    fn default_policy_preserves_literal_launch_arguments() {
        let prompt = "--model 'quoted value'\n{member_id}";
        let model = "provider/model with spaces";
        let launch =
            |agent: CodingAgent, default: &str, model: Option<&str>, effort: Option<&str>| {
                let policy = agent.resolve_policy(None).unwrap();
                assert_eq!(policy.requested_mode(), None, "{agent:?}");
                assert_eq!(policy.resolved_mode(), default, "{agent:?}");
                let explicit = agent.resolve_policy(Some(default)).unwrap();
                assert_eq!(explicit.requested_mode(), Some(default), "{agent:?}");
                assert_eq!(
                    explicit.resolved_mode(),
                    policy.resolved_mode(),
                    "{agent:?}"
                );
                assert_eq!(
                    explicit.permission_argv(),
                    policy.permission_argv(),
                    "{agent:?}"
                );
                agent
                    .build_spawn_argv_with_policy(prompt, "display name", model, effort, &policy)
                    .unwrap()
            };
        assert_eq!(
            launch(Claude, "auto", Some(model), Some("max")),
            [
                "claude",
                "--permission-mode",
                "auto",
                "--prompt-suggestions",
                "false",
                "--allowedTools",
                "Bash(cafleet message *)",
                "--name",
                "display name",
                "--model",
                model,
                "--effort",
                "max",
                prompt,
            ]
        );
        assert_eq!(
            launch(Codex, "approve-for-me", None, None),
            ["codex", "--no-daemon", "--approve-for-me", prompt]
        );
        assert_eq!(
            launch(Opencode, "cafleet-ask", Some(model), None),
            [
                "opencode",
                "mini",
                "--standalone",
                "--agent",
                "cafleet-ask",
                "--model",
                model,
                "--prompt",
                prompt
            ]
        );
    }

    #[test]
    fn explicit_modes_pass_through_and_codex_sets_the_sandbox() {
        let cases = [
            (Claude, "dontAsk"),
            (Codex, "on-request"),
            (Opencode, "cafleet"),
        ];
        for (agent, mode) in cases {
            let policy = agent.resolve_policy(Some(mode)).unwrap();
            assert_eq!(policy.requested_mode(), Some(mode), "{agent:?}");
            assert_eq!(policy.resolved_mode(), mode, "{agent:?}");
            assert!(
                policy.permission_argv().iter().any(|arg| arg == mode),
                "{agent:?}"
            );
        }
        let policy = Codex.resolve_policy(Some("on-request")).unwrap();
        assert_eq!(
            Codex
                .build_spawn_argv_with_policy(
                    "run",
                    "worker",
                    Some("a b"),
                    Some("minimal"),
                    &policy
                )
                .unwrap(),
            [
                "codex",
                "--no-daemon",
                "--ask-for-approval",
                "on-request",
                "--sandbox",
                "workspace-write",
                "--model",
                "a b",
                "--config=model_reasoning_effort=minimal",
                "run",
            ]
        );
    }

    #[test]
    fn model_and_effort_validation_preserves_backend_rules() {
        let invalid = ["model", "/model", "provider/"];
        for model in invalid {
            assert!(Opencode.validate_model(Some(model)).is_err(), "{model}");
        }
        Opencode.validate_model(Some("a/b/c")).unwrap();
        Claude.validate_model(Some("model")).unwrap();
        assert!(Claude.validate_effort(Some("minimal")).is_err());
        assert!(Codex.validate_effort(Some("max")).is_err());
        assert!(Opencode.validate_effort(Some("high")).is_err());
    }

    #[test]
    fn forwarded_config_uses_only_the_selected_absolute_override() {
        let cases = [
            (Claude, "CLAUDE_CONFIG_DIR"),
            (Codex, "CODEX_HOME"),
            (Opencode, "OPENCODE_CONFIG_DIR"),
        ];
        for (agent, key) in cases {
            let lookup = |value: Option<&str>| {
                agent.forwarded_config(&|name| {
                    assert_eq!(name, key, "{agent:?}");
                    Ok(value.map(str::to_owned))
                })
            };
            let path = "/cfg/with spaces/";
            let expected = Some((key.to_owned(), path.to_owned()));
            assert_eq!(lookup(Some(path)).unwrap(), expected, "{key}");
            assert_eq!(lookup(None).unwrap(), None, "{key}");
            let error = format!("{key} must be an absolute path (got 'rel')");
            assert_eq!(lookup(Some("rel")).unwrap_err().message(), error, "{key}");
        }
    }

    #[test]
    fn preflight_checks_the_binary_before_the_selected_relocated_preset() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("preset-base");
        let agents = config.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("cafleet.md"), "deny").unwrap();
        let mut probe = FakeProbe {
            home: dir.path(),
            binary: None,
            config: Some(&config),
        };
        let missing =
            |probe: &FakeProbe<'_>| Opencode.ensure_available(probe, "cafleet-ask").unwrap_err();
        assert_eq!(
            missing(&probe).message(),
            "binary opencode not found on PATH"
        );
        let binary = Path::new("/fixture/bin/opencode");
        probe.binary = Some(("opencode", binary));
        assert_eq!(
            Opencode.ensure_available(&probe, "cafleet").unwrap(),
            binary
        );
        let failure = missing(&probe);
        assert!(matches!(failure, CafleetError::App(_)));
        let text = failure.message();
        let path = agents.join("cafleet-ask.md");
        let prefix = format!("cannot read opencode agent preset at {}: ", path.display());
        assert!(text.starts_with(&prefix));
        assert!(text.ends_with("; run 'cafleet setup --coding-agent opencode' first"));
    }

    #[test]
    fn version_token_records_the_documented_first_lines_without_a_leading_v() {
        for (line, expected) in [
            ("2.1.302 (Claude Code)", Ok("2.1.302")),
            ("codex-cli 0.163.0", Ok("0.163.0")),
            ("opencode v2.1.4", Ok("2.1.4")),
            ("v1.2.3-beta.1", Ok("1.2.3-beta.1")),
            ("codex 2.1 build 2.1.302", Ok("2.1.302")),
            ("codex 2.1", Err("printed no version token")),
            ("opencode vv2.1.4", Err("printed no version token")),
            ("v2.1.4 2.1.5", Err("printed several version tokens")),
        ] {
            assert_eq!(version_token(line), expected, "{line}");
        }
    }

    mod native_version_probe {
        use super::*;

        fn probe(executable: &Path) -> Result<String, CafleetError> {
            // A parallel test's fork can briefly inherit a fresh stub's write descriptor.
            for _ in 0..50 {
                let deadline = Instant::now() + Duration::from_secs(2);
                match Claude.probe_native_version(executable, deadline) {
                    Err(error) if error.message().contains("Text file busy") => {
                        std::thread::sleep(Duration::from_millis(20))
                    }
                    result => return result,
                }
            }
            panic!("an executable stub stayed busy")
        }

        #[test]
        fn native_launch_probes_and_launches_the_same_resolved_executable() {
            let dir = tempfile::tempdir().unwrap();
            let path = stub(
                dir.path(),
                "custom claude",
                "[ \"$#\" -eq 1 ] && [ \"$1\" = --version ] || exit 3\nprintf '2.1.302 (Claude Code)\\n'",
            );
            let installed = FakeProbe {
                home: dir.path(),
                binary: Some(("claude", &path)),
                config: None,
            };
            let policy = Claude.resolve_policy(None).unwrap();
            let resolved = Claude
                .ensure_available(&installed, policy.resolved_mode())
                .unwrap();
            assert_eq!(resolved, path);
            assert_eq!(probe(&resolved).unwrap(), "2.1.302");
            let launch = |exe: &Path| Claude.launch_argv(exe, "run", "worker", None, None, &policy);
            assert_eq!(launch(&resolved).unwrap()[0], path.to_str().unwrap());
            assert!(launch(Path::new("claude")).is_err());
        }

        #[test]
        fn native_version_probe_rejects_failed_ambiguous_invalid_or_missing_versions() {
            let dir = tempfile::tempdir().unwrap();
            for (index, (case, body)) in [
                ("nonzero exit", "printf '2.1.302\\n'; exit 1"),
                (
                    "version outside the first line",
                    "printf 'Claude Code\\n2.1.302\\n'",
                ),
                ("empty output", "exit 0"),
                ("non-UTF-8 output", "printf '2.1.302 \\377\\n'"),
            ]
            .into_iter()
            .enumerate()
            {
                let path = stub(dir.path(), &format!("native-{index}"), body);
                assert!(probe(&path).is_err(), "{case} must not yield a version");
            }
            assert!(
                probe(&dir.path().join("absent")).is_err(),
                "unstartable binary"
            );
        }

        #[test]
        fn native_version_probe_kills_and_reaps_a_probe_running_at_its_bound() {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("probe.pid");
            let path = stub(
                dir.path(),
                "native",
                &format!(
                    "printf '%s' \"$$\" > '{}'\nexec /bin/sleep 30",
                    pid_file.display()
                ),
            );
            // A stub launch can take about half a second on a macOS host, so the bound leaves the
            // stub time to record its pid and reach its sleep before the probe times out. A loaded
            // host can still kill the stub before it records its pid; only an attempt whose stub
            // recorded its pid can show the reap, so such an attempt is repeated.
            let bound = Duration::from_secs(2);
            let pid = (0..3)
                .find_map(|_| {
                    let start = Instant::now();
                    let result = CodingAgent::Claude.probe_native_version(&path, start + bound);
                    assert!(result.is_err());
                    assert!(
                        start.elapsed() < bound + Duration::from_secs(1),
                        "{:?}",
                        start.elapsed()
                    );
                    std::fs::read_to_string(&pid_file)
                        .ok()
                        .filter(|pid| !pid.is_empty())
                })
                .expect("the stub records its pid within the bound in one of three attempts");
            let pid: i32 = pid.parse().unwrap();
            assert_eq!(
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
                Err(nix::errno::Errno::ESRCH),
                "the timed-out probe is killed and reaped"
            );
        }

        #[test]
        fn failed_probe_leaves_version_unset_and_warns() {
            for &agent in CodingAgent::all() {
                let failed =
                    native_launch_identity(agent, Err(CafleetError::App("probe failed".into())));
                assert_eq!(failed.native_version, None, "{agent:?}");
                let warning = format!(
                    "Warning: native version unavailable for {}: probe failed.",
                    agent.name()
                );
                assert_eq!(failed.warning, Some(warning), "{agent:?}");
            }
        }
    }

    #[test]
    fn runtime_policy_codex_unknown_choice_fails_with_the_exact_usage_error() {
        let failure = CodingAgent::Codex
            .resolve_policy(Some("auto"))
            .expect_err("unknown Codex policy must fail");
        assert!(matches!(failure, CafleetError::Usage(_)));
        assert_eq!(failure.exit_code(), 2);
        assert_eq!(
            failure.message(),
            "--permission-mode for codex must be one of on-request, never, approve-for-me (got 'auto')"
        );
    }

    #[test]
    fn shared_server_requires_the_program_basename_before_the_subcommand() {
        let [signature] = Codex.shared_server_signatures() else {
            panic!("expected a Codex shared server");
        };
        let cases = [
            ("wrapper", "node /bin/codex --quiet app-server --list", true),
            ("reversed", "app-server codex", false),
            ("directory", "/opt/codex/bin/node app-server", false),
            ("suffix", "codex-sandbox app-server", false),
            ("prefix", "xcodex app-server", false),
            ("subcommand", "codex app-server-other", false),
        ];
        for (name, command, expected) in cases {
            let argv: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
            assert_eq!(signature.matches(&argv), expected, "{name}");
        }
    }
}
