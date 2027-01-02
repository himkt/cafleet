# CAFleet specification guide

## Host requirements

Run CAFleet on Linux or macOS. Use a local SQLite file and writable runtime and configuration directories. Terminal operations require an interactive PTY inside a supported tmux or herdr session, a reachable multiplexer server and the selected native agent executable. Database lookups can run without a multiplexer. The [host contract](lean/Spec/Release.lean) defines requirements by operation.

## Actors

The **Director** registers the fleet from its native session, manages members and decides how to respond to their requests. A **member** works in its own native session and communicates through the broker. The **operator** authorizes actions under the host's permission policy and can act on the original native surface.

The **CLI** validates commands and reads and writes broker state. A **runner** owns the member's native PTY and relays input and output. The Director's launch relay provides terminal delivery for its own session. The **multiplexer** owns pane placement, and the native agent owns its editor, interactions and command execution.

## Task map

The [CLI reference](assets/skills/cafleet/cli.md#subcommand-summary) owns syntax, output shapes and errors. Use the same selected database for related commands and keep the IDs the CLI returns.

| Task | Commands |
|---|---|
| [Prepare the host](#prepare-the-host) | `setup`, `doctor` |
| [Start or end a fleet](#start-or-end-a-fleet) | `launch`, `fleet create`, `fleet list`, `fleet show`, `fleet delete` |
| [Manage member panes](#manage-member-panes) | `member create`, `member list`, `member show`, `member capture`, `member delete` |
| [Follow a message](#follow-a-message) | `message send`, `message show` |
| [Answer an observed request](#answer-an-observed-request) | `event show`, `permission inspect`, `permission respond` |
| [Deliver terminal input](#deliver-terminal-input) | `member prompt`, `member exec`, `member press` |
| [Recover interrupted input](#recover-interrupted-input) | `input show`, `input reconcile` |

## Prepare the host

Run `cafleet setup` to initialize the release's database and install the embedded [skills](assets/skills/), [presets](assets/presets/) and [extensions](assets/extensions/). Use `cafleet doctor` to check the database, multiplexer and backend configuration. The [setup and doctor reference](assets/skills/cafleet/cli.md#setup-and-doctor) explains checks and diagnostics. Correct failed checks before relying on the affected operation. The [release contract](lean/Spec/Release.lean) describes host support and installed bytes. The [release workflow](.github/workflows/release.yml) selects publication targets.

### Database selection and compatibility

By default, CAFleet uses `~/.local/share/cafleet/cafleet_<VERSION>.db`. Pass `--database-url` on each invocation for an explicitly selected file. IDs are scoped to their database and may refer to different records in another file. A runner binds to the original database instance. Replacing a file at the same pathname fences the old runner.

The running release checks the application's identity and release marker before using a database. Before switching across a breaking release, finish old fleets and inspect or reconcile outstanding operations with the matching executable. Initialize the new release's fresh database and keep the old database for lookup. See [database selection](assets/skills/cafleet/cli.md#database-selection) for paths and [storage](lean/Spec/Storage.lean) for classification and initialization.

## Start or end a fleet

The operator runs `cafleet launch -- COMMAND [ARG...]` from an interactive tmux or herdr pane with the chosen [supported Director frontend](#role-requirements). From inside that native session, the Director runs `cafleet fleet create --name NAME --coding-agent AGENT` against the database selected for setup and launch. CAFleet verifies the launch, current editor and pane identity and commits the fleet and its Director registration together. Keep the returned IDs. If registration fails, use `doctor` and the [Director launch procedure](assets/skills/cafleet/director.md#director-launch-recovery) before retrying.

Use `fleet list` to find active fleets. Inspect a registration by ID with `fleet show`, including after retirement. Use `fleet delete` to end the ordinary members and retire the fleet registration. When cleanup stops partway, inspect the reported member and the list of members already removed, then retry after resolving the cause. The [fleet reference](assets/skills/cafleet/cli.md#fleet-commands) describes the command outcomes, and the [fleet contract](lean/Spec/Cli/Fleet.lean) defines registration and cleanup decisions.

### Role requirements

The Director needs a native goal lifecycle or a CAFleet extension verified for goal lifecycle, persistence and continuation. PTY delivery requires a supported native frontend at or above the declared minimum version, running through `cafleet launch`. The live registration check verifies that CAFleet can identify the editor.

An ordinary member needs a compatible PTY and a default permission mode classified `auto` or `manual`. Within measured layouts, declared detection coverage includes the approval forms that mode can render and the applicable request-bound allow and deny answers. Use the native pane to answer clipped or unrecognized forms. Backends without detection launch with `coverage=unknown`.

Use the [backend bindings and eligibility](assets/skills/cafleet/coding-agents.md) for current verdicts, goal mechanisms and minimum native versions. The [backend contract](lean/Spec/Backend.lean) defines `Backend.directorPTYEligible`, `Backend.directorEligible` and `Backend.memberEligible`.

## Manage member panes

The Director uses `member create` with a fleet ID, member name, optional `--description` and one nonblank UTF-8 prompt. The member inherits the Director's backend unless explicitly selected. CAFleet resolves the executable, launch policy and native arguments before spawning. The startup prompt begins with generated identity, backend, database and ready-command lines, then a blank line and the literal prompt body. Use the generated IDs and database for broker commands.

The layout lock serializes fleet placement. CAFleet checks managed anchors and live geometry, fills eligible stacks or creates an overflow window. To open a new window, CAFleet checks that the stored ordinal is at least as high as every managed window ordinal, then increments it by one. A stale ordinal blocks allocation.

Publish the placement and send Start for that pane before attempting to spawn the native child. The [creation contract](lean/Spec/Runtime.lean) applies even when the spawn fails. The [member creation reference](assets/skills/cafleet/cli.md#member-create) describes layout, arguments and failure compensation. Inspect any pane or process named in a cleanup failure before retrying. The [layout contract](lean/Spec/Layout.lean) defines selection and placement.

Use `member list` for the active roster and message activity and `member show` for one member's placement and runtime health. Use `member capture` to read the live pane tail. Pass `--ansi` to retain escape sequences. The Director uses `member delete` to end the member's runner, close its owned pane and retire the registration. Diagnose a failed or incomplete shutdown before retrying. For the Director's own registration, use `fleet delete`. See [member commands](assets/skills/cafleet/cli.md#member-commands) and the [lifecycle contract](lean/Spec/Lifecycle.lean).

### Runner ownership and recovery

A runner is bound to its run, original database, placement and child. Before effects that use the PTY, CAFleet checks the current target and owner. Recovery uses durable evidence and requires verified death and exclusive takeover where ownership has passed. A missing runtime path by itself does not establish death. Read `member show` and `doctor` for the observed state and retry cleanup once the cause is resolved.

PTY transport continues under SQLite contention. Events become durable at commit, and bounded accounting and recovery use the durable outcome already recorded. A crash can lose uncommitted observations and transient command literals. Durable inbox rows and receipts remain available through the original database. See [runtime presentation](assets/skills/cafleet/cli.md#runtime-presentation), [runtime events](assets/skills/cafleet/cli.md#runtime-events) and the [lifecycle contract](lean/Spec/Lifecycle.lean).

## Follow a message

A member or Director runs `cafleet message send` with the sender ID, recipient ID and body. The broker stores the original body and returns a queued receipt with a message ID. Use the full suffix of `| body: ` directly for an inline ordinary message. For an ordinary `| fetch` notification the native prompt hook can attach the original message before inference. Use the matching attachment or run `cafleet message show MESSAGE_ID --json` on the original database to read the exact `message.text`. Match the ID and sender in the envelope and handle the ID once per database. Verify linked runtime events separately as described under [Answer an observed request](#answer-an-observed-request).

### Recipient PTY delivery

The runner stages a complete single-line ordinary body or a fetch reference according to the [notification rules](assets/skills/cafleet/cli.md#push-notifications). Each form must fit a fresh, verified empty editor under [shared terminal guarantees](#shared-terminal-guarantees). A reserved message goes first, then the lowest eligible queued message ID per recipient. Delivery verifies the ordinary or event-bound association before writing. Self-sends follow the same delivery path. Any stored message can be looked up before notification.

`sent` records acceptance of the complete reference write by the terminal and the corresponding database update. A reply gives separate evidence that the recipient acted. If SQLite is busy after the write, the same owner retries accounting for that write. A known zero-byte literal attempt can leave the row queued. A possibly effective interrupted write that cannot safely resume yields uncertainty and disarms automatic retry. Automatic Enter requires a fresh match for the exact staged reference and remains disarmed after interference. Inspect the receipt and pane before arranging a resend. If the reference cannot fit, enlarge the pane and wait for fresh output.

See the [message reference](assets/skills/cafleet/cli.md#messages) and [delivery reporting](assets/skills/cafleet/cli.md#delivery-reporting). The decisions are specified by `Cli.messageCommand` in the [CLI contract](lean/Spec/Cli/Core.lean) and `Runner.applyAccounting` in the [runner contract](lean/Spec/Runner.lean). The [reachable-history contract](lean/Spec/Runner/Message/History.lean) states `Runner.message_attempt_bound`.

## Answer an observed request

The Director uses `event show EVENT_ID --json` to verify the durable event linked to a fetched message. Confirm the source, run, interaction and current state. `director_action` supplies a suggested read-only inspection command for actionable events. Check the original database and authority before acting. For an actionable native permission or question event, run `permission inspect` to obtain the current bound token and available answers. Follow the launch mode and host permission policy to establish the authority for the selected decision. Use `permission respond` with the inspected binding and decision or choice, or answer on the original native surface when required.

An answer is bound to the current run, interaction, evidence and native activity. While the terminal paints a synchronized update or moves the selection marker, the runner withholds the next key. It resumes only after verifying the expected focus or continuation for that request.

A stale binding requires fresh inspection. Once a potentially effective answer has begun, the runner refuses another answer for that episode. On `uncertain`, inspect the pane for the native outcome. Closure can release deferred work. Verify the decision, any command result and continuation separately.

Count each first-stage write with positive or unknown progress as an answer attempt. A write known to have transferred zero bytes contributes nothing. Later stages continue the same attempt. The [permission reference](assets/skills/cafleet/cli.md#permission-inspect) gives the inspection and response inputs and outcomes. The [permission contract](lean/Spec/Permission.lean) bounds answers through `Permission.atMostOneAttempt`, and the [agent contract](lean/Spec/Agent.lean) defines event consumption and inherited response authority.

## Deliver terminal input

The Director uses `member prompt` for a native chat turn, `member exec` for the backend's visible shell shortcut and `member press` for explicit, ordered keys. Check the member and establish authorization before dispatch. The [Director-only command guard](assets/skills/cafleet/cli.md#director-only-command-guard) checks the supplied root Director ID as a cooperative role check. Native permissions still govern what happens after dispatch.

Prompt and exec use verified editor admission and submission. A clear editor can admit immediate input. Eligible deferral stores a receipt and keeps the literal in the owning runner's memory. The runner delivers queued literals in FIFO order when they become eligible. A busy or unavailable path can return `held`, certifying zero bytes and no admission. `queued` identifies a pending receipt and `submitted` records verified native submission. Verify command execution and its result on the native surface. Use `member press` for authorized manual intervention under the pane input lock. The [command reference](assets/skills/cafleet/cli.md#member-prompt) gives staging and key behavior.

## Recover interrupted input

The Director reads `input show INPUT_ID --json` after a lost reply or a possible write. When the input ID is missing, check delivery events and `runtime.unresolved_input_ids` in `member show MEMBER_ID --json`. Inspect the receipt, delivery event and native pane. Use `input reconcile` with the observed disposition and evidence when the receipt requires settlement. Reconciliation writes evidence without sending input. The receipt shows the current disposition, and the delivery event preserves the first published outcome. Check the receipt again after an ambiguous reconciliation reply.

An `uncertain` receipt blocks dependent queued writes until settlement. After a possible literal write, automatic preview also waits for fresh, verified empty chat. Inspect the pane before manually clearing or submitting text. A queued attempt that expires before typing can settle as `not_submitted`. A stalled-input event identifies the receipt to inspect. If the runner stops, recover disposition from durable evidence. A new CLI invocation uses a new operation key. Internal retries retain the original run, key and digest and resolve a retained result before writing again.

Follow [Director recovery](assets/skills/cafleet/director.md#reconcile-generated-input) for stall and clearance procedures. See the [receipt reference](assets/skills/cafleet/cli.md#input-show-and-input-reconcile), [input service](lean/Spec/Runner/InputService.lean) and [control exchange](lean/Spec/ControlExchange.lean).

## Shared terminal guarantees

The member loop shares scheduling between the inbox and deferred input. A reserved notification can advance before waiting explicit input. After it clears, eligible explicit input goes before a fresh notification. The message body and reservation live in SQLite. The deferred-input receipt lives in SQLite, while the literal stays with the runner. Accounting for a completed notification write can advance while the pane is unavailable for a new write. Manual keys and bound permission answers have their own admission paths.

Generated literals require fresh screen evidence and matching target ownership before writing. A resize requires current geometry and fresh output. For prompt and exec, compare the staged literal with the visible composer before sending the submit key. A persistent draft after that key remains unconfirmed until the deadline. Fresh verified editor clearance or a qualifying new interaction can confirm submission. An interrupted write keeps its observed stage and disposition for recovery. See [runner admission](lean/Spec/Runner/Planning.lean) and [submission verification](lean/Spec/Detector/Submission.lean).

### Backend terminal behavior

The detector interprets the terminal frame for the selected backend. It uses pane rows and columns, cursor state, cell style and wrapping to locate the editor and interaction regions. Composer extraction preserves the visible text and reports incomplete evidence for clipped or unobservable input. Fit includes the selected backend's framing and plain-input limits. When content cannot fit, enlarge the pane and check the next fresh frame.

A recognized interaction selects a rule from the backend's measured layouts. The detector extracts the visible request and exposes only the answers applicable to that rule and episode. Inspect the native surface for unsupported or ambiguous frames. The [detector registry](lean/Spec/Detector/Registry.lean) specifies those rule decisions. The [editor model](lean/Spec/Detector/Editor.lean) specifies how measured layouts determine editor evidence.

## Conformance

[Spec.lean](lean/Spec.lean) imports the Lean contract modules. Start with the module referenced by the operation and use its `[spec_entry]` declarations for supporting results. The [conformance contract](lean/Spec/Conformance.lean) relates observations to executions. For a given starting state and sequence of checked turns, an accepted runner observation is unique. `Conformance.runner_attempts` bounds potentially effective attempts in its visible write records to one per message and one per input operation. A partial write and its suffix share an attempt. The bound covers a runner history from creation, including reopen with inherited state.

The model takes host observations as evidence. Supply a complete inventory of approval forms for the selected default mode, verify the Director's goal capabilities, and bind raw terminal relay observations to the current owner and PTY. The [contributing guide](docs/docs/contributing.md#proofs-and-runtime-tests) describes how to check the host assumptions and runtime behavior.

## Database schema

SQLite files use application ID `1128351299`. The tables below list columns in storage order. A `?` marks a nullable column. Foreign keys reference the target table’s primary key. A referenced row must remain present unless the relationship specifies cascading deletion.

### `members`

A member belongs to one fleet. Index the roster by fleet and status.

| Column | Type | Constraints |
|---|---|---|
| `member_id` | integer | Auto-incrementing primary key |
| `fleet_id` | integer | References `fleets` |
| `name` | text | — |
| `description` | text | Defaults to the empty string |
| `status` | text | — |
| `registered_at` | text | — |

### `fleets`

The Director link is optional during registration. The window ordinal starts at zero and stays nonnegative.

| Column | Type | Constraints |
|---|---|---|
| `fleet_id` | integer | Auto-incrementing primary key |
| `name` | text | — |
| `created_at` | text | — |
| `deleted_at` | text? | — |
| `director_member_id` | integer? | References `members` |
| `last_window_ordinal` | integer | Default 0 |

### `member_placements`

Each member has at most one placement and supplies its public `created_at` from `registered_at`. Publish the pending window ID, label and pane ID together, with a nonnegative window ordinal. Deleting the member removes its placement.

| Column | Type | Constraints |
|---|---|---|
| `member_id` | integer | Primary key. References `members` |
| `mux_session` | text | — |
| `mux_window_id` | text? | — |
| `mux_window_name` | text? | — |
| `window_ordinal` | integer | — |
| `column_side` | text | Initial `left` or `right` column |
| `mux_pane_id` | text? | — |
| `backend` | text | — |
| `mux_server` | text | — |
| `coding_agent` | text | — |

### `director_sessions`

A runner process and its start time identify one session. Each fleet binds at most one session. Record the native PID and start time together before binding. A sample requires a bound fleet. Record the sample time, delivery state and reason together. Each geometry pair is complete or absent. The last uncertain timestamp and message ID also form a pair.

| Column | Type | Constraints |
|---|---|---|
| `session_id` | text | Primary key. Defaults to 16 random bytes in lowercase hexadecimal |
| `runner_pid` | integer | Positive |
| `runner_started_at` | text | Nonempty |
| `executable_identity` | text | Nonempty |
| `native_pid` | integer? | Positive |
| `native_started_at` | text? | Nonempty |
| `database_identity` | text | Valid JSON |
| `coding_agent` | text | — |
| `mux_backend` | text | — |
| `mux_server` | text | — |
| `mux_session` | text | — |
| `mux_window_id` | text | — |
| `mux_pane_id` | text | — |
| `fleet_id` | integer? | References `fleets`. Unique |
| `observed_at` | text? | — |
| `rows` | integer? | Positive |
| `columns` | integer? | Positive |
| `min_rows` | integer? | Positive |
| `min_columns` | integer? | Positive |
| `delivery_state` | text? | `ready`, `held`, `unavailable` |
| `reason` | text? | `ready`, `paste_disabled`, `waiting_for_clear`, `composer_busy`, `composer_too_small`, `storage_unavailable`, `draining`, `pane_busy`, `accounting_pending`, `fenced` |
| `message_id` | integer? | References `messages` |
| `last_uncertain_at` | text? | — |
| `last_uncertain_message_id` | integer? | References `messages` |

### `messages`

Index each sender’s and recipient’s history by creation time. Index queued rows by `(to_member_id, message_id)`. Serve the recipient’s reservation first, otherwise select its least queued ID. A non-null reservation timestamp requires a queued message. A partial unique index permits one reservation per recipient.

| Column | Type | Constraints |
|---|---|---|
| `message_id` | integer | Auto-incrementing primary key |
| `from_member_id` | integer | References `members` |
| `to_member_id` | integer | References `members` |
| `created_at` | text | — |
| `status_state` | text | `queued`, `sent`, `uncertain` |
| `status_timestamp` | text | — |
| `text` | text | — |
| `preview_reserved_at` | text? | — |

### `runtime_database_identity`

Initialize the single row with key 1 and a fresh random instance ID. The ID distinguishes separate databases created at the same path.

| Column | Type | Constraints |
|---|---|---|
| `singleton_id` | integer | Primary key. Always 1 |
| `instance_id` | text | 32 lowercase hexadecimal digits |

### `cafleet_database`

Store the creating release’s version in the single row with key 1.

| Column | Type | Constraints |
|---|---|---|
| `singleton_id` | integer | Primary key. Always 1 |
| `cafleet_version` | text | Nonblank |

### `member_runs`

Each member has at most one run outside the terminal states `exited`, `failed` and `lost`. The owner epoch identifies the current generation of ownership.

| Column | Type | Constraints |
|---|---|---|
| `run_id` | integer | Auto-incrementing primary key |
| `member_id` | integer | References `members` |
| `fleet_id` | integer | References `fleets` |
| `director_member_id` | integer | References `members` |
| `backend` | text | Registered [backend name](#backend-terminal-behavior) |
| `database_identity_json` | text | JSON object |
| `launch_nonce` | text | 64 lowercase hexadecimal digits |
| `runtime_path` | text | Nonblank |
| `requested_mode` | text? | — |
| `resolved_mode` | text | Nonblank |
| `status` | text | `starting`, `prepared`, `running`, `degraded`, `recovering`, `exited`, `failed`, `lost` |
| `native_version` | text? | — |
| `owner_epoch` | integer | Positive |
| `owner_kind` | text | `creator`, `runner`, `reconciler` |
| `owner_pid` | integer | Positive |
| `owner_start_identity` | text | Nonblank |
| `cleanup_state` | text | `complete`, `incomplete` |
| `runtime_dir_identity_json` | text? | JSON object |
| `run_lock_identity_json` | text? | JSON object |
| `runner_pid` | integer? | Positive |
| `runner_start_identity` | text? | — |
| `child_pid` | integer? | Positive |
| `child_start_identity` | text? | — |
| `started_at` | text? | — |
| `last_health_at` | text? | — |
| `ended_at` | text? | — |
| `exit_code` | integer? | — |
| `cleanup_diagnostics_json` | text? | JSON array |
| `recovery_origin_status` | text? | Same domain as `status`. In the [runtime lifecycle](#runner-ownership-and-recovery), locked and database-only recovery takeovers persist the existing origin or the prior status. |

### `member_interactions`

Episode numbers are unique within a run. Each run has at most one open interaction. Set the closing time and reason together. Verify the digest inside `evidence_json` against canonical evidence before storage and on authoritative reads. Expose the verified digest as `interaction.evidence_digest`.

| Column | Type | Constraints |
|---|---|---|
| `interaction_id` | integer | Auto-incrementing primary key |
| `run_id` | integer | References `member_runs` |
| `episode_seq` | integer | Positive |
| `classification` | text | `permission_request`, `question`, `unknown_interaction` |
| `opened_at` | text | — |
| `closed_at` | text? | — |
| `close_reason` | text? | `not_visible`, `superseded`, `process_exited`, `monitor_lost` |
| `evidence_json` | text | JSON object |

### `member_runtime_events`

Event numbers are unique within a run. Exactly one association is present. A unique message projects `notification_state` as `inbox`, and an archive reason projects it as `archived`.

| Column | Type | Constraints |
|---|---|---|
| `event_id` | integer | Auto-incrementing primary key |
| `run_id` | integer | References `member_runs` |
| `event_seq` | integer | Positive |
| `interaction_id` | integer? | References `member_interactions` |
| `kind` | text | `interaction_opened`, `interaction_closed`, `input_delivery_result`, `input_delivery_stalled`, `runner_degraded`, `runner_lost`, `runner_exited` |
| `observed_at` | text | — |
| `payload_json` | text | JSON object |
| `message_id` | integer? | References `messages`. Unique |
| `archive_reason` | text? | `member_inactive`, `fleet_deleted`, `director_inactive`, `head_not_ready`, `duplicate_delivery` |

### `member_input_operations`

Operation keys are unique within a run. Only settled operations have a disposition and every settled operation has one. Record the deferral time and reason together. Only uncertain or settled operations may carry a stop cause.

| Column | Type | Constraints |
|---|---|---|
| `input_id` | integer | Auto-incrementing primary key |
| `run_id` | integer | References `member_runs` |
| `operation_key` | text | Nonblank |
| `kind` | text | `prompt`, `exec` |
| `payload_digest` | text | 64 lowercase hexadecimal digits |
| `state` | text | `ready`, `in_progress`, `accepted`, `uncertain`, `settled` |
| `created_at` | text | — |
| `updated_at` | text | — |
| `disposition` | text? | `submitted`, `not_submitted`, `abandoned_uncertain` |
| `evidence_ref` | text? | — |
| `delivery_method` | text? | — |
| `delivery_reason` | text? | Nonblank |
| `deferred_at` | text? | — |
| `defer_reason` | text? | — |
| `stop_cause` | text? | `interaction_open`, `interaction_candidate`, `literal_mismatch`, `composer_clipped`, `composer_unreadable`, `submit_unconfirmed`, `deadline_expired`, `short_write`, `write_failed`, `runner_stopped` |

### `member_runner_diagnostics`

Group occurrences by run, source and message. Index recent diagnostics by run and last occurrence.

| Column | Type | Constraints |
|---|---|---|
| `diagnostic_id` | integer | Auto-incrementing primary key |
| `run_id` | integer | References `member_runs` |
| `source` | text | `event_writer`, `observation`, `deferred_input`, `queue_housekeeping`, `preview_sweep`, `input_result`, `permission_answer`, `shutdown` |
| `message` | text | Nonblank, at most 512 bytes |
| `first_at` | text | — |
| `last_at` | text | — |
| `count` | integer | Positive |
