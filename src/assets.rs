use crate::coding_agent::CodingAgent;
use crate::config::EnvLookup;
use crate::config::opencode_skills_base;
use crate::error::CafleetError;
use std::io::{self, Write};
use std::path::Path;
use std::path::PathBuf;

pub(crate) struct AgentPaths {
    skills_dir: PathBuf,
    presets: Vec<(String, PathBuf)>,
    extension: Option<FileExtension>,
}

/// A backend whose extension is a set of embedded files installed beside one executable record.
struct FileExtension {
    prefix: &'static str,
    dir: PathBuf,
    record: &'static str,
}

pub(crate) const OPENCODE_EXTENSION_PREFIX: &str = "opencode/";
pub(crate) const OPENCODE_EXECUTABLE_RECORD: &str = "cafleet.executable";

pub(crate) fn agent_paths(
    env: EnvLookup<'_>,
    home: &Path,
    agent: CodingAgent,
) -> Result<AgentPaths, CafleetError> {
    let base = agent.config_dir(env, home)?;
    let skills_dir = skills_dir(agent, &base, home);
    let presets = match agent {
        CodingAgent::Claude => vec![],
        CodingAgent::Codex => vec![(
            "codex/cafleet.rules".into(),
            base.join("rules/cafleet.rules"),
        )],
        CodingAgent::Opencode => agent
            .policy_choices()
            .iter()
            .map(|mode| {
                let target = agent
                    .required_preset(&base, mode)
                    .expect("OpenCode requires a preset for every launch policy");
                (format!("opencode/{mode}.md"), target)
            })
            .collect(),
    };
    let extension = match agent {
        CodingAgent::Opencode => Some(FileExtension {
            prefix: OPENCODE_EXTENSION_PREFIX,
            dir: opencode_plugins_dir(&base),
            record: OPENCODE_EXECUTABLE_RECORD,
        }),
        CodingAgent::Claude | CodingAgent::Codex => None,
    };
    Ok(AgentPaths {
        skills_dir,
        presets,
        extension,
    })
}

/// Where setup installs `agent`'s skills, given its resolved configuration `base`.
pub(crate) fn skills_dir(agent: CodingAgent, base: &Path, home: &Path) -> PathBuf {
    match agent {
        CodingAgent::Opencode => opencode_skills_base(home).join("skills"),
        _ => base.join("skills"),
    }
}

pub(crate) fn opencode_plugins_dir(preset_base: &Path) -> PathBuf {
    preset_base.join("plugins")
}

/// Every embedded extension file under `prefix`, with its path relative to the extension root.
pub(crate) fn embedded_extension(prefix: &str) -> Vec<(&'static str, &'static [u8])> {
    let files = EXTENSIONS
        .iter()
        .filter_map(|(path, bytes)| path.strip_prefix(prefix).map(|rest| (rest, *bytes)))
        .collect::<Vec<_>>();
    assert!(!files.is_empty(), "the {prefix} extension is embedded");
    files
}

pub(crate) fn install_agent(
    agent: CodingAgent,
    paths: &AgentPaths,
    out: &mut dyn Write,
) -> Result<(), CafleetError> {
    install_agent_with(
        agent,
        paths,
        out,
        |path, bytes| std::fs::write(path, bytes),
        remove_existing_target,
    )?;
    install_prompt_hook(agent, paths).map_err(|e| {
        CafleetError::App(format!(
            "failed to install {} prompt hook: {e}",
            agent.name()
        ))
    })
}

fn install_prompt_hook(agent: CodingAgent, paths: &AgentPaths) -> io::Result<()> {
    let name = match agent {
        CodingAgent::Claude => "settings.json",
        CodingAgent::Codex => "hooks.json",
        CodingAgent::Opencode => return Ok(()),
    };
    let base = paths
        .skills_dir
        .parent()
        .expect("skill directory has a configuration root");
    let target = base.join(name);
    let exe = std::env::current_exe()?.canonicalize()?;
    let raw = exe
        .to_str()
        .filter(|path| !path.contains(['\r', '\n']))
        .ok_or_else(|| io::Error::other("hook executable requires a single-line UTF-8 path"))?;
    let quoted = crate::cli::shell_word(raw);
    let command = format!(
        r#"[ "$CAFLEET_LOOKUP_EXE" = {quoted} ] || exit 0; exec {quoted} internal-lookup {}"#,
        agent.name()
    );
    let config = serde_json::json!({"hooks":{"UserPromptSubmit":[{"hooks":[
        {"type":"command","command":command,"timeout":2}
    ]}]}});
    let fragment = paths.skills_dir.join("cafleet/lookup-hook.json");
    std::fs::write(fragment, format!("{config}\n"))?;
    let mut file = tempfile::NamedTempFile::new_in(base)?;
    writeln!(file, "{config}")?;
    match file.persist_noclobber(&target) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.error),
    }
}

fn install_agent_with(
    agent: CodingAgent,
    paths: &AgentPaths,
    out: &mut dyn Write,
    mut write: impl FnMut(&Path, &[u8]) -> io::Result<()>,
    mut remove: impl FnMut(&Path) -> io::Result<()>,
) -> Result<(), CafleetError> {
    let mut operations = AssetOperations {
        write: &mut write,
        remove: &mut remove,
    };
    let version = crate::cli::VERSION;
    let mut report = |line: String| crate::cli::output_result(writeln!(out, "{line}"));
    let fail = |error: std::io::Error| {
        CafleetError::App(format!(
            "failed to install skills into {}: {error}",
            paths.skills_dir.display()
        ))
    };
    let roots = SKILLS
        .iter()
        .filter_map(|(path, _)| {
            path.strip_suffix("/SKILL.md")
                .filter(|root| !root.contains('/'))
        })
        .collect::<Vec<_>>();
    assert!(
        !roots.is_empty(),
        "embedded skills have top-level manifests"
    );
    for skill in &roots {
        let prefix = format!("{skill}/");
        (operations.remove)(&paths.skills_dir.join(skill)).map_err(fail)?;
        for (path, bytes) in SKILLS.iter().filter(|(path, _)| path.starts_with(&prefix)) {
            let target = paths.skills_dir.join(path);
            std::fs::create_dir_all(target.parent().expect("skill file has a parent"))
                .map_err(fail)?;
            (operations.write)(&target, bytes).map_err(fail)?;
        }
    }
    report(format!(
        "{}: installed {} (v{version}) -> {}",
        agent.name(),
        roots.join(", "),
        paths.skills_dir.display()
    ))?;
    for (source, target) in &paths.presets {
        let bytes = preset(source).expect("embedded preset exists");
        operations.replace(target, bytes).map_err(|error| {
            CafleetError::App(format!(
                "failed to install preset into {}: {error}",
                target.display()
            ))
        })?;
        report(format!(
            "{}: installed preset (v{version}) -> {}",
            agent.name(),
            target.display()
        ))?;
    }
    if let Some(extension) = &paths.extension {
        for target in install_file_extension(extension, &mut operations)? {
            report(format!(
                "{}: installed extension (v{version}) -> {}",
                agent.name(),
                target.display()
            ))?;
        }
    }
    Ok(())
}

