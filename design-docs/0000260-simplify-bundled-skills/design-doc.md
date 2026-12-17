# Simplify bundled skills

**Status**: In Progress
**Progress**: 7/7 tasks complete
**Last Updated**: 2026-12-17

## Overview

Flatten the CAFleet and design-document skill bundles into eight files. Give shared operations and each role a single authoritative location so teammates can start from their assigned section and read only the references their work requires.

## Success Criteria

- [x] The source bundle and each supported backend's isolated installation contain the exact eight paths specified below. Reinstalling a prior layout removes its obsolete files and preserves unrelated skills.
- [x] Every live prompt, rule, skill and documentation example uses the new paths and headings. Relative Markdown links and spawn role targets resolve, and the create and execute phase gates, CLI behavior, permission boundaries and model policy are preserved.
- [x] Static walkthroughs of the startup examples show a single instruction to read each required section, both requested skill loads for design members, and correct ready, poll and dispatch behavior. Report the bundle and startup measurements against the estimates.
- [x] A fresh design-document team demonstrates role selection, handshake and role-specific activity from an isolated candidate installation. The live record includes observed reads, loader overhead and verified teardown.

---

## Background

At baseline `96eabac5`, the 17 bundled Markdown files contain 2,027 lines and 26,197 words. The Codex Programmer's seven-file reference set covers 483 lines and 4,796 words when counted with the complete Codex section of the backend reference. The current startup instructions repeat role, backend, core and workflow guidance across nested files. The other cost is maintenance: repository rules, local skills and published prompts each depend on the current paths.

---

## Specification

### Flat layout and ownership

Paths are relative to `assets/skills/`. Keep both skill manifest names and their native loader entry points.

| Target path | Authoritative content and source |
| --- | --- |
| `cafleet/SKILL.md` | Shared broker startup and overlay resolution, identity, database selection, send/poll/show, and `## Member` from `roles/member.md`. Keep named sections for BASE, command execution and denial routing. |
| `cafleet/director.md` | Director authority, startup, supervision, spawn rendering, model selection and replacement, observation and recovery, and shutdown. Merge `roles/director.md` and the triggered procedures in `reference/model-selection.md`. |
| `cafleet/cli.md` | Command registry, invocation and output contracts, preview shapes, delivery and exact errors from `reference/cli.md`. |
| `cafleet/coding-agents.md` | Backend headings, runtime bindings and caveats, role eligibility and model catalogs/defaults from `reference/coding-agents.md`. Preserve model data and its freshness metadata. |
| `cafleet-design-doc/SKILL.md` | Main-session dispatch, format-only routing, assigned-member entry and `## Coordination protocol` from `reference/coordination.md`. |
| `cafleet-design-doc/create.md` | Create Director phases and the authoritative `## Drafter` and `## Reviewer` sections. The Drafter section owns fresh, resume and review-only entry points. |
| `cafleet-design-doc/execute.md` | Execute Director phases and the authoritative `## Programmer`, `## Tester`, `## Verifier` and `## Reviewer` sections. Keep TDD and Programmer-only composition and the conditional Verifier and fresh Reviewer gates. |
| `cafleet-design-doc/guidelines.md` | Document template, task-scope resolution, numbering and completeness from `reference/guidelines.md`, consulted on demand. |

A producer links to the owner of a rule. The CAFleet core owns when members send and poll, the Director guide owns Director-side decisions, and the CLI reference owns command facts and output interpretation. Backend-specific behavior lives under its backend heading and links to the relevant procedure. Keep each workflow phase, ownership rule and error path where an agent uses it. Remove repeated explanations and redundant startup lists after reconciling them against the authoritative text.

The broker continues to transport ordinary text for every team. The verb, pointer and role-tagged `COMMENT` marker protocol applies to design-document teams and workflows that explicitly adopt it. Preserve its vocabulary, pointer placement, marker lifecycle, anchorless statuses and payload exemptions. `clean-docs` continues to adopt it with its own scanner role and run pointers. Preserve the existing CLI, message delivery, permission and approval behavior, BASE containment and no-BASE handling, backend/model selection and both workflows' review and user gates. This is a documentation and prompt migration built on the existing installer and broker.

### Spawn and startup

Render `ROLE DEFINITION` with an absolute path and a separate exact heading title, for example `Open /tmp/probe/.codex/skills/cafleet-design-doc/create.md at the "Drafter" section`. Validate both against the selected installation when rendering. External workflows supply their own file and heading.

