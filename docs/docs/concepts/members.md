# Members

Register the calling session as Director, then create independent member panes and dispatch each assignment after its ready signal.

## Registration and readiness

`fleet create` overwrites the current Director window/tab name with `cafleet-<fleet_id>-0`, verifies the name and pane location, then atomically registers the Director with that placement and multiplexer server. Every later command drives the multiplexer through the recorded placement. When CAFleet cannot confirm the Director's pane, registration needs one step from you ([Director pane verification](#director-pane-verification)). A naming or verification failure rolls back uncommitted registration and leaves the Director pane running; an applied name remains, and the error identifies the attempted target for inspection. `member create` inherits that Director's backend unless overridden, validates model/effort, native policy and prompt identity before registration, then starts the member's owned PTY runner. A failed member creation rolls back or deregisters its pending member and reports the original cause with any cleanup error ([creation failure compensation](https://github.com/himkt/cafleet/blob/main/SPEC.md#creation-failure-compensation)).

Members send `ready` first. The Director can assign work once it receives that message.

### Director pane verification

[Launching through CAFleet](director.md#launch-and-register) verifies the pane and runs Codex with `--no-daemon`. On registration the session, database, backend and any explicit placement must match that launch.

A directly started Codex Director can run its tool commands through a shared daemon. Such a server can hand `cafleet` the multiplexer variables of another pane, even one in another multiplexer. Without `--pane`, `fleet create` therefore registers the pane only after confirming that the `cafleet` command descends from that pane's own process. Otherwise it registers nothing and names a command for you to run in the Director pane.

The Director then asks you to run that command and reply with the pane ID and server it shows, and reruns `fleet create` with `--pane <pane-id> --mux-server <server>`. Run the command yourself in the Director pane; the agent's own shell cannot report that pane reliably.

| Multiplexer | What you do in the Director pane | Reply with |
|---|---|---|
| tmux | Press the tmux prefix key, type `:display-message -d 0 "#{pane_id} #{socket_path}"` and press Enter; the status line shows the pane ID, then the server socket | The pane ID (e.g. `%12`) and the socket path (e.g. `/tmp/tmux-1000/default`) |
| herdr | With the Director pane focused, type `! env -u HERDR_PANE_ID herdr --session <session> pane current --current` into the Director's composer. `<session>` is the herdr session you attached, `default` unless herdr was started with `--session <name>`, and `herdr session list` shows the running sessions | `result.pane.pane_id` (e.g. `w4:p3N`) and the session name |

The pane ID's form names its multiplexer (`%N` for tmux, `<workspace>:<pane>` for herdr), so the rerun works even when the Director's environment names the other multiplexer. If the rerun reports that the pane was not found, the Director asks you once more. `cafleet doctor` reports the same check on its `multiplexer` line as `warn`, which leaves its exit status unchanged. The [caller pane verification contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#caller-pane-verification) lists every refusal and its exact message.

## Pane layout

A fleet spreads its member panes across several windows, a tmux window or a herdr tab. Creation names the Director window `cafleet-<fleet_id>-0`, such as `cafleet-3-0`. The Director keeps the left half of that window alone, and members stack in its right column. When that column is full, `member create` opens an overflow window named `cafleet-<fleet_id>-<ordinal>`, starting at `cafleet-3-1` for that fleet, in the background without taking focus. An overflow window fills its left column top to bottom, then its right column. After every member creation and deletion, the panes of each column in that window have equal heights.

The Director window rename and its verification share a five-second budget during fleet registration. If registration fails after the rename attempt, check `cafleet fleet list` and the window shown in the error before retrying.

| Rule | Effect |
|---|---|
| Column capacity | A column holds one member for every 15 rows of window height on tmux (16 on herdr, whose pane borders take a row more), up to 8; a backend whose bundled profile needs taller panes takes larger slots. The capacity is read when a member is created, so resizing your terminal affects only later members |
| Small terminals | A Director window shorter than one slot holds no members, so every member opens in an overflow window. An overflow window always takes at least one member per column |
| Free slots | A slot freed by `member delete` is reused first, so a newer member can land in the Director window while older members sit in overflow windows |
| Existing members | A member never moves to another window or column after creation. When a resize shrinks a pane below its backend's minimum, `member show` and `cafleet doctor` report it, and previews shorten or wait until the pane grows ([Pane size](#pane-size)) |
| Window numbers | Overflow numbers only increase within a fleet, and a failed creation can skip one. An overflow window closes when its last member leaves; the Director window stays open |

Each ordinary member's pane carries `<member ID> - <member name>`, such as `12 - drafter`, so the pane shows the ID the `member` commands take: herdr labels the pane, and tmux sets its pane title, which shows when `pane-border-status` is on and which a coding agent may retitle. Ordinary pane naming is best effort; Director window naming is required for successful fleet registration. `member list` shows each member's `window` and `pane_id`, and `member create` and `member show` print `window=<name>`. These names are placement snapshots: existing fleets retain their recorded names, and later user renames leave the registry unchanged. Fleet deletion leaves the Director window's current name in place.

Member creations and deletions in one fleet wait for each other, up to 60 seconds, so concurrent calls never pick the same slot. If you close an overflow window by hand while its members stay registered, the next `member create` fails and names the window and its members; run `cafleet member delete MEMBER_ID` for each, then retry. The [fleet window layout contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#fleet-window-layout) defines capacity, slot selection, naming and the layout lock.

## Assignment and receiving

Messages are point-to-point: send one to each selected recipient. Runner-managed members receive previews through their runner, which delivers, queues or holds each one as [Deliver generated input](#deliver-generated-input) describes. The root Director receives replies through [its own PTY or manual polling](director.md). The guide to [running a fleet](../mixed-backend-team.md#receive-results) explains delivery and consumption.

## Command routing

A member runs commands its host permits and routes a required denied command to the Director, who authorizes `member exec`: it visibly submits the actual native shell command and returns submission metadata. Inspect native output with `member capture`; after completion, continue a member the host has not resumed with an explicit `member prompt`. Inspect a failed or uncertain dispatch and its durable input receipt before any newly authorized retry. A held permission request follows [Member permission events](#member-permission-events).

The [native dispatch contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#member-exec) owns validation, lock and uncertainty errors. File-edit permission gaps need a matching host rule or a Director edit.

The [Director-only command guard](https://github.com/himkt/cafleet/blob/main/SPEC.md#director-only-command-guard) checks the root Director's `--from-member-id` for explicit pane input, permission answers and input reconciliation. The check is cooperative. Anyone can copy an ID, so follow your assigned role and route these actions to the Director.

## Inspection and recovery

Check roster and pane evidence with `member list` and `member capture`, which returns the last 20 lines unless `--lines` asks for more. Judge completion from messages and artifacts: an empty composer does not establish completion, and a timeout alone establishes neither failure nor completion. Replace an unusable member only when its replacement is authorized, carrying its assignment, messages and artifacts into the replacement prompt.

Use `cafleet doctor` to locate the problem, then inspect the affected pane.

| Symptom | Next step |
|---|---|
| Director dimensions unavailable or delivery held | Check the [Director session](director.md#manual-polling) and poll for replies while automatic delivery is unavailable. |
| Pane below minimum or input too large for the editor | Enlarge the pane and check again. A hidden herdr tab keeps its last visible size. |
| Member runtime probe fails or observation stays degraded | Check `cafleet member show MEMBER_ID --json` for live status and recent diagnostics. If the runner cannot recover, delete and replace the member once authorized. |
| Expected preview missing | Check the [message state](#deliver-generated-input) and recover the body before resending. |

See the [doctor checks](https://github.com/himkt/cafleet/blob/main/SPEC.md#cafleet-doctor--environment-diagnosis) for warning and error thresholds and [runtime presentation](https://github.com/himkt/cafleet/blob/main/SPEC.md#runtime-presentation) for probe details. The Director has no member runtime.

## Teardown

Runner-managed deletion coordinates shutdown and event recovery under each member's pane-input lock, explicitly retaining unconfirmed child cleanup and recoverable artifacts. A runner that already exited without recording it is not contacted: deletion settles its runtime as lost and completes, and a runner that exits mid-deletion is completed by a rerun. Member deletion kills the owned pane and deregisters the member. Fleet deletion ends every remaining ordinary member the same way, reporting each pane outcome, then deregisters the root Director and the fleet, leaving the Director's pane open; a member that cannot be ended stops it with the fleet still registered, and a rerun resumes. Both serialize placement changes with pane input and with the fleet's other creations and deletions, and fail without registry changes when pane input stays busy for five seconds or the fleet's pane layout for 60 seconds. Member deletion refuses the root Director.

## Member permission events

The member's PTY runner reports native interactions to the [Director's inbox](../mixed-backend-team.md#receive-results) even when a form blocks the member.

### Choose a native policy

Omit `--permission-mode` for the backend default. Pass `--permission-mode MODE` only for a requested member override. [Launch modes](coding-agents.md#launch-modes) determine which forms the member can encounter. The Director's authority depends on its own session.

### Consume a runtime event

1. Record the unfinished action. Use `cafleet event show EVENT_ID --json` to match the message, run and interaction. Treat a closed request as history.
2. For an open request, run `cafleet permission inspect` with the event's arguments. Check visibility, supported answers and the current token. If the form is unsupported or a question lists no choices, ask the user to answer in the member pane and skip to step 6.
3. Verify the operation, arguments, working directory, environment, targets, effects and choice scope from authorized evidence. Notifications omit command details. Ask the user to inspect anything unclear.
4. Verify the Director's effective mode from its current session. In verified auto mode, evaluate the risk and decide allow or deny, or select a listed question choice. In every other or unknown mode, obtain the user's decision for this request before answering.
5. Run [`cafleet permission respond`](https://github.com/himkt/cafleet/blob/main/SPEC.md#permission-commands) with the inspected values and `--decision` or `--choice`, or give the user the complete command to run.
6. Check the native decision, actual output and [resumed work](https://github.com/himkt/cafleet/blob/main/SPEC.md#director-consumption-and-continuation). Closure alone proves no result. After closure the runner resumes pending delivery and reports deferred prompt and exec outcomes through `input_delivery_result`.

### Preserve a native request

A candidate or open interaction holds previews and queues prompts and commands without typing, even Escape. Human input remains available. A change of request, focus or choices, human keyboard or pointer input, obscured screen, unreliable observation or lost ownership invalidates the token. Inspect again and confirm the decision even if the same form returns.

The runner tracks [one answer per episode](https://github.com/himkt/cafleet/blob/main/SPEC.md#one-answer-per-episode) in memory from the first answer byte. For an `uncertain` response, check the native result in the pane. Only explicit prompts and commands have durable input receipts. Dispatching a separate command requires its own authorization.

### Deliver generated input

A successful `cafleet message send` stores the message. The runner waits for earlier explicit input to clear before [automatic submission](director.md#automatic-submission). Later prompts and commands wait for the staged editor to clear.

| Message state | Recipient action |
|---|---|
| `queued` | Wait for delivery or [poll manually](director.md#manual-polling). |
| `sent` | Read the [body or fetch notice](#pane-size). Check any retained draft before submitting or clearing it. |
| `manual_only` | Poll for self-sends and short or uncertain writes. Check the editor for partial text. |
| `completed` | A poll already returned the message. Read it again by ID. |

If a poll omits an expected reply, get the ID from the sender's result and run `cafleet message show MESSAGE_ID --json` against the same database.

### Explicit prompts and commands

For `member prompt` and `member exec`, the runner uses bracketed paste when the plan supports it and the child enables it. Plain framing limits also affect [preview size](#pane-size). Oversized input without safe framing is refused before typing. Without a submission plan, [fallback](https://github.com/himkt/cafleet/blob/main/SPEC.md#delivery-method-and-interaction-priority) sends Escape first, which can interrupt work, change a draft or dismiss a form.

On a verified run the runner checks the whole editor before typing and before Enter. Extra text or a blank edit row can withhold Enter with `literal_mismatch`. A key racing the final check can still join submission. A retained literal leaves submission unconfirmed.

Inspect `cafleet input show INPUT_ID --json` for the [delivery result](https://github.com/himkt/cafleet/blob/main/SPEC.md#delivery-reporting) and `stop_cause`. Check `cafleet member show MEMBER_ID --json` for the composer diagnostic and inspect the pane before clearing or submitting leftover text. A manual clear can look like submission.

If a queued attempt expires before typing, it settles as `not_submitted` and the queue resumes. An `uncertain` receipt pauses queued input and previews until the Director uses [input reconciliation](https://github.com/himkt/cafleet/blob/main/SPEC.md#runtime-event-and-input-commands) with pane evidence. Settlement sends no input.

### Stalled queues

An interaction, insufficient pane space or a blocking `uncertain` receipt resets the queue head's wait for its first delivery attempt. A separate timer runs while the same receipt blocks queued input. Even during a dialog or in a small pane, the Director can receive an [`input_delivery_stalled` event](https://github.com/himkt/cafleet/blob/main/SPEC.md#input-delivery-stalled-event) naming that receipt for reconciliation.

| Wait | Director action |
|---|---|
| Front of queue without a delivery attempt | Capture the pane. If the editor holds text, use authorized `member press` keys verified from the capture to submit or clear it, or ask the user to do so in the pane. |
| Waiting behind an uncertain prompt or command | Inspect the named blocking receipt and the pane, then settle that receipt with `input reconcile`. |

### Pane size

When the rendered body fits, the recipient sees a line like this one.

```text
[cafleet #42 from #3] resume your work if something was running | body: Review the changes
```

If the editor or framing limit is too small, CAFleet tries a shorter notice.

```text
[cafleet #42 from #3] resume your work if something was running | fetch: cafleet message show 42 --json
```

Read the tag immediately after the first ` | `. Use the message ID in the header and your usual database for `show`. This also recovers exact newlines, tabs and trailing spaces from an inline message. When neither form fits, enlarge the pane or use manual polling. [Composer geometry](https://github.com/himkt/cafleet/blob/main/SPEC.md#composer-geometry-and-fit) describes how the visible area is measured.