struct AssetOperations<'a> {
    write: &'a mut dyn FnMut(&Path, &[u8]) -> io::Result<()>,
    remove: &'a mut dyn FnMut(&Path) -> io::Result<()>,
}

impl AssetOperations<'_> {
    fn replace(&mut self, target: &Path, bytes: &[u8]) -> io::Result<()> {
        std::fs::create_dir_all(target.parent().expect("owned file has a parent"))?;
        (self.remove)(target)?;
        (self.write)(target, bytes)
    }
}

fn extension_failure(target: &Path, cause: impl std::fmt::Display) -> CafleetError {
    CafleetError::App(format!(
        "failed to install extension into {}: {cause}",
        target.display()
    ))
}

/// Writes each embedded extension file, then the executable record, and returns the files.
fn install_file_extension(
    extension: &FileExtension,
    operations: &mut AssetOperations<'_>,
) -> Result<Vec<PathBuf>, CafleetError> {
    let mut installed = Vec::new();
    for (relative, bytes) in embedded_extension(extension.prefix) {
        let target = extension.dir.join(relative);
        operations
            .replace(&target, bytes)
            .map_err(|error| extension_failure(&target, error))?;
        installed.push(target);
    }
    let record = extension.dir.join(extension.record);
    let running = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| {
            extension_failure(
                &record,
                format!("cannot resolve the running cafleet: {error}"),
            )
        })?;
    write_executable_record(&record, &running, operations)?;
    Ok(installed)
}

fn write_executable_record(
    record: &Path,
    running: &Path,
    operations: &mut AssetOperations<'_>,
) -> Result<(), CafleetError> {
    let running = running
        .to_str()
        .ok_or_else(|| extension_failure(record, "the running cafleet path is not valid UTF-8"))?;
    if running.contains(['\r', '\n'])
        || running.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') != running
    {
        return Err(extension_failure(
            record,
            "the running cafleet path cannot round-trip as a single-line executable record",
        ));
    }
    let contents = format!("{running}\n");
    let fail = |error: io::Error| extension_failure(record, error);
    (operations.remove)(record).map_err(fail)?;
    (operations.write)(record, contents.as_bytes()).map_err(fail)
}

/// Why an installed executable record is unusable, or `None` when it names an executable file.
pub(crate) fn executable_record_problem(record: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let text = match std::fs::read_to_string(record) {
        Ok(text) => text,
        Err(error) => return Some(error.to_string()),
    };
    let target = text.trim();
    if target.is_empty() {
        return Some("the record is empty".into());
    }
    match std::fs::metadata(target) {
        Ok(metadata) if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 => None,
        Ok(_) => Some(format!("{target} is not an executable file")),
        Err(error) => Some(format!("{target}: {error}")),
    }
}

/// Every embedded skill file at its install path under `skills_dir`.
pub(crate) fn skill_files(skills_dir: &Path) -> Vec<(PathBuf, &'static [u8])> {
    SKILLS
        .iter()
        .map(|(relative, bytes)| (skills_dir.join(relative), *bytes))
        .collect()
}

/// Why an installed copy of an embedded file is unusable, or `None` when it equals the embedded
/// bytes.
pub(crate) fn installed_file_problem(target: &Path, embedded: &[u8]) -> Option<String> {
    match std::fs::read(target) {
        Ok(bytes) if bytes == embedded => None,
        Ok(_) => Some("differs from the embedded copy".into()),
        Err(error) => Some(error.to_string()),
    }
}

