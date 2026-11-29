pub(crate) mod catalog;
pub(crate) mod detector;
pub(crate) mod geometry;
pub(crate) mod hermes;

use crate::broker::runtime::Coverage;
use crate::broker::runtime::ModeSource;
pub(crate) use crate::coding_agent::catalog::AnswerPlan;
pub(crate) use crate::coding_agent::catalog::AnswerStage;
pub(crate) use crate::coding_agent::catalog::ComposerOperation;
pub(crate) use crate::coding_agent::catalog::ProfileCatalog;
pub(crate) use crate::coding_agent::catalog::StageGate;
pub(crate) use crate::coding_agent::detector::AnswerMatch;
pub(crate) use crate::coding_agent::detector::Detector;
pub(crate) use crate::coding_agent::detector::MatchEvidence;
pub(crate) use crate::coding_agent::detector::ObservationKind;
pub(crate) use crate::coding_agent::detector::ScreenObservation;
pub(crate) use crate::coding_agent::detector::SemanticFingerprint;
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
    Hermes,
    Pi,
}

const PI_THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

impl CodingAgent {
    pub(crate) fn all() -> &'static [Self] {
        Self::value_variants()
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Hermes => "hermes",
            Self::Pi => "pi",
        }
    }

    pub(crate) fn config_variable(self) -> &'static str {
        match self {
            Self::Claude => "CLAUDE_CONFIG_DIR",
            Self::Codex => "CODEX_HOME",
            Self::Opencode => "OPENCODE_CONFIG_DIR",
            Self::Hermes => "HERMES_HOME",
            Self::Pi => "PI_CODING_AGENT_DIR",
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
            Self::Hermes => home.join(".hermes"),
            Self::Pi => home.join(".pi/agent"),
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
        if self == Self::Pi
            && let Some(model) = model
            && model
                .rsplit_once(':')
                .is_some_and(|(_, suffix)| PI_THINKING_LEVELS.contains(&suffix))
        {
            return Err(CafleetError::Usage(format!(
                "--model for the pi backend names a model without a ':<thinking>' suffix; pass the thinking level with --effort (got '{model}')."
            )));
        }
        Ok(())
    }

    pub(crate) fn validate_prompt(self, prompt: &str) -> Result<(), CafleetError> {
        if self == Self::Pi && prompt.starts_with('@') {
            return Err(CafleetError::Usage(
                "a pi spawn prompt begins with text, not '@' (pi reads a leading '@' argument as a file attachment).".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn validate_effort(self, effort: Option<&str>) -> Result<(), CafleetError> {
        let Some(effort) = effort else { return Ok(()) };
        let choices = match self {
            Self::Claude => &["low", "medium", "high", "xhigh", "max"][..],
            Self::Codex => &["minimal", "low", "medium", "high", "xhigh"][..],
            Self::Hermes => &[
                "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
            ][..],
            Self::Pi => &PI_THINKING_LEVELS[..],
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
        if self == Self::Pi {
            for (relative, _) in
                crate::assets::embedded_extension(crate::assets::PI_EXTENSION_PREFIX)
            {
                let extension = crate::assets::pi_extensions_dir(&config).join(relative);
                std::fs::read(&extension).map_err(|error| CafleetError::App(format!(
                    "cannot read the CAFleet pi extension at {}: {error}; run 'cafleet setup --coding-agent pi' first", extension.display()
                )))?;
            }
        }
        Ok(executable)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn launch_argv(
        self,
        executable: &Path,
        prompt: &str,
        display_name: &str,
        cwd: &Path,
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
            self.build_spawn_argv_with_policy(prompt, display_name, cwd, model, effort, policy)?;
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

const HERMES_SHARED_SERVERS: &[SharedServerSignature] = &[SharedServerSignature {
    programs: &["hermes", "hermes_cli.main"],
    subcommand: &["gateway", "run"],
}];

impl CodingAgent {
    pub(crate) fn shared_server_signatures(self) -> &'static [SharedServerSignature] {
        match self {
            Self::Codex => CODEX_SHARED_SERVERS,
            Self::Hermes => HERMES_SHARED_SERVERS,
            Self::Claude | Self::Opencode | Self::Pi => &[],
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
    mode_source: ModeSource,
    permission_argv: Vec<String>,
}

impl LaunchPolicySelection {
    pub(crate) fn requested_mode(&self) -> Option<&str> {
        self.requested_mode.as_deref()
    }
    pub(crate) fn resolved_mode(&self) -> &'static str {
        self.resolved_mode
    }
    pub(crate) fn mode_source(&self) -> ModeSource {
        self.mode_source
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
            Self::Hermes => "smart",
            Self::Pi => "cafleet-ask",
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
            Self::Hermes => &["smart"],
            Self::Pi => &["cafleet", "cafleet-ask"],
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
            Self::Hermes => vec![],
            Self::Pi => vec!["--cafleet-gate".into(), mode.into()],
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
            mode_source: if requested.is_some() {
                ModeSource::Explicit
            } else {
                ModeSource::Default
            },
            permission_argv: self.permission_arguments(mode),
        })
    }
    pub(crate) fn build_spawn_argv_with_policy(
        self,
        prompt: &str,
        display_name: &str,
        cwd: &Path,
        model: Option<&str>,
        effort: Option<&str>,
        policy: &LaunchPolicySelection,
    ) -> Result<Vec<String>, CafleetError> {
        assert!(
            self.validate_model(model).is_ok() && self.validate_effort(effort).is_ok(),
            "member create validates model and effort before argv construction"
        );
        assert!(
            self.validate_prompt(prompt).is_ok(),
            "member create validates the spawn prompt before argv construction"
        );
        let mut argv = vec![self.name().into()];
        match self {
            Self::Opencode => argv.extend(["mini".into(), "--standalone".into()]),
            Self::Codex => argv.push("--no-daemon".into()),
            Self::Hermes => {
                let cwd = cwd.to_str().ok_or_else(|| {
                    CafleetError::App(format!(
                        "member working directory must be UTF-8 (got {})",
                        cwd.display()
                    ))
                })?;
                argv.extend(["chat", "--cli", "--source", "tool", "--in", cwd].map(String::from));
            }
            Self::Claude | Self::Pi => {}
        }
        argv.extend(policy.permission_argv.clone());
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
        if self == Self::Pi {
            argv.extend([
                "--no-approve".into(),
                "--tui-mode".into(),
                "fullscreen".into(),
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
                Self::Hermes => argv.extend(["--reasoning".into(), effort.into()]),
                Self::Pi => argv.extend(["--thinking".into(), effort.into()]),
                Self::Opencode => unreachable!("effort validated before argv construction"),
            }
        }
        match self {
            Self::Opencode => argv.push("--prompt".into()),
            Self::Hermes => argv.push("-q".into()),
            Self::Pi => argv.push("--".into()),
            Self::Claude | Self::Codex => {}
        }
        argv.push(prompt.into());
        Ok(argv)
    }
}

#[cfg(test)]
impl CodingAgent {
    pub(crate) fn validate_spawn_policy_argv(
        self,
        argv: &[String],
        policy: &LaunchPolicySelection,
    ) -> Result<(), CafleetError> {
        let invalid = || CafleetError::App("capture emitted permission argv mismatch".into());
        let cwd = match self {
            Self::Hermes => {
                let index = argv
                    .iter()
                    .position(|value| value == "--in")
                    .ok_or_else(invalid)?;
                Path::new(argv.get(index + 1).ok_or_else(invalid)?)
            }
            _ => Path::new("/"),
        };
        let flag_prompt = usize::from(matches!(self, Self::Opencode | Self::Hermes | Self::Pi));
        let baseline = self.build_spawn_argv_with_policy("", "", cwd, None, None, policy)?;
        let name_index = matches!(self, Self::Claude | Self::Pi).then(|| {
            baseline
                .iter()
                .position(|value| value == "--name")
                .expect("Claude and pi name option")
                + 1
        });
        let display_name = match name_index {
            Some(index) => argv.get(index).ok_or_else(invalid)?.as_str(),
            None => "",
        };
        let mut cursor = baseline.len() - 1 - flag_prompt;
        let model = if argv.len() > cursor + 1 && argv[cursor] == "--model" {
            let value = argv.get(cursor + 1).ok_or_else(invalid)?;
            cursor += 2;
            Some(value.as_str())
        } else {
            None
        };
        let effort = if argv.len() > cursor + 1 {
            match self {
                Self::Claude if argv[cursor] == "--effort" => {
                    let value = argv.get(cursor + 1).ok_or_else(invalid)?;
                    cursor += 2;
                    Some(value.as_str())
                }
                Self::Pi if argv[cursor] == "--thinking" => {
                    let value = argv.get(cursor + 1).ok_or_else(invalid)?;
                    cursor += 2;
                    Some(value.as_str())
                }
                Self::Hermes if argv[cursor] == "--reasoning" => {
                    let value = argv.get(cursor + 1).ok_or_else(invalid)?;
                    cursor += 2;
                    Some(value.as_str())
                }
                Self::Codex => {
                    let value = argv[cursor].strip_prefix("--config=model_reasoning_effort=");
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
            (Self::Opencode, [flag, prompt]) if flag == "--prompt" => Some(prompt.as_str()),
            (Self::Hermes, [flag, prompt]) if flag == "-q" => Some(prompt.as_str()),
            (Self::Pi, [flag, prompt]) if flag == "--" => Some(prompt.as_str()),
            (Self::Claude | Self::Codex, [prompt]) => Some(prompt.as_str()),
            _ => return Err(invalid()),
        };
        let mut expected = self.build_spawn_argv_with_policy(
            prompt.unwrap_or(""),
            display_name,
            cwd,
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
        Ok(())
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
    pub(crate) coverage: Coverage,
    pub(crate) warning: Option<String>,
}

pub(crate) fn native_launch_identity(
    backend: CodingAgent,
    probe: Result<String, CafleetError>,
    catalog: &ProfileCatalog,
) -> NativeLaunchIdentity {
    let coverage = catalog.detection_coverage(backend);
    match probe {
        Ok(version) => NativeLaunchIdentity {
            native_version: Some(version),
            coverage,
            warning: None,
        },
        Err(cause) => NativeLaunchIdentity {
            native_version: None,
            coverage,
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
        self.version_from_line(first)
            .map(str::to_owned)
            .map_err(|cause| fail(cause.into()))
    }

    pub(crate) fn version_from_line(self, line: &str) -> Result<&str, &'static str> {
        match self {
            Self::Hermes => hermes_version(line),
            Self::Claude | Self::Codex | Self::Opencode | Self::Pi => version_token(line),
        }
    }
}

fn hermes_version(line: &str) -> Result<&str, &'static str> {
    static RULE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^Hermes Agent v[^\t\n\v\f\r ]+ \((?P<version>[^)]+)\)$")
            .expect("the Hermes version rule is a valid pattern")
    });
    let version = RULE
        .captures(line)
        .ok_or("printed no Hermes version line")?
        .name("version")
        .expect("the Hermes version rule captures its version")
        .as_str();
    NativeVersion::parse(version)
        .map(|_| version)
        .ok_or("printed a non-SemVer Hermes version")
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
    use crate::coding_agent::CodingAgent;
    use crate::coding_agent::SpawnProbe;
    use crate::error::CafleetError;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::path::PathBuf;
    use std::time::Duration;

    pub(crate) fn executable_stub(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    pub(crate) fn run_stub<T>(
        mut run: impl FnMut() -> Result<T, CafleetError>,
    ) -> Result<T, CafleetError> {
        // A parallel test's fork can briefly inherit a fresh stub's write descriptor.
        for _ in 0..50 {
            match run() {
                Err(error) if error.message().contains("Text file busy") => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                result => return result,
            }
        }
        panic!("an executable stub stayed busy")
    }

    /// A spawn probe that resolves each name in `binaries` and reads each variable from `env`.
    pub(crate) struct FakeProbe {
        pub(crate) home: PathBuf,
        pub(crate) binaries: BTreeMap<String, PathBuf>,
        pub(crate) env: BTreeMap<String, String>,
    }

    impl FakeProbe {
        /// Every backend binary resolves to `/fixture/bin/<name>`; no variable is set.
        pub(crate) fn installed(home: &Path) -> Self {
            Self {
                home: home.into(),
                binaries: CodingAgent::all()
                    .iter()
                    .map(|agent| {
                        (
                            agent.name().to_owned(),
                            Path::new("/fixture/bin").join(agent.name()),
                        )
                    })
                    .collect(),
                env: BTreeMap::new(),
            }
        }

        pub(crate) fn with_binary(mut self, name: &str, path: &Path) -> Self {
            self.binaries.insert(name.into(), path.into());
            self
        }

        pub(crate) fn with_env(mut self, name: &str, value: &str) -> Self {
            self.env.insert(name.into(), value.into());
            self
        }
    }

    impl SpawnProbe for FakeProbe {
        fn resolve_binary(&self, name: &str) -> Option<PathBuf> {
            self.binaries.get(name).cloned()
        }
        fn home_dir(&self) -> Result<PathBuf, CafleetError> {
            Ok(self.home.clone())
        }
        fn env_var(&self, name: &str) -> Result<Option<String>, CafleetError> {
            Ok(self.env.get(name).cloned())
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::coding_agent::test_support::FakeProbe;
    use crate::coding_agent::*;
    use std::time::Duration;

    const CWD: &str = "/fixture/member work dir";

    fn cwd() -> &'static Path {
        Path::new(CWD)
    }

    fn only(var: &str, value: &str) -> impl Fn(&str) -> Result<Option<String>, CafleetError> {
        let (var, value) = (var.to_owned(), value.to_owned());
        move |name: &str| Ok((name == var).then(|| value.clone()))
    }

    #[test]
    fn supported_backends_have_the_public_registry_order() {
        assert_eq!(
            CodingAgent::all()
                .iter()
                .map(|agent| agent.name())
                .collect::<Vec<_>>(),
            ["claude", "codex", "opencode"]
        );
    }

    #[test]
    fn literal_argv_preserves_permission_and_optional_flag_boundaries() {
        let prompt = "--model 'quoted value'\n{member_id} \"next\"";
        for (agent, base) in [
            (
                CodingAgent::Claude,
                vec![
                    "claude",
                    "--permission-mode",
                    "auto",
                    "--prompt-suggestions",
                    "false",
                    "--allowedTools",
                    "Bash(cafleet message *)",
                    "--name",
                    "display name",
                ],
            ),
            (
                CodingAgent::Codex,
                vec!["codex", "--no-daemon", "--approve-for-me"],
            ),
            (
                CodingAgent::Opencode,
                vec!["opencode", "mini", "--standalone", "--agent", "cafleet-ask"],
            ),
        ] {
            for configured in [false, true] {
                let mut expected = base
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect::<Vec<_>>();
                if configured {
                    expected.extend(["--model".into(), "provider/model with spaces".into()]);
                }
                let effort = if configured && agent != CodingAgent::Opencode {
                    Some("high")
                } else {
                    None
                };
                match (agent, effort) {
                    (CodingAgent::Claude, Some(value)) => {
                        expected.extend(["--effort".into(), value.into()])
                    }
                    (CodingAgent::Codex, Some(value)) => {
                        expected.push(format!("--config=model_reasoning_effort={value}"))
                    }
                    _ => {}
                }
                match agent {
                    CodingAgent::Opencode => expected.push("--prompt".into()),
                    _ => {}
                }
                expected.push(prompt.into());
                assert_eq!(
                    agent
                        .build_spawn_argv_with_policy(
                            prompt,
                            "display name",
                            cwd(),
                            configured.then_some("provider/model with spaces"),
                            effort,
                            &agent.resolve_policy(None).unwrap()
                        )
                        .unwrap(),
                    expected
                );
            }
        }
    }

    #[test]
    fn model_and_effort_validation_preserves_backend_rules() {
        for agent in CodingAgent::all() {
            assert!(agent.validate_model(None).is_ok());
            assert!(agent.validate_effort(None).is_ok());
            assert!(agent.validate_effort(Some("turbo")).is_err());
        }
        for model in ["provider/model", "a/b/c"] {
            assert!(CodingAgent::Opencode.validate_model(Some(model)).is_ok());
        }
        for model in ["model", "/model", "provider/", ""] {
            assert!(CodingAgent::Opencode.validate_model(Some(model)).is_err());
        }
        for (agent, valid, invalid) in [
            (
                CodingAgent::Claude,
                &["low", "medium", "high", "xhigh", "max"][..],
                "minimal",
            ),
            (
                CodingAgent::Codex,
                &["minimal", "low", "medium", "high", "xhigh"][..],
                "max",
            ),
        ] {
            for effort in valid {
                agent.validate_effort(Some(effort)).unwrap();
            }
            assert!(agent.validate_effort(Some(invalid)).is_err());
            agent.validate_model(Some("arbitrary model")).unwrap();
        }
        assert!(CodingAgent::Opencode.validate_effort(Some("high")).is_err());
    }

    #[test]
    fn selected_preflight_checks_paths_then_binary_and_relocated_required_preset() {
        let dir = tempfile::tempdir().unwrap();
        for agent in CodingAgent::all() {
            let mode = agent.resolve_policy(None).unwrap().resolved_mode();
            let config = dir.path().join(agent.name());
            let mut probe =
                FakeProbe::installed(dir.path()).with_env(agent.config_variable(), "relative");
            assert!(
                agent
                    .ensure_available(&probe, mode)
                    .unwrap_err()
                    .message()
                    .contains(agent.config_variable())
            );
            probe = probe.with_env(agent.config_variable(), config.to_str().unwrap());
            let installed = probe.binaries.remove(agent.name()).unwrap();
            assert!(
                agent
                    .ensure_available(&probe, mode)
                    .unwrap_err()
                    .message()
                    .contains("not found on PATH")
            );
            probe = probe.with_binary(agent.name(), &installed);
            if *agent == CodingAgent::Opencode {
                let preset = config.join(format!("agents/{mode}.md"));
                std::fs::create_dir_all(preset.parent().unwrap()).unwrap();
                std::fs::write(&preset, "preset").unwrap();
            }
            assert_eq!(agent.ensure_available(&probe, mode).unwrap(), installed);
        }
        assert!(coding_agent("Claude").is_none());
        assert!(coding_agent("unknown").is_none());
    }

    fn every_config_variable(name: &str) -> Result<Option<String>, CafleetError> {
        Ok(match name {
            "CLAUDE_CONFIG_DIR" => Some("/cfg/claude dir/".into()),
            "CODEX_HOME" => Some("/cfg/codex".into()),
            "OPENCODE_CONFIG_DIR" => Some("/cfg/opencode".into()),
            _ => None,
        })
    }

    #[test]
    fn forwarded_config_returns_only_the_selected_variable_with_the_creator_exact_value() {
        for &agent in CodingAgent::all() {
            let expected = every_config_variable(agent.config_variable())
                .unwrap()
                .unwrap();
            assert_eq!(
                agent.forwarded_config(&every_config_variable).unwrap(),
                Some((agent.config_variable().to_owned(), expected)),
                "{agent:?} forwards only its own variable with the creator's exact value"
            );
        }
    }

    #[test]
    fn forwarded_config_is_absent_when_the_selected_variable_is_unset() {
        for &agent in CodingAgent::all() {
            let others = |name: &str| {
                if name == agent.config_variable() {
                    Ok(None)
                } else {
                    every_config_variable(name)
                }
            };
            assert_eq!(
                agent.forwarded_config(&others).unwrap(),
                None,
                "{agent:?} forwards no default and no other backend's variable"
            );
        }
    }

    #[test]
    fn forwarded_config_rejects_an_invalid_selected_value_with_the_config_dir_error() {
        for &agent in CodingAgent::all() {
            let lookup = only(agent.config_variable(), "relative/cfg");
            let expected = format!(
                "{} must be an absolute path (got 'relative/cfg')",
                agent.config_variable()
            );
            let forwarded = agent
                .forwarded_config(&lookup)
                .expect_err("an invalid config location fails before registration");
            assert!(matches!(forwarded, CafleetError::App(_)));
            assert_eq!(forwarded.message(), expected);
            assert_eq!(
                agent.config_dir(&lookup, &home()).unwrap_err().message(),
                expected
            );
        }
    }

    #[test]
    fn required_preset_is_the_selected_opencode_agent_file_and_absent_for_other_backends() {
        let config = Path::new("/fixture/preset-base");
        for mode in CodingAgent::Opencode.policy_choices() {
            assert_eq!(
                CodingAgent::Opencode.required_preset(config, mode),
                Some(config.join(format!("agents/{mode}.md")))
            );
        }
        for agent in [CodingAgent::Claude, CodingAgent::Codex] {
            for mode in agent.policy_choices() {
                assert_eq!(agent.required_preset(config, mode), None, "{mode}");
            }
        }
    }

    #[test]
    fn opencode_launch_policy_records_the_agent_for_the_omitted_and_explicit_modes() {
        let omitted = CodingAgent::Opencode.resolve_policy(None).unwrap();
        assert_eq!(omitted.requested_mode(), None);
        assert_eq!(omitted.resolved_mode(), "cafleet-ask");
        assert_eq!(omitted.mode_source(), ModeSource::Default);
        assert_eq!(omitted.permission_argv(), ["--agent", "cafleet-ask"]);
        let config = Path::new("/fixture/preset-base");
        assert_eq!(
            CodingAgent::Opencode.required_preset(config, omitted.resolved_mode()),
            Some(config.join("agents/cafleet-ask.md"))
        );
        let explicit = CodingAgent::Opencode
            .resolve_policy(Some("cafleet"))
            .unwrap();
        assert_eq!(explicit.requested_mode(), Some("cafleet"));
        assert_eq!(explicit.resolved_mode(), "cafleet");
        assert_eq!(explicit.mode_source(), ModeSource::Explicit);
        assert_eq!(explicit.permission_argv(), ["--agent", "cafleet"]);
        assert_eq!(
            CodingAgent::Opencode.policy_choices(),
            ["cafleet", "cafleet-ask"]
        );
    }

    #[test]
    fn selected_preflight_reads_only_the_selected_opencode_preset_with_the_shipped_error() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("preset-base");
        let probe = FakeProbe::installed(dir.path())
            .with_env("OPENCODE_CONFIG_DIR", config.to_str().unwrap());
        let agents = config.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        let deny_preset = agents.join("cafleet.md");
        let ask_preset = agents.join("cafleet-ask.md");
        let assert_missing = |mode: &str, preset: &Path| {
            let failure = CodingAgent::Opencode
                .ensure_available(&probe, mode)
                .expect_err("a missing selected preset fails the preflight");
            assert!(
                matches!(failure, CafleetError::App(_)),
                "exit 1: {}",
                failure.message()
            );
            let text = failure.message();
            let cause = text
                .strip_prefix(&format!(
                    "cannot read opencode agent preset at {}: ",
                    preset.display()
                ))
                .and_then(|rest| {
                    rest.strip_suffix("; run 'cafleet setup --coding-agent opencode' first")
                })
                .unwrap_or_else(|| panic!("shipped missing-preset error: {text}"));
            assert!(!cause.is_empty(), "the read cause is carried: {text}");
        };

        std::fs::write(&deny_preset, "deny preset").unwrap();
        CodingAgent::Opencode
            .ensure_available(&probe, "cafleet")
            .unwrap();
        assert_missing("cafleet-ask", &ask_preset);

        std::fs::remove_file(&deny_preset).unwrap();
        std::fs::write(&ask_preset, "ask preset").unwrap();
        assert_eq!(
            CodingAgent::Opencode
                .ensure_available(&probe, "cafleet-ask")
                .unwrap(),
            PathBuf::from("/fixture/bin/opencode"),
            "the unselected cafleet preset is not consulted"
        );
        assert_missing("cafleet", &deny_preset);

        std::fs::remove_file(&ask_preset).unwrap();
        std::fs::create_dir(&ask_preset).unwrap();
        assert_missing("cafleet-ask", &ask_preset);
    }

    fn home() -> PathBuf {
        PathBuf::from("/home/tester")
    }

    fn default_config_dir(agent: CodingAgent) -> PathBuf {
        home().join(match agent {
            CodingAgent::Claude => ".claude",
            CodingAgent::Codex => ".codex",
            CodingAgent::Opencode => ".config/opencode",
        })
    }

    #[test]
    fn config_dir_resolves_only_the_backend_variable_or_its_default() {
        type Lookup = Box<dyn Fn(&str) -> Result<Option<String>, CafleetError>>;
        for &agent in CodingAgent::all() {
            let var = agent.config_variable();
            let cases: [(&str, Lookup, PathBuf); 3] = [
                (
                    "unset variable",
                    Box::new(|_| Ok(None)),
                    default_config_dir(agent),
                ),
                (
                    "absolute value used verbatim",
                    Box::new(only(var, "/custom/cfg")),
                    PathBuf::from("/custom/cfg"),
                ),
                (
                    "every other variable set",
                    Box::new(move |name: &str| Ok((name != var).then(|| "/other/cfg".to_string()))),
                    default_config_dir(agent),
                ),
            ];
            for (name, lookup, expected) in cases {
                assert_eq!(
                    agent.config_dir(&lookup, &home()).unwrap(),
                    expected,
                    "{agent:?}: {name}"
                );
            }
        }
    }

    #[test]
    fn native_launch_probes_and_launches_the_same_resolved_executable() {
        use crate::coding_agent::test_support::executable_stub;
        use crate::coding_agent::test_support::run_stub;
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let versions = dir.path().join("versions/2.1.302");
        std::fs::create_dir_all(&versions).unwrap();
        let executable = executable_stub(
            &versions,
            "claude",
            "[ \"$#\" -eq 1 ] && [ \"$1\" = --version ] || exit 3\nread -r ignored || true\nprintf '2.1.302 (Claude Code)\\n'\nprintf 'ignored\\n' >&2",
        );
        let backend = CodingAgent::Claude;
        let probe = FakeProbe::installed(dir.path())
            .with_binary("claude", &executable)
            .with_env(
                "CLAUDE_CONFIG_DIR",
                dir.path().join("claude-config").to_str().unwrap(),
            );
        let resolved = backend.ensure_available(&probe, "dontAsk").unwrap();
        assert_eq!(resolved, executable);
        assert_eq!(
            run_stub(
                || backend.probe_native_version(&resolved, Instant::now() + Duration::from_secs(2))
            )
            .unwrap(),
            "2.1.302",
            "the probe runs the resolved executable"
        );
        let policy = backend.resolve_policy(None).unwrap();
        let bare = backend
            .build_spawn_argv_with_policy(
                "assignment",
                "worker",
                cwd(),
                None,
                Some("high"),
                &policy,
            )
            .unwrap();
        assert_eq!(bare[0], "claude");
        let launched = backend
            .launch_argv(
                &resolved,
                "assignment",
                "worker",
                cwd(),
                None,
                Some("high"),
                &policy,
            )
            .unwrap();
        assert_eq!(
            launched[0],
            executable.to_str().unwrap(),
            "argv[0] is the probed path"
        );
        assert_eq!(launched[1..], bare[1..]);
        assert!(
            backend
                .launch_argv(
                    Path::new("claude"),
                    "assignment",
                    "worker",
                    cwd(),
                    None,
                    None,
                    &policy
                )
                .is_err(),
            "a launched argv[0] is always an absolute path"
        );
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
        use crate::coding_agent::test_support::executable_stub as stub;
        use crate::coding_agent::test_support::run_stub;
        use crate::coding_agent::tests::*;
        use std::time::Instant;

        fn probe(executable: &Path) -> Result<String, CafleetError> {
            run_stub(|| {
                CodingAgent::Claude
                    .probe_native_version(executable, Instant::now() + Duration::from_secs(2))
            })
        }

        #[test]
        fn bounded_runs_name_an_unstartable_program_and_each_expired_deadline() {
            let dir = tempfile::tempdir().unwrap();
            let run = |program: &Path| {
                let mut result = None;
                for _ in 0..50 {
                    let attempt = run_bounded_output(
                        program,
                        &[],
                        &[],
                        Instant::now() + Duration::from_millis(300),
                    );
                    match attempt {
                        Err(cause) if cause.contains("Text file busy") => {
                            std::thread::sleep(Duration::from_millis(20))
                        }
                        other => {
                            result = Some(other);
                            break;
                        }
                    }
                }
                result
                    .expect("an executable stub stayed busy")
                    .err()
                    .expect("the bounded run fails")
            };
            assert!(
                run(&dir.path().join("absent")).starts_with("could not start: "),
                "unstartable binary"
            );
            assert_eq!(
                run(&stub(dir.path(), "sleeping", "exec /bin/sleep 30")),
                "did not finish within its deadline"
            );
            assert_eq!(
                run(&stub(dir.path(), "holding", "/bin/sleep 30 & exit 0")),
                "output did not close within its deadline"
            );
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

        use crate::coding_agent::catalog::test_support::inspection_fixture_definition;
        use crate::coding_agent::catalog::test_support::single_profiles;

        fn launched(
            backend: CodingAgent,
            version: &str,
            catalog: &ProfileCatalog,
        ) -> NativeLaunchIdentity {
            native_launch_identity(backend, Ok(version.into()), catalog)
        }

        #[test]
        fn native_launch_identity_launches_every_parsed_version_with_the_backends_profile() {
            let catalog = crate::coding_agent::catalog::test_support::load(&single_profiles(&[(
                CodingAgent::Codex,
                "only",
            )]))
            .unwrap();
            for version in ["0.0.1", "1.0.0", "1.5.0", "3.0.0-beta.1", "99.0.0+build.1"] {
                let identity = launched(CodingAgent::Codex, version, &catalog);
                assert_eq!(
                    identity.native_version.as_deref(),
                    Some(version),
                    "{version}"
                );
                assert_eq!(identity.coverage, Coverage::Tested, "{version}");
                assert_eq!(
                    identity.warning, None,
                    "{version} launches without a warning"
                );
            }
        }

        #[test]
        fn native_launch_identity_launches_the_lowest_parsed_version_with_the_bundled_profile() {
            let catalog = ProfileCatalog::bundled();
            for &backend in CodingAgent::all() {
                let identity = launched(backend, "0.0.1", catalog);
                assert_eq!(
                    identity.native_version.as_deref(),
                    Some("0.0.1"),
                    "{backend:?}"
                );
                assert_eq!(
                    identity.coverage,
                    catalog.detection_coverage(backend),
                    "{backend:?}"
                );
                assert_eq!(identity.warning, None, "{backend:?}");
            }
            for backend in [
                CodingAgent::Claude,
                CodingAgent::Codex,
                CodingAgent::Opencode,
            ] {
                assert_eq!(
                    launched(backend, "0.0.1", catalog).coverage,
                    Coverage::Tested,
                    "{backend:?} declares detection"
                );
            }
        }

        #[test]
        fn native_launch_identity_launches_a_failed_probe_with_the_profile_coverage_and_its_warning()
         {
            let catalog = ProfileCatalog::bundled();
            for backend in [CodingAgent::Claude, CodingAgent::Codex] {
                let failed = native_launch_identity(
                    backend,
                    Err(CafleetError::App("probe exited with status 1".into())),
                    catalog,
                );
                assert_eq!(failed.native_version, None, "{backend:?}");
                assert_eq!(failed.coverage, Coverage::Tested, "{backend:?}");
                assert_eq!(
                    failed.warning,
                    Some(format!(
                        "Warning: native version unavailable for {}: probe exited with status 1.",
                        backend.name()
                    )),
                    "{backend:?}"
                );
            }
            let without_profile =
                crate::coding_agent::catalog::test_support::load(&inspection_fixture_definition())
                    .unwrap();
            let failed = native_launch_identity(
                CodingAgent::Claude,
                Err(CafleetError::App("probe exited with status 1".into())),
                &without_profile,
            );
            assert_eq!(failed.native_version, None);
            assert_eq!(failed.coverage, Coverage::Unknown);
            assert_eq!(
                failed.warning.as_deref(),
                Some("Warning: native version unavailable for claude: probe exited with status 1.")
            );
        }

        #[test]
        fn native_launch_identity_without_any_profile_for_the_backend_records_unknown_silently() {
            let catalog =
                crate::coding_agent::catalog::test_support::load(&inspection_fixture_definition())
                    .unwrap();
            for backend in [CodingAgent::Claude, CodingAgent::Opencode] {
                let identity = launched(backend, "2.1.302", &catalog);
                assert_eq!(identity.native_version.as_deref(), Some("2.1.302"));
                assert_eq!(identity.coverage, Coverage::Unknown);
                assert_eq!(identity.warning, None);
            }
        }
    }

    fn permission_argv(backend: CodingAgent, selected: &str) -> Vec<String> {
        match backend {
            CodingAgent::Claude => vec!["--permission-mode".into(), selected.into()],
            CodingAgent::Codex if selected == "approve-for-me" => vec!["--approve-for-me".into()],
            CodingAgent::Codex => vec![
                "--ask-for-approval".into(),
                selected.into(),
                "--sandbox".into(),
                "workspace-write".into(),
            ],
            CodingAgent::Opencode => vec!["--agent".into(), selected.into()],
        }
    }

    #[test]
    fn runtime_policy_omission_selects_each_backends_default_argv() {
        for &backend in CodingAgent::all() {
            let selection = backend.resolve_policy(None).unwrap();
            let expected_mode = match backend {
                CodingAgent::Claude => "auto",
                CodingAgent::Codex => "approve-for-me",
                CodingAgent::Opencode => "cafleet-ask",
            };
            assert_eq!(selection.requested_mode(), None, "{backend:?}");
            assert_eq!(selection.resolved_mode(), expected_mode, "{backend:?}");
            assert_eq!(selection.mode_source(), ModeSource::Default);
            assert_eq!(
                selection.permission_argv(),
                permission_argv(backend, expected_mode)
            );
        }
    }

    #[test]
    fn runtime_policy_each_registered_explicit_choice_maps_to_one_literal_native_mode() {
        for &backend in CodingAgent::all() {
            let choices = backend.policy_choices();
            assert!(!choices.is_empty());
            let mut unique = std::collections::BTreeSet::new();
            for &mode in choices {
                assert!(unique.insert(mode), "duplicate policy {mode}");
                let selection = backend.resolve_policy(Some(mode)).unwrap();
                assert_eq!(selection.requested_mode(), Some(mode));
                assert_eq!(selection.resolved_mode(), mode);
                assert_eq!(selection.mode_source(), ModeSource::Explicit);
                assert_eq!(selection.permission_argv(), permission_argv(backend, mode));
                let mut expected: Vec<String> = match backend {
                    CodingAgent::Claude => vec![
                        "claude".into(),
                        "--permission-mode".into(),
                        mode.into(),
                        "--prompt-suggestions".into(),
                        "false".into(),
                        "--allowedTools".into(),
                        "Bash(cafleet message *)".into(),
                        "--name".into(),
                        "fixture name".into(),
                    ],
                    CodingAgent::Codex => {
                        let mut argv = vec!["codex".into(), "--no-daemon".into()];
                        argv.extend(permission_argv(backend, mode));
                        argv
                    }
                    CodingAgent::Opencode => vec![
                        "opencode".into(),
                        "mini".into(),
                        "--standalone".into(),
                        "--agent".into(),
                        mode.into(),
                    ],
                };
                expected.extend(["--model".into(), "provider/model".into()]);
                let effort = (backend != CodingAgent::Opencode).then_some("high");
                match backend {
                    CodingAgent::Claude => expected.extend(["--effort".into(), "high".into()]),
                    CodingAgent::Codex => {
                        expected.push("--config=model_reasoning_effort=high".into())
                    }
                    CodingAgent::Opencode => expected.push("--prompt".into()),
                }
                expected.push("literal '$x' `text` assignment".into());
                assert_eq!(
                    backend
                        .build_spawn_argv_with_policy(
                            "literal '$x' `text` assignment",
                            "fixture name",
                            cwd(),
                            Some("provider/model"),
                            effort,
                            &selection
                        )
                        .unwrap(),
                    expected
                );
            }
        }
    }

    #[test]
    fn runtime_policy_invalid_explicit_selection_reports_backend_and_catalog_choices() {
        for &backend in CodingAgent::all() {
            for invalid in ["", " ", "unsupported-fixture-mode"] {
                let failure = backend
                    .resolve_policy(Some(invalid))
                    .expect_err("invalid explicit policy must fail");
                assert!(matches!(failure, CafleetError::Usage(_)));
                let text = failure.message();
                assert!(text.contains(backend.name()), "{text}");
                for choice in backend.policy_choices() {
                    assert!(text.contains(choice), "{text}");
                }
            }
        }
    }

    #[test]
    fn runtime_policy_help_lists_every_catalog_with_its_default() {
        assert_eq!(
            CodingAgent::permission_mode_help(),
            "Launch-only native permission policy for the resolved backend — claude: default, manual, dontAsk, acceptEdits, auto, bypassPermissions, plan (default auto); codex: on-request, never, approve-for-me (default approve-for-me); opencode: cafleet, cafleet-ask (default cafleet-ask)"
        );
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
    mod shared_server_signatures {
        use crate::coding_agent::*;

        const CODEX_DAEMON: &[&str] = &[
            "/root/.codex/packages/app-server-daemon/releases/0.167.1-x86_64-unknown-linux-musl/bin/codex",
            "app-server",
            "--list",
        ];
        fn matching_labels(argv: &[&str]) -> Vec<String> {
            let argv: Vec<String> = argv.iter().map(|token| (*token).to_owned()).collect();
            CodingAgent::all()
                .iter()
                .flat_map(|agent| {
                    agent
                        .shared_server_signatures()
                        .iter()
                        .map(move |signature| (*agent, signature))
                })
                .filter(|(_, signature)| signature.matches(&argv))
                .map(|(agent, signature)| signature.label(agent))
                .collect()
        }

        #[test]
        fn an_argv_matches_a_signature_only_by_its_program_then_contiguous_subcommand() {
            let codex = &["codex app-server"][..];
            let none: &[&str] = &[];
            let cases: [(&str, &[&str], &[&str]); 12] = [
                ("codex daemon", CODEX_DAEMON, codex),
                (
                    "codex without the daemon",
                    &[
                        "codex",
                        "--no-daemon",
                        "--dangerously-bypass-approvals-and-sandbox",
                        "<prompt>",
                    ],
                    none,
                ),
                (
                    "codex enabling daemon auto start",
                    &[
                        "codex",
                        "--enable",
                        "daemon_auto_start",
                        "--dangerously-bypass-approvals-and-sandbox",
                        "<prompt>",
                    ],
                    none,
                ),
                ("opencode serve", &["opencode", "serve", "--service"], none),
                ("claude", &["claude"], none),
                ("empty argv", &[], none),
                (
                    "an option before a different subcommand",
                    &["codex", "--quiet", "app-server-other"],
                    none,
                ),
                (
                    "separate tokens spelling a different subcommand",
                    &["codex", "server", "app"],
                    none,
                ),
                (
                    "subcommand before the program",
                    &["app-server", "codex"],
                    none,
                ),
                (
                    "program with a suffix",
                    &["/usr/bin/codex-linux-sandbox", "app-server"],
                    none,
                ),
                (
                    "program with a prefix",
                    &["/opt/xcodex", "app-server"],
                    none,
                ),
                (
                    "program in a directory of that name",
                    &["/opt/codex/bin/node", "app-server"],
                    none,
                ),
            ];
            for (name, argv, labels) in cases {
                assert_eq!(matching_labels(argv), labels, "{name}");
            }
        }

        #[test]
        fn only_codex_declares_a_shared_server_signature() {
            for agent in CodingAgent::all() {
                let expected = usize::from(*agent == CodingAgent::Codex);
                assert_eq!(
                    agent.shared_server_signatures().len(),
                    expected,
                    "{}",
                    agent.name()
                );
            }
        }

        #[test]
        fn labels_name_the_backend_and_its_subcommand() {
            let label = |agent: CodingAgent| {
                let [signature] = agent.shared_server_signatures() else {
                    panic!("{} declares exactly one signature", agent.name());
                };
                signature.label(agent)
            };
            assert_eq!(label(CodingAgent::Codex), "codex app-server");
        }
    }
}
