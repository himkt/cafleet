use crate::coding_agent::CodingAgent;
use crate::config::EnvLookup;
use crate::config::opencode_skills_base;
use crate::error::CafleetError;
use std::io::Write;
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
        remove_existing_target(&paths.skills_dir.join(skill)).map_err(fail)?;
        for (path, bytes) in SKILLS.iter().filter(|(path, _)| path.starts_with(&prefix)) {
            let target = paths.skills_dir.join(path);
            std::fs::create_dir_all(target.parent().expect("skill file has a parent"))
                .map_err(fail)?;
            std::fs::write(target, bytes).map_err(fail)?;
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
        replace_owned_file(target, bytes).map_err(|error| {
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
        for target in install_file_extension(extension)? {
            report(format!(
                "{}: installed extension (v{version}) -> {}",
                agent.name(),
                target.display()
            ))?;
        }
    }
    Ok(())
}

fn replace_owned_file(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(target.parent().expect("owned file has a parent"))?;
    remove_existing_target(target)?;
    std::fs::write(target, bytes)
}

fn extension_failure(target: &Path, cause: impl std::fmt::Display) -> CafleetError {
    CafleetError::App(format!(
        "failed to install extension into {}: {cause}",
        target.display()
    ))
}

/// Writes each embedded extension file, then the executable record, and returns the files.
fn install_file_extension(extension: &FileExtension) -> Result<Vec<PathBuf>, CafleetError> {
    let mut installed = Vec::new();
    for (relative, bytes) in embedded_extension(extension.prefix) {
        let target = extension.dir.join(relative);
        replace_owned_file(&target, bytes).map_err(|error| extension_failure(&target, error))?;
        installed.push(target);
    }
    write_executable_record(&extension.dir.join(extension.record))?;
    Ok(installed)
}

fn write_executable_record(record: &Path) -> Result<(), CafleetError> {
    let running = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| {
            extension_failure(
                record,
                format!("cannot resolve the running cafleet: {error}"),
            )
        })?;
    let fail = |error: std::io::Error| extension_failure(record, error);
    remove_existing_target(record).map_err(fail)?;
    std::fs::write(record, format!("{}\n", running.display())).map_err(fail)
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
    use crate::assets::*;
    use crate::cli::VERSION;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;

    fn expected_presets(agent: CodingAgent, base: &Path) -> Vec<(&'static str, PathBuf)> {
        match agent {
            CodingAgent::Claude => vec![],
            CodingAgent::Codex => vec![("codex/cafleet.rules", base.join("rules/cafleet.rules"))],
            CodingAgent::Opencode => vec![
                ("opencode/cafleet.md", base.join("agents/cafleet.md")),
                (
                    "opencode/cafleet-ask.md",
                    base.join("agents/cafleet-ask.md"),
                ),
            ],
        }
    }

    fn extension_targets(agent: CodingAgent, base: &Path) -> Vec<(&'static [u8], PathBuf)> {
        let (prefix, root) = match agent {
            CodingAgent::Claude | CodingAgent::Codex => return vec![],
            CodingAgent::Opencode => (OPENCODE_EXTENSION_PREFIX, base.join("plugins")),
        };
        embedded_extension(prefix)
            .into_iter()
            .map(|(relative, bytes)| (bytes, root.join(relative)))
            .collect()
    }

    fn extension_record(agent: CodingAgent, base: &Path) -> Option<PathBuf> {
        match agent {
            CodingAgent::Claude | CodingAgent::Codex => None,
            CodingAgent::Opencode => Some(base.join("plugins/cafleet.executable")),
        }
    }

    fn extension_line(agent: CodingAgent, target: &Path) -> String {
        format!(
            "{}: installed extension (v{VERSION}) -> {}",
            agent.name(),
            target.display()
        )
    }

    fn assert_executable_record(record: &Path) {
        let running = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert!(running.is_absolute());
        assert_ne!(
            std::fs::metadata(&running).unwrap().permissions().mode() & 0o111,
            0
        );
        assert_eq!(
            std::fs::read_to_string(record).unwrap(),
            format!("{}\n", running.display()),
            "{}",
            record.display()
        );
    }

    fn assert_embedded_extensions(targets: &[(&'static [u8], PathBuf)]) {
        for (embedded, target) in targets {
            assert_eq!(
                std::fs::read(target).unwrap(),
                *embedded,
                "{}",
                target.display()
            );
        }
    }

    fn expected_skills_dir(agent: CodingAgent, base: &Path, home: &Path) -> PathBuf {
        match agent {
            CodingAgent::Opencode => home.join(".config/opencode/skills"),
            _ => base.join("skills"),
        }
    }

    fn output_lines(output: Vec<u8>) -> Vec<String> {
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn installation_replaces_owned_symlinks_and_embeds_bytes_at_selected_paths() {
        let home = tempfile::tempdir().unwrap();
        let external = home.path().join("operator");
        std::fs::create_dir(&external).unwrap();
        std::fs::write(external.join("keep"), "operator bytes").unwrap();
        for agent in CodingAgent::all() {
            let custom = home.path().join(format!("custom-{}", agent.name()));
            let paths = agent_paths(
                &|name| Ok((name == agent.config_variable()).then(|| custom.display().to_string())),
                home.path(),
                *agent,
            )
            .unwrap();
            let skills_dir = expected_skills_dir(*agent, &custom, home.path());
            let presets = expected_presets(*agent, &custom);
            let extensions = extension_targets(*agent, &custom);
            std::fs::create_dir_all(&skills_dir).unwrap();
            symlink(&external, skills_dir.join("cafleet")).unwrap();
            let record = extension_record(*agent, &custom);
            let owned_targets = presets
                .iter()
                .map(|(_, target)| target)
                .chain(extensions.iter().map(|(_, target)| target))
                .chain(record.iter());
            for target in owned_targets {
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                symlink(external.join("keep"), target).unwrap();
            }
            for _ in 0..2 {
                install_agent(*agent, &paths, &mut Vec::<u8>::new()).unwrap();
                for (relative, bytes) in SKILLS {
                    assert_eq!(std::fs::read(skills_dir.join(relative)).unwrap(), *bytes);
                }
                for (source, target) in &presets {
                    assert_eq!(
                        std::fs::read(target).unwrap(),
                        preset(source).unwrap(),
                        "{}",
                        target.display()
                    );
                }
                assert_embedded_extensions(&extensions);
                if let Some(record) = &record {
                    assert_executable_record(record);
                }
                assert_eq!(
                    std::fs::read(external.join("keep")).unwrap(),
                    b"operator bytes"
                );
                assert_eq!(
                    std::fs::read_dir(&external).unwrap().count(),
                    1,
                    "a replaced symlink's referent stays intact"
                );
            }
            if *agent == CodingAgent::Opencode {
                assert!(!custom.join("skills").exists());
            }
        }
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
    return next(specifier, context)
  },
})
const installed = pathToFileURL(process.argv[1])
const verifier = new URL("./verify", installed)
writeFileSync(verifier, `#!/bin/sh
case "$# $*" in
  "4 member show 17 --json") echo '{"kind":"director"}' ;;
  "4 member show 18 --json") echo '{"kind":"member"}' ;;
  *) exit 1 ;;
esac
`, { mode: 0o700 })
writeFileSync(new URL("./cafleet.executable", installed), fileURLToPath(verifier) + "\n")
const { default: plugin } = await import(installed.href)

async function host(storage = new Map()) {
  const sessionID = "goal-session"
  const goalKey = `goal/${sessionID}`
  const entries = new Map()
  const items = []
  const attempts = []
  const faults = {}
  const tools = new Map()
  let command, contextHook
  let next = Promise.withResolvers()

  function inject(key) {
    if (Object.hasOwn(faults, key)) {
      const error = faults[key]
      delete faults[key]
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
        storage.set(key, structuredClone(value))
      },
      remove: key => storage.delete(key),
    },
    session: {
      instructions: { entry: {
        put({ key, value }) {
          inject("put")
          if (storage.get(goalKey)?.status === "paused") inject("pauseInstruction")
          entries.set(key, value)
        },
        remove: ({ key }) => entries.delete(key),
      } },
      synthetic(input) {
        attempts.push(input)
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

  return {
    storage, entries, items, attempts, faults,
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
    async inContext(item) {
      const message = { id: item.id, metadata: item.metadata, role: "user", content: [{ type: "text", text: item.text }] }
      const input = { sessionID, messages: [message] }
      await contextHook(input)
      return input.messages.length
    },
  }
}

for (const operation of ["set", "resume"]) {
  for (const fault of ["before", "after"]) {
    test(`${operation} pauses on queue failure ${fault} acceptance and can resume`, async () => {
      const h = await host()
      if (operation === "resume") {
        await h.command("original objective")
        await h.command("pause")
      }
      const priorCount = h.items.length
      const primary = Error("queue acknowledgement failed")
      h.faults[fault] = primary
      await assert.rejects(h.command(operation === "set" ? "original objective" : "resume"), error => error === primary)
      const paused = h.goal()
      assert.equal(paused.status, "paused")
      assert.ok(paused.generation > h.attempts.at(-1).metadata.cafleetGoalGeneration)
      assert.equal(paused.objective, "original objective")
      assert.equal(paused.continuations, 1)
      assert.equal(h.entries.size, 1)
      assert.match(h.entries.get("cafleet-goal"), /paused.*original objective/)
      assert.equal(h.items.length, priorCount + Number(fault === "after"))
      const stale = fault === "after" ? h.items.at(-1) : undefined
      if (stale) {
        assert.equal(await h.inContext(stale), 0)
      }
      await h.command("resume")
      const recovered = h.goal()
      assert.equal(recovered.status, "active")
      assert.ok(recovered.generation > paused.generation)
      assert.equal(recovered.continuations, 1)
      assert.equal(recovered.idle_streak, 0)
      assert.equal(h.items.length, priorCount + Number(fault === "after") + 1)
      const current = h.items.at(-1)
      assert.equal(current.metadata.cafleetGoalGeneration, recovered.generation)
      assert.equal(await h.inContext(current), 1)
      if (stale) assert.equal(await h.inContext(stale), 0)
    })
  }
}

for (const [fault, expectedStatus] of [["pause", "active"], ["pauseInstruction", "paused"]]) {
  test(`a ${fault} write failure reports both causes and preserves the durable goal`, async t => {
    const h = await host()
    const primary = Error("queue rejected")
    const secondary = Error("pause write failed")
    const diagnostic = t.mock.method(console, "error", () => {})
    h.faults.before = primary
    h.faults[fault] = secondary
    await assert.rejects(h.command("objective"), error => error === primary)
    assert.ok(diagnostic.mock.calls.some(call => call.arguments.some(value => String(value).includes(secondary.message))))
    await h.command("status")
    assert.equal(h.goal().status, expectedStatus)
    assert.equal(h.items.at(-1).text, `[cafleet goal] status: ${JSON.stringify(h.goal())}`)
    assert.equal(h.goal().continuations, 1)
  })
}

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
    restored.faults.put = Error("unexpected second restoration")
    await restored.command("status")
  })
}

for (const status of ["absent", "paused"]) {
  test(`first touch restores no active instruction when the goal is ${status}`, async () => {
    const original = await host()
    if (status === "paused") {
      await original.command("objective")
      await original.command("pause")
    }
    const restored = await host(original.storage)
    await restored.command("status")
    assert.equal(restored.entries.size, 0)
    assert.deepEqual(restored.items.map(item => item.text), [
      `[cafleet goal] status: ${JSON.stringify(original.goal() ?? null)}`,
    ])
  })
}

test("native denial and a member identity both prevent goal access", async () => {
  const h = await host()
  h.faults.read = Error("unauthorized read")
  h.faults.permission = Error("permission denied")
  await assert.rejects(h.tool("cafleet_goal_status"), /permission denied/)
  const refusal = await h.tool("cafleet_goal_complete", { director_id: 18, summary: "done" })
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
  await assert.rejects(h.tool("cafleet_goal_progress", { note: "step" }), /instruction failed/)
  await h.emit("session.execution.succeeded")
  assert.equal(h.goal().idle_streak, 1)
  await h.deliver()
  await h.tool("cafleet_goal_progress", { note: "step" })
  await h.emit("session.execution.succeeded")
  const active = h.goal()
  assert.equal(active.idle_streak, 0)
  assert.deepEqual(await h.tool("cafleet_goal_complete", { summary: "done" }), { ok: true })
  assert.deepEqual(await h.tool("cafleet_goal_status"), {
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

    #[test]
    fn installation_prints_skills_then_presets_then_extensions() {
        let home = tempfile::tempdir().unwrap();
        for agent in CodingAgent::all() {
            let custom = home.path().join(format!("custom {}", agent.name()));
            let paths = agent_paths(
                &|name| Ok((name == agent.config_variable()).then(|| custom.display().to_string())),
                home.path(),
                *agent,
            )
            .unwrap();
            let mut output = Vec::new();
            install_agent(*agent, &paths, &mut output).unwrap();
            let lines = output_lines(output);
            let expected = expected_presets(*agent, &custom)
                .iter()
                .map(|(_, target)| {
                    format!(
                        "{}: installed preset (v{VERSION}) -> {}",
                        agent.name(),
                        target.display()
                    )
                })
                .chain(
                    extension_targets(*agent, &custom)
                        .iter()
                        .map(|(_, target)| extension_line(*agent, target)),
                )
                .collect::<Vec<_>>();
            let skills_suffix = format!(
                " (v{VERSION}) -> {}",
                expected_skills_dir(*agent, &custom, home.path()).display()
            );
            assert!(
                lines[0].starts_with(&format!("{}: installed ", agent.name()))
                    && !lines[0].contains("installed preset")
                    && !lines[0].contains("installed extension")
                    && lines[0].ends_with(&skills_suffix),
                "skills line first: {lines:?}"
            );
            assert_eq!(lines[1..], expected, "{}", agent.name());
        }
    }

    #[test]
    fn opencode_preset_failure_fails_installation() {
        let home = tempfile::tempdir().unwrap();
        let base = home.path().join("preset-base");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("agents"), "blocked parent").unwrap();
        let paths = agent_paths(
            &|name| Ok((name == "OPENCODE_CONFIG_DIR").then(|| base.display().to_string())),
            home.path(),
            CodingAgent::Opencode,
        )
        .unwrap();
        let mut output = Vec::new();
        let failure = install_agent(CodingAgent::Opencode, &paths, &mut output)
            .expect_err("a blocked preset target fails installation");
        assert!(
            failure.message().starts_with(&format!(
                "failed to install preset into {}: ",
                base.join("agents/cafleet.md").display()
            )),
            "{}",
            failure.message()
        );
        let lines = output_lines(output);
        assert_eq!(lines.len(), 1, "only the completed skills line: {lines:?}");
        assert!(
            lines[0].starts_with("opencode: installed ")
                && lines[0].ends_with(&format!(
                    "-> {}",
                    home.path().join(".config/opencode/skills").display()
                )),
            "{lines:?}"
        );
        assert!(!base.join("agents/cafleet-ask.md").exists());
        assert!(
            !base.join("plugins").exists(),
            "extensions install after presets"
        );
    }

    #[test]
    fn opencode_extension_failure_reports_only_completed_installation_steps() {
        let cases = [("blocked plugin parent", false), ("record write", true)];
        for (case, fail_record) in cases {
            let home = tempfile::tempdir().unwrap();
            let base = home.path().join(".config/opencode");
            let agent = CodingAgent::Opencode;
            let mut paths = agent_paths(&|_| Ok(None), home.path(), agent).unwrap();
            let plugins = base.join("plugins");
            let targets = extension_targets(agent, &base);
            let failed_target = if fail_record {
                let extension = paths.extension.as_mut().unwrap();
                extension.record = "missing/cafleet.executable";
                plugins.join(extension.record)
            } else {
                std::fs::create_dir_all(&base).unwrap();
                std::fs::write(&plugins, "blocked parent").unwrap();
                targets[0].1.clone()
            };
            let mut output = Vec::new();
            let failure = install_agent(agent, &paths, &mut output).expect_err(case);
            assert_eq!(failure.exit_code(), 1, "{case}");
            assert!(
                failure.message().starts_with(&format!(
                    "failed to install extension into {}: ",
                    failed_target.display()
                )),
                "{case}: {}",
                failure.message()
            );
            let presets = expected_presets(agent, &base)
                .into_iter()
                .map(|(_, target)| {
                    format!(
                        "opencode: installed preset (v{VERSION}) -> {}",
                        target.display()
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(output_lines(output)[1..], presets, "{case}");
            if fail_record {
                assert_embedded_extensions(&targets);
            } else {
                assert_eq!(std::fs::read(plugins).unwrap(), b"blocked parent", "{case}");
            }
        }
    }

    #[test]
    fn opencode_default_installation_uses_the_native_config_directory_for_every_asset() {
        let home = tempfile::tempdir().unwrap();
        let paths = agent_paths(&|_| Ok(None), home.path(), CodingAgent::Opencode).unwrap();
        let base = home.path().join(".config/opencode");
        install_agent(CodingAgent::Opencode, &paths, &mut Vec::<u8>::new()).unwrap();
        for (source, target) in expected_presets(CodingAgent::Opencode, &base) {
            assert_eq!(
                std::fs::read(&target).unwrap(),
                preset(source).unwrap(),
                "{}",
                target.display()
            );
        }
        assert_embedded_extensions(&extension_targets(CodingAgent::Opencode, &base));
        assert_executable_record(&base.join("plugins/cafleet.executable"));
    }
}
