# CAFleet CLI reference

For command authority and procedures, see [Member](SKILL.md#member) and the [Director guide](director.md).

## Subcommand summary

| Command | Purpose | Subject | JSON |
|---|---|---|---|
| `setup` | Initialize the version's database and install assets | — | no |
| `doctor` | Diagnose multiplexer, database and agent assets | — | yes |
| `launch` | Run a command in an interactive PTY inside tmux or herdr | `COMMAND` after `--` | no |
| `fleet create` | Register the calling Director atomically | — | yes |
| `fleet list` / `fleet show` | Read fleet registry | `FLEET_ID` for show | yes |
| `fleet delete` | End a fleet's ordinary members, then deregister the fleet | `FLEET_ID` | yes |
| `member create` | Register and spawn an independent agent | `--fleet-id` relationship | yes |
| `member delete` | Kill its owned pane and deregister | `MEMBER_ID` | yes |
| `member show` / `member list` | Read detail / active roster | `MEMBER_ID` / `FLEET_ID` | yes |
| `member prompt` / `member exec` | Submit authorized native input | `MEMBER_ID` | yes |
| `member press` | Request explicit ordered keys | `MEMBER_ID` | yes |
| `member capture` | Read a pane tail | `MEMBER_ID` | yes |
| `event show` | Read a durable runtime event and current state | `EVENT_ID` | yes |
| `input show` / `input reconcile` | Read / settle a durable input receipt | `INPUT_ID` | yes |
| `permission inspect` / `permission respond` | Inspect / answer the current native permission request or question | `INTERACTION_ID` | yes |
| `message send` | Persist a point-to-point message for the recipient's runner to preview | Sender/recipient flags | yes |
| `message show` | Read one message | `MESSAGE_ID` | yes |

`cafleet --version` prints `cafleet <version>` and exits 0. `cafleet help COMMAND…` equals `cafleet COMMAND… --help`; `cafleet` alone, or a group such as `cafleet fleet` without its subcommand, prints help to stderr and exits 2. Repeating a singleton option at one level (`--json --json`) exits 2. `--opt=value` equals `--opt value`.

## Positional subject ids

Place the complete database-assigned integer subject immediately after its subcommand; related fleet and recipient state comes from that row. An ID may carry a leading `+` or leading zeros (`007` is 7). Missing, malformed or out-of-range IDs exit 2 with parser errors whose first line begins `error: `.

## Director-only command guard

`member prompt`, `member exec`, `member press`, `permission respond` and `input reconcile` require `--from-member-id <director-member-id>` (missing: parse error, exit 2). Before any pane access, each requires its subject's fleet live with that ID as root Director; an unknown subject keeps its not-found error. Otherwise it exits 1 with empty stdout and stderr `Error: 'cafleet <command>' is a Director-only command and member <id> is not the root Director of fleet <fleet_id>; send the request to your Director.`

`permission inspect` also requires the Director's `--from-member-id`; every other command carries no guard. The guard is cooperative, checking only the ID a command carries.

## Database selection

The global `--database-url <url>` selects SQLite. Pass it once per command level (`cafleet`, group, subcommand). Repeating a level exits 2. The deepest level wins. The default database is `~/.local/share/cafleet/cafleet_<VERSION>.db`, with the package version substituted. Explicit `sqlite:///<path>` takes a literal file path, so `sqlite:///etc/x` is relative to cwd and `sqlite:////var/x.db` is absolute. CAFleet reads no `CAFLEET_*` environment variable.

| Condition | Error (exit 1) |
|---|---|
| `HOME` unset when deriving the default | `Error: HOME is not set; cannot derive the default database path` |
| `HOME` invalid UTF-8 when deriving the default | `Error: HOME is not valid UTF-8; cannot derive the default database path` |
| URL without the SQLite prefix | `Error: database URL must use the sqlite scheme (sqlite:///<path>); got '<url>'` |
| Empty path or `:memory:` | `Error: database URL has no file path` |

Use the fleet URL per [IDs](SKILL.md#ids). Omitting it reaches the default database and may select another fleet's IDs. Spawn-prompt rendering and building or revalidating events with a Director action derive the default for comparison even when the URL is explicit.

Config overrides `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `OPENCODE_CONFIG_DIR` must be absolute, `Error: <VAR> must be an absolute path (got '<value>')`; a set override or `HOME` that is not UTF-8 fails with `Error: <VAR> is not valid UTF-8`; both exit 1. Creation forwards only the selected backend's set override and launches the runner with `--database-url sqlite:///<canonical path>`.

## Output shapes

Text output truncates message bodies at 200 codepoints; `--json` returns compact, complete UTF-8. Place `--json` before any `--` separator; commands marked no in the summary, and the root group, reject it.

| Record | JSON fields |
|---|---|
| Message | `message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text`; `message send` and `message show` return this record under the `message` key |
| Fleet create | `fleet_id,name,created_at,director` |
| Fleet list | Array of `fleet_id,name,created_at,director_member_id,member_count`; active members include the Director |
| Fleet show | `fleet_id,name,created_at,deleted_at,director_member_id`; `deleted_at` is nullable |
| Fleet delete | `fleet_id,deregistered_count,members` |
| Member delete | `member_id,pane_status` |
| Member capture | `member_id,pane_id,lines,content,captured_at,content_sha256` |

### Member list output

Roster rows are sorted by ascending `member_id`. Fields are `member_id,name,kind,placement,last_sent,last_recv,idle`. Kind is `director` or `member`; activity may be null. The ordered placement keys are `backend,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,coding_agent,created_at`. Pending placement has null `mux_window_id`, `mux_window_name` and `mux_pane_id`. `column_side` is `left` or `right`. Managed windows use `cafleet-<fleet_id>-<ordinal>`, with ordinal `0` for the Director.

Text prints `N members:` or `1 member:`, then columns `member_id name kind backend window pane_id idle` with the coding agent under `backend`. Pending placement prints `(pending)`; absent activity prints `-`. An empty roster prints only `0 members.`.

## `permissions.allow` coverage

Use recorded broker invocations with a trailing `--database-url URL` to match the scoped Codex and OpenCode grants. Claude members receive a broker group grant at spawn. Recommended Claude host grants use the individual `Bash(cafleet message send *)` and `Bash(cafleet message show *)` prefixes. A leading URL follows normal host review unless a separate grant matches that exact URL and verb. `launch` and Director-only commands follow normal host policy. An operator may keep `Bash(cafleet member prompt *)`, `Bash(cafleet member exec *)` and `Bash(cafleet member press *)` under ask to confirm each Director pane-input dispatch; ask outranks allow.

## Text bodies

`message send` and `member create` take exactly one positional body or `--file PATH` (`--file -` reads UTF-8 stdin). They preserve nonblank text exactly. Empty or all-Unicode-whitespace text is blank. Missing or conflicting sources and blank positionals exit 2. Blank, unreadable or invalid file or stdin bodies exit 1 ([Error messages](#error-messages)).

## Launch

Run `cafleet launch [--database-url URL] -- COMMAND [ARG...]` from a tmux or herdr pane with terminal stdin and stdout. Exactly one of `TMUX` and `HERDR_ENV` must be nonempty. The command and arguments must be UTF-8. CAFleet resolves a bare command through `PATH` and a token containing `/` as an executable path. The command receives the supplied arguments literally, including a second `--` and empty tokens. Missing syntax or invalid UTF-8 arguments exit 2. An unusable terminal, failed multiplexer detection or unresolved executable exits 1 before the command starts. The relay returns the child's status, 128 plus its terminating signal, or 1 if it stops before observing an exit.

Launch opens a PTY and forwards input, output and resizes. The database selector applies when you request registration.

## Fleet commands

The CLI derives `--coding-agent` choices for `fleet create`, `member create` and `setup` from the backend registry. An unsupported value exits 2 during argument parsing, before database or multiplexer access.
`cafleet fleet create --name NAME --coding-agent AGENT [--json]` registers a running interactive agent inside [`cafleet launch`](#launch). For example, start `cafleet launch -- claude --resume`, select a conversation and register with `--coding-agent claude`. Use the same database for setup, launch and registration. CAFleet verifies the direct child, caller ancestry, supported version, chat editor, database and pane. Each session can host one active fleet. With no wrapper, it exits 1 with `cafleet fleet create requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it.` Check `fleet list` for an existing binding before retrying a failed registration.

Registration renames the Director's window or tab to `cafleet-<fleet_id>-0`, verifies the name and pane location, then commits. The rename and both verification calls share five seconds. A naming, verification or registration failure exits 1 with no success payload, even under `--json`, and rolls back. Its diagnostic names the attempted IDs and cause and says the terminal name may have changed. Inspect with `fleet list` and explicit-server multiplexer commands.

`cafleet fleet list [--json]` reads the registry. `cafleet fleet show FLEET_ID [--json]` includes deleted fleets; unknown IDs give `fleet 'X' not found.`, exit 1.

`cafleet fleet delete FLEET_ID [--json]` deletes active ordinary members through member deletion, then deregisters the remaining members and the fleet, retaining messages and the Director pane. It is idempotent; a rerun resumes partial cleanup.

Each failure exits 1; only a member that cannot be ended leaves earlier members deregistered:

| Outcome | Error |
|---|---|
| Pane input lock busy | `fleet ID pane input remained busy for 5 seconds at member MEMBER_ID; fleet was not deleted.` |
| Fleet layout lock busy for 60 seconds | `Error: fleet <fleet-id> pane layout remained busy for 60 seconds; fleet was not deleted.` |
| A member cannot be ended | `fleet ID was not deleted: member MEMBER_ID: CAUSE. Members already deleted: IDS.`, where `CAUSE` is that member's deletion cause (§ `member delete`) without trailing `.` and `IDS` is the ended IDs joined by `, ` or `none` |
| Placement set changed during cleanup | `fleet ID placement or runtime ownership changed during cleanup; fleet was not deleted.` |

## Messages

### `message send`

`cafleet message send --from-member-id ID --to-member-id ID (TEXT | --file PATH) [--json]` persists one delivery and returns the ID in the text header or `message.message_id`. A pre-commit storage failure exits 1. Every send starts `queued`, including self-sends. The recipient's PTY loop processes queued messages oldest first. The row stays `queued` through intermediate parts and changes to `sent` when accounting commits for the last complete part. The PTY resumes a short write at the first unwritten byte while safe. When an interrupted write cannot continue safely, CAFleet attempts to settle it as `uncertain` and disarms Enter and automatic retries for that row. See [Message delivery](#message-delivery) for exceptional states.

### `message show`

`cafleet message show MESSAGE_ID [--json]` reads a record by ID without changing it. JSON includes the exact stored body and PTY write state. The text envelope truncates the body to 200 scalars.

## Push notifications

[Receive](SKILL.md#receive) covers both tags.

```text
[cafleet #ID from #SENDER] resume your work if something was running | body: BODY
[cafleet #ID from #SENDER] resume your work if something was running | part: CHUNK [i/n]
```

The first form carries the complete rendered body. Newlines display as `⏎`, tabs as `␉`, other C0/DEL controls as `\xNN` and trailing whitespace as visible escapes. Each insertion includes at most 512 Unicode scalars counting the prefix, draft separators and numbering. CAFleet splits the rendered text into smaller parts to fit the live editor and framing limits. Numbers start at 1 and repeat the same total. If the smallest part or the next fixed part cannot fit, enlarge the pane.

### Director previews

The [launched](#launch) Director checks for pending messages oldest first every 250 ms while bound, even with no active members. Check `cafleet doctor` for delivery state, then follow [Director wake](director.md#director-wake).

### Automatic submission

Both roles stage one notification at a time in verified chat. In a draft, CAFleet inserts at the native caret with a space on each side that borders text on the same line. With a committed pending write, a matching leading message and sender header qualifies for Enter on the first eligible inspection of fresh, verified chat, even with a clipped or changed tail. Other verified nonempty chat with a known, different start qualifies after ten unchanged minutes. Empty, unreadable or blocked chat holds Enter. Input activity, visible edits and real size changes reset the ten-minute interval. A proven zero-byte Enter allows one retry under the current editor rule, on the next eligible inspection for a matching header or after a new ten-minute interval for other text.

Automatic Enter submits the whole editor, including any draft or replacement text. Keep unfinished or private text outside the editor until you intend to submit it. Follow [Director wake](director.md#director-wake) for release and recovery.

After a qualifying submit, the first eligible inspection that sees fresh, verified empty chat releases the slot. CAFleet can stage the next part on that turn, or select a new message after the final part clears. If admission is held or the queue is empty, the next opportunity is the regular inbox check.

During pending accounting, the same PTY owner retries the database update on regular delivery turns. Manual input continues and automatic Enter stays disarmed. CAFleet retains verified manual submission and clearance across commit or fence. After a commit, any intervening manual submit keeps Enter disarmed. The recorder sets `sent` on the final commit, and the native transcript supplies separate submission evidence.

Earlier [explicit input](#delivery-reporting) takes priority over new previews. Later prompt and exec requests wait for the last part to clear. Reconcile uncertain explicit input, and wait for fresh, verified empty chat after any possible explicit literal write before preview admission.

## Member commands

Pane operations require active placement. Individual deletion protects the Director.

### `member create`

`cafleet member create --fleet-id ID --name NAME --description DESCRIPTION [--coding-agent AGENT] [--model MODEL] [--permission-mode MODE] [--effort LEVEL] (PROMPT | --file PATH) [--json]`

Registers and spawns under the fleet's Director; an omitted backend inherits the Director's placement backend. Description is one sentence. Each member pane is named `<member_id> - <name>`, such as `12 - drafter`; `member list` `window` and `pane_id` locate it. `--model` forwards to the native CLI: OpenCode requires `<provider-id>/<model-id>`.

Resolve permission modes, their `auto` or `manual` classes, defaults and supported `{effort_levels}` from the selected [backend's Runtime bindings and notes](coding-agents.md). An invalid permission selection exits 2 with `--permission-mode for BACKEND must be one of CHOICES (got 'VALUE')`.

Effort validation precedes side effects. An unlisted level exits 2 with `Error: --effort for the BACKEND backend must be one of LEVELS (got '<value>').`; any `--effort` for opencode exits 2 with `Error: opencode does not support reasoning effort.`

A malformed OpenCode model exits 2 before registration with `Error: --model for the opencode backend must be '<provider-id>/<model-id>' (got '<value>').`

Substitute exactly `{fleet_id}`, `{member_id}`, `{director_member_id}`, `{coding_agent}` and `{database_url}`; `{database_url}` renders `default` or `sqlite:///<canonical path>`. Double literal braces `{{`/`}}`; malformed or unknown placeholders exit 2 (§ Error messages). A placeholder name is the exact text between the braces, so `{}` and `{ fleet_id }` are unknown. The malformed `<detail>` is `unexpected '{' in placeholder name`, `expected '}' before end of string` or `single '}' encountered outside a placeholder`. A non-default database with a prompt lacking `{database_url}` exits 1 before registration: `Error: the fleet database is not the default; the spawn prompt must include {database_url} so the member passes --database-url`.

Creation waits up to 60 seconds for the fleet's pane layout lock. The member fills the Director window's right column, then overflow windows' columns and opens an overflow window `cafleet-<fleet_id>-<ordinal>` without taking focus when all are full. Each column holds up to 8 members at a floor of 15 rows per slot on tmux or 16 on herdr, raised for backends requiring taller panes. An overflow column always accepts its first member. Existing members keep their placements.

Text output is `ID NAME backend=AGENT pane=PANE window=WINDOW` plus the runtime line; `PANE` and `WINDOW` print `(pending)` while pending.

Each layout failure below exits 1 with nothing registered; a failed herdr re-parenting move instead lets creation continue with stderr `layout re-parenting incomplete: <cause>`.

| Condition | Error |
|---|---|
| Fleet layout lock busy for 60 seconds | `Error: fleet <fleet-id> pane layout remained busy for 60 seconds; member was not created.` |
| An overflow window cannot be read | `Error: window <window-name> (ordinal <ordinal>) of fleet <fleet-id> cannot be read: <cause>. Its active members <member-ids> may have lost their panes; run 'cafleet member delete MEMBER_ID' for each, then retry.` |
| The window ordinal changed under the lock | `Error: fleet <fleet-id> window ordinal changed under the layout lock` |
| A malformed tmux `new-window` or herdr `tab create` reply | `Error: runner pane spawn failed: <cause>`, followed on the next line by `pane ID unknown; pane cleanup unconfirmed`. The cause is `unexpected tmux new-window output: <quoted>`, `herdr tab create missing '<key>' field` or `herdr tab create returned an empty pane ID` |

Before registration, resolve the backend configuration and check executable availability. OpenCode also requires the selected launch mode's preset at `<preset base>/agents/<mode>.md`. These checks exit 1 on failure. See [Database selection](#database-selection) for config-path errors and [Error messages](#error-messages) for the missing binary and preset diagnostics.

Creation records the native `--version` as the run's `native_version` and selects member terminal behavior by backend. A failed probe warns `Warning: native version unavailable for BACKEND: CAUSE.`, records null and continues.

A failed creation cleans up its owned runner, child and pane, marks the run `failed` and deregisters, keeping the primary exit category. A failed backend close or an unknown pane after launch is recorded as incomplete cleanup. Inspect resources named by `cleanup failed for pane <id>: <detail>`, `owned child cleanup remains unconfirmed` or `pane ID unknown; pane cleanup unconfirmed`.

### `member delete`

`cafleet member delete MEMBER_ID [--json]` shuts down the member's runner, closes its pane and deregisters. Rerun the delete after `member runtime: ECONNREFUSED`. Deleting the Director fails per § Error messages.

Any failure below exits 1 and keeps the member registered. Inspect with `cafleet doctor`, then retry.

| Cause | Error |
|---|---|
| Busy pane input | `member ID's pane input remained busy for 5 seconds; member was not deleted.` |
| Busy fleet layout | `Error: fleet <fleet-id> pane layout remained busy for 60 seconds; member was not deleted.` |
| Placement or ownership race | `member placement or runtime ownership changed <stage>`, with `before cleanup`, `before pane close` or `after pane close` |
| Child may still run | `member <member-id> child cleanup remains unconfirmed: <diagnostics>; inspect with cafleet doctor` |
| Stopped runner recovery unfinished | `member recovery remains incomplete; inspect with cafleet doctor` |
| Pane remains | `pane <pane-id> could not be closed: <cause>. Verify with 'cafleet doctor'.` |
| Pane closed; registration remains | `pane <pane-id> was closed, but deregister failed: <cause>` |

Text output is `Member deleted.`, `  member_id: <member-id>` and `  pane_id:   <pane-id> (killed)` (or `(pending — no pane)`).

### `member list`

`cafleet member list FLEET_ID [--json]` lists active Director and ordinary records (§ Member list output).

### `member show`

`cafleet member show MEMBER_ID [--json]` reads any active member, Director included, without a multiplexer. Text is `ID NAME STATUS window=WINDOW`, then the runtime line for an ordinary member. For a `running` or `degraded` run it probes runner health (1 s deadline) into the runtime object (§ Runtime presentation); a failed probe still exits 0.

### `member prompt`

`cafleet member prompt MEMBER_ID --from-member-id DIRECTOR_ID TEXT [--json]` takes one nonempty line without control characters. Invalid text gives `text must be one non-empty line without control characters.`, exit 2. Output fields are `member_id,pane_id,text,input_id,delivery`.

### `member exec`

`cafleet member exec MEMBER_ID --from-member-id DIRECTOR_ID (COMMAND | --file PATH) [--json]` accepts UTF-8 stdin as `--file -` and strips at most one final LF/CRLF from a file or stdin body. A blank line or any C0/DEL control gives `command must be one non-empty line without control characters.`, exit 2. A one-line script invocation can carry multiline work. The runner submits `! ` plus the command. The host owns cwd, environment, permissions, output and exit. JSON fields are `member_id,pane_id,coding_agent,command,dispatched,input_id,delivery`, with `dispatched=false` when queued. Follow [Director-side dispatch](director.md#director-side-dispatch) after native completion.

See [Delivery reporting](#delivery-reporting) for prompt and exec outcomes and [Director recovery](director.md#reconcile-generated-input) before retrying.

| Condition | Prompt error | Exec error |
|---|---|---|
| Root Director target, before I/O | `cannot prompt the Director's own pane` | `cannot exec in the Director's own pane` |
| Rejected before any byte | `prompt was not dispatched to member ID: CAUSE` | `native command was not dispatched to member ID: CAUSE` |
| Held, rejected after typing began or uncertain | `prompt delivery to member ID is STATUS[: REASON][ (method=METHOD)]` | `native command delivery to member ID is STATUS[: REASON][ (method=METHOD)]` |

Over-limit input without safe framing gives a pre-write error whose `CAUSE` is `the input is N UNIT, above the BACKEND plain-input limit of MAX UNIT, and the BACKEND profile has no bracketed-paste delivery` or `the input is N UNIT, above the BACKEND plain-input limit of MAX UNIT, and the native CLI has not enabled bracketed paste`. `UNIT` is `bytes` or `characters`.

### `member press`

`cafleet member press MEMBER_ID --from-member-id DIRECTOR_ID KEY... [--json]` requests 1–64 ordered keys, each at most 32 UTF-8 bytes, with no implicit Escape, Enter or shell submission. For punctuation use `cafleet member press 42 --from-member-id 1 -- '-' '+' ';'`. Wrapped members receive keys through the outer pane. Every probe and the write share one five-second deadline. Exit 0 establishes backend acknowledgment, not native effect; fields are `member_id,pane_id,keys,status`, with `status=acknowledged`.

| Condition | Error body (exit 2) |
|---|---|
| Key count outside the domain | `press requires between 1 and 64 keys` |
| A key exceeds its UTF-8 bound | `press key at position N exceeds 32 UTF-8 bytes` |
| A key is outside the common grammar | `invalid press key at position N: JSON_QUOTED_TOKEN` |

Operational failures exit 1 with empty stdout, including with `--json`. The primary error is followed by `keys were not dispatched to member ID.` when no writing process started, or `key delivery to member ID is uncertain; any prefix may have been handled. Inspect the pane before an explicit retry.` when the write failed, timed out or returned an unreadable acknowledgment.

| Local refusal | Primary error body |
|---|---|
| Root Director target, before I/O | `cannot press keys in the Director's own pane` |
| Input lock remains busy | `member ID's pane input remained busy` |
| Revalidated target changes | `member ID placement changed before key dispatch` |
| Live context differs from placement | `press target context does not match the recorded placement` |

For request-bound decisions use [permission respond](#permission-respond).

### `member capture`

`cafleet member capture MEMBER_ID [--lines N] [--ansi] [--json]` reads trailing lines (default 20, at least 1) without the input lock; a failure of the capture call, `--lines 0` included, exits 1 with `Error: capture failed: <cause>`, while a missing multiplexer (`tmux binary not found on PATH`) keeps its own error; `--ansi` preserves escapes, otherwise redraws and escapes are cleaned. Pending placement fails. `captured_at` stamps the read; `content_sha256` hashes the emitted `content`.

## Pane input and previews

Writers share one lock per concrete pane; capture is read-only, and human input is independent.

A multiplexer process failure names the backend and the full argv joined by spaces: `<backend> binary not found: <cause>`, `<backend> command was not started: <cause>: <argv>`, `<backend> command timed out at the pane input deadline: <argv>`, or `<backend> command failed: <argv>` followed by a `stderr: <stderr>` line. Multiplexer calls for launch discovery, recorded pane verification before fleet registration, the `multiplexer` and `multiplexer.caller_pane` doctor rows, and `member capture` have no deadline. Other calls use the operation's deadline.

Keys accept printable ASCII U+0021–U+007E, `Space`, `Escape`, `Enter`, `Tab`, `Backspace`, arrows, `F1`–`F12`, `Ctrl+a`–`Ctrl+z` and `Shift+Tab`. Printable case is preserved; names and modifiers are case-insensitive, control letters canonicalize lowercase.

## Member runtime

### Runtime presentation

Create and show include `member_id,name,registered_at,placement,runtime`; show adds `description,status,kind`. `runtime` is null for the root Director. Runtime fields cover identity (`run_id,resolved_mode,owner_epoch`), state (`status,last_health_at,coverage,current_interaction_id`), ownership (`owner_kind,owner_pid,owner_start_identity,runner_pid,runner_start_identity,child_pid,child_start_identity`) and `unresolved_input_ids` in ascending input-ID order. The list includes `ready` only when `deferred_at` is set and the runner owns the queued input. It also includes `in_progress` and `uncertain`, which need Director reconciliation, and `accepted`, which remains listed until settlement and requires no Director action. Only member show's probe keys establish live health.

Member show appends, after `child_start_identity`:

| Key | Value |
|---|---|
| `observation_probe` | `skipped` (status neither `running` nor `degraded`), `answered` or `failed` |
| `observation` | Ordered `visibility,eligibility,degraded,diagnostic,writer_diagnostic,pending_count,gap_count,gap_open_since,geometry`; null when skipped, failed or before child start |
| `observation_error` | The probe failure message when `failed`, otherwise null |
| `diagnostics` | The run's latest 5 runner diagnostics, newest first, each `source,message,first_at,last_at,count` |

`eligibility` is `composer_empty` or `hold:<reason>` (`candidate`, `interaction`, `unknown`, `geometry`, `observer_unavailable`, `gap`); `hold:geometry` is an unrecognized screen in a pane below the backend's minimum size. `geometry` is null without composer geometry, otherwise ordered `rows,columns,min_rows,min_columns,below_minimum` for the live pane; `below_minimum` clears when the pane grows. `degraded` holds generated input for an observer fault, open gap or writer error. Only a writer error sets `writer_diagnostic`. Pending transitions alone can also cause `hold:gap`. The text runtime line appends ` observation=STATE` (the eligibility; `pending` without an observation, `unavailable` when failed, `-` when skipped), then ` degraded` when degraded and ` geometry=ROWSxCOLUMNS below_minimum` when below the minimum: `Runtime: run=37 mode=auto status=running coverage=tested observation=hold:gap degraded`.

### Message delivery

For either role, `member show --json` appends `message_delivery` after `runtime`. The field is null during routine delivery or when exceptional evidence is unavailable. Otherwise it contains ordered keys `state,message_id,source,recovery`. In text mode it is a separate line, `Message delivery: state=STATE message=MESSAGE_ID source=SOURCE. RECOVERY`, omitted for a null result.

| State | Recovery text |
|---|---|
| `accounting_pending` | `Restore write access to the original database and rerun this check. The same PTY owner retries recording automatically. Inspect cafleet message show MESSAGE_ID --json and the pane before submitting the draft or arranging a resend.` |
| `fenced` | `Inspect cafleet message show MESSAGE_ID --json and the pane or transcript. End or recover the affected runner or Director session through CAFleet to retire its reservation, then check later queued messages before arranging a resend.` |

The suggested lookup includes `--database-url` for the original non-default database. Member state comes from the live runner health reply. Director state comes from a validated live reply or, if unavailable, a fresh binding sample. The source is `live` or `sampled`. The projection is independent of observation health, and the affected ID can remain visible after the editor clears.

### Delivery reporting

Prompt and exec report `delivery` with `status,method,reason`. `method=profile` indicates that delivery used the backend's measured submission plan, which sends the literal and submit key. Without a plan, `fallback` (`submission_plan_unavailable`) sends Escape, the literal (exec includes `! `) and Enter. Escape can interrupt work or dismiss a form, and text can merge with drafts. [Inspect before dispatch](director.md#director-side-dispatch). The method is null before selection.

Verified prompt and exec delivery requires an empty editor. A native suggestion can count as empty. A busy agent with an empty editor can queue submitted text natively behind its turn. Use [Member Press](director.md#member-press) to interrupt. Bracketed paste requires a declared plan and an enabled child. Above the operation's plain limit without paste, the runner refuses before writing or cancels queued work with `plain_limit_exceeded`.

| Status | Outcome | Exit |
|---|---|---|
| `submitted` | Immediate success appears only in output and [receipt](#input-show-and-input-reconcile), with null `deferred_at,defer_reason` | 0 |
| `queued` | Durable `ready` receipt with both deferral fields set, zero bytes | 0 |
| `held` | Zero bytes and no queue acceptance for unavailable observation, ownership or storage, uncertain reachability or pending or changed placement | 1 |
| `uncertain` | Possible write requiring [reconciliation](director.md#reconcile-generated-input) | 1 |
| `not_submitted` | Cancellation or evidence-based reconciliation | Later result |

Refusals exit 1 and can add `run_id=R input_id=N operation_key="…"`. An uncertain exec reports `input_id=INPUT_ID`. Queued text ends with `The member's runner will retry it after the blocking work ends; run cafleet input show INPUT_ID --json for its result.`

Queue reasons are `interaction_open,interaction_candidate,composer_busy,composer_too_small,composer_geometry_unavailable,earlier_input,delivery_budget_exhausted`. Zero-byte reasons include `pane_input_busy,storage_unavailable,observer_unavailable,delivery_budget_exhausted,composer_too_small,composer_geometry_unavailable,plain_limit_exceeded,target_inactive,target_changed,runner_stopped,runner_lost`.

The Director receives one [`input_delivery_result`](#runtime-events) for the first deferred `submitted`, `not_submitted` or `uncertain` outcome and for a stopped immediate staged write (`uncertain`). Later results leave the original output unchanged.

### Runtime events

Event notifications carry the full event JSON to the [Director](director.md#runtime-events). Event kinds are `coverage_unknown,interaction_opened,interaction_closed,input_delivery_result,input_delivery_stalled,runner_degraded,runner_lost,runner_exited`.

Identity fields are `event_id,run_id,event_seq,member_id,fleet_id,director_member_id`; context includes `kind,interaction_id,classification,observed_at,source,decision_outcome,evidence`, plus closure `close_reason` or lifecycle `cause`. `director_action` contains `kind,instruction,inspect_argv`; every permission request carries `review_permission_request` and every question `interaction_opened` carries `review_question`, each with its `permission inspect` argv. For a non-default database, every `inspect_argv` ends with `--database-url URL`. Events without a listed action carry null.

Evidence contains `backend,native_version,rule_id,screen_seq,evidence_digest` and no screen text; read the operation and choices from `member capture`. Payloads are bounded at 16 KiB.

Delivery results contain `input_id,delivery,stage`, source `runner_lifecycle`, null `director_action` and `cause={"kind":STOP_CAUSE}` when a stop cause is recorded. Stages are `zero_bytes,partial,submitted,unknown`; a prefix short of the submit key is `partial`.

`input_delivery_stalled` carries `input_id,blocked_by_input_id,waiting_since` with exactly one ID set. Each wait has its own 3-minute timer.

| Set ID | Wait | Action and default-database `inspect_argv` |
|---|---|---|
| `input_id` | Queue head without an attempt. An interaction or candidate, uncertain blocker, undersized pane or `composer_too_small` resets the timer. | `review_stalled_delivery` — `["cafleet","member","capture","MEMBER_ID","--json"]` |
| `blocked_by_input_id` | Nonempty queue behind the same lowest uncertain input. A different blocker starts a fresh wait. | `reconcile_uncertain_input` — `["cafleet","input","show","BLOCKER_ID","--json"]` |

A `runner_degraded` event with cause `{"kind":"event_rejected","rejected_kind":KIND,"rejected_observed_at":TIMESTAMP,"error":MESSAGE}` replaces an event the runner could not store; a rejected `interaction_opened` leaves the request visible only on the member's pane. Repeated delivery records and stalled heads no longer `ready` are archived (`archive_reason` `duplicate_delivery` or `head_not_ready`) without an inbox message. [Director recovery](director.md#reconcile-generated-input) owns the procedure.

### `event show`

`cafleet event show EVENT_ID [--json]` returns `event,notification_state,message_id,archive_reason,run,interaction`: the full versioned payload, the run's current summary and nullable interaction `interaction_id,run_id,episode_seq,classification,evidence_digest,opened_at,evidence_json,closed_at,close_reason`.

### `input show` and `input reconcile`

`cafleet input show INPUT_ID [--json]`; `cafleet input reconcile INPUT_ID --from-member-id DIRECTOR_ID --disposition DISPOSITION --evidence-ref REFERENCE [--database-url URL] [--json]`. For a non-default database, supply the fleet's URL on both commands. Use the waiting head's own input ID for cancellation and `blocked_by_input_id` for an uncertain blocker. Result `input` contains `input_id,run_id,operation_key,kind,payload_digest,state,created_at,updated_at,disposition,evidence_ref,delivery,deferred_at,defer_reason,stop_cause`.

Kinds are `prompt,exec`; states `ready,in_progress,accepted,uncertain,settled`, where ready certifies zero bytes. Stored dispositions are `submitted,not_submitted,abandoned_uncertain`; the CLI takes `submitted,not-submitted,abandoned-uncertain`. Receipts hold digests, not literals.

`delivery` reports deferred ready as queued with its reason; other ready as held `zero_bytes_ready`; in-progress, uncertain and abandoned-uncertain as uncertain; accepted and submitted as submitted; not-submitted as not_submitted with its cancellation reason and null method or its reconciled selection, and `method_unrecorded` when no method was recorded. `stop_cause` records why a write ended without confirmed submission; it is set on transition to uncertain, retained through settlement, and otherwise null.

| Cause | Recorded when |
|---|---|
| `interaction_open` | An interaction appeared mid-write |
| `interaction_candidate` | A candidate interaction appeared mid-write |
| `literal_mismatch` | Editor differs from staged text before Enter, stage `partial` |
| `composer_clipped` | Only part of the literal is visible before Enter, stage `partial` |
| `composer_unreadable` | Indeterminate comparison before Enter, stage `partial` |
| `submit_unconfirmed` | Submission stayed unconfirmed; stage `submitted` |
| `deadline_expired` | Time ran out before the submit key |
| `short_write` | A prefix stopped inside a scalar or paste marker, or an answer wrote short |
| `write_failed` | A PTY, checkpoint, close or submit-key write failed |
| `runner_stopped` | Shutdown ended a possibly written attempt |

Reconciling uncertainty requires nonempty evidence, owner synchronization and no active writer; an unreachable owner preserves uncertainty. Missing live placement fails with `Error: receipt reconciliation requires the member's live runner; the input stays uncertain`. Repeating a settled disposition returns the original evidence; a conflicting one fails. Reconciling a queued `ready` input as `not-submitted` cancels it with zero bytes. Settlement writes no input and grants no answer. IDs are positive; malformed input exits 2.

### `permission inspect`

`cafleet permission inspect INTERACTION_ID --event-id EVENT_ID --from-member-id DIRECTOR_ID [--json]` reads pinned-runner state without child bytes; a stale or unavailable owner fails.

Result `request` contains identity `event_id,message_id,member_id,fleet_id,director_member_id,run_id,owner_epoch,interaction_id,episode_seq`; context `classification,visibility,backend,native_version`; capability `answer_rule_id,answer_capability,capability_reason,supported_decisions,supported_choices,request_token,output_seq`; and `evidence,missing_evidence`.

Visibility is `visible,obscured,not_visible,unknown`; capability `tested,unknown`, with null `capability_reason` when answerable and a bounded explanation otherwise. A permission request lists the tested subset of `allow,deny` in `supported_decisions`, `[]` choices, and `missing_evidence` `operation,arguments,cwd,environment,targets,effects,choice_scope`: obtain the facts you need before deciding. A question has `[]` decisions and one `{choice_id,label,scope}` per tested choice, `missing_evidence` `[]`, and capability `unknown` with `question has no tested answer` when none is tested. Blocked or unsupported requests return empty arrays and a null token; otherwise the token is request-bound lowercase 64-hex. Text `answers=` lists the decisions or choice ids.

### `permission respond`

`cafleet permission respond INTERACTION_ID --event-id EVENT_ID --from-member-id DIRECTOR_ID --expected-run-id RUN_ID --expected-owner-epoch EPOCH --request-token TOKEN (--decision allow|deny | --choice CHOICE_ID) [--json]`

Pass `--decision` for a permission request or `--choice` with an inspected `supported_choices` id for a question; both, neither, or a choice id outside 1–64 bytes of lowercase hyphen-separated words exits 2, as do non-positive IDs. Follow [Director authorization](director.md#consume-observed-interactions).

The runner accepts one answer per episode: after its first byte, a later respond returns `rejected/zero_bytes` with `an answer was already sent for this episode`; a zero-byte refusal leaves the episode answerable.

Result `response` contains `status,member_id,run_id,owner_epoch,interaction_id,event_id,decision,choice,stage,output_seq,reason`, exactly one of `decision` and `choice` non-null; text adds `choice=CHOICE` after `decision=DECISION`. `accepted` means submitted, `held` and `rejected` zero bytes, `uncertain` partial, submitted or unknown, reporting its stop cause or `manual_input` when keyboard or pointer input revoked a written answer. Acceptance establishes key submission, not native approval.

An accepted response exits 0 and may carry a null `reason`. A held, rejected or uncertain response includes a nonblank `reason`, prints the response and exits 1 with `Error: permission response STATUS for interaction INTERACTION_ID: REASON`.

A blocked request writes no byte: `Error: runner control: permission request is blocked: REASON`, followed by known run and interaction context. REASON, matching inspection, is `permission input is fenced`, `manual input accounting failed`, `observation degraded: CODE`, `observation transitions pending`, `observation update pending`, `observation incomplete`, `terminal input interrupted`, `outer terminal closed`, `native output closed`, `terminal output still arriving`, `terminal reply pending`, `permission request is not visible` or `permission request is not the current interaction`.

A wrong-kind answer is a zero-byte `rejected` response (exit 1): `choice answers apply only to question interactions`, `decision answers apply only to permission requests` or `choice CHOICE_ID has no tested answer for this question`.

## `setup` and `doctor`

`cafleet setup [--coding-agent AGENT...]` initializes the version's database, then installs embedded skills, presets and extensions offline in registry order. Each repeatable `--coding-agent` takes one or more names. Setup installs each selected backend once, defaulting to all. The first failure exits 1: `failed to install skills into <skills_dir>: <error>`, `failed to install preset into <target>: <error>`, `failed to install extension into <target>: <error>` or a config-path error.

Setup installs Codex `<codex home>/rules/cafleet.rules`, allowing the individual broker verb prefixes; the OpenCode `cafleet` and `cafleet-ask` presets (shell rules for member `message send` and `message show`, `"cafleet": "deny"` tool permission) and plugin `<preset base>/plugins/cafleet.ts` with its `cafleet.executable` record. The plugin runs the CAFleet executable named in that record. Setup runs no backend command. Claude prints a skills line, Codex adds a preset line, and OpenCode prints preset and extension lines.

`cafleet doctor [--json]` runs every check. On a terminal, the report groups rows under `Environment`, `Sessions` (when present) and `Backends`, with a subheading for each backend in registry order. Each row includes an aligned `OK`, `INFO`, `WARN` or `ERROR` label, the full check name, escaped detail and any inline recovery guidance. Only the label gets color, when `TERM` is nonempty valid UTF-8 other than `dumb` and `NO_COLOR` is unset or empty.

For scripts, `--json` always prints a compact array in check order with keys `name`, `status` and `detail` in that order and the original detail string. Without `--json`, redirected or piped stdout prints one flat `<status> <name>: <detail>` row per check in the same order, escaping LF and CR in the detail. Both formats use lowercase statuses. In every format, any `error` makes doctor print `Error: doctor found errors` to stderr and exit 1 after reporting. Other statuses exit 0.

Read `<agent>.version` after the executable check. A warning shows the unsupported version or the probe failure and lists the exact versions available for Director delivery. An absent optional executable gives `info`. Member detection remains independent of the Director version check.

When `database` is `ok`, one `member.<member_id>.runtime` row follows per active ordinary member with a non-terminal run, in member-ID order, probing `running` and `degraded` runs within 1 s; values follow § Runtime presentation. The first matching row applies:

| Situation | Status | Detail |
|---|---|---|
| Run `starting`, `prepared` or `recovering` | `info` | `run=<run_id> status=<status>: not probed` |
| Probe failed | `error` | `run=<run_id> health probe failed: <cause>; <hint>` |
| Answered without an observation | `info` | `run=<run_id> observation=pending` |
| Observation gap open over 30 s | `error` | `run=<run_id> observation=<eligibility> diagnostic=<code> gap_open_since=<ts>; <hint>` |
| Otherwise degraded | `warn` | `run=<run_id> observation=<eligibility> diagnostic=<code>` |
| Otherwise | `ok` | `run=<run_id> observation=<eligibility>` |

`<hint>` is ``inspect with `cafleet member show <member_id> --json`; if it does not recover, run `cafleet member delete <member_id>` and create a replacement member``. When the caller supplied `--database-url`, including an explicit default URL, both commands include that option with its value quoted as one shell argument.

Each runtime row has a `member.<member_id>.geometry` row from the same probe. A member with exceptional delivery also has a `member.<member_id>.delivery` row. The Director delivery row is `fleet.<fleet_id>.director.delivery`. Both roles report exceptional delivery as `warn` with `reason=STATE message=MESSAGE_ID source=SOURCE. RECOVERY` in the detail, after `director=ID ` for the Director. See [Message delivery](#message-delivery) for the recovery text.

Routine Director delivery is `ok` when ready, `info` when held and `warn` when unavailable. A valid live reply takes precedence over a sample and reports `source=live`. If the live reply is unavailable, a fresh sample reports `source=sampled`. A missing or stale sample without a live reply, or a missing or dead binding, reports `warn`. A live binding also reports `fleet.<fleet_id>.director.geometry` from sample evidence. Follow [Missing replies](https://www.himkt.dev/cafleet/concepts/members#missing-replies) for recovery.

Geometry detail starts with `run=<run_id>` for members or `director=<member_id>` for Directors.

| Situation | Status | Remaining detail |
|---|---|---|
| No geometry | `info` | `geometry=unavailable` for members. Directors append `: process unavailable` or `: no fresh size and minimum`. |
| Below minimum | `warn` | `rows=<r> columns=<c> below the <backend> minimum <min_rows>x<min_columns>; previews shorten or hold until the pane grows`. Directors use `Director previews`. |
| Otherwise | `ok` | `rows=<r> columns=<c>` |

`multiplexer` reports `ok` `<backend> server=<server>`; the following `multiplexer.caller_pane` reports the caller's pane verification for [launch](#launch).

| Situation | `multiplexer` | `multiplexer.caller_pane` |
|---|---|---|
| Pane verified | `ok` | `ok` `<VAR>=<pane_id> session=<session> window=<window_id>` |
| Shared-server ancestor | `info` `not checked: a shared <label> server (pid <pid>) supplies the caller environment` | `warn` with the refusal body |
| Env pane unset or unverified | `ok` | `warn` with the refusal body |
| Verification or context read errored | `ok` | `error` with the error |
| Detection, server or availability failed | `error` with the cause | `info` `unavailable: the multiplexer is unavailable` |

The refusal body omits the `cafleet fleet create ` prefix.

Each backend reports `<agent>.configuration`, `<agent>.executable`, its preset and extension checks, then `<agent>.skills`. An absent executable is `info` `<binary> is optional and absent from PATH`, and its later checks are `info` `unavailable: executable is absent`. `<agent>.skills` byte-compares installed skill files with the embedded copies: missing skills are `warn` `skills not installed at <skills dir>; run 'cafleet setup --coding-agent <agent>'`; a differing or unreadable file is `error` `<path>: <cause or "differs from the embedded copy">; run 'cafleet setup --coding-agent <agent>'`.

An extension check is `info` `unavailable: configuration failed: <cause>` when its backend configuration fails. It is `ok` only when every embedded file equals its installed copy and the executable record names an existing executable.

`opencode.extension` reports `ok` with the installed path, or `error` `<path>: <cause or "differs from the embedded copy">; run 'cafleet setup --coding-agent <agent>'` or `<record path>: <cause>; run 'cafleet setup --coding-agent <agent>'`.

## Error messages

Application errors print to stderr prefixed `Error: `, even with `--json`; structured permission responses are the exception. Usage, parser, model, effort and line-validation errors exit 2; application, database and transport errors exit 1. Each command section owns its command-specific errors; the rows below exit 1 unless marked `(exit 2)`.

| Command | Situation | Error message |
|---|---|---|
| Any but `setup` and `doctor` | No database | `no cafleet database; run 'cafleet setup'` |
| Any but `setup` and `doctor` | Incompatible database file, including another version's | `database format is incompatible at 'PATH'; choose an empty database path and run 'cafleet setup'.` |
| Any with output | Writing stdout fails other than by broken pipe | `Error: failed to write output: <cause>` |
| `member create` | The backend binary is missing | `Error: binary <name> not found on PATH` |
| `member create` | The selected opencode preset is unreadable | `Error: cannot read opencode agent preset at <preset>: <cause>; run 'cafleet setup --coding-agent opencode' first` |
| `fleet show` / `fleet delete` / `member list` / `member create` | Unknown fleet ID | `Error: fleet '<fleet-id>' not found.` |
| `member create` / `member list` / `member show` | Into or of a soft-deleted fleet | `Error: fleet X is deleted` |
| `member create` / `member list` / `member show` | The fleet's root Director is inactive | `Error: fleet <fleet-id>'s root Director (member <id>) is not active.` |
| `setup` | `HOME` is unset (read after database preparation) | `Error: HOME is not set` |
| `event show` / `input show` / `input reconcile` | An unknown event or input ID | `Error: Event <event-id> not found`, `Error: Input <input-id> not found` |
| `member create` | An unknown `{placeholder}` in the prompt | `Error: Unknown placeholder '<name>' in custom prompt. Supported placeholders: {fleet_id}, {member_id}, {director_member_id}, {coding_agent}, {database_url}. Double literal braces ({{, }}) to keep them as text.` (exit 2) |
| `member create` | A malformed brace expression in the prompt | `Error: Malformed custom prompt: <detail>. Double literal braces ({{, }}) to keep them as text.` (exit 2) |
| `member delete` | Against the root Director | `Error: cannot deregister the root Director; use 'cafleet fleet delete' instead` |
| `message show` | An unknown `MESSAGE_ID` | `Error: Message <message-id> not found` |
| `message send` | The sender is unknown or inactive | `Error: Sender member not found or not active: <from-member-id>` |
| `message send` | The recipient is unknown or inactive | `Error: Destination member not found: <to-member-id>` |
| `message send` | Sender and recipient in different fleets | `Error: members <from-member-id> and <to-member-id> are not in the same fleet.` |
| `member capture` / `member prompt` / `member exec` / `member press` | The member has a pending placement | <code>Error: member &lt;id&gt; has no pane yet (pending placement) — nothing to &lt;capture&#124;prompt&#124;exec&#124;press&gt;.</code> |
| `member show` / `prompt` / `exec` / `capture` / `delete` / `press` | An unknown or inactive target member | `Error: Member <member-id> not found`. Press appends `keys were not dispatched to member <id>.` |
| `permission inspect` | An unknown `INTERACTION_ID` | `Error: Interaction <interaction-id> not found` |
| `permission respond` | `--expected-run-id` names no run | `Error: Run <run-id> not found` |

Text-body errors of `message send` and `member create`:

| Situation | Error message |
|---|---|
| Positional body blank | `Error: text may not be empty.` (exit 2) |
| `--file <path>` to a blank file | `Error: --file <path>: file is empty.` |
| `--file -` with blank or closed stdin | `Error: --file -: stdin is empty.` |
| `--file <path>` to a missing path or a directory | `Error: --file <path>: file does not exist or is not a regular file. (<io error>)` |
| `--file <path>` that cannot be read otherwise | `Error: --file <path>: file is not readable. (<io error>)` |
| `--file <path>` or `--file -` to invalid UTF-8 | `Error: --file <path>: file is not valid UTF-8.` (`--file -: …` for stdin) |
| Reading stdin for `--file -` fails | `Error: --file -: <io error>` |