fn remove_existing_target(target: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(target) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(target),
        Ok(_) => std::fs::remove_file(target),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

include!(concat!(env!("OUT_DIR"), "/embedded_data.rs"));

pub(crate) fn preset(path: &str) -> Option<&'static [u8]> {
    PRESETS
        .iter()
        .find(|(entry, _)| *entry == path)
        .map(|(_, bytes)| *bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn executable_record_preserves_the_previous_value_when_the_path_cannot_round_trip() {
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("cafleet.executable");
        let mut operations = AssetOperations {
            write: &mut |path, bytes| fs::write(path, bytes),
            remove: &mut remove_existing_target,
        };
        let valid = Path::new("/opt/cafleet 測試");
        write_executable_record(&record, valid, &mut operations).unwrap();
        let expected = "/opt/cafleet 測試\n".as_bytes();
        assert_eq!(fs::read(&record).unwrap(), expected);

        let invalid: &[&[u8]] = &[
            b"/opt/cafleet-\xff",
            b"/opt/ca\rfleet",
            b"/opt/ca\nfleet",
            b"/opt/cafleet ",
            "/opt/cafleet\u{00a0}".as_bytes(),
        ];
        for bytes in invalid {
            let path = Path::new(std::ffi::OsStr::from_bytes(bytes));
            let error = write_executable_record(&record, path, &mut operations).unwrap_err();
            assert!(error.to_string().contains("cafleet.executable"), "{error}");
            assert_eq!(fs::read(&record).unwrap(), expected, "{path:?}");
        }
    }

    #[test]
    fn extension_installation_preserves_the_completed_prefix_and_can_retry_partial_effects() {
        for (case, partial_write) in [("write", true), ("remove", false)] {
            let home = tempfile::tempdir().unwrap();
            let db = crate::db::test_support::initialized_file_conn(&home);
            let agent = CodingAgent::Opencode;
            let paths = agent_paths(&|_| Ok(None), home.path(), agent).unwrap();
            let extension = paths.extension.as_ref().unwrap();
            let target = extension.dir.join("cafleet.ts");
            let removed = target.join("removed");
            let remaining = target.join("remaining");
            let outside = extension.dir.join("operator-plugin");
            let record = extension.dir.join(extension.record);
            fs::create_dir_all(&target).unwrap();
            for path in [&removed, &remaining, &outside, &record] {
                fs::write(path, b"original").unwrap();
            }
            let bytes = embedded_extension(extension.prefix)
                .into_iter()
                .find_map(|(name, bytes)| (name == "cafleet.ts").then_some(bytes))
                .unwrap();
            let mut output = Vec::new();
            let error = install_agent_with(
                agent,
                &paths,
                &mut output,
                |path, bytes| {
                    if partial_write && path == target {
                        fs::write(path, &bytes[..4])?;
                        return Err(std::io::Error::other("fault after writing prefix"));
                    }
                    fs::write(path, bytes)
                },
                |path| {
                    if !partial_write && path == target {
                        fs::remove_file(&removed)?;
                        return Err(std::io::Error::other("fault after removing one child"));
                    }
                    remove_existing_target(path)
                },
            )
            .unwrap_err();
            assert!(
                error.message().contains(target.to_str().unwrap()),
                "{case}: {error}"
            );
            assert!(error.message().contains("fault after"), "{case}: {error}");
            let output = String::from_utf8(output).unwrap();
            assert_eq!(
                output.lines().count(),
                1 + paths.presets.len(),
                "{case}: {output}"
            );
            for (source, path) in &paths.presets {
                assert_eq!(fs::read(path).unwrap(), preset(source).unwrap(), "{case}");
            }
            if partial_write {
                assert_eq!(fs::read(&target).unwrap(), &bytes[..4], "{case}");
            } else {
                assert!(!removed.exists(), "{case}");
                assert_eq!(fs::read(remaining).unwrap(), b"original", "{case}");
            }
            assert_eq!(fs::read(&record).unwrap(), b"original", "{case}");
            let reader = rusqlite::Connection::open(db.path().unwrap()).unwrap();
            assert_eq!(
                reader
                    .query_row("SELECT cafleet_version FROM cafleet_database", [], |row| {
                        row.get::<_, String>(0)
                    })
                    .unwrap(),
                crate::cli::VERSION,
                "{case}"
            );
            let mut retry = Vec::new();
            install_agent(agent, &paths, &mut retry).unwrap();
            assert_eq!(fs::read(target).unwrap(), bytes, "{case}");
            assert_eq!(executable_record_problem(&record), None, "{case}");
            assert_eq!(fs::read(outside).unwrap(), b"original", "{case}");
            assert!(
                String::from_utf8(retry)
                    .unwrap()
                    .contains("installed extension"),
                "{case}"
            );
        }
    }

    #[test]
    fn installation_replaces_owned_symlinks_and_embeds_bytes_at_selected_paths() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let external = home.join("operator");
        fs::create_dir(&external).unwrap();
        fs::write(external.join("keep"), "original").unwrap();
        let skills = home.join(".config/opencode/skills");
        fs::create_dir_all(&skills).unwrap();
        symlink(&external, skills.join("cafleet")).unwrap();
        let base = home.join("custom");
        let plugins = base.join("plugins");
        fs::create_dir_all(&plugins).unwrap();
        let record = plugins.join("cafleet.executable");
        symlink(external.join("keep"), &record).unwrap();
        let env = |_: &str| Ok(Some(base.display().to_string()));
        let install = |agent| {
            let paths = agent_paths(&env, home, agent).unwrap();
            install_agent(agent, &paths, &mut std::io::sink()).unwrap();
        };
        install(CodingAgent::Opencode);
        assert!(!base.join("skills").exists());
        for (file, bytes) in SKILLS {
            assert_eq!(fs::read(skills.join(file)).unwrap(), *bytes, "{file}");
        }
        for (file, bytes) in embedded_extension("opencode/") {
            assert_eq!(fs::read(plugins.join(file)).unwrap(), bytes, "{file}");
        }
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert_eq!(
            fs::read_to_string(record).unwrap(),
            format!("{}\n", exe.display())
        );
        install(CodingAgent::Codex);
        for (source, path) in [
            ("codex/cafleet.rules", "rules/cafleet.rules"),
            ("opencode/cafleet.md", "agents/cafleet.md"),
            ("opencode/cafleet-ask.md", "agents/cafleet-ask.md"),
        ] {
            assert_eq!(
                fs::read(base.join(path)).unwrap(),
                preset(source).unwrap(),
                "{source}"
            );
        }
        assert_eq!(fs::read(external.join("keep")).unwrap(), b"original");
        assert_eq!(fs::read_dir(external).unwrap().count(), 1);
    }

    #[test]
    fn extension_success_waits_for_the_executable_record() {
        let home = tempfile::tempdir().unwrap();
        let agent = CodingAgent::Opencode;
        let mut paths = agent_paths(&|_| Ok(None), home.path(), agent).unwrap();
        paths.extension.as_mut().unwrap().record = "missing/cafleet.executable";
        let mut output = Vec::new();
        let error = install_agent(agent, &paths, &mut output).unwrap_err();
        assert!(
            error
                .message()
                .contains("plugins/missing/cafleet.executable")
        );
        assert!(
            home.path()
                .join(".config/opencode/plugins/cafleet.ts")
                .is_file()
        );
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("installed preset"));
        assert!(!output.contains("installed extension"));
    }

    #[test]
    fn installed_opencode_extension_recovers_goal_commands_and_instructions() {
        let home = tempfile::tempdir().unwrap();
        let paths = agent_paths(&|_| Ok(None), home.path(), CodingAgent::Opencode).unwrap();
        install_agent(CodingAgent::Opencode, &paths, &mut Vec::new()).unwrap();
        let extension = paths.extension.unwrap().dir.join("cafleet.ts");
        let result = std::process::Command::new("node")
            .args([
                "--input-type=module",
                "--eval",
                OPENCODE_GOAL_SCENARIOS,
                "--",
            ])
            .arg(extension)
            .output()
            .expect("project tests use the Node toolchain pinned in mise.toml");
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }

    const OPENCODE_GOAL_SCENARIOS: &str = r#"
import assert from "node:assert/strict"
import { writeFileSync } from "node:fs"
import { registerHooks } from "node:module"
import test from "node:test"
import { setImmediate } from "node:timers/promises"
import { fileURLToPath, pathToFileURL } from "node:url"

registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "@opencode/plugin") {
      return { url: "data:text/javascript,export const Plugin={define:plugin=>plugin}", shortCircuit: true }
    }
    if (specifier === "node:child_process") {
      const shim = `
        import { PassThrough } from "node:stream"

        export function execFile(file, args, options, callback) {
          if (args[0] === "internal-lookup") {
            const stdin = new PassThrough()
            let input = ""
            stdin.setEncoding("utf8")
            stdin.on("data", chunk => { input += chunk })
            stdin.once("end", () => {
              try {
                const {error, stdout} = globalThis.cafleetLookupFixture(file, args, input)
                callback(error, stdout, "")
              } catch (cause) {
                callback(cause, "", "")
              }
            })
            return {stdin}
          }
          queueMicrotask(() => {
            try {
              const reply = globalThis.cafleetGoalFixture(file, args)
              if (reply.error) callback(new Error("CLI refused the request"), JSON.stringify(reply), "")
              else callback(null, JSON.stringify(reply), "")
            } catch (cause) {
              callback(cause, "", "")
            }
          })
        }
      `
      return { url: "data:text/javascript," + encodeURIComponent(shim), shortCircuit: true }
    }
    return next(specifier, context)
  },
})
const installed = pathToFileURL(process.argv[1])
const verifier = new URL("./verify", installed)
writeFileSync(verifier, "", { mode: 0o700 })
writeFileSync(new URL("./cafleet.executable", installed), fileURLToPath(verifier) + "\n")
globalThis.cafleetGoalFixture = (file, args) => {
  assert.equal(file, fileURLToPath(verifier))
  if (args[2] === "agent" && globalThis.cafleetWakeFixture) {
    return globalThis.cafleetWakeFixture(args)
  }
  if (args.join(" ") === "member show 17 --json" ||
      args.join(" ") === "--database-url sqlite:goal.db member show 17 --json" ||
      args.join(" ") === "--database-url sqlite:///director-wake.db member show 17 --json" ||
      args.join(" ") === "--database-url sqlite:///director-wake.db member show 19 --json") {
    return {kind: "director"}
  }
  assert.deepEqual(args, ["member", "show", "18", "--json"])
  return {kind: "member"}
}
const { default: plugin } = await import(installed.href)

async function host(storage = new Map()) {
  const sessionID = "goal-session"
  const goalKey = `goal/${sessionID}`
  const entries = new Map()
  const items = []
  const faults = {}
  const tools = new Map()
  let command, contextHook
  let next = Promise.withResolvers()

  function inject(key) {
    if (Object.hasOwn(faults, key)) {
      const error = faults[key]
      delete faults[key]
      if (typeof error === "function") return error()
      throw error
    }
  }

  await plugin.setup({
    command: { transform: install => install({ add: value => { command = value } }) },
    tool: { transform: install => install({ add: tool => tools.set(tool.name, tool) }) },
    permission: { assert: () => inject("permission") },
    storage: {
      get(key) {
        if (key === goalKey) inject("read")
        return storage.get(key)
      },
      set(key, value) {
        if (key === goalKey && value.status === "paused") inject("pause")
        if (key === goalKey && value.status === "active") inject("activeBefore")
        storage.set(key, structuredClone(value))
        if (key === goalKey && value.status === "active") inject("activeAfter")
      },
      remove: key => storage.delete(key),
    },
    session: {
      instructions: { entry: {
        put({ key, value }) {
          inject("put")
          if (value.startsWith("CAFleet goal (paused)")) inject("putPaused")
          entries.set(key, value)
        },
        remove: ({ key }) => entries.delete(key),
      } },
      synthetic(input) {
        inject("before")
        const item = { ...input, id: String(items.length + 1) }
        items.push(item)
        inject("after")
        return item
      },
      hook(name, handle) {
        assert.equal(name, "context")
        contextHook = handle
      },
    },
    event: { async *subscribe({ types }) {
      while (true) {
        const { event, done } = await next.promise
        next = Promise.withResolvers()
        assert.ok(types.includes(event.type), event.type)
        yield event
        done()
      }
    } },
  })

  async function inContextMessages(messages) {
    const input = {sessionID, messages}
    await contextHook(input)
    return input.messages
  }

  return {
    storage, entries, items, faults,
    schemas: [...tools.values()].map(({ name, input }) => [name, input]),
    async tool(name, input = {}) {
      const context = { sessionID, agent: "agent", messageID: "message", id: "call" }
      const result = await tools.get(name).execute({ director_id: 17, ...input }, context)
      return JSON.parse(result.content)
    },
    emit(type, data = {}) {
      const { promise, resolve } = Promise.withResolvers()
      next.resolve({ event: { type, data: { sessionID, ...data } }, done: resolve })
      return promise
    },
    deliver() { return this.emit("session.inbox.delivered", { inboxID: items.at(-1).id }) },
    command: text => command.execute({ sessionID, prompt: { text } }),
    goal: () => storage.get(goalKey),
    inContextMessages,
    async inContext(item) {
      const message = { id: item.id, metadata: item.metadata, role: "user", content: [{ type: "text", text: item.text }] }
      return (await inContextMessages([message])).length
    },
  }
}

const notification = "[cafleet #51 from #2] resume your work if something was running | fetch"

function textPart(text) {
  return {type: "text", text}
}

function notificationMessage() {
  return {id: "lookup-turn", role: "user", content: [textPart(notification)]}
}

async function lookupHost(t, {stdout, error = null, enabled = true}) {
  const executable = fileURLToPath(verifier)
  const previous = process.env.CAFLEET_LOOKUP_EXE
  if (enabled) {
    process.env.CAFLEET_LOOKUP_EXE = executable
  } else {
    delete process.env.CAFLEET_LOOKUP_EXE
  }
  const requests = []
  globalThis.cafleetLookupFixture = (file, args, input) => {
    requests.push({file, args, input: JSON.parse(input)})
    return {error, stdout}
  }
  t.after(() => {
    delete globalThis.cafleetLookupFixture
    if (previous === undefined) delete process.env.CAFLEET_LOOKUP_EXE
    else process.env.CAFLEET_LOOKUP_EXE = previous
  })
  return {...await host(), executable, requests}
}

test("OpenCode attaches lookup output as a separate text part on the latest notification", async t => {
  const context = "original\tα\r\n漢字  "
  const h = await lookupHost(t, {stdout: JSON.stringify({context})})
  const previous = {id: "earlier-turn", role: "user", content: [textPart("earlier prompt")]}
  const latest = notificationMessage()
  const expected = [previous, {...latest, content: [textPart(notification), textPart(context)]}]

  const enriched = await h.inContextMessages(structuredClone([previous, latest]))
  assert.deepEqual(enriched, expected)
  assert.deepEqual(await h.inContextMessages(enriched), expected)
  assert.deepEqual(h.requests, [{
    file: h.executable,
    args: ["internal-lookup", "opencode"],
    input: {prompt: notification, session_id: "goal-session", turn_id: "lookup-turn"},
  }])
})