The skeleton itself supplies the ready and poll commands, database rule, missing-target procedure and absolute reference paths. Keep the five CLI placeholders `{fleet_id}`, `{director_member_id}`, `{member_id}`, `{coding_agent}` and `{database_url}`, BASE when available, audit rules and host prerequisites. Workflow deltas select the role, mode, inputs, hard constraints and start cue. Update hard lines naming relocated files and render them verbatim from the new deltas. Use compact references within the existing transport limits.

1. Open the assigned role section first using a non-shell text reader when available. Resolve the executing backend's runtime bindings, loader and notes under its heading in `cafleet/coding-agents.md`. Honor host prerequisites before dependent actions.
2. Load `cafleet`. Both design workflow deltas also request `cafleet-design-doc`. Claude Code invokes both through Skill. Absolute-path loaders read both manifests from the supplied installation. The design manifest sends assigned members directly to shared coordination and their existing assignment. Only main-session requests dispatch a team. Require each section once and reuse content already supplied by the loader.
3. Send bare `ready` as the first operational broker command and poll the member's inbox with `--json`. Use literal IDs and pass the supplied non-default database URL on every command. Record full previews directly and poll once per shorter preview. Keep pre-report polling, message-ID deduplication and Director wake behavior.
4. If the assigned file or heading is missing, complete the prompt's handshake, then send the Director a plain startup status such as `role-unavailable path=/tmp/probe/.codex/skills/cafleet-design-doc/create.md heading=Drafter`. This anchorless status needs no document or marker. Hold assigned work. The Director verifies the installation, corrects the target and routes the corrected reference or replaces the member before dispatching work.
5. Consult `guidelines.md` when a task requires document format, numbering, task-folder resolution or a completeness check. Look up exact command details in `cli.md` as needed.

| Startup example | Required bundled reads in order | First assignment |
| --- | --- | --- |
| Codex create Drafter | `create.md` → Drafter, `coding-agents.md` → Codex runtime, CAFleet `SKILL.md` → Member, design `SKILL.md` → Coordination protocol | Read task context and send clarification before writing any design file. |
| Codex execute Programmer | `execute.md` → Programmer and assigned composition, `coding-agents.md` → Codex runtime, CAFleet `SKILL.md` → Member, design `SKILL.md` → Coordination protocol | Read the target design and act on the Director's routed assignment within the assigned source/test ownership. |
| Plain CAFleet member | CAFleet `SKILL.md` → Member, `coding-agents.md` → own runtime, reuse the CAFleet core | With BASE omitted, send `audit-disabled no BASE in spawn prompt` once after the handshake and exchange a free-text assignment and report using CAFleet guidance alone. |

For example, a Drafter assigned member ID `3` by Director ID `2` with an explicit database uses these two independent shell invocations:

```bash
cafleet message send --from-member-id 3 --to-member-id 2 --database-url sqlite:////tmp/cf-check/team.db "ready"
cafleet message poll 3 --json --database-url sqlite:////tmp/cf-check/team.db
```

For main-session create/execute, the design-document manifest dispatches to the selected workflow. Resolve the executing backend and read the CAFleet core and Director guidance before registering or spawning. Use `guidelines.md` to resolve the document. In format-only use, consult the relevant guidelines directly.

### Migrate live consumers in the same change

| Consumer | Migration |
| --- | --- |
| Bundled files and spawn prompts | Switch cross-links and role deltas to the new paths and exact headings, including the common skeleton, create resume/review-only mode and execute hard lines. Keep all intentional protocol links scoped to their users. Remove superseded files in the same change. |
| `docs/docs/mixed-backend-team.md` and `docs/docs/contributing.md` | Rewrite the example prompt itself to open the CAFleet core at Member, load the backend heading from the new path and follow the same ready/poll and preview rules. Update contributor guidance to the flat overlay and authoritative sections. Align the overview and coding-agents pages with assigned-member startup and keep both design-team Skill calls in the Claude permissions example. |
| `.claude/rules/commands.md` and `.claude/rules/documentation-maintenance.md` | Redirect member command execution and denial routing, task-scope resolution, Director model policy and backend template ownership. Reconcile required-reading language with role-first startup and backend binding before use. |
| Local CAFleet-using skills | Update `cafleet-model-list-refresh` paths and model ownership, `skill-author` authoring and spawn guidance, and `clean-docs` core, roles, protocol and role target cues. Retain the local `clean-docs` role file and its section-specific deltas. |
| Build, setup and development installation | Check `build.rs`, `src/assets.rs`, `src/cli/setup.rs`, the local install tasks and release packaging against the eight-path layout. The embedded tree is discovered recursively and setup replaces each owned skill directory. Validate both consumers of the layout and adjust any live install reference that assumes nested files. |

