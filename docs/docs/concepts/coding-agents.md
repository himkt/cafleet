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

Check [Role eligibility](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/coding-agents.md) for the current verdicts and goal mechanisms. Choose a backend marked `yes` for each role.

## Director requirements

Run `cafleet doctor` before registering a Director. The `<agent>.version` row compares the executable on PATH with the minimum version for Director delivery. A warning gives the minimum when the probe fails or finds an older version. You can still use a different version as a member and check its live behavior separately.

[Launch and register](director.md#launch-and-register) with a listed frontend at or above its minimum version. Registration also checks the live chat editor against the [PTY delivery requirements](https://github.com/himkt/cafleet/blob/main/SPEC.md#role-requirements).

| Backend | Preview during a running turn | Goal |
|---|---|---|
| `claude` | Waits for the turn to end | Native `/goal` |
| `codex` | Joins the turn without interrupting it | Native `/goal` |
| `opencode` | Waits for the turn to end | [CAFleet plugin](#opencode-configuration) command `/cafleet-goal` |

Use `message send` for assignments. To submit an authorized slash command, pass the entire line to `member prompt` so the command starts at the beginning of the editor. The backend interprets the command. Use `member exec` for an authorized shell command. Check the [delivery receipt and native result](members.md#command-routing) before retrying.

CAFleet stages previews using bracketed paste for Codex and plain text for Claude Code and OpenCode. Dialogs and unrecognized layouts hold [automatic submission](director.md#automatic-submission).

## Launch modes

[Choose a native policy](members.md#choose-a-native-policy) from `cafleet member create --help`. In `auto` modes a reviewer or fixed policy decides, though a reviewer may escalate. In `manual` modes the backend prompts for operations its rules leave undecided. Native and managed rules apply throughout.

| Backend | Default mode | Class | Member behavior |
|---|---|---|---|
| `claude` | `auto` | `auto` | [Claude Code](#claude-code-configuration) can still prompt for outside reads. |
| `codex` | `approve-for-me` | `auto` | Each member uses `--no-daemon` so commands see its own pane. |
| `opencode` | `cafleet-ask` | `manual` | The [preset](#opencode-configuration) controls shell access. |

See [launch policy](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/coding-agents.md) for every mode and [spawn arguments](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#member-create) for sandbox boundaries.

[Member eligibility](https://github.com/himkt/cafleet/blob/main/SPEC.md#role-requirements) requires automatic detection and request-bound allow and deny for every default-mode approval form within documented layouts. The Director handles recognized forms as [runtime events](members.md#consume-a-runtime-event). Answer clipped or unrecognized forms in the member pane.

Each backend defines detection, minimum editor dimensions and submission plans for prompts and commands. These remain available if the native version probe fails. A small or unreadable editor holds delivery.

## cafleet usage from a member pane

An assigned member opens the exact role heading in its spawn prompt first, then resolves its own backend bindings and loads the requested skills. Design-document team members load both `cafleet` and `cafleet-design-doc` and continue their assigned workflow. The [member prompt example](../mixed-backend-team.md#create-and-dispatch-a-member) shows the ready command and how to receive assignments.

The CAFleet CLI uses the same commands from every backend pane. `cafleet member create` prepends the generated `FLEET ID`, `DIRECTOR MEMBER ID`, `YOUR MEMBER ID`, `CODING AGENT`, `DATABASE URL` and `READY COMMAND` lines, followed by a blank line and the literal prompt body. The body retains its original whitespace and braces. Use the generated IDs and pass the selected database on every command when it differs from `default`. See [member creation](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#member-create) for the prompt format and [Storage](storage.md#backend) for database selection.

Each backend honors a leading `!` shell shortcut, including the OpenCode member interface. `cafleet member exec` submits a visible native command through the runner. Follow [Deliver generated input](members.md#deliver-generated-input) for dispatch and [Command routing](members.md#command-routing) for commands the member's harness refuses.

## One-shot command isolation

Members and the Director run each `cafleet` command as the only command of its shell-tool invocation, so the host's single-command permission rules match it; a compound line can fail with a permission error even when every command in it is allowed.

## Model choice

Before each spawn, the Director resolves the member's backend and model from the installed CAFleet skill's Director policy, which owns the exact rules, and that backend's model catalog — exact spawn tokens, Claude aliases, reviewed capability classes, standard input/output prices and official sources, most to least capable within each backend — then passes `--coding-agent` and `--model`; the CLI only forwards the model. The OpenCode catalog lists every Console model (`opencode/` prefix) not past its published deprecation date and every OpenCode Go model (`opencode-go/` prefix).

Name a model, a backend or both. A bare Claude or GPT reference selects Claude Code or Codex on any fleet. A provider-prefixed reference such as `opencode/glm-5.3`, naming OpenCode, or a bare name only OpenCode offers that uniquely matches a catalog ID selects OpenCode; an OpenCode model named without a provider uses the Go form when your providers offer it, otherwise the Console form. The Director asks you to resolve an unknown, ambiguous or mismatched reference, a missing suitable model or an OpenCode model your providers do not offer.

Explicit backend, model and effort settings take precedence over role defaults. The bundled `cafleet-model-policy` skill applies cost ranking to ordinary members without a pinned model only when your original request contains `cost efficiency mode`. It uses a catalog reviewed within 30 days. Prices are estimates.

You can invoke the same skill separately to replace a member after a demonstrated capability failure. A pinned model or effort requires your decision before replacement.

`cafleet member create --model <string>` forwards the value to the backend's model flag; omitted, the binary's default applies. Claude and Codex pass any value through and let the binary reject unknown models, so a new model needs no CAFleet release. OpenCode requires `<provider-id>/<model-id>`, checked at creation ([model selection contract](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#member-create)).

## Reasoning effort

`cafleet member create --effort <level>` forwards a reasoning-effort level to the spawned backend binary. Unlike `--model`, the level is validated per backend at create time, before any registration or multiplexer side effect; omitted, the binary uses its own default. OpenCode has no reasoning-effort control, so omit the flag for OpenCode members. See the [backend bindings](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/coding-agents.md) for supported levels.

## Backend differences

Compare [backend capabilities](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/coding-agents.md) for reasoning effort and sandbox isolation. See [Pane layout](members.md#pane-layout) to identify members by pane title or label.

The backend's measured framing and plain-input limit determine whether the [fetch reference](members.md#pane-size) fits. See [Backend terminal behavior](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-terminal-behavior) for the fit checks and the modules that define the measured values.

## Backend configuration

[Quickstart](../quickstart.md#configure) gives each backend's starting configuration; this section explains it and lists fixes for common symptoms.

### Config directories

`CLAUDE_CONFIG_DIR` and `CODEX_HOME` relocate their backend's installed assets; `OPENCODE_CONFIG_DIR` relocates only the OpenCode presets and plugin, leaving its skills under `~/.config/opencode/skills`. Set the variable where you run `cafleet setup` and `cafleet member create`: `member create` forwards only the selected backend's variable to the member, which then reads the configuration CAFleet installed into. The [config-dir resolution contract](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#database-selection) describes path validation and forwarding.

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

Managed operations use Claude's native permission policy. If the operator grants a managed member operation, match its individual Bash prefix, for example `Bash(cafleet agent evidence-read *)`. Keep native prompts and Director routing for operations outside the approved scope.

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

`cafleet setup` installs `~/.codex/rules/cafleet.rules` with individual token prefixes for broker and session-bound member commands. Matching `allow` rules permit execution outside the sandbox, subject to [stricter rules and managed policy](https://learn.chatgpt.com/docs/agent-configuration/rules). After upgrading, rerun setup, replace any operator-owned CAFleet-wide grants with scoped verb grants, and restart affected sessions. Keep custom rules beside the installed file. See the [shipped Codex rules](https://github.com/himkt/cafleet/blob/main/assets/presets/codex/cafleet.rules).

Managed operations follow Codex's native command policy and CAFleet separately verifies the current actor, database and operation scope. For custom grants, match the individual authorized operation.

Put `--database-url URL` after the broker verb to match the shipped Codex rules or the Claude broker entries. A leading URL follows normal host review. To authorize one leading URL spelling and broker verb, use a separate prefix grant. The following Codex rule matches a leading `sqlite:////srv/fleet.db` selector followed by `message show`.

```python
prefix_rule(
    pattern = ["cafleet", "--database-url", "sqlite:////srv/fleet.db", "message", "show"],
    decision = "allow",
)
```

Use the same prefix in Claude's `permissions.allow` as `Bash(cafleet --database-url sqlite:////srv/fleet.db message show *)`.

These grants match the leading tokens through the broker verb and allow additional arguments. CAFleet selects the deepest `--database-url` in the command. Adding `--database-url sqlite:////srv/other.db` after `message show` leaves the prefix match intact and selects `/srv/other.db`. Database selection follows the [CLI contract](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#database-selection).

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

Both presets allow the member broker commands and explicitly listed session-bound member operations. For other shell commands `cafleet-ask` prompts and `cafleet` denies without prompting. Keep panes wide enough to display the entire form and command. See the [shipped OpenCode presets](https://github.com/himkt/cafleet/tree/main/assets/presets/opencode).

A broker `message send --file` can copy a `.env` file despite file-tool denials. Keep MCP servers out of loaded configurations, submit one shell command per invocation and use Codex for kernel-enforced isolation.

While a goal is active the plugin continues the session turn by turn, pausing the goal after three continuation turns without reported progress or after 50 continuations; `/cafleet-goal resume` restarts it with a fresh continuation budget.

When managed wake is enabled, the plugin queues continuations for actionable events. Wait for the synthetic wake to appear in context, then include its one-use `wake_receipt` and `database_url` with the Director's ID when reporting progress or completion. The tool confirms consumption of that exact delivery as part of the same call. Goal status reports the goal state. The ordinary tools still handle goal updates when there is no managed delivery to confirm.

If starting or resuming a goal fails, the plugin reports the original error and checks the stored state. It attempts to pause only the active generation it was starting. A failed pause can leave that goal active. A failed status read leaves its state unknown. Check `/cafleet-goal status` and use `/cafleet-goal resume` for a paused goal once the error is resolved.

OpenCode allows every action by default, so the plugin tools run on a default Director without a prompt. If your configuration adds a broad `ask` or `deny` rule, add this rule after it so the Director keeps the plugin tools:

```json
{ "action": "cafleet", "resource": "*", "effect": "allow" }
```