test("OpenCode leaves ineligible user prompts untouched without running a lookup", async t => {
  const h = await lookupHost(t, {stdout: JSON.stringify({context: "unexpected"})})
  const latest = notificationMessage()
  const plain = {id: "other-turn", role: "user", content: [textPart("normal prompt")]}
  const cases = [
    ["older notification", [latest, plain]],
    ["multiple text parts", [{...latest, content: [textPart(notification), textPart("extra")]}]],
    ["mixed parts", [{...latest, content: [textPart(notification), {type: "image", url: "fixture"}]}]],
    ["extra text in the same part", [{...latest, content: [textPart(notification + "\nextra")]}]],
    ["edited whitespace", [{...latest, content: [textPart(notification + " ")]}]],
    ["missing turn ID", [{role: latest.role, content: latest.content}]],
  ]
  for (const [name, messages] of cases) {
    assert.deepEqual(await h.inContextMessages(structuredClone(messages)), messages, name)
    assert.deepEqual(h.requests, [], name)
  }
})

for (const [name, options] of [
  ["empty lookup reply", {stdout: "{}"}],
  ["malformed lookup reply", {stdout: "{"}],
  ["failed lookup", {stdout: "", error: Error("lookup unavailable")}],
  ["lookup disabled", {stdout: "{}", enabled: false}],
]) {
  test(`OpenCode preserves the fetch reference after ${name}`, async t => {
    const h = await lookupHost(t, options)
    const messages = [notificationMessage()]
    assert.deepEqual(await h.inContextMessages(structuredClone(messages)), messages)
    assert.equal(h.requests.length, options.enabled === false ? 0 : 1)
  })
}

function wakeRpc(args, state) {
  const expanded = args.includes("--json")
  const [selector, database, agent, operation, arg, params, key, requestID] = args.filter(flag => flag !== "--json")
  assert.deepEqual([selector, database, agent, arg, key], [
    "--database-url", "sqlite:///director-wake.db", "agent", "--params", "--request-id",
  ])
  assert.ok(requestID)
  const input = JSON.parse(params)
  state.requests.push({operation, input})
  let data, error
  switch (operation) {
    case "wake-status":
      if (state.mode === "unbound") {
        error = {code: "forbidden", message: "forbidden: peer is outside the selected database's registered native sessions"}
      } else if (state.mode === "unsupported") {
        error = {code: "unsupported", message: "unsupported: private owner endpoint unavailable"}
      } else {
        data = {enabled: state.mode === "enabled", generation: state.generation,
                active: state.active, held: state.held, pending: state.pending}
        if (input.delivery) {
          data.acknowledged = state.acknowledged.some(delivery =>
            delivery.wake_id === input.delivery.wake_id &&
            delivery.goal_generation === input.delivery.goal_generation)
        }
      }
      break
    case "wake-goal":
      assert.equal(input.expected_generation, state.generation)
      state.active = input.active
      state.generation += 1
      if (input.start) state.pending = true
      data = {generation: state.generation}
      break
    case "wake-poll":
      assert.equal(input.goal_generation, state.generation)
      data = {wake: state.pending ? {wake_id: 1, sequences: [17]} : null}
      break
    case "wake-submit":
      assert.equal(input.goal_generation, state.generation)
      state.held = true
      data = {submitted: true}
      break
    case "wake-ack":
      assert.equal(input.wake_id, 1)
      if (state.beforeAck === "pause") {
        state.generation += 1
        state.active = false
      } else if (state.beforeAck === "external settlement") {
        state.pending = state.held = false
        state.acknowledged.push({wake_id: input.wake_id, goal_generation: input.goal_generation})
      }
      if (input.native_confirmation && (!state.held || (state.mode === "enabled" &&
          (!state.active || input.goal_generation !== state.generation)))) {
        error = {code: "conflict", message: "conflict: native wake confirmation is no longer current"}
        break
      }
      state.pending = state.held = false
      state.acknowledged.push(input)
      data = {acknowledged: true}
      break
    default:
      throw new Error("unexpected wake operation " + operation)
  }
  if (error) return {status: "error", error}
  if (operation === "wake-status" && expanded) {
    return {status: "ok", operation, data, provenance: {
      fleet_id: 1, member_id: 17, run_id: null, owner_generation: 1, operator: false,
    }}
  }
  return {status: "ok", data}
}

