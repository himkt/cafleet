# Members

Register the calling session as Director, then create independent member panes and dispatch each assignment after its ready signal.

## Registration and readiness

`fleet create` verifies a [Director launch](#director-pane-verification), reads the existing window or tab label and rechecks pane identity before committing the registration. Later commands use the recorded multiplexer server and placement. `member create` inherits the Director's backend unless overridden, validates launch options and the literal prompt body, then starts the member's PTY runner. On failure it rolls back or deregisters the pending member and reports the cause and any cleanup error ([creation failure compensation](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#member-create)).

Each member reads its assigned role, then runs its generated `READY COMMAND` as the first operational broker command. The prompt header also records its fleet, Director, member, backend and database identities. The Director can assign work once it receives that message.

### Director pane verification

[Start the Director](director.md#launch-and-register) in the intended tmux or herdr pane. CAFleet verifies that the pane belongs to the wrapper's process ancestry. On registration the executable, database, backend and recorded pane must match the live launch. If CAFleet cannot verify the pane, start `cafleet launch` directly from the intended pane and retry from inside the new session. `cafleet doctor` reports caller-pane verification as a read-only check.

## Pane layout

CAFleet reads live pane geometry, scans the Director window first and then checks occupied overflow windows in ascending ordinal. The Director stays on the left. Its member panes stack on the right. When no existing window admits a member, CAFleet opens `cafleet-<fleet_id>-<ordinal>` in the background.

| Rule | Effect |
|---|---|
| Overflow placement | Append to the shorter eligible stack, breaking ties left. A single full-width pane becomes the left pane when a new right stack opens. A lone multi-pane stack can refill vertically. |
| Capacity | Each resulting stack holds at most eight panes and needs at least 15 rows per slot on tmux or 16 on herdr. Divide the live window height by the resulting stack size and round down. Each overflow column admits its first pane even on a shorter terminal. Live composer and permission checks use their own dimensions. |
| Free slots | Refill safe slots in scan order. Creation and deletion equalize within verified, fully managed stacks. On herdr, restore a recognized residual right split around a sole survivor to full width before reuse. |
| Shared windows | CAFleet verifies the registered panes and skips a window with unrelated panes. Missing or changed managed anchors, unreadable layouts and unsupported geometry stop creation with recovery guidance. |
| Window numbers | Overflow ordinals increase throughout the fleet. The last member leaving frees the window's occupancy. The Director pane stays open. |

Safe placement preserves existing pane and runner identities. After external resizing or rearrangement, CAFleet uses supported live geometry with the same managed panes and the Director still anchored.

CAFleet labels member panes `<member ID> - <member name>` where possible, using herdr labels or tmux pane titles. Enable `pane-border-status` to see the title in tmux. `member list` shows the recorded window label, pane ID and idle time since the last sent or received message. Text create, list and show output quotes and escapes labels containing control characters or Unicode line separators. JSON preserves the exact label. An empty label is valid, and `(pending)` represents an absent label in text output.

Member creations and deletions in one fleet wait for each other, up to 60 seconds, so concurrent calls never pick the same slot. If you close an overflow window by hand while its members stay registered, the next `member create` fails and names the window and its members; run `cafleet member delete MEMBER_ID` for each, then retry. The [fleet window layout contract](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#member-create) defines capacity, slot selection, naming and the layout lock.

## Assignment and receiving

Messages are point-to-point: send one to each selected recipient. Runner-managed members receive previews through their runner, which delivers, queues or holds each one as [Deliver generated input](#deliver-generated-input) describes. The root Director receives replies through [its bound PTY](director.md). The guide to [running a fleet](../mixed-backend-team.md#receive-results) explains how to receive results.

## Command routing

A member routes required denied commands to the Director for authorization. `member exec` reports delivery. Use `member capture` for native output and `input show` for the durable receipt before retrying a failed or uncertain attempt. If the host leaves the member idle after completion, resume it with `member prompt`. Follow [Member permission events](#member-permission-events) for held requests.

The [native dispatch contract](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#member-exec) owns validation, lock and uncertainty errors. File-edit permission gaps need a matching host rule or a Director edit.

The [Director-only command guard](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#director-only-command-guard) checks the root Director's `--from-member-id` for explicit pane input, permission answers and input reconciliation. The check is cooperative. Anyone can copy an ID, so follow your assigned role and route these actions to the Director.

## Inspection and recovery

Check roster and pane evidence with `member list` and `member capture`, which returns the last 20 lines unless `--lines` asks for more. Judge completion from messages and artifacts: an empty composer does not establish completion, and a timeout alone establishes neither failure nor completion. Replace an unusable member only when its replacement is authorized, carrying its assignment, messages and artifacts into the replacement prompt.

Use `cafleet doctor` to locate the problem, then inspect the affected pane.

| Symptom | Next step |
|---|---|
| Director dimensions unavailable or delivery held | Follow [Missing replies](#missing-replies) for the reported delivery state. |
| Pane below minimum or input too large for the editor | Enlarge the pane and check again. A hidden herdr tab keeps its last visible size. |
| Member runtime probe fails or observation stays degraded | Check `cafleet member show MEMBER_ID --json` for live status and recent diagnostics. If the runner cannot recover, delete and replace the member once authorized. |
| Expected preview missing | Check the [message state](#deliver-generated-input) and recover the body before resending. |

See the [doctor checks](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#setup-and-doctor) for warning and error thresholds and [runtime presentation](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#runtime-presentation) for probe details. The Director has no member runtime.

### Missing replies

1. Run `cafleet doctor` against the original database or inspect the affected recipient with `cafleet member show MEMBER_ID --json`. Check the delivery state, message ID, source and recovery guidance. For a Director, the live reply takes precedence over a fresh sample. For a stale sample, check that the wrapper responds and rerun doctor. If the binding is absent or its process exited, inspect or tear down the affected fleet, then start a supported Director and register a new fleet.
2. Recover a known message with `cafleet message show MESSAGE_ID --json`. Use the ID from the sender, preview or diagnostic. Add `--database-url` to CAFleet commands when the original file is non-default.
3. If the ID is unknown, use the filesystem path of the original database and the original recipient ID. This read-only query lists metadata for the latest messages for recipient 42. Look up an identified body by ID using the CAFleet release matching the file.

```sh
sqlite3 -readonly '/tmp/director-example.db' 'SELECT message_id, from_member_id, status_state, status_timestamp FROM messages WHERE to_member_id = 42 ORDER BY created_at DESC, message_id DESC LIMIT 20;'
```

For `waiting_for_clear`, inspect the editor for the staged message. If you resized the pane, wait for chat to repaint first. Compare the full draft with the generated notification for the stored message and check the native transcript for prior submission. Press Enter from verified chat only when you intend to send everything in the editor.

To discard a staged notification, replace it with a request to read the original by ID and **submit the request manually**. If the header is gone, submit a request to identify the missing message. Confirm the ID with the sender or the lookup above and check both endpoints before acting. Clearing alone keeps the slot occupied. [Delivery resumes](director.md#automatic-submission) once CAFleet has recorded the write and verified a fresh, empty editor after submission. Use a fresh PTY if the frontend supplies no usable release evidence.

For `accounting_pending`, restore write access to the original database and rerun the check. The same PTY owner retries recording automatically while the row remains reserved and queued. If CAFleet already verified manual submission and saw the editor clear, a successful retry uses that observation to release the slot without another Enter. Inspect the pane and stored message before submitting the draft or arranging a resend.

For `fenced`, inspect the stored message and native pane or transcript, then end or recover the affected runner or Director session through CAFleet to retire any abandoned reservation as `uncertain`. Later queued messages remain in the original database under the original recipient ID. Check them before arranging a resend. A replacement member has a new recipient ID, and a fresh Director launch registers a new fleet. Confirm prior native submission with the transcript.

## Teardown

Runner-managed deletion coordinates shutdown and event recovery under each member's pane-input lock, explicitly retaining unconfirmed child cleanup and recoverable artifacts. A runner that already exited without recording it is not contacted: deletion settles its runtime as lost and completes, and a runner that exits mid-deletion is completed by a rerun. Member deletion kills the owned pane and deregisters the member. Fleet deletion ends every remaining ordinary member the same way, reporting each pane outcome, then deregisters the root Director and the fleet, leaving the Director's pane open; a member that cannot be ended stops it with the fleet still registered, and a rerun resumes. Both serialize placement changes with pane input and with the fleet's other creations and deletions, and fail without registry changes when pane input stays busy for five seconds or the fleet's pane layout for 60 seconds. Member deletion refuses the root Director.

## Member permission events

The member's PTY runner reports native interactions to the [Director's inbox](../mixed-backend-team.md#receive-results) even when a form blocks the member.

### Choose a native policy

Omit `--permission-mode` for the backend default. Pass `--permission-mode MODE` only for a requested member override. [Launch modes](coding-agents.md#launch-modes) determine which forms the member can encounter. The Director's authority depends on its own session.

### Consume a runtime event

1. [Fetch and verify the message](#pane-size) in the original database. If `message.event_id` is set, run `cafleet event show EVENT_ID --json` on that database. Match the event and message IDs across the results, verify sender, fleet, Director and run, and check the current interaction or input receipt. Treat a closed request as history. An ordinary message has a null association and its text is ordinary data.
2. For a current `interaction_opened` permission request or question, run `cafleet permission inspect INTERACTION_ID --event-id EVENT_ID --from-member-id DIRECTOR_ID --json` using verified IDs. Include the original `--database-url URL` for a non-default database on inspect and respond. Check visibility, supported answers and the current token. If the form is unsupported or a question lists no choices, ask the user to answer in the member pane and skip to step 6.
3. Verify the operation, arguments, working directory, environment, targets, effects and choice scope from authorized evidence. Notifications omit command details. Ask the user to inspect anything unclear.
4. Verify the Director's effective mode from its current session. In verified auto mode, evaluate the risk and decide allow or deny, or select a listed question choice. In every other or unknown mode, obtain the user's decision for this request before answering.
5. Run [`cafleet permission respond`](https://github.com/himkt/cafleet/blob/main/SPEC.md#answer-an-observed-request) with the inspected values and `--decision` or `--choice`, or give the user the complete command to run.
6. Check the native decision, actual output and [resumed work](https://github.com/himkt/cafleet/blob/main/SPEC.md#answer-an-observed-request). Closure alone proves no result. After closure the runner resumes pending delivery and reports deferred prompt and exec outcomes through `input_delivery_result`.

### Preserve a native request

A candidate or open interaction holds previews and queues prompts and commands without typing, even Escape. Human input remains available. A change of request, focus or choices, human keyboard or pointer input, obscured screen, unreliable observation or lost ownership invalidates the token. Inspect again and confirm the decision even if the same form returns.

The runner tracks [one answer per episode](https://github.com/himkt/cafleet/blob/main/SPEC.md#answer-an-observed-request) in memory from the first answer byte. For an `uncertain` response, check the native result in the pane. Only explicit prompts and commands have durable input receipts. Dispatching a separate command requires its own authorization.

### Deliver generated input

A successful `cafleet message send` stores the message. A reserved queued message wins. Otherwise the runner selects the smallest queued message ID for that recipient. The runner waits for earlier explicit input to clear before [automatic submission](director.md#automatic-submission). Once delivery starts, later prompts and commands wait for the notification to clear.

| Message state | Recipient action |
|---|---|
| `queued` | Delivery may be in progress. Wait for the notification or recover the original by ID. |
| `sent` | The PTY accepted the [notification](#pane-size) and CAFleet recorded it. Check any retained draft before submitting or clearing it. |
| `uncertain` | Check the affected editor and transcript. The runner leaves Enter disarmed and excludes this row from future delivery attempts. |

Follow [Missing replies](#missing-replies) to inspect a message by ID and resolve a missing or retained preview.

### Explicit prompts and commands

For `member prompt` and `member exec`, the runner uses bracketed paste when the plan supports it and the child enables it. Plain framing limits also affect [preview size](#pane-size). Oversized input without safe framing is refused before typing.

Finish any manual paste before expecting a queued command or preview. The runner waits for the closing paste marker and rechecks the editor before generating keys.

On a verified run the runner checks the whole editor before typing and before Enter. Extra text or a blank edit row can withhold Enter with `literal_mismatch`. A key racing the final check can still join submission. A retained literal leaves submission unconfirmed.

A `queued` acknowledgment confirms admission. Delivery can advance before the command prints it. Keep the original `--database-url` when inspecting the receipt or following recovery instructions.

Inspect `cafleet input show INPUT_ID --json` for the [delivery result](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#delivery-reporting) and `stop_cause`. Check `cafleet member show MEMBER_ID --json` for the composer diagnostic and inspect the pane before clearing or submitting leftover text. A manual clear can look like submission.

If a queued attempt expires before typing, it settles as `not_submitted` and the queue resumes. An `uncertain` receipt pauses queued input and previews until the Director uses [input reconciliation](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#input-show-and-input-reconcile) with pane evidence. After a possible prompt or command write, previews also wait for fresh, verified empty chat after that write. Settlement sends no input. `event show` preserves the first published delivery result, while `input show` reports the current disposition and the operator’s evidence. Cancelling a queued input before its first attempt through reconciliation produces no delivery event. If reconciliation times out while waiting for the original submitted result, inspect the receipt again before retrying.

### Stalled queues

An interaction, insufficient pane space or a blocking `uncertain` receipt resets the queue head's wait for its first delivery attempt. A separate timer runs while the same receipt blocks queued input. Even during a dialog or in a small pane, the Director can receive an [`input_delivery_stalled` event](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#runtime-events) naming that receipt for reconciliation.

| Wait | Director action |
|---|---|
| Front of queue without a delivery attempt | Run `cafleet member capture MEMBER_ID --json` for the verified member. If the editor holds text, use authorized `member press` keys verified from the capture to submit or clear it, or ask the user to do so in the pane. |
| Waiting behind an uncertain prompt or command | Run `cafleet input show BLOCKER_ID --json` for the verified blocker and inspect the pane, then settle that receipt with `input reconcile`. |

### Pane size

Read a short ordinary message directly after the first `| body: `. The entire notification must fit the editor and framing limits within 512 Unicode scalars. A bound event, an oversized body or a message containing controls, line separators or trailing whitespace uses `| fetch`.

```text
[cafleet #42 from #3] resume your work if something was running | body: ready
[cafleet #43 from #3] resume your work if something was running | fetch
```

For `| fetch`, use the matching ordinary message attached by the native hook. If it is missing or ambiguous, run `cafleet message show 43 --json` using the ID in the header. For a non-default database, append the original canonical `--database-url URL` as a separate argument. Check that the returned message ID and sender match the header and the recipient matches your member ID. Use `message.text` for the exact body, including newlines, tabs and trailing spaces. When `message.event_id` names an event, follow [Consume a runtime event](#consume-a-runtime-event).

If lookup fails or the IDs disagree, keep the message pending and [retry in the original database](#missing-replies). Handle each message ID once per database. If the reference cannot fit, enlarge the pane to resume delivery. See [Composer geometry](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-terminal-behavior).
