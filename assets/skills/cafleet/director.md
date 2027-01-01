# Director

Own lifecycle, model selection, authorization, supervision and recovery. Direct only from a backend whose Director eligibility is `yes`; otherwise report the unmet requirements and eligible alternatives from [coding-agents.md](coding-agents.md). The host owns goals, native tool results and operator approval gates.

## Required reading

Resolve your executing [backend](coding-agents.md) and [CAFleet core](SKILL.md), then read [BASE resolution](#base-directory-resolution) before writing and [Supervision](#supervision) before orchestrating. Use [model selection](#model-selection) and the selected backend's catalog, defaults and bindings when spawning. Read [dispatch](#director-side-dispatch), [Recovery](#recovery) or [Shutdown](#shutdown) before the corresponding action. [cli.md](cli.md) owns command and output contracts.

## Supervision

Start a [Director frontend](cli.md#launch) through `cafleet launch` in a verified tmux or herdr pane. Use the same database for setup, launch, fleet creation and subsequent commands. Register one fleet at a time from the running chat.

### Spawn Protocol

Use the commands below directly. Substitute literal IDs and the selected backend and model. Read the relevant section of [cli.md](cli.md) for extra options. Run a single command's `--help` only when the installed CLI rejects the documented syntax.

```sh
cafleet doctor --json
cafleet fleet create --name NAME --coding-agent AGENT --json
cafleet member create --fleet-id FLEET_ID --name NAME --coding-agent AGENT --model MODEL --file PROMPT_PATH --json
cafleet member list FLEET_ID --json
cafleet message send --from-member-id DIRECTOR_ID --to-member-id MEMBER_ID "Assignment"
```

Use the first two commands once per new fleet. Create each planned member with the selected launch options. List members when you need to check placement and send the assignment after the ready handshake. For cleanup follow [Shutdown](#shutdown).

1. Resolve BASE, each member's eligibility and model, and the host prerequisites before rendering its prompt. Run `cafleet doctor --json`; resolve actual issues and check the reported cause of an unverified `multiplexer.caller_pane`.
2. Run `cafleet fleet create --name <name> --coding-agent <backend> --json`; keep the literal returned fleet and Director IDs and follow [Director launch recovery](#director-launch-recovery) on refusal. Pass the selected non-default database to this and every subsequent command.
3. [Render and validate](#canonical-spawn-prompt-skeleton) each role target in the selected backend's installation. [Create the member](#member-create), then record its ready and dispatch each assignment once its prerequisites exist, independent of other members. If a member sends `role-unavailable`, verify the path and heading, send the corrected reference or replace the member, then dispatch.
4. Handle each [wake](#director-wake) until [Shutdown](#shutdown).

### Director launch recovery

For `Operation not permitted` or `Permission denied` while inspecting processes, the database or the multiplexer, request host approval for the same standalone command in this Director session. Verify the result with `cafleet fleet list --json` before repeating a possibly committed registration.

Verify the executable, database, backend and placement against the launch. When CAFleet cannot verify the pane, ask the operator through {decision_surface} to start `cafleet launch` from the intended tmux or herdr pane. Register from inside the verified session. Check `cafleet fleet list` before retrying after a naming error.

### Director wake

Apply [Receive](SKILL.md#receive) with your Director ID. Keep a host-owned record of pending work and any required decisions. Broker traffic supplies neither a user answer nor host goal control.

A bound Director receives messages even after the last member exits. Use known-ID lookup on the original database for a missing reply. Check [message delivery](cli.md#message-delivery) for pending accounting or a fence, and follow [Missing replies](https://www.himkt.dev/cafleet/concepts/members#missing-replies) to recover. A new launch binds to the fleet it creates. For overdue work follow [Stall Response](#stall-response).

Let verified chat repaint after a resize. For `waiting_for_clear`, review the full editor before submitting manually. To discard a staged notice, replace it with a request to retrieve the original by ID and submit that request. If the header is gone, request identification using [Missing replies](https://www.himkt.dev/cafleet/concepts/members#missing-replies). Clearing alone holds the slot. After a qualifying submit, fresh verified empty chat releases the editor once accounting commits. Waiting explicit input precedes the next message.

#### Authorization-Scope Guard (CRITICAL)

Carry the user's authority across wakes. Dispatch ready authorized work and keep required approvals pending for the operator.

#### Stop signals

Apply cancellation, decisions, unrecoverable failures and workflow gates to the affected work. Continue independent authorized work where the host permits.

### Stall Response

Check the expected reply point, known message IDs and artifacts. Locate the pane with [`member list <fleet-id> --json`](cli.md#member-list) and inspect enough history with [`member capture <member-id> --lines <depth>`](cli.md#member-capture). Confirm progress from messages and artifacts. Use the current pane and delivery evidence to determine whether work stalled.

For a visible approval form without an `interaction_opened` event, apply [interaction authority](#consume-observed-interactions) and use authorized [manual keys](#member-press) or the operator's native answer.

#### Escalation

After two delivered re-engagements without progress and captures showing an unresponsive session, relay evidence and recovery choices through {decision_surface}.

### User Delegation Protocol

Relay member questions through {decision_surface} and send the user's answer verbatim via `message send`. Capture proves what the pane shows. Authorization comes from the operator or verified host policy. Interpret free-form replies by intent and record revisions in the workflow's coordination format.

## Member Create

Use [member create](cli.md#member-create) with literal fleet ID, `--name`, selected backend/model/effort and the literal assignment in `--file PATH`. Model and effort apply at launch. A failed binary, preset or configuration preflight exits 1 before registration. Use a positional prompt for compact unaudited spawns under [BASE rules](#member-create--scratch-and-audit-files).

### Member launch policy

Use the selected backend's default unless the user requests a mode for that member. Read that backend's Runtime bindings and caveats for the effective mode and class. Route first-launch and nudge dialogs and `interaction_opened` via [observed interactions](#consume-observed-interactions), and command requests without an event via [dispatch](#director-side-dispatch).

### Spawn prompt size limit

Keep prompts compact and reference instructions by path and exact heading. Even with `--file`, the resolved assignment occupies one native agent argv element.

### Canonical spawn-prompt skeleton

Render `[INSERT …]` and delta slots `‹…›` before passing the prompt to CAFleet. Validate each role file and its separately named exact heading and confirm each requested manifest exists. Resolve the backend reference and bundled manifests from the selected backend's installed skill root. External workflows supply their own absolute role and manifest paths and exact role heading. Write literal braces and whitespace in the body. CAFleet prepends the generated registration header and ready command.

```text
You are ‹ROLE TITLE› in a ‹TEAM NAME› team (CAFleet-native).

ROLE DEFINITION: Open [INSERT absolute role path] at the "‹ROLE HEADING›" section before any other action. ‹ROLE-DEF SUFFIX›
Use a non-shell reader when available. If shell is the only reader, prerequisite reads may precede ready.
For startup, read Role requirements in [INSERT absolute cafleet/coding-agents.md path], then only Runtime bindings, applicable notes and Role eligibility under the heading named by CODING AGENT.
Load cafleet — ‹cafleet-load purpose› — and each additional skill below through your backend's loader. For absolute-path loading read [INSERT absolute cafleet/SKILL.md path] and use the manifest path given next to each additional skill. Reuse sections already supplied and follow Member for broker and command procedures. Continue your assigned workflow.
‹EXTRA SKILL LOADS›

BASE: [INSERT absolute BASE path]
‹CONTEXT LINES›

‹IMPORTANT / ROLE-CONSTRAINT LINES›
Host prerequisites: [INSERT required host rules or equivalent session instructions and their source]. Route essential missing rules before dependent work.

Run the generated READY COMMAND as your first operational broker command. Run each command separately. If DATABASE URL is other than default, append --database-url with its canonical value to subsequent CAFleet commands.

If the role file or heading is unavailable, complete the handshake, send role-unavailable path=<absolute-path> heading=<title> and hold work until the Director resolves it.

‹START CUE›
```

The workflow delta supplies title/team, role file and exact heading, optional role suffix or mode, additional skill names and absolute manifest paths, context inputs, hard constraints and start cue. Render every hard/IMPORTANT line and start cue verbatim, including any Director-message instruction. Honor [audit and output rules](#member-create--scratch-and-audit-files).

### Member Create — Scratch and audit files

Write agent-only scratch, audits, figures and spawn renders in hidden folders and deliverables in visible folders under resolved BASE, or at an explicit consumer-supplied absolute target. Guard `${BASE} != <unset>` before constructing audit paths.

Before `member create --file`, write each literal assignment body to `<BASE>/.prompts/<role>-<UTC-compact>.md` with lowercase `--name` and `YYYYMMDDTHHMMSSZ`; create the folder lazily and suffix `_2`, `_3`, … on same-second collisions.

When BASE is `<unset>`, omit the BASE line, skip audits and use a compact path-by-reference positional `PROMPT` under about 2 KB; explicit output targets remain available. Unguarded construction fails with `Error: BASE is <unset>; refusing to fall back to /tmp`.

Discover panes through `member list`'s `window` and `pane_id`; pane title: {pane_title}.

### Base directory resolution

Resolve BASE once, writing nothing, and pass members the absolute path. A task folder uses [Task-scope resolution](../cafleet-design-doc/guidelines.md#task-scope-resolution), whose containment check alone can return the case-sensitive `<unset>` sentinel ([Scratch and audit files](#member-create--scratch-and-audit-files)). Otherwise compare CWD with HOME and every backend's config root:

| Backend | User-level config root |
|---|---|
| claude | `~/.claude` |
| codex | `~/.codex` |
| opencode | `~/.config/opencode` |

When CWD is neither HOME nor inside a config root, BASE is literal CWD. Otherwise ask through {decision_surface}: `Select the base directory for output files:`, offering `/tmp/cafleet (recommended)`, literal CWD and free text resolved against CWD. Persist nothing, so a later HOME/config-scope run asks again.

## Model selection

Resolve each member's backend in this order:

1. Use the operator's explicit backend for that member and [explicit mapping](#explicit-backend-model-mapping).
2. Otherwise apply [model-name inference](#model-name-to-backend-inference) on every fleet backend.
3. Otherwise inherit the fleet backend.

Pass exact `--model` tokens and supported `--effort` values. Use the selected backend's `{reviewer_model}` / `{reviewer_effort}` for reviewers and `{other_model}` / `{other_effort}` otherwise. A `—` default omits that flag. Apply [OpenCode token selection](#opencode-token-selection) for every OpenCode spawn, including inherited defaults.

Honor explicit backend, model and effort pins. Apply [cost ranking](#cost-ranking) only when the originating request includes the exact phrase `cost efficiency mode`. For a capability failure, relay an operator choice unless the operator separately requested [ranked replacement](#ranked-replacement). Each option applies independently.

## Model-name-to-backend inference

When the operator names a model but no backend ("please create a member with sonnet"), apply the first matching row, testing [comparison keys](#model-name-normalization):

| # | Model reference | Backend | Flags to pass |
|---|---|---|---|
| 1 | Contains `/` (`opencode/glm-5.3`, `anthropic/claude-sonnet-4-6`) | `opencode` | `--coding-agent opencode --model <provider-id>/<model-id>`, verbatim |
| 2 | Key starts with `claude`, `fable`, `opus`, `sonnet` or `haiku` (`opus`, `claude-opus-4-8`, `Opus 5.5`) | `claude` | `--coding-agent claude --model <token>` via normalization; bare `claude` uses the claude Role default |
| 3 | Key starts with `gpt` (`gpt-6.1-sol`, `gpt6.1-sol`, `GPT 6 Luna`) | `codex` | `--coding-agent codex --model <token>` via normalization; bare `gpt` uses the codex Role default |
| 4 | Key equals the key of exactly one OpenCode candidate ID (`glm-5.3`, `kimi-k3.1-pro`) | `opencode` | `--coding-agent opencode --model <token>` via OpenCode token selection |
| 5 | Anything else (`o3-mini`, `gemini`) | none | Request an explicit backend/model pair through routing failures |

Claude and GPT names select their native backends even when an OpenCode table lists them. Keys match by equality: `glm-5.3` never matches `glm-5.3-flash`.

## Worked resolutions

Resolve role-default placeholders from the selected member backend and omit unsupported effort.

| Operator reference | Fleet backend | Result |
|---|---|---|
| `claude` reviewer | `codex` | `--coding-agent claude --model {reviewer_model} --effort {reviewer_effort}` |
| `gpt` ordinary member | `opencode` | `--coding-agent codex --model {other_model} --effort {other_effort}` |
| OpenCode reviewer | any | `--coding-agent opencode --model {reviewer_model}` |
| `glm-5.3`, both provider candidates listed | any | `--coding-agent opencode --model opencode-go/glm-5.3` |
| `opus` with Codex | any | Mismatched pair; routing failures |
| `anthropic/claude-sonnet-4-6` | any | Explicit OpenCode token, verbatim |

## Model-name normalization

1. **Comparison key.** Lowercase and keep only letters and digits (`GPT 6.1 Sol` → `gpt61sol`). OpenCode candidates are the distinct bare IDs of the Console and OpenCode Go tables, keyed after stripping `opencode/` or `opencode-go/`. A Claude candidate also matches its key without the leading `claude` (`claude-opus-5-5` → `opus55`).
2. **Native catalog first.** A Claude or GPT reference (inference row 2 / 3) whose key equals exactly one `Model` or `Alias` key in the `claude` / `codex` catalog resolves to that row's `Model` token.
3. **Spelling dictionary.** Otherwise, a key equal to exactly one Claude/GPT OpenCode candidate ID passes that bare ID as a manual `--model` on the native backend ("sonnet 4.6" → `--coding-agent claude --model claude-sonnet-4-6`).
4. **Exact shape.** An exact `claude-*` / `gpt-*` token that matches nothing passes through verbatim to its native backend.
5. **Otherwise ask.** Route no match or several key-equal tokens through routing failures.

## Explicit backend model mapping

When [backend-resolution](#model-selection) step 1 selects an explicit backend, resolve `--model` from that backend's first matching row.

**OpenCode.**

| Reference | Resolved `--model` |
|---|---|
| No model ("spawn an opencode reviewer") | The opencode Role default, verbatim |
| Provider-prefixed token (`opencode/…`, `opencode-go/…`, `anthropic/…`) | The token, verbatim |
| `claude` | `opencode/` + the `claude` Role default, verbatim |
| `gpt` | `opencode/` + the `codex` Role default, verbatim |
| Claude alias (`fable`, `opus`, `sonnet`, `haiku`) | The `claude` catalog Model it names, through OpenCode token selection |
| Any other name | The one OpenCode candidate ID with an equal step-1 key, through OpenCode token selection ("sonnet 4.6 with OpenCode" → `claude-sonnet-4-6`) |

**Claude Code / Codex.**

| Reference | Resolved `--model` |
|---|---|
| No model, or the backend's family word (`claude` / `gpt`) | That backend's Role default |
| The backend's own family (inference row 2 / 3) | Normalization steps 2–4 against that backend ("opus 4.8 with Claude Code" → `claude-opus-4-8`) |
| Another family, or a provider-prefixed token | none — a mismatched pair; routing failures |

## OpenCode token selection

Pass an explicit provider-prefixed token verbatim without a listing. Otherwise run `opencode models` once per spawn. Use whole `provider/model` lines present in both the listing and the corresponding catalog. Require the exact mapped token for defaults and family words. For a bare ID prefer `opencode-go/<id>` over `opencode/<id>`. Follow [routing failures](#model-routing-failures) for missing matches.

## Model routing failures

Relay an operator choice via {decision_surface} before spawning for a mismatched pair, ambiguous or unmatched normalization, failed or empty provider listing, missing required token or no suitable candidate. A missing native binary (`Error: binary <name> not found on PATH`, exit 1) also requires a report and relay with the selected backend pinned.

Keep running members when their model leaves the catalog. Resolve the next spawn against the current catalog.

## Cost ranking

After resolving the backend, rank only ordinary members without a model pin. A specific model, version or alias pins both model and backend. A family or backend alone pins only the backend. Keep reviewers on their role defaults.

Use the selected backend's [catalog](coding-agents.md) reviewed within 30 days. Restrict candidates to models capable of the work at its expected context length. Follow [model routing failures](#model-routing-failures) for stale data, ties, missing workload evidence or no suitable candidate.

- For native models, choose the lowest applicable input and output rates. When rates cross, compare totals using the expected token counts in each direction.
- For OpenCode, use the [provider listing](#opencode-token-selection) for this spawn. Choose the cheapest reliable eligible Go entry at catalog rates. If none qualifies, choose the cheapest reliable eligible Console entry, including free rows. Pass the chosen token verbatim.

## Ranked replacement

Require an explicit operator request for ranked replacement and evidence of insufficient capability. Accept a self-report of inability, repeated failures after correction, a Reviewer `[INCORRECT]` naming the gap, or a materially incorrect or incomplete result confirmed by the Director. Keep the member through delays, pending user input and transient infrastructure failures.

1. Pause the task and collect progress, paths, checks, blockers and next steps. Use `member capture` if the member cannot respond.
2. Keep the backend fixed. Apply the [catalog, context and rate checks](#cost-ranking) to models ranked above the failed model that meet the demonstrated need. For OpenCode require a higher rank in every table listing the failed ID.
3. Allow at most two replacements per task. Exclude every model already tried on the task, comparing bare OpenCode IDs across providers. Before deletion, ask the operator to override, rescope or stop for a pinned model or effort, a stale catalog, an unlisted model, an empty candidate set, ambiguous evidence or an exhausted limit.
4. Record the trigger, evidence pointers, models and attempt number without secrets or prompt contents. [Delete the original member](#member-delete) before [spawning](#spawn-protocol) its successor. Preserve the assignment, handoff, paths, task pointer and review point.

## Member Delete

Use [member delete](cli.md#member-delete) for an ordinary member. If pane input is busy, inspect it before retrying. Remove a root Director through [fleet delete](cli.md#fleet-commands).

## Director-side dispatch

### Authority and refusal

Use your host-authorized tools directly for your own work. Close routed requests in inbox order with an authorized dispatch, recorded reasoned refusal, or an operator decision through {decision_surface}.

### The Director's pane primitives

| Command | Role |
|---|---|
| [member exec](cli.md#member-exec) | Submit the exact authorized one-line native command |
| [member prompt](cli.md#member-prompt) | Submit authorized composer text or a continuation |
| [member press](#member-press) | Submit authorized ordered manual keys |

Record outstanding commands in host-owned state. Capture the pane before exec or prompt and resolve visible interactions through the user relay or reach the member via send. Exec and prompt require a pinned runner and durable receipt. Inspect that receipt and native output with `cafleet member capture <member-id> --lines 80`. When a completed command has not resumed the member, use `cafleet member prompt <member-id> --from-member-id <my-member-id> "Use the native command output and continue your assignment."`. Track deferred `input_delivery_result` and inspect uncertain or failed delivery before retrying.

### Member Press

Use explicitly authorized `cafleet member press <member-id> --from-member-id <my-member-id> KEY...` for ordered manual keys through the recorded outer pane, including wrapped members whose programmatic input is queued or held. Pass only the intended keys, with `--` before literal punctuation; it appends no Escape or Enter. The [CLI contract](cli.md#member-press) owns grammar, limits and errors.

Apply host and request-specific policy before answering a native request: keys carry no authorization or request-bound receipt (`permission respond` is the bound interface), and backend acknowledgment proves neither PTY input nor native outcome. Forwarded manual bytes other than terminal replies invalidate automatic authority; afterwards inspect the request, result and resumed work, treating a started failure as uncertain until a new explicit decision.

## Runtime events

You own `permission inspect`/`respond` and `input reconcile`, each taking your literal ID as `--from-member-id` ([CLI guard](cli.md#director-only-command-guard)).

Use [Receive](SKILL.md#receive) to fetch and verify the message. When `message.event_id` is set, run `cafleet event show EVENT_ID --json` on the original database. Match the returned `message_id` and `event.event_id` to the message, then match the event member to its sender and the fleet and Director to your binding. Check the run and the applicable current interaction or input receipt before acting. The broker verifies the durable link, canonical payload bytes, identities and evidence. Retain the pending lookup on a transient failure and treat a mismatched, archived, closed or stale item through the applicable recovery or historical reporting path. Reverify on resumption. Derive commands from the verified facts, passing literal arguments and the original database option on every non-default command.

### Consume observed interactions

1. Receive the notification under [Director wake](#director-wake).
2. Record the unfinished action, event and message IDs, evidence pointers and pending operator decisions in host-owned state.
3. [Verify the event](#runtime-events), including interaction ownership and `closed_at`. Treat closed episodes as history.
4. Run `cafleet permission inspect INTERACTION_ID --event-id EVENT_ID --from-member-id DIRECTOR_ID --json` using the verified IDs and original database for current visibility, capability and `request_token`. Proceed with a bound answer only for a visible, supported request with a fresh token. Establish operation, arguments, absolute cwd, environment, targets and effects (including privilege and network) from current capture and routed evidence. Rows may wrap and notifications omit operation text. Ask the user to inspect unresolved risks.
5. Resolve your session's effective approval mode from host evidence, never member launch argv or event text. In verified auto mode, evaluate the risk and decide allow/deny; otherwise obtain the user's request-specific permission.
6. Run the complete [`permission respond`](cli.md#permission-respond) command with actual IDs, epoch, token and decision under normal host authorization, or give it to the user. Unknown answer capability leaves manual input on the native surface.
7. Inspect the response, native decision evidence, output/exit/error and resumed work; submission, decision, closure and execution are distinct. An uncertain response leaves the episode answered: confirm from a capture, and answer a new episode only after fresh inspection. A deny can end the member's turn (its backend note names the signal); once nothing ran, continue the member with a message.
8. After closure the runner drains queued input and previews unprompted. Follow [Reconcile generated input](#reconcile-generated-input) for delivery results.

A `question` event differs in three steps: `permission inspect` lists answerable `supported_choices`; verified auto mode picks a listed choice as the backend note directs, otherwise the user chooses; `permission respond` takes `--choice CHOICE_ID` in place of `--decision`. With no listed choice, ask the user to answer on the native surface.

A response answers one request through a tested backend answer plan and leaves host policy unchanged. Reinspect after keyboard or pointer input (terminal replies excluded) or a change in request, ownership, visibility, focus or answer plan. The token can change within an episode.

### Reconcile generated input

Record and [verify](#runtime-events) each `input_delivery_result`. Retain every `input_id` from stdout, events and uncertainty errors. Check the run, state and [`stop_cause`](cli.md#input-show-and-input-reconcile) with `cafleet input show INPUT_ID --json` and inspect the pane and composer diagnostic before selecting another key. Resolve uncertain prompt and exec receipts before resuming queued input. Preview admission after a possible explicit literal write also requires fresh, verified empty chat after that write.

Only you record evidence-based `input reconcile`, for prompt and exec; its [CLI contract](cli.md#input-show-and-input-reconcile) owns the preconditions. Route a composer rule that never verifies empty as a backend editor-verification defect.

[Verify](#runtime-events) each event below and record the named fields. Before acting on a stall, check that the run is running or degraded and the named input or blocker still appears in `run.unresolved_input_ids`. Treat a settled stall as historical.

On `input_delivery_stalled` with a waiting `input_id`, follow these steps.

1. Run `cafleet member capture MEMBER_ID --json` using the verified member ID and confirm with `member show MEMBER_ID --json` that no interaction is open.
2. When the composer holds text, submit or clear it with authorized `member press` keys the capture establishes, or ask the user through {decision_surface} to do so natively.
3. When the composer is empty and a waiting head (`input_id`) still waits, inspect it with `input show INPUT_ID --json`; when it cannot proceed, cancel it using the [reconcile command](cli.md#input-show-and-input-reconcile) with the head's own `input_id`, disposition `not-submitted`, your Director ID, the evidence reference and the fleet's selected database and resend deliberately.

On `input_delivery_stalled` with `blocked_by_input_id`, follow these steps.

1. Run `cafleet input show BLOCKER_ID --json` using the verified blocker ID, reading `state` and `stop_cause`. When it is no longer `uncertain`, the queue has resumed: record that and stop; a further uncertain input gets its own event.
2. Establish from a capture and routed member evidence whether it was submitted.
3. Use the [reconcile command](cli.md#input-show-and-input-reconcile) with `blocked_by_input_id`, your Director ID, the evidence reference and the fleet's selected database. Choose `submitted` or `not-submitted` from the evidence, or `abandoned-uncertain` when the evidence is inconclusive. Queued input resumes when eligible. After a possible literal write, preview admission also requires fresh, verified empty chat.

On `runner_degraded` with `cause.kind=event_rejected` (`rejected_kind`, `rejected_observed_at`, `error`), the runner replaced an event it could not store and kept working:

1. Check `runtime.observation` and `runtime.diagnostics` with `member show MEMBER_ID --json`. Use [eligibility](cli.md#runtime-presentation) to check for remaining holds even when `degraded` is false.
2. For `interaction_opened` or `interaction_closed`, capture the pane and ask the user through {decision_surface} to handle any visible request or question natively; CAFleet holds no interaction for it. For a rejected delivery event, read the `runtime.diagnostics` `event_writer` row naming the kind and `event_seq`, then inspect each `runtime.unresolved_input_ids` entry with `input show INPUT_ID --json`.

When `member show` keeps reporting `degraded` with an open `gap_open_since`, or doctor reports `error` on `member.<id>.runtime`, the runner holds all generated input; follow that row's hint, replacing the member when it does not recover.

## Recovery

Establish loss or an unusable session from [stall evidence](#stall-response). [`member show --json`](cli.md#member-show) reads stored runtime state and probes the runner.

Once evidence confirms a missing or dead pane, or an unusable-session replacement is authorized, run [Member Delete](#member-delete), then `cafleet member create` with a context-preserving prompt: assignment, full message IDs, completed and remaining work, artifacts and blockers. The replacement gets a new ID and its own ready gate. Preserve unknown process/receipt outcomes until evidence resolves them.

For a multiplexer failure, diagnose the recorded placements and server before destructive recovery; registry existence proves no physical pane.

For OpenCode goal tool failures follow [OpenCode Director launch and goal](coding-agents.md#opencode-director-launch-and-goal).

## Shutdown

1. Review received messages and complete all approval gates. Recover outstanding reports before teardown.
2. Run `cafleet fleet delete <fleet-id>`, which ends every ordinary member and deregisters the fleet, leaving your pane open ([fleet commands](cli.md#fleet-commands)).
3. When it exits 1, the fleet stays active: run `cafleet member list <fleet-id>`, resolve the reported cause, and rerun `cafleet fleet delete <fleet-id>`.
4. Confirm with `cafleet fleet list` that the fleet is absent, cleaning up only fleets this task authorizes.