async function directorWakeHost(t, mode, fixture = mode) {
  const signal = fileURLToPath(new URL("./wake-signal-" + fixture, installed))
  const environment = {
    CAFLEET_WAKE_DATABASE_URL: "sqlite:///director-wake.db",
    CAFLEET_WAKE_SIGNAL: signal,
  }
  const state = {mode, generation: 0, active: false, held: false, pending: false,
                 acknowledged: [], requests: []}
  globalThis.cafleetWakeFixture = args => wakeRpc(args, state)
  const original = Object.fromEntries(Object.keys(environment).map(key => [key, process.env[key]]))
  Object.assign(process.env, environment)
  t.after(() => {
    delete globalThis.cafleetWakeFixture
    for (const [key, value] of Object.entries(original)) {
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
  })
  writeFileSync(signal, "")
  const h = await host()
  return {
    ...h,
    tool(name, input = {}) {
      return h.tool(name, {database_url: environment.CAFLEET_WAKE_DATABASE_URL, ...input})
    },
    state: () => state,
    disable() { state.mode = "disabled" },
    acknowledgeExternally(delivery) {
      state.pending = state.held = false
      state.acknowledged.push(delivery)
    },
  }
}

for (const mode of ["unbound", "unsupported", "disabled"]) {
  test(`director goal uses the generic lifecycle when managed wake is ${mode}`, async t => {
    const diagnostic = t.mock.method(console, "warn", () => {})
    const h = await directorWakeHost(t, mode)
    await h.command("retain the generic goal")
    assert.equal(h.items.length, 1)
    assert.equal(h.items[0].metadata.cafleetWake, undefined)
    assert.deepEqual(h.state().requests.map(({operation}) => operation), ["wake-status"])
    assert.equal(diagnostic.mock.callCount(), 1)
  })
}

function wakeReceipt(wake) {
  const receipts = [...wake.text.matchAll(/\bwake_receipt=([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\b/g)]
  assert.equal(receipts.length, 1)
  return receipts[0][1]
}

function wakeAcknowledgments(h) {
  return h.state().requests.filter(({operation}) => operation === "wake-ack").map(({input}) => input)
}

function nativeConfirmation(wake) {
  return {...wake.metadata.cafleetWake, native_confirmation: true}
}

test("only managed progress and completion expose an optional wake receipt", async t => {
  t.mock.method(console, "warn", () => {})
  const generic = await host()
  const h = await directorWakeHost(t, "enabled")
  assert.deepEqual(h.schemas.map(([name]) => name), generic.schemas.map(([name]) => name))
  for (const [name, schema] of generic.schemas) {
    const {properties, ...shape} = new Map(h.schemas).get(name)
    const {wake_receipt: receipt, ...directorProperties} = properties
    assert.deepEqual({ ...shape, properties: directorProperties }, schema, name)
    if (name === "cafleet_goal_status") {
      assert.equal(receipt, undefined, name)
    } else {
      assert.equal(receipt.type, "string", name)
    }
  }
})

test("authenticated Director queues one actionable wake and falls back after a settled disable", async t => {
  t.mock.method(console, "warn", () => {})
  const h = await directorWakeHost(t, "enabled", "keyed-success")
  await h.command("finish the Director goal")
  assert.equal(h.items.length, 1)
  const wake = h.items[0]
  const receipt = wakeReceipt(wake)
  assert.deepEqual(wake.metadata.cafleetWake, {wake_id: 1, goal_generation: 1})
  assert.equal(await h.inContext(wake), 1)
  await h.emit("session.execution.succeeded", {messageID: "unrelated"})
  assert.equal(h.state().held, true, "unrelated completion keeps the wake held")
  assert.equal(h.items.length, 1)
  assert.equal(await h.inContext(wake), 1)
  await h.emit("session.execution.succeeded", {messageID: wake.id})
  assert.equal(h.state().held, false)
  assert.deepEqual(wakeAcknowledgments(h), [nativeConfirmation(wake)])
  const settled = h.goal()
  assert.equal((await h.tool("cafleet_goal_complete", {wake_receipt: receipt})).ok, false)
  assert.deepEqual(h.goal(), settled)
  await h.emit("session.execution.succeeded", {messageID: wake.id})
  assert.deepEqual(wakeAcknowledgments(h), [nativeConfirmation(wake)])
  assert.equal(h.items.length, 1, "idle success does not queue a managed turn")
  h.disable()
  await h.emit("session.execution.succeeded")
  assert.equal(h.items.length, 2)
  assert.equal(h.items[1].metadata.cafleetWake, undefined)
})

test("a disabled Director wake stays held until its matching native completion", async t => {
  const diagnostic = t.mock.method(console, "warn", () => {})
  const h = await directorWakeHost(t, "enabled", "drain")
  await h.command("finish the submitted Director wake")
  const wake = h.items[0]
  h.disable()
  assert.equal(await h.inContext(wake), 1)
  await h.emit("session.execution.succeeded", {messageID: "unrelated"})
  assert.equal(h.state().held, true)
  assert.equal(h.items.length, 1)
  assert.match(diagnostic.mock.calls[0].arguments[0], /submission awaiting reconciliation/)
  assert.equal(await h.inContext(wake), 1)
  await h.emit("session.execution.succeeded", {messageID: wake.id})
  assert.equal(h.state().held, false)
  assert.equal(h.items.length, 2)
  assert.equal(h.items[1].metadata.cafleetWake, undefined)
  assert.deepEqual(wakeAcknowledgments(h), [nativeConfirmation(wake)])
  await h.emit("session.execution.succeeded", {messageID: wake.id})
  assert.deepEqual(wakeAcknowledgments(h), [nativeConfirmation(wake)])
})

for (const tool of ["cafleet_goal_progress", "cafleet_goal_complete"]) {
  test(`${tool} preserves a managed wake until its current attached receipt is supplied`, async t => {
    t.mock.method(console, "warn", () => {})
    const h = await directorWakeHost(t, "enabled", tool)
    await h.command("check receipt binding")
    const wake = h.items[0]
    const receipt = wakeReceipt(wake)
    const wrong = receipt.replace(/^./, digit => digit === "0" ? "1" : "0")
    const goal = h.goal()
    assert.equal(JSON.stringify(wake.metadata).includes(receipt), false)
    assert.equal(JSON.stringify([...h.entries]).includes(receipt), false)
    assert.equal(JSON.stringify(await h.tool("cafleet_goal_status")).includes(receipt), false)
    const cases = [
      { name: "unattached", input: {wake_receipt: receipt}, attach: false },
      { name: "missing", input: {}, attach: true },
      { name: "wrong", input: {wake_receipt: wrong}, attach: true },
      { name: "wrong Director", input: {director_id: 19, wake_receipt: receipt}, attach: true },
    ]
    for (const {name, input, attach} of cases) {
      if (attach) assert.equal(await h.inContext(wake), 1, name)
      assert.equal((await h.tool(tool, input)).ok, false, name)
      assert.deepEqual(h.goal(), goal, name)
      assert.equal(h.state().held, true, name)
      assert.deepEqual(wakeAcknowledgments(h), [], name)
    }

    const completes = tool === "cafleet_goal_complete"
    if (completes) h.disable()
    for (const event of [{}, {messageID: "unrelated"}]) {
      assert.equal(await h.inContext(wake), 1)
      await h.emit("session.execution.succeeded", event)
      assert.equal(h.state().held, true)
      assert.deepEqual(wakeAcknowledgments(h), [])
    }
    assert.equal(await h.inContext(wake), 1)
    assert.deepEqual(await h.tool(tool, {wake_receipt: receipt}), {ok: true})
    const settled = h.goal()
    assert.equal(settled.status, completes ? "complete" : "active")
    assert.equal(h.state().held, false)
    assert.deepEqual(wakeAcknowledgments(h), [nativeConfirmation(wake)])

    assert.equal((await h.tool("cafleet_goal_complete", {wake_receipt: receipt})).ok, false)
    assert.deepEqual(h.goal(), settled)
    await h.emit("session.execution.succeeded", {messageID: wake.id})
    assert.deepEqual(wakeAcknowledgments(h), [nativeConfirmation(wake)])
  })
}

for (const path of ["keyed success", "receipt tool"]) {
  test(`${path} preserves the goal when confirmation races with ${path === "keyed success" ? "pause" : "external settlement"}`, async t => {
    t.mock.method(console, "warn", () => {})
    const h = await directorWakeHost(t, "enabled", path.replace(" ", "-race-"))
    await h.command("check acknowledgment fencing")
    const wake = h.items[0]
    const goal = h.goal()
    const delivery = wake.metadata.cafleetWake
    assert.equal(await h.inContext(wake), 1)
    const keyed = path === "keyed success"
    h.state().beforeAck = keyed ? "pause" : "external settlement"
    const before = h.state().requests.length
    if (keyed) {
      await h.emit("session.execution.succeeded", {messageID: wake.id})
    } else {
      const reply = await h.tool("cafleet_goal_complete", {wake_receipt: wakeReceipt(wake)})
      assert.equal(reply.ok, false)
    }
    assert.deepEqual(h.state().requests.slice(before, before + 2), [
      {operation: "wake-status", input: {delivery}},
      {operation: "wake-ack", input: nativeConfirmation(wake)},
    ])
    assert.deepEqual(wakeAcknowledgments(h), [nativeConfirmation(wake)])
    assert.deepEqual(h.state().acknowledged, keyed ? [] : [delivery])
    assert.equal(h.state().held, keyed)
    assert.equal(h.state().generation, delivery.goal_generation + Number(keyed))
    assert.deepEqual(h.goal(), goal)
    assert.equal(h.items.length, 1)
  })
}

test("a CLI generation change fences an attached receipt and filters the queued wake from context", async t => {
  t.mock.method(console, "warn", () => {})
  const h = await directorWakeHost(t, "enabled", "stale-generation")
  await h.command("check CLI generation fencing")
  const wake = h.items[0]
  const receipt = wakeReceipt(wake)
  const goal = h.goal()
  assert.equal(await h.inContext(wake), 1)
  h.state().generation += 1
  assert.equal((await h.tool("cafleet_goal_complete", {wake_receipt: receipt})).ok, false)
  assert.deepEqual(h.goal(), goal)
  assert.equal(await h.inContext(wake), 0)
  assert.equal(h.state().held, true)
  assert.deepEqual(wakeAcknowledgments(h), [])
})

test("a disabled Director wake falls back after matching external acknowledgment", async t => {
  t.mock.method(console, "warn", () => {})
  const h = await directorWakeHost(t, "enabled", "external-ack")
  await h.command("finish the externally acknowledged Director wake")
  const wake = h.items[0]
  const delivery = wake.metadata.cafleetWake
  h.disable()
  h.acknowledgeExternally({ ...delivery, goal_generation: delivery.goal_generation + 1 })
  assert.equal(h.state().held, false)

  for (const event of [{messageID: "unrelated"}, {}]) {
    assert.equal(await h.inContext(wake), 1)
    await h.emit("session.execution.succeeded", event)
    assert.equal(h.items.length, 1)
  }

  const beforeAcknowledgment = h.state().requests.length
  h.acknowledgeExternally(delivery)
  await h.emit("session.execution.succeeded")
  assert.equal(h.items.length, 2)
  assert.equal(h.items[1].metadata.cafleetWake, undefined)
  assert.deepEqual(h.state().requests.filter(({operation}) => operation === "wake-ack"), [])
  const reconciliation = h.state().requests.slice(beforeAcknowledgment)
    .find(({operation, input}) => operation === "wake-status" && input.delivery)
  assert.deepEqual(reconciliation?.input, {delivery})
})

function checkPersisted(diagnostic, goal) {
  const serialized = goal === undefined ? "null" : JSON.stringify(goal)
  assert.ok(diagnostic.mock.calls.some(({ arguments: args }) => {
    const lines = args.join(" ")
    return lines.includes("persisted status for session goal-session:") && lines.includes(serialized)
  }), serialized)
}

for (const action of ["set", "resume"]) {
  for (const fault of ["activeBefore", "activeAfter", "put"]) {
    test(`${action} recovers from ${fault} at the activation boundary`, async t => {
      const h = await host()
      if (action === "resume") {
        await h.command("retained objective")
        await h.command("pause")
      }
      const previous = h.goal()
      const issued = h.storage.get("goal-generation/goal-session") ?? 0
      const queued = h.items.length
      const diagnostic = t.mock.method(console, "error", () => {})
      const failure = Error(`${fault} failed`)
      h.faults[fault] = failure
      await assert.rejects(h.command(action === "resume" ? "resume" : "new objective"), observed => observed === failure)
      const expected = fault === "activeBefore" ? previous : {
        objective: previous?.objective ?? "new objective",
        status: "paused", generation: issued + 2, continuations: 1, idle_streak: 0,
      }
      assert.deepEqual(h.goal(), expected)
      checkPersisted(diagnostic, expected)
      if (expected) assert.match(h.entries.get("cafleet-goal"), /CAFleet goal \(paused\)/)
      await h.emit("session.execution.succeeded")
      assert.equal(h.items.length, queued)
      assert.deepEqual(h.goal(), expected)
    })
  }
}

test("a lost queue acknowledgement fences the accepted turn even after resume", async () => {
  const h = await host()
  h.faults.after = Error("acknowledgement lost")
  await assert.rejects(h.command("original objective"), /acknowledgement lost/)
  const paused = h.goal()
  const stale = h.items[0]
  const unidentified = { ...stale, metadata: undefined }
  assert.equal(paused.status, "paused")
  assert.ok(paused.generation > stale.metadata.cafleetGoalGeneration)
  assert.equal(paused.objective, "original objective")
  assert.match(h.entries.get("cafleet-goal"), /paused.*original objective/)
  assert.equal(await h.inContext(stale), 0)
  assert.equal(await h.inContext(unidentified), 0)
  await h.deliver()
  await h.emit("session.execution.succeeded")
  assert.equal(h.items.length, 1)
  await h.command("resume")
  const recovered = h.goal()
  assert.equal(recovered.status, "active")
  assert.ok(recovered.generation > paused.generation)
  assert.equal(recovered.continuations, 1)
  assert.equal(h.items.length, 2)
  assert.equal(h.items[1].metadata.cafleetGoalGeneration, recovered.generation)
  assert.equal(await h.inContext(h.items[1]), 1)
  assert.equal(await h.inContext(stale), 0)
  assert.equal(await h.inContext(unidentified), 1)
})

test("a failed pause reports its cause without hiding the queue failure", async t => {
  const h = await host()
  const diagnostic = t.mock.method(console, "error", () => {})
  h.faults.before = Error("queue rejected")
  h.faults.pause = Error("pause write failed")
  await assert.rejects(h.command("objective"), /queue rejected/)
  assert.ok(diagnostic.mock.calls.some(call => call.arguments.some(value => String(value).includes("pause write failed"))))
  assert.deepEqual(h.goal(), {
    objective: "objective", status: "active", generation: 1, continuations: 1, idle_streak: 0,
  })
  assert.equal(h.storage.get("goal-generation/goal-session"), 2)
  assert.match(h.entries.get("cafleet-goal"), /active.*objective/)
  assert.deepEqual(h.items, [])
  checkPersisted(diagnostic, h.goal())
  await h.emit("session.execution.succeeded")
  assert.equal(h.goal().continuations, 2)
  assert.equal(h.items[0].metadata.cafleetGoalGeneration, h.goal().generation)
})

test("a failed pause instruction reports an already persisted pause", async t => {
  const h = await host()
  const diagnostic = t.mock.method(console, "error", () => {})
  const error = Error("queue rejected")
  h.faults.before = error
  h.faults.putPaused = Error("pause instruction failed")
  await assert.rejects(h.command("new objective"), observed => observed === error)
  assert.deepEqual(h.goal(), {
    objective: "new objective", status: "paused", generation: 2, continuations: 1, idle_streak: 0,
  })
  checkPersisted(diagnostic, h.goal())
  assert.ok(diagnostic.mock.calls.some(({ arguments: args }) => args.join(" ").includes("pause instruction failed")))
  await h.emit("session.execution.succeeded")
  assert.deepEqual(h.items, [])
})

test("failed activation leaves a superseding active generation eligible on the next event", async t => {
  const h = await host()
  const diagnostic = t.mock.method(console, "error", () => {})
  const error = Error("queue rejected after supersession")
  const newer = { objective: "newer goal", status: "active", generation: 2, continuations: 4, idle_streak: 1 }
  h.faults.before = () => {
    h.storage.set("goal/goal-session", newer)
    h.storage.set("goal-generation/goal-session", newer.generation)
    throw error
  }
  await assert.rejects(h.command("superseded objective"), observed => observed === error)
  assert.deepEqual(h.goal(), newer)
  checkPersisted(diagnostic, newer)
  await h.emit("session.execution.succeeded")
  assert.deepEqual(h.goal(), { ...newer, continuations: 5 })
  assert.equal(h.items[0].metadata.cafleetGoalGeneration, newer.generation)
  assert.match(h.items[0].text, /newer goal/)
})

for (const fault of ["read", "put"]) {
  test(`first touch retries a failed ${fault} on the next command`, async () => {
    const original = await host()
    await original.command("restore this goal")
    const restored = await host(original.storage)
    const error = Error(`first ${fault} failed`)
    restored.faults[fault] = error
    await assert.rejects(restored.command("status"), observed => observed === error)
    assert.equal(restored.entries.size, 0)
    await restored.command("status")
    assert.deepEqual([...restored.entries], [...original.entries])
    assert.equal(restored.goal().continuations, 1)
  })
}

test("goal tools expose the same strict Director input schema", async () => {
  const h = await host()
  assert.deepEqual(h.schemas.map(([name]) => name), [
    "cafleet_goal_status", "cafleet_goal_progress", "cafleet_goal_complete",
  ])
  for (const [name, schema] of h.schemas) {
    assert.deepEqual({
      type: schema.type,
      properties: Object.fromEntries(Object.entries(schema.properties).map(([key, value]) => [key, value.type])),
      required: schema.required,
      additionalProperties: schema.additionalProperties,
    }, {
      type: "object",
      properties: { director_id: "integer", database_url: "string" },
      required: ["director_id"],
      additionalProperties: false,
    }, name)
  }
})

test("native denial and a member identity both prevent goal access", async () => {
  const h = await host()
  h.faults.read = Error("unauthorized read")
  h.faults.permission = Error("permission denied")
  await assert.rejects(h.tool("cafleet_goal_status"), /permission denied/)
  const refusal = await h.tool("cafleet_goal_complete", { director_id: 18 })
  assert.deepEqual(refusal, { ok: false, error: "cafleet tools run only in a Director session: " })
})

test("a rejected tool leaves the next command ahead of a concurrent event", async t => {
  const h = await host()
  await h.command("objective")
  const active = h.goal()
  const blocked = Promise.withResolvers()
  const failure = Error("status read failed")
  let pause
  const reads = t.mock.method(h.storage, "get")
  reads.mock.mockImplementationOnce(() => {
    pause = h.command("pause")
    throw failure
  })
  reads.mock.mockImplementationOnce(() => blocked.promise, 1)
  await assert.rejects(h.tool("cafleet_goal_status"), error => error === failure)
  const event = h.emit("session.execution.succeeded")
  await setImmediate()
  blocked.resolve(active)
  await Promise.all([pause, event])
  assert.equal(h.goal().status, "paused")
  assert.equal(h.items.length, 1)
})

test("successful progress clears the idle streak and completion advances the goal generation", async () => {
  const h = await host()
  await h.command("objective")
  await h.deliver()
  h.faults.put = Error("instruction failed")
  await assert.rejects(h.tool("cafleet_goal_progress"), /instruction failed/)
  await h.emit("session.execution.succeeded")
  assert.equal(h.goal().idle_streak, 1)
  await h.deliver()
  await h.tool("cafleet_goal_progress")
  await h.emit("session.execution.succeeded")
  const active = h.goal()
  assert.equal(active.idle_streak, 0)
  assert.deepEqual(await h.tool("cafleet_goal_complete"), { ok: true })
  assert.deepEqual(await h.tool("cafleet_goal_status", { database_url: "sqlite:goal.db" }), {
    ...active, status: "complete", generation: active.generation + 1,
  })
})

test("a user interrupt pauses the goal and clears the delivered turn", async () => {
  const h = await host()
  await h.command("objective")
  await h.deliver()
  await h.emit("session.execution.interrupted", { reason: "user" })
  assert.equal(h.goal().status, "paused")
  await h.command("resume")
  await h.emit("session.execution.succeeded")
  assert.equal(h.goal().idle_streak, 0)
})

const idleReason = "no progress in 3 consecutive continuation turns"
const limits = [
  ["idle", 3, 3, idleReason],
  ["total", 50, 0, "reached 50 continuations"],
  ["idle before total", 50, 3, idleReason],
]
for (const [name, issued, idle, reason] of limits) {
  test(`the ${name} limit pauses exactly at the boundary`, async () => {
    const h = await host()
    await h.command("objective")
    for (let turn = 1; turn <= issued; turn++) {
      if (turn > issued - idle) await h.deliver()
      await h.emit("session.execution.succeeded")
    }
    assert.equal(h.goal().status, "paused")
    assert.equal(h.goal().continuations, issued)
    const notice = h.items.at(-1)
    assert.equal(notice.text, `[cafleet goal] paused: ${reason}; the operator resumes it with /cafleet-goal resume`)
    assert.equal(notice.resume, false)
  })
}
"#;
}