Make coordination conditional in the `skill-author` prerequisite table. State that `summarize-pr` adopts the design protocol for its summary artifact. Point that example and `clean-docs` to the design manifest’s protocol section. Define the disabled-audit status in the CAFleet core itself. Check the plain member case above with only the CAFleet bundle available.

Search the tracked live tree for old relative and absolute paths, retired heading links, role-file conventions and embedded prompt text. Resolve Markdown destinations and heading fragments, including cross-skill links in the installed copies. Keep historical design and research artifacts as records of their original layouts.

### Measurement and isolated validation

Use `wc -l -w` over the bundled Markdown files, including manifests, and report file, line and word totals. Compare with the estimates of 900–1,200 total lines and three to four startup files. Explain differences, retaining required behavior.

- For each static walkthrough, render the prompt and follow required references through the first assignment or payload. Record the ordered sections and count distinct files through the handshake and through that assignment separately. Count any additional required reads, including on-demand guidance. Compare the Codex Programmer with the seven-file baseline by counting the full contents of required files except `coding-agents.md`, where both measurements use the entire Codex section. Check missing-target handling and the plain no-BASE case from the prompts and referenced text.
- For live participants, record the backend, actual loads and sections observed in tool or pane output, including repeated or whole-file reads imposed by the loader. Identify any unobservable details explicitly. Only observed sessions support claims about actual reads. A static prompt review covers roles outside the live trial.

The executing Director owns isolated setup, probe launch, lifecycle and teardown. Keep the implementation fleet on its original runtime, installation and database. Run the probe with its own Director pane, members, temporary repository and database. The executing Director records sanitized commands, outcomes and observations in `<BASE>/.verification/startup.md` and gives that absolute path to the execute Verifier. The Verifier checks each criterion against the evidence, records results at its assigned destination and routes gaps for recheck. The executing Director supplies the evidence to the fresh Reviewer.

1. Build the candidate with `mise //:build` and use the resulting executable by absolute path for setup. Give the probe a fresh short temporary root, an isolated `HOME`, isolated config directories and an explicit SQLite URL under that root. Set or clear inherited configuration overrides so they resolve there. In particular, OpenCode skills resolve under the isolated home's `.config/opencode/skills` regardless of `OPENCODE_CONFIG_DIR`. Use the candidate binary for broker commands and in the probe's `PATH` where prompts invoke `cafleet`.
2. Run setup with the explicit URL. For each supported backend, compare the two owned skill directories to the eight-path manifest and source bytes. Seed a prior tree from the baseline and an unrelated sentinel skill into the isolated directories, then run setup again. Verify removal of the old nested paths, identical candidate bytes and the sentinel's preservation. Validate the local working-tree installation path in the same kind of disposable environment, away from user-scope installs.
3. Launch a dedicated Director session on a separate tmux server in the disposable repository. Have it run doctor and register one real create team. Use eligible backends, the candidate install and its explicit URL for every probe command, including teardown. Supply backend authentication through authorized means and keep it out of evidence. Resolve native trust or permission prompts on the isolated backend. Give the team five minutes from the first spawn attempt to produce startup evidence. Start the Drafter and Reviewer through the installed create workflow. Verify that each opens its own named section in the installed `create.md`, sends one initial `ready` before any other broker command, and polls its own inbox. Observe the Drafter's clarification and the Reviewer's wait or a Director-routed benign assignment. Keep sanitized pane excerpts showing role selection and command order plus the explicit URL, installed root and message IDs. Review the execute startup and other composition cases against rendered prompts.
4. Stop at the startup checkpoint or deadline, keeping the probe separate from an actual design approval. On success or failure, delete probe-owned members, verify the root-only roster, delete the fleet and verify its absence using the same URL. Shut down the dedicated tmux server and remove disposable probe state after retaining the sanitized evidence. Preserve existing user settings, production installs and active fleets throughout. A timeout, blocked launch or missing required evidence leaves verification open. Record the cause, resolve it and rerun the live check before acceptance.

---

## Implementation

> Task format: `- [x] Done task <!-- completed: 2026-02-13T14:30 -->`
> When completing a task, check the box and record the timestamp in the same edit.

