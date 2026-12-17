# Coding agents

Select a member backend through the CLI’s `--coding-agent` choices; mixed-backend members share the same broker contracts, and the placement's `coding_agent` column records the value.

| Backend | Product | How the pane loads requested skills |
|---|---|---|
| `claude` | Claude Code | Invokes each installed skill through the Skill tool |
| `codex` | OpenAI Codex CLI | Reads installed manifests and referenced sections by absolute path |
| `opencode` | opencode.ai | Reads installed manifests and referenced sections by absolute path |

Plain `cafleet setup` installs assets for every supported backend in one run, and `--coding-agent` narrows the selection; [Quickstart](../quickstart.md#configure) gives the starting configuration.

- `cafleet fleet create --coding-agent` is required operator-declared metadata naming the backend the Director actually runs on: cafleet does not spawn the root Director's process and cannot detect what already runs in the calling pane. `fleet create` records the calling pane and its multiplexer server after confirming the pane, and asks you for the pane ID and server when it cannot ([Director pane verification](members.md#director-pane-verification)).
- `cafleet member create --coding-agent` selects the spawned backend and is recorded as placement metadata; when omitted, the member inherits the spawning Director's placement backend.

Run the root Director on a backend whose Director verdict is `yes` and members on backends whose Member verdict is `yes`; a backend whose Director verdict is `no` runs only as a member. [Role eligibility](https://github.com/himkt/cafleet/blob/main/SPEC.md#role-eligibility) records each backend's verdicts with their evidence.

## Director requirements

A Director backend needs two capabilities, checked independently: goal lifecycle controls, from the backend itself or a CAFleet extension supporting the full goal lifecycle across compaction and restarts, and pane delivery. With pane delivery, the fleet's member runners type a preview of each pending message into the Director's pane, which starts a turn when the Director is idle. They type only while the backend's bundled profile recognizes the Director's composer as empty with no dialog open, on both tmux and herdr ([Role requirements](https://github.com/himkt/cafleet/blob/main/SPEC.md#role-requirements) defines the requirement and its probe). Each bundled backend supplies them as follows, and [Role eligibility](https://github.com/himkt/cafleet/blob/main/SPEC.md#role-eligibility) records which requirements its evidence establishes:

| Backend | Director launch | A preview during a running turn | Goal |
|---|---|---|---|
| `claude` | Your usual Claude Code session | Waits for the end of the turn | Native `/goal` |
| `codex` | Your usual Codex session | Joins the running turn without interrupting it | Native `/goal` |
| `opencode` | OpenCode 2.2.0 or later as `opencode mini --standalone` from the project directory, with the default agent | Waits for the end of the turn | The CAFleet plugin's `/cafleet-goal` command |

The [bundled Director delivery capability](https://github.com/himkt/cafleet/blob/main/SPEC.md#director-delivery-capability) lists the backends that identify the editable region from its native layout even as status rows change. Delivery waits while a draft or dialog is present or the editable region cannot be verified. A Claude Code Director's empty editor is recognised from the bare `❯` prompt it shows after its first turn, without the faint placeholder: at idle, and during a running turn while the footer shows `esc to interrupt`. Every Director editor is recognised from how its parts are coloured relative to each other, so any theme palette works. An idle editor holding only spaces looks the same as an empty one in Claude Code, and in OpenCode themes that draw typed text in the same colour as the editor's blank padding. On tmux the cursor after the spaces gives the draft away, so delivery waits until you clear it. On herdr, which reports no cursor, it counts as empty and the preview is typed after the spaces; the staged-text check then finds the extra spaces and withholds Enter, leaving the preview in the editor for you to send or clear. Each preview is typed in the backend's measured framing: Codex receives it as one bracketed paste, so a long preview arrives as a single paste rather than a burst of keystrokes, and Claude Code and OpenCode receive plain text. After typing a preview, the runner checks the complete staged text before sending Enter. tmux can read a smaller part of the pane when it contains all the evidence for the current check. herdr reads the whole visible pane.

Each preview is fitted to the Director pane's current size, so a small pane receives a shorter form that still asks for `message poll`, while a full preview carries the whole message and is consumed at delivery. A pane too small for any form waits until it grows ([Pane size](members.md#pane-size)). `cafleet doctor` warns about a Director pane below its backend's minimum. A herdr tab that is not on screen keeps the size it last had on screen, so a preview into a hidden Director tab can be shorter than the tab's layout suggests. [Receive results](../mixed-backend-team.md#receive-results) covers the points where the Director polls by hand.

The shared OpenCode background service passes no client environment to plugins, so it is not a supported Director launch.

For OpenCode, `cafleet setup` installs the CAFleet plugin beside the skills and presets and records the `cafleet` executable it runs; `cafleet doctor` checks that the plugin matches the CLI's embedded copy. The plugin tools take the Director's ID and run only for a root Director. The OpenCode member presets deny these tools.

## Launch modes

New members run through the CAFleet PTY runner with declared detection coverage. Claude and Codex default to an `auto` mode, where native automatic review or a fixed policy decides requests. OpenCode defaults to a `manual` mode. For example, its `cafleet-ask` preset opens a native form when a command needs a decision.

Run `cafleet member create --help` for the installed backend choices and defaults. The [SPEC launch policy and capability registry](https://github.com/himkt/cafleet/blob/main/SPEC.md#launch-policy-and-capability-registry) maps each mode to its class. To configure approvals, follow the [backend configuration](#backend-configuration) for your host.

Every Codex member runs with `--no-daemon`, as its own Codex session outside the shared background server, so its commands always see the member's own pane.

The Director handles an approval prompt the member's bundled runner profile recognizes as a [runtime event](members.md#consume-a-runtime-event); an unrecognized one, such as in a pane narrower than the profile's captured layouts, is answered manually on the member's native surface. A Member-eligible backend's profile recognizes every approval prompt its default mode can show outside its recorded layout limits ([Role requirements](https://github.com/himkt/cafleet/blob/main/SPEC.md#role-requirements)). Each backend's launch configuration supplies broker access, subject to native and managed rules. [Choose a native policy](members.md#choose-a-native-policy) covers mode selection and profile coverage; the [spawn argv contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#per-backend-spawn-argv-exact-token-by-token) specifies child arguments, defaults and sandbox boundaries.

## cafleet usage from a member pane

An assigned member opens the exact role heading in its spawn prompt first, then resolves its own backend bindings and loads the requested skills. Design-document team members load both `cafleet` and `cafleet-design-doc` and continue their assigned workflow. The [member prompt example](../mixed-backend-team.md#create-and-dispatch-a-member) shows the ready and poll commands and when previews require a poll.

The cafleet CLI works unchanged from any backend pane. `cafleet member create` renders the spawn prompt's identity and database placeholders to literals, so a member reads its IDs as plain text lines (e.g. `FLEET ID: 1`, `YOUR MEMBER ID: 4`) and passes them explicitly on every command, including a non-default database as [Storage](storage.md#backend) describes; the [spawn-prompt substitution contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#spawn-prompt-substitution) lists each placeholder and its label line. Each backend honors a leading-`!` shell shortcut on its input line, including the minimal `mini` interface of OpenCode member panes; [backend capabilities](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-capabilities) compares their sandbox and shell-command posture. `cafleet member exec` submits a visible native command through the runner ([Deliver generated input](members.md#deliver-generated-input)), and a member routes a command its harness does not run through the Director ([Command routing](members.md#command-routing)). The [CLI specification](https://github.com/himkt/cafleet/blob/main/SPEC.md#63-cli) is the full command reference.

## One-shot command isolation

Members and the Director run each `cafleet` command as the only command of its shell-tool invocation, so the host's single-command permission rules match it; a compound line can fail with a permission error even when every command in it is allowed.

## Model choice

Before each spawn, the Director resolves the member's backend and model from the installed CAFleet skill's Director policy, which owns the exact rules, and that backend's model catalog — exact spawn tokens, Claude aliases, reviewed capability classes, standard input/output prices and official sources, most to least capable within each backend — then passes `--coding-agent` and `--model`; the CLI only forwards the model. The OpenCode catalog lists every Console model (`opencode/` prefix) not past its published deprecation date and every OpenCode Go model (`opencode-go/` prefix).

Name a model, a backend or both. A bare Claude or GPT reference selects Claude Code or Codex on any fleet. A provider-prefixed reference such as `opencode/glm-5.3`, naming OpenCode, or a bare name only OpenCode offers that uniquely matches a catalog ID selects OpenCode; an OpenCode model named without a provider uses the Go form when your providers offer it, otherwise the Console form. The Director asks you to resolve an unknown, ambiguous or mismatched reference, a missing suitable model or an OpenCode model your providers do not offer.

Explicit backend, model and effort values are overrides. Only the exact phrase `cost efficiency mode` in your originating request activates cheapest-capable selection for ordinary members: the Director chooses a backend, then compares models within it, preferring models in your OpenCode Go subscription as effectively free. Otherwise ordinary members use the backend's other-member default; reviewers use their role defaults, including supported effort levels. The catalog is refreshed at least every 30 days through the model-refresh workflow; a stale catalog disables cost efficiency mode until a refreshed release ships. Prices are planning estimates and classes reviewed judgments, not invoice guarantees or provider benchmark claims.

Evidence of insufficient capability can trigger a replacement with a strictly stronger model on the same backend, a bounded number of times per task; a user-pinned model requires your decision first.

`cafleet member create --model <string>` forwards the value to the backend's model flag; omitted, the binary's default applies. Claude and Codex pass any value through and let the binary reject unknown models, so a new model needs no CAFleet release. OpenCode requires `<provider-id>/<model-id>`, checked at creation ([model selection contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#model-selection)).

## Reasoning effort

`cafleet member create --effort <level>` forwards a reasoning-effort level to the spawned backend binary. Unlike `--model`, the level is validated per backend at create time, before any registration or multiplexer side effect; omitted, the binary uses its own default. OpenCode has no reasoning-effort control, so omit the flag for OpenCode members. The [reasoning effort contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#reasoning-effort) lists each backend's levels and forwarding form.

## Backend differences

The backends differ in reasoning effort, pane titles and sandbox isolation, as the [backend capabilities table](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-capabilities) compares. herdr labels every member pane with its member ID and name and tmux titles it, though an agent may retitle a tmux pane; `cafleet member list` shows each member's `window` and `pane_id`.

The backend's measured framing and plain-input limit determine which [preview forms](members.md#pane-size) are eligible. The [bundled profile contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#bundled-profiles-and-native-screen-fixtures) owns the measured values.

## Backend configuration

[Quickstart](../quickstart.md#configure) gives each backend's starting configuration; this section explains it and lists fixes for common symptoms.

### Config directories

`CLAUDE_CONFIG_DIR` and `CODEX_HOME` relocate their backend's installed assets; `OPENCODE_CONFIG_DIR` relocates only the OpenCode presets and plugin, leaving its skills under `~/.config/opencode/skills`. Set the variable where you run `cafleet setup` and `cafleet member create`: `member create` forwards only the selected backend's variable to the member, which then reads the configuration CAFleet installed into. The [config-dir resolution contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#config-dir-resolution) specifies validation and every install target.

### Working-directory trust

Before unattended startup, open the backend in the working directory and accept
any native folder-trust prompt. Follow its displayed scope; worktrees may need
separate consent. Command permissions apply separately.

### Claude Code configuration

Start with the recommended `auto` profile in [Quickstart](../quickstart.md#claude-code). For a Director using another [supported permission mode](#launch-modes), set `permissions.defaultMode` to that mode and add `Bash(cafleet *)` to `permissions.allow`. Both profiles pre-approve what members need beyond their broker commands; in auto mode the classifier reviews every other member call and every Director command no rule matches, so that profile carries no `Bash(cafleet ...)` entry.

| Entry | Profile | Needed by | Why |
|---|---|---|---|
| `Bash(cafleet *)` | Other modes | The Director | One pattern pre-approves every subcommand the Director runs, for every fleet, because IDs are literal integer arguments |
| `Skill(cafleet)`, `Skill(cafleet-design-doc)` | Both | The Director and design-document team members | Design teams load both installed skills through the Skill tool. Plain CAFleet teams load `cafleet`. |
| `Read(~/.claude/skills/**)` | Both | The Director and every member | Role and reference pages of an installed skill sit outside the working directory; under a relocated `CLAUDE_CONFIG_DIR`, use that directory's `skills/**` |
| `Edit`, `Write` | Both | Every member that writes files | A matching entry pre-approves the member's edits; no entry covers a protected path such as `.git` or `.claude` |
| The `member prompt`, `member exec` and `member press` prefixes under `ask` | Both, optional | The Director | The operator confirms each Director dispatch, including each `member exec` for a member's denied or refused command; `ask` entries outrank allow entries |

`defaultMode` selects auto mode only from user-level or managed settings. `Edit` and `Write` apply to every session that reads the settings file, your own included; to confine them, replace both with a path rule such as `Edit(~/work/**)`, which covers every file-editing tool.

A claude member needs no broker allow rule: cafleet passes `Bash(cafleet message *)` on its spawn command line. A `deny` or `ask` rule matching a broker command, the managed setting `allowManagedPermissionRulesOnly` or a blocking `PreToolUse` hook still stops it. A member whose shell command is denied or refused by auto mode asks its Director to run it, and Director-only commands refuse a member's own ID ([Command routing](members.md#command-routing)).

| Symptom | Cause | Resolution |
|---|---|---|
| A member reports a refused or denied shell command | Auto mode's classifier refused it, or a `deny` rule matched it | Add an allow entry for the command |
| A member reports a refused or denied file edit | No `Edit` entry matches, or the path is protected | Add `Edit` and `Write` or widen the path rule; for a protected path, the Director makes the edit |
| The Director is prompted for every `cafleet` command | The session runs in a non-auto mode with the auto mode profile | Switch the session to auto mode, or use the other-modes profile |
| The classifier blocks a Director `cafleet` command | Auto mode judged the action outside the request | Add an allow pattern for that subcommand |
| `defaultMode: "auto"` has no effect | It is set in a project or local settings file, or auto mode is unavailable for the organization or model | Move it to `~/.claude/settings.json`; when auto mode is unavailable, use the other-modes profile |

Claude Code can show two auto-mode dialogs in a member pane after a turn: `Make auto mode your default permission mode?` when your `~/.claude/settings.json` pins a non-`auto` `defaultMode`, and `Teach auto mode about your environment?` in auto mode. The runner holds input behind each and sends the Director a question event. The Director dismisses the first with `No, keep …` and the second with `Not now`, asking you before `Don't show again`; each answer changes only that dialog's flag in the member's Claude configuration. CAFleet never sends the `Yes` choices; answer them in the member pane if you want them.

When a claude member asks a question with its AskUserQuestion tool, the runner holds input behind the form and sends the Director a question event that lists no choice. The Director relays the question to you, and you answer it in the member pane.

### Codex configuration

#### Command rules and sandbox access

`cafleet setup` installs `~/.codex/rules/cafleet.rules`; restart Codex to load it
and keep custom rules beside it. Matching `allow` rules permit execution outside
the sandbox, subject to [stricter rules and managed policy](https://learn.chatgpt.com/docs/agent-configuration/rules).

Under `[sandbox_workspace_write]`, add `network_access = true` only for blocked
multiplexer socket access, or `writable_roots = ["/absolute/database/directory"]`
for an otherwise unwritable [database directory](storage.md#backend).

#### Director approval policy

Use `approval_policy = "on-request"` when current policy prevents needed escalation.
`approvals_reviewer` selects `user` (you) or `auto_review` (automatic review);
changing policy preserves that selection. Keep a working automatic reviewer.
`approval_policy = "never"` cannot request escalation. [Quickstart](../quickstart.md#codex)
configures the Director; `--permission-mode` selects member policy.
[Managed policy and reviewer decisions](https://learn.chatgpt.com/docs/sandboxing/auto-review) still govern execution.

### OpenCode configuration

`cafleet setup` installs both agent presets into `~/.config/opencode/agents/` and the CAFleet plugin as `~/.config/opencode/plugins/cafleet.ts`, with a `cafleet.executable` file naming the `cafleet` it runs; rerun setup after moving or upgrading the CLI. Both presets allow only the member's broker message commands. The default `cafleet-ask` opens a native permission form for the Director to answer for every other shell command, and `cafleet` denies it without a prompt. Keep member panes wide enough that each form and its command show in full, or expect to answer some forms on the member's pane. A broker `message send --file` naming a `.env` file copies its contents into a message despite the presets' `.env` file-tool denials. Neither preset is an OS-level sandbox: keep every loaded OpenCode configuration free of MCP servers, submit one shell command per invocation, and use the `codex` backend for kernel-enforced isolation.

While a goal is active the plugin continues the session turn by turn, pausing the goal after three continuation turns without reported progress or after 50 continuations; `/cafleet-goal resume` restarts it with a fresh continuation budget.

If the first continuation fails to queue when starting or resuming a goal, the plugin pauses the goal and reports the queue error. Use `/cafleet-goal status` to inspect the stored state and `/cafleet-goal resume` to retry after addressing the error.

OpenCode allows every action by default, so the plugin tools run on a default Director without a prompt. If your configuration adds a broad `ask` or `deny` rule, add this rule after it so the Director keeps the plugin tools:

```json
{ "action": "cafleet", "resource": "*", "effect": "allow" }
```
