# Coding agents

Select a member backend through the CLI’s `--coding-agent` choices; mixed-backend members share the same broker contracts, and the placement's `coding_agent` column records the value.

| Backend | Product | How the pane loads requested skills |
|---|---|---|
| `claude` | Claude Code | Invokes each installed skill through the Skill tool |
| `codex` | OpenAI Codex CLI | Reads installed manifests and referenced sections by absolute path |
| `opencode` | opencode.ai | Reads installed manifests and referenced sections by absolute path |

Plain `cafleet setup` installs assets for every supported backend in one run, and `--coding-agent` narrows the selection; [Quickstart](../quickstart.md#configure) gives the starting configuration.

- `cafleet fleet create --coding-agent` names the actual Director backend. It must match the verified [Director launch](director.md).
- `cafleet member create --coding-agent` selects the spawned backend and is recorded as placement metadata; when omitted, the member inherits the spawning Director's placement backend.

Check [Role eligibility](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#role-eligibility) for the current verdicts and goal mechanisms. Choose a backend marked `yes` for each role.

## Director requirements

Run `cafleet doctor` before registering a Director. The `<agent>.version` row compares the executable on PATH with the minimum version for Director delivery. A warning gives the minimum when the probe fails or finds an older version. You can still use a different version as a member and check its live behavior separately.

[Launch and register](director.md#launch-and-register) with a listed frontend at or above its minimum version. Registration also checks the live chat editor against the [PTY delivery requirements](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#pty-delivery-requirement).

| Backend | Preview during a running turn | Goal |
|---|---|---|
| `claude` | Waits for the turn to end | Native `/goal` |
| `codex` | Joins the turn without interrupting it | Native `/goal` |
| `opencode` | Waits for the turn to end | [CAFleet plugin](#opencode-configuration) command `/cafleet-goal` |

CAFleet stages previews using bracketed paste for Codex and plain text for Claude Code and OpenCode. Dialogs and unrecognized layouts hold [automatic submission](director.md#automatic-submission).

## Launch modes

[Choose a native policy](members.md#choose-a-native-policy) from `cafleet member create --help`. In `auto` modes a reviewer or fixed policy decides, though a reviewer may escalate. In `manual` modes the backend prompts for operations its rules leave undecided. Native and managed rules apply throughout.

| Backend | Default mode | Class | Member behavior |
|---|---|---|---|
| `claude` | `auto` | `auto` | [Claude Code](#claude-code-configuration) can still prompt for outside reads. |
| `codex` | `approve-for-me` | `auto` | Each member uses `--no-daemon` so commands see its own pane. |
| `opencode` | `cafleet-ask` | `manual` | The [preset](#opencode-configuration) controls shell access. |

See [launch policy](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#launch-policy-and-capability-registry) for every mode and [spawn arguments](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#per-backend-spawn-argv-exact-token-by-token) for sandbox boundaries.

[Member eligibility](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#role-requirements) requires automatic detection and request-bound allow and deny for every default-mode approval form within documented layouts. The Director handles recognized forms as [runtime events](members.md#consume-a-runtime-event). Answer clipped or unrecognized forms in the member pane.

Member behavior follows the backend across native versions, even if the version probe fails. Detection, answering and composer support are independent. With `coverage=unknown`, use manual input and check [prompt and command fallback](members.md#explicit-prompts-and-commands).

## cafleet usage from a member pane

An assigned member opens the exact role heading in its spawn prompt first, then resolves its own backend bindings and loads the requested skills. Design-document team members load both `cafleet` and `cafleet-design-doc` and continue their assigned workflow. The [member prompt example](../mixed-backend-team.md#create-and-dispatch-a-member) shows the ready command and how to receive assignments.

The cafleet CLI works unchanged from any backend pane. `cafleet member create` renders the spawn prompt's identity and database placeholders to literals, so a member reads its IDs as plain text lines (e.g. `FLEET ID: 1`, `YOUR MEMBER ID: 4`) and passes them explicitly on every command, including a non-default database as [Storage](storage.md#backend) describes; the [spawn-prompt substitution contract](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#spawn-prompt-substitution) lists each placeholder and its label line. Each backend honors a leading-`!` shell shortcut on its input line, including the minimal `mini` interface of OpenCode member panes; [backend capabilities](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#backend-capabilities) compares their sandbox and shell-command posture. `cafleet member exec` submits a visible native command through the runner ([Deliver generated input](members.md#deliver-generated-input)), and a member routes a command its harness does not run through the Director ([Command routing](members.md#command-routing)). The [CLI specification](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#63-cli) is the full command reference.

## One-shot command isolation

Members and the Director run each `cafleet` command as the only command of its shell-tool invocation, so the host's single-command permission rules match it; a compound line can fail with a permission error even when every command in it is allowed.

## Model choice

Before each spawn, the Director resolves the member's backend and model from the installed CAFleet skill's Director policy, which owns the exact rules, and that backend's model catalog — exact spawn tokens, Claude aliases, reviewed capability classes, standard input/output prices and official sources, most to least capable within each backend — then passes `--coding-agent` and `--model`; the CLI only forwards the model. The OpenCode catalog lists every Console model (`opencode/` prefix) not past its published deprecation date and every OpenCode Go model (`opencode-go/` prefix).

Name a model, a backend or both. A bare Claude or GPT reference selects Claude Code or Codex on any fleet. A provider-prefixed reference such as `opencode/glm-5.3`, naming OpenCode, or a bare name only OpenCode offers that uniquely matches a catalog ID selects OpenCode; an OpenCode model named without a provider uses the Go form when your providers offer it, otherwise the Console form. The Director asks you to resolve an unknown, ambiguous or mismatched reference, a missing suitable model or an OpenCode model your providers do not offer.

Explicit backend, model and effort values are overrides. Only the exact phrase `cost efficiency mode` in your originating request activates cheapest-capable selection for ordinary members: the Director chooses a backend, then compares models within it, preferring models in your OpenCode Go subscription as effectively free. Otherwise ordinary members use the backend's other-member default; reviewers use their role defaults, including supported effort levels. The catalog is refreshed at least every 30 days through the model-refresh workflow; a stale catalog disables cost efficiency mode until a refreshed release ships. Prices are planning estimates and classes reviewed judgments, not invoice guarantees or provider benchmark claims.

Evidence of insufficient capability can trigger a replacement with a strictly stronger model on the same backend, a bounded number of times per task; a user-pinned model requires your decision first.

`cafleet member create --model <string>` forwards the value to the backend's model flag; omitted, the binary's default applies. Claude and Codex pass any value through and let the binary reject unknown models, so a new model needs no CAFleet release. OpenCode requires `<provider-id>/<model-id>`, checked at creation ([model selection contract](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#model-selection)).

## Reasoning effort

`cafleet member create --effort <level>` forwards a reasoning-effort level to the spawned backend binary. Unlike `--model`, the level is validated per backend at create time, before any registration or multiplexer side effect; omitted, the binary uses its own default. OpenCode has no reasoning-effort control, so omit the flag for OpenCode members. The [reasoning effort contract](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#reasoning-effort) lists each backend's levels and forwarding form.

## Backend differences

Compare [backend capabilities](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#backend-capabilities) for reasoning effort and sandbox isolation. See [Pane layout](members.md#pane-layout) to identify members by pane title or label.

The backend's measured framing and plain-input limit determine which [preview forms](members.md#pane-size) are eligible. The [measured submission plans](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#measured-submission-plans-and-settle-intervals) owns the measured values.

## Backend configuration

[Quickstart](../quickstart.md#configure) gives each backend's starting configuration; this section explains it and lists fixes for common symptoms.

### Config directories

`CLAUDE_CONFIG_DIR` and `CODEX_HOME` relocate their backend's installed assets; `OPENCODE_CONFIG_DIR` relocates only the OpenCode presets and plugin, leaving its skills under `~/.config/opencode/skills`. Set the variable where you run `cafleet setup` and `cafleet member create`: `member create` forwards only the selected backend's variable to the member, which then reads the configuration CAFleet installed into. The [config-dir resolution contract](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#config-dir-resolution) specifies validation and every install target.

### Working-directory trust

Before unattended startup, open the backend in the working directory and accept
any native folder-trust prompt. Follow its displayed scope; worktrees may need
separate consent. Command permissions apply separately.

### Claude Code configuration

Start with the recommended `auto` profile in [Quickstart](../quickstart.md#claude-code). For a Director using another [supported permission mode](#launch-modes), select that mode in `permissions.defaultMode` and use the same skill and file grants. To pre-approve broker commands in either mode, add the individual broker entries below to `permissions.allow`. The host's normal policy handles `launch` and Director-only commands.

| Entry | Profile | Needed by | Why |
|---|---|---|---|
| `Bash(cafleet message send *)`, `Bash(cafleet message show *)` | Both, optional | The Director | Pre-approves the broker verbs with arguments, including a trailing database selector |
| `Skill(cafleet)`, `Skill(cafleet-design-doc)` | Both | The Director and design-document team members | Design teams load both installed skills through the Skill tool. Plain CAFleet teams load `cafleet`. |
| `Read(~/.claude/skills/**)` | Both | The Director and every member | Role and reference pages of an installed skill sit outside the working directory; under a relocated `CLAUDE_CONFIG_DIR`, use that directory's `skills/**` |
| `Edit`, `Write` | Both | Every member that writes files | A matching entry pre-approves the member's edits; no entry covers a protected path such as `.git` or `.claude` |
| The `member prompt`, `member exec` and `member press` prefixes under `ask` | Both, optional | The Director | The operator confirms each Director dispatch, including each `member exec` for a member's denied or refused command; `ask` entries outrank allow entries |

`defaultMode` selects auto mode only from user-level or managed settings. `Edit` and `Write` apply to every session that reads the settings file, your own included; to confine them, replace both with a path rule such as `Edit(~/work/**)`, which covers every file-editing tool.

CAFleet passes the broker group rule `Bash(cafleet message *)` when spawning a Claude member. A `deny` or `ask` rule matching a broker command, the managed setting `allowManagedPermissionRulesOnly` or a blocking `PreToolUse` hook still stops it. A member whose shell command is denied or refused by auto mode asks its Director to run it, and Director-only commands refuse a member's own ID ([Command routing](members.md#command-routing)).

| Symptom | Cause | Resolution |
|---|---|---|
| A member reports a refused or denied shell command | Auto mode's classifier refused it, or a `deny` rule matched it | Add an allow entry for the command |
| A member reports a refused or denied file edit | No `Edit` entry matches, or the path is protected | Add `Edit` and `Write` or widen the path rule; for a protected path, the Director makes the edit |
| `defaultMode: "auto"` has no effect | It is set in a project or local settings file, or auto mode is unavailable for the organization or model | Move it to `~/.claude/settings.json`; when auto mode is unavailable, select another supported mode |

Claude can prompt for outside reads even in auto mode until `.claude.json` records `hasSeenAutoModeOutsideReadPrompt` as `true`. Manual forms include file access outside working directories and a three-choice Bash prompt when auto mode is unavailable.

After a turn, the runner holds input for Claude's auto-mode dialogs and sends a [question event](members.md#consume-a-runtime-event). Only a Director in verified auto mode dismisses them automatically. In other or unknown modes the Director asks for your choice.

| Dialog | Verified auto dismissal |
|---|---|
| `Make auto mode your default permission mode?` when settings pin another mode | `No, keep …` |
| `Teach auto mode about your environment?` | `Not now` |

Each dismissal affects only that dialog's flag. `Don't show again` requires your permission. Choose `Yes` or answer an `AskUserQuestion` form directly in the member pane.

### Codex configuration

#### Command rules and sandbox access

`cafleet setup` installs `~/.codex/rules/cafleet.rules` with individual token prefixes for `cafleet message send` and `cafleet message show`. Matching `allow` rules permit execution outside the sandbox, subject to [stricter rules and managed policy](https://learn.chatgpt.com/docs/agent-configuration/rules). After upgrading, rerun setup, replace any operator-owned CAFleet-wide grants with broker verb grants, and restart affected sessions. Keep custom rules beside the installed file.

Put `--database-url URL` after the broker verb to match the shipped Codex rules or the Claude broker entries. A leading URL follows normal host review. To authorize one leading URL spelling and broker verb, use a separate prefix grant. The following Codex rule matches a leading `sqlite:////srv/fleet.db` selector followed by `message show`.

```python
prefix_rule(
    pattern = ["cafleet", "--database-url", "sqlite:////srv/fleet.db", "message", "show"],
    decision = "allow",
)
```

Use the same prefix in Claude's `permissions.allow` as `Bash(cafleet --database-url sqlite:////srv/fleet.db message show *)`.

These grants match the leading tokens through the broker verb and allow additional arguments. CAFleet selects the deepest `--database-url` in the command. Adding `--database-url sqlite:////srv/other.db` after `message show` leaves the prefix match intact and selects `/srv/other.db`. Database selection follows the [CLI contract](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#database-selection).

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

`cafleet setup` installs agent presets in `~/.config/opencode/agents/` and the plugin at `~/.config/opencode/plugins/cafleet.ts`. It records the CLI path in `cafleet.executable`. Rerun setup after moving or upgrading the CLI and check the plugin with `cafleet doctor`. Goal tools require the root Director's ID and are denied by the member presets.

Both presets allow member broker commands. For other shell commands `cafleet-ask` prompts and `cafleet` denies without prompting. Keep panes wide enough to display the entire form and command.

A broker `message send --file` can copy a `.env` file despite file-tool denials. Keep MCP servers out of loaded configurations, submit one shell command per invocation and use Codex for kernel-enforced isolation.

While a goal is active the plugin continues the session turn by turn, pausing the goal after three continuation turns without reported progress or after 50 continuations; `/cafleet-goal resume` restarts it with a fresh continuation budget.

If starting or resuming a goal fails, the plugin reports the original error and checks the stored state. It attempts to pause only the active generation it was starting. A failed pause can leave that goal active. A failed status read leaves its state unknown. Check `/cafleet-goal status` and use `/cafleet-goal resume` for a paused goal once the error is resolved.

OpenCode allows every action by default, so the plugin tools run on a default Director without a prompt. If your configuration adds a broad `ask` or `deny` rule, add this rule after it so the Director keeps the plugin tools:

```json
{ "action": "cafleet", "resource": "*", "effect": "allow" }
```