### Step 1: Align site guidance and bundled skills

- [x] Check `SPEC.md` for affected contracts, migrate site examples and contributor guidance, then check README coverage in documentation-maintenance order. <!-- completed: 2026-12-17T19:46 -->
- [x] Flatten the CAFleet skill, consolidate member and Director procedures, and verify CLI and backend contract coverage against the source sections. <!-- completed: 2026-12-17T19:51 -->
- [x] Flatten the design-document skill, move roles into named workflow sections, and separate shared coordination in the manifest from on-demand guidelines. <!-- completed: 2026-12-17T19:51 -->

### Step 2: Migrate startup and consumers

- [x] Update the shared spawn skeleton, workflow deltas, project rules and local skills in that order. Inspect rendered prompts, resolve links, search for obsolete references and run `mise //docs:build`. <!-- completed: 2026-12-17T19:54 -->

### Step 3: Verify installation and startup

- [x] Run `mise //:test` and `mise //:lint`. Have the executing Director verify isolated fresh installation and replacement across supported targets and install paths. <!-- completed: 2026-12-17T20:02 -->
- [x] Run the bounded live create-team startup, retain sanitized role selection and handshake evidence, and verify teardown. <!-- completed: 2026-12-17T20:15 -->
- [x] Report the bundle and startup measurements, address contract gaps, and record how the resulting startup traces compare with the baseline. <!-- completed: 2026-12-17T20:15 -->

### Verification record

The candidate uses eight flat files. `wc -l -w` over the tracked bundle reports 1,564 lines and 21,556 words. CLI contracts and backend data account for 808 lines, including exact errors, recovery conditions and the full model catalog. These details explain most of the difference from the estimated range.

| Static walkthrough | Files through handshake | Files through first assignment | Reading order |
| --- | --- | --- | --- |
| Codex Drafter | 4 | 4 | Drafter in `create.md`, Codex bindings, CAFleet Member, design coordination. The template adds one file when drafting begins. |
| Codex Programmer | 4 | 4 | Programmer and composition in `execute.md`, Codex bindings, CAFleet Member, design coordination. |
| Plain member without BASE | 2 | 2 | CAFleet Member, own backend, reuse core for disabled audits and ordinary messages. |

Counting the full required files and the complete Codex section gives 350 lines and 4,380 words for the Programmer. Static renders covered create modes, execution compositions, plain membership, missing-role handling, the handshake and both local `clean-docs` roles. The latter resolve the installed CAFleet and the repository-local manifest separately. Each design member requests both skill loads.

The documentation build, lint, release build and Rust tests passed (1,668 passed, 11 ignored). Isolated setup reproduced the source bytes on every backend, replaced the baseline directory trees and preserved an unrelated skill. The interactive checkout installer writes Codex skills to `~/.agents/skills` and retained 15 nested files on an in-place update. Following the contributor guide to back up the matching directories outside skill discovery first produced the eight expected paths at each destination and preserved the backup and unrelated skills. Local Markdown and role targets resolved.

An authenticated retry on a dedicated tmux server completed the live check with Codex 0.177.3. The Director verified its pane explicitly after doctor reported shared-server attribution limits. The Drafter and Reviewer each opened their own section of the installed `create.md` first, sent one initial `ready` and immediately polled their own inbox. The Drafter sent a clarification round about 42 seconds after the first spawn attempt. The Reviewer waited for the draft. The Director stopped before answering, verified a root-only roster after member deletion and then deleted the fleet. The fleet list was empty, and the dedicated server and temporary state were removed.

Both members opened four distinct bundled files through their first activity, with no repeated file reads observed. The Reviewer extracted the Codex section and read both manifests in full. The Drafter requested the full backend reference and both manifests in parallel. The tool clipped part of the OpenCode catalog while retaining the Codex section and requested manifests. These traces agree with the static create file count. The Programmer comparison of seven files to four remains a static measurement.

After review changes to the shared prompt, a new isolated run confirmed the same handshake and teardown in under a minute from member launch. The Drafter located the heading, read its section, opened the full backend reference alongside the CAFleet manifest, and loaded the design manifest. The Reviewer extracted its section, read the full backend reference and loaded both manifests. Each used four files through the handshake. The Drafter made an additional on-demand lookup in `cli.md` before sending the clarification, bringing the count through that payload to five. The Reviewer waited with four. These observed reads vary with the task and loader.
