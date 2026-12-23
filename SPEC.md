# CAFleet — Reimplementation Specification

## 1. Overview & goals

CAFleet coordinates independent coding-agent sessions in tmux or herdr through durable point-to-point messages. The executable release inputs are this specification, the release version and the matching release assets (§3). Conformance additionally uses the terminal vectors and native recordings in §9. A command's result depends on its arguments and streams, environment and working directory, the selected database and filesystem, the clock, concurrent operations and host responses.

### 1.1 Conformance

Compare the observables in §9 at the stated boundaries. Require exact authored bytes, including whitespace, escaping and JSON key order, exact argv tokens and PTY input, exit status, stored values, ordering, lock effects and timing constraints. Substitute fields such as IDs, paths, clock readings and generated identities from the run being compared. Keep each identity consistent across all its uses.

| Permitted variation | Required boundary |
|---|---|
| System and library causes (`<io error>`, `<error>`, `<cause>`) and native exit-status descriptions | Preserve the underlying failure, authored prefixes, any named errno, stream, order and cleanup diagnostics. Host wording, quoting and numeric suffixes may vary. |
| Help layout and parser diagnostics | Preserve the quoted strings, argument identification, output streams and exit rules in §6.3 CLI parse rules and Help text. |
| Runtime probe failures | §6.3 Runtime presentation specifies which `observation_error` text may vary. Preserve all other fields and the authored missing-path error. |
| Unicode version | §6.4 Quoted text permits variation only for scalars whose classification changes. |
| Required terminal behavior definitions | §6.9 Pattern syntax fixes the meaning of native patterns. Every backend implementation must pass §9.3. |
| Private runner descriptor | Its encoding and size bound are local to one binary version. Enforce §6.9 Runner boundary and creation transaction at both ends. |
| Internal scheduling, pipe read sizes, signal masking and platform lock interactions | Meet the specified deadlines, cleanup, exclusion and signal behavior (§6.5 and §6.9). The platform determines interaction of `flock` with `fcntl` locks. |
| Unreachable internal invariant violation | Fail with a nonzero exit. Diagnostic wording may vary. Reachable invalid inputs and corrupt rows follow their specified errors. |

## 2. Host requirements

Use a host with process identity and ancestry inspection, local files and advisory locks, Unix-domain sockets, signals and PTYs as specified in §§6.3, 6.5 and 6.9. SQLite must support the exact DDL in §8, foreign keys, JSON operations, transactional writes and `RETURNING`. Database-only operations can run without a live multiplexer or native agent. Apply executable, terminal, role and version checks at the operations that require them.

## 3. Release inputs

Embed the release data offline. For each of `assets/skills/`, `assets/presets/` and `assets/extensions/`, recursively collect files, skipping names beginning with `.` at every depth. Require a readable, nonempty tree with UTF-8 names. Order files by their UTF-8 relative paths with `/` separators and retain their bytes. §6.3 Asset installation defines selection, destinations, existing-file handling and the executable record. Installed files and directories are filesystem state. The version in an installation success line is output.

Implement the backend terminal behavior in §6.9 and the configuration and extensions in §6.7. Embed the SQL in §8. A release build uses only executable release inputs. The §9.2 vectors and the native screen recordings in `assets/conformance/screens/` (§9.3) are conformance inputs. A clean release build succeeds with the screen tree absent, and when present that tree contributes no dependencies, embedded bytes or setup files.

## 4. Process responsibilities

The CLI resolves the invocation and synchronously reads or commits broker state. SQLite serializes competing writes. A commit makes the result durable independently of subsequent output or pane I/O. Multiplexer commands discover placement, manage windows and panes, capture output and dispatch explicit keys. Locks coordinate processes that share a database (§6.5).

Each member runner owns its native child PTY, observes it, accepts control requests and checks that member's inbox. A Director started by `cafleet launch` owns a separate PTY and can service its bound inbox independently. The native host controls the effect of submitted input and the continuation of its work. Authored submission evidence, authorization and native execution are separate observations.

## 5. Shared domain model

### 5.1 Timestamps

Write UTC timestamps as fixed-width `YYYY-MM-DDTHH:MM:SS.ffffff+00:00` with six fractional digits. Share one reading across a send's creation and status times, a fleet's creation and Director registration and placement, or a member's registration and placement. Use monotonic time for durations and deadlines.

Order stored timestamps by their text. For age arithmetic parse the selected value as a valid Gregorian date and time with four-digit year, two-digit components, `-` date separators, `T`, `t` or space before the time, and `:` time separators. Accept seconds 00–60, mapping 60 to 59. An optional decimal point requires one or more ASCII digits. Keep the first nine fractional digits, padding on the right with zeros to nanoseconds. Require `Z`, `z` or a signed `HH:MM` offset (00–23 hours, 00–59 minutes, ASCII sign or U+2212 minus). Subtract the offset to obtain UTC. Reject malformed stored values when parsed.

### 5.2 Core entities

| Entity | Identity and state |
|---|---|
| Fleet | A database-assigned ID, name, creation time, optional deletion time, root Director and highest allocated window ordinal |
| Member | A database-assigned ID, fleet, name, description, registration time and status |
| Placement | One member's registration in a multiplexer and coding-agent backend, with server, session, slot, optional concrete target and creation time |
| Message | A database-assigned ID, sender, recipient, exact text, creation time, PTY write state and its timestamp |
| Director session | A launch generation with a database and pane identity and at most one fleet binding |
| Member run | A launch and owner generation with its interactions, events, input operations and diagnostics (§6.9) |

### 5.3 Enums

Decode the stored domains in §8, including required fields in optional records once present. Unknown required values fail at the read boundary. §6.5 and §6.7 define the multiplexer and coding-agent tokens.

### 5.4 Member kind discriminator

Derive `director` exactly when `fleets.director_member_id == members.member_id`, otherwise `member`.

### 5.5 Recipient and pending placement

The integer `to_member_id` identifies one inbox. An active member can receive a message while placement is pending. At registration the placement already has a `window_ordinal` and `column_side`. Publication supplies `mux_window_id`, `mux_window_name` and `mux_pane_id` together. Until then all three are null, the member occupies no concrete slot and a concrete pane action fails with its command-specific error. A Director is registered with a concrete placement.

### 5.6 Typed records and wire presenters

Read required values before rendering a result. §6.3 Output shapes and §6.4 Rendered shape define the message envelope. Its state records PTY writes (§6.9 Message accounting) independently of work on the message. Reading it leaves the state unchanged.

## 6. Operations

### 6.1 Persistence & Schema

Resolve the plain file path under §6.3 Database selection. Enable foreign keys and a 5000 ms busy timeout on each connection. Bound a timed operation's database waits by its remaining budget. Use the canonical database file for shared lock paths (§6.5).

Classify the selected file under §8 before using application rows. Apply §6.3 Schema-version guard to existing-file operations. Only setup initializes an empty database. A successful format check establishes the application and version, with individual row and field checks still required at read time.

### 6.2 Broker

#### Fleets

For a live-fleet check, require the fleet row, reject a non-null `deleted_at`, then require an active Director row belonging to that fleet. A command that needs a placement also validates the placement.

After §6.3 `fleet create` verifies the caller, begin a transaction and insert the fleet to allocate its ID. Perform the launch binding checks, window naming and context confirmation in the order given there. Insert the active root Director and concrete placement at ordinal `0`, column `left`. Backfill `director_member_id`, read back the result inside the transaction and commit. The original pane stays with the Director. §6.3 defines the effects of failure on the window and transaction.

At final fleet deletion, in one immediate transaction clear the launch binding and its samples, set `deleted_at` only if null, deregister remaining active members and delete all the fleet's placements. Keep messages and runtime history. A repeated deletion counts zero new deregistrations. §6.3 `fleet delete` defines the earlier per-member commits and partial outcomes.

#### Members

Under the fleet layout lock, choose a slot (§6.5 Slot selection). Require a live fleet and insert the active member and pending placement atomically with the launch intent (§6.9 Runner boundary and creation transaction). For a new window, advance `last_window_ordinal` in that transaction conditional on the fleet ID and previously read ordinal. Require exactly one changed row or roll back with the §6.3 ordinal invariant error. Later compensation preserves a committed ordinal.

Deregistration changes an active ordinary member's status to `deregistered` and removes its placement in one transaction. Individual deletion of the root Director fails. §6.3 `member delete` specifies pending deregistration and the locks, revalidation and shutdown required for a concrete pane.

Read the active roster in ascending member ID order. For each member take the maximum sent and received `created_at` separately. Select the lexicographically greatest non-null value of the two activity fields before parsing it. Without activity, `idle` is null. Otherwise reject an invalid selected timestamp, clamp future activity to zero and truncate elapsed seconds to an integer.

#### Messaging

For each send, begin an immediate transaction. Require an active sender, a live sender fleet, an active destination and then equal fleet IDs, in that order. Insert exact text with `queued` and the timestamps of §5.1. A self-send follows the same queued delivery path. Commit before reporting the ID. Each send commits independently. SQLite serializes the inserting transactions, so increasing committed `AUTOINCREMENT` message IDs give commit order.

Show reads one existing message without changing it.

Automatic delivery selects a recipient's reserved `queued` row first, otherwise its oldest `queued` row by `(created_at, message_id)`. A reservation pins the head even across clock changes. §6.9 Recipient PTY delivery defines write outcomes and serialization.

#### Broker errors

Preserve the validation boundary and explicit cause. Missing member/message, inactive fleet/Director, and cross-fleet pair fail with application errors; §6.3 CLI *Error Messages* lists their exact strings.

### 6.3 CLI

#### Subcommand summary

| Command | Purpose | Subject | JSON |
|---|---|---|---|
| `setup` | Initialize the version's database and install assets | — | no |
| `launch -- COMMAND [ARG...]` | Run a command in an interactive PTY inside tmux or herdr | `COMMAND` | no |
| `doctor` | Diagnose multiplexer, database and agent assets | — | yes |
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
| `permission inspect` / `permission respond` | Inspect / answer the current native permission request | `INTERACTION_ID` | yes |
| `message send` | Persist a point-to-point message for the recipient's runner to preview | Sender/recipient flags | yes |
| `message show` | Read one message | `MESSAGE_ID` | yes |

#### Database selection

The global option `--database-url <url>` selects the SQLite database. Allow one occurrence per level of the command path: after `cafleet`, after a command group such as `fleet`, and after the leaf subcommand. A repeat on one level is a parse error (exit 2). When several levels carry the option, use the deepest level's value. For example, `cafleet --database-url A fleet list --database-url B` selects `B`. When the option is omitted, use `sqlite:///` plus `~/.local/share/cafleet/cafleet_<VERSION>.db` with `<VERSION>` set to the running release version (§7.6).

Commands that use the database derive the default from `HOME` once. The relay derives it only on a registration request (§ `fleet create`). An unset or invalid UTF-8 `HOME` during derivation causes exit 1 (§ Error Messages). Explicit URL selection skips this read. `member create` still reads `HOME` to decide whether `{database_url}` renders `default` (§ Spawn-prompt substitution), after the native version probe and before the placeholder check. Building or re-validating a runtime event with a Director action also reads `HOME` for the same default database decision, even with an explicit `--database-url` (§6.9 Persistence, notification and read interfaces).

An explicit URL has the form `sqlite:///<path>`: the path is the text after the literal prefix `sqlite:///`, so `sqlite:///etc/x` names the relative path `etc/x` and an absolute path needs four slashes (`sqlite:////var/x.db`). An invalid prefix, an empty path or `:memory:` fails with exit 1 (§ Error Messages). The path is a plain filesystem filename: it is never interpreted as an SQLite `file:` URI, so `sqlite:///file:x?mode=memory` names the relative file `file:x?mode=memory`. Resolve a relative file path against the invoking working directory (§6.5 Pane spawn working directory) before canonicalizing the database file for shared pane-lock identity. A literal tilde in an explicit URL is not expanded.

CAFleet reads no `CAFLEET_*` environment variable. Member creation renders the selected database into the spawn prompt (§ Spawn-prompt substitution), and a member whose `DATABASE URL:` line names a URL passes `--database-url <url>` on every `cafleet` command. A member that omits the option on a custom-database fleet reaches the default database: when that file is absent the command fails (§ Schema-version guard), and when it exists its literal IDs may match another fleet. This is the same cooperative limit as the Director-only command guard (§ Director-only command guard).

#### Global Options

`cafleet --version` and `cafleet -V` print `cafleet <version>` and exit 0 before dispatch; `--database-url` follows § Database selection.

##### CLI parse rules

Argument parsing completes before any other step (§ Validation order):

- `-h` and `--help` print help on any command; `cafleet help [COMMAND…]` prints the same help as `cafleet COMMAND… --help`. Help, `--version` and `-V` write to stdout, exit 0 and open no database.
- `--opt=value` and `--opt value` are equivalent, except that a separate value starting with `-`, other than `-` itself, is read as an option unless it follows `--` (a parse error such as `--from-member-id -1` or the positional `message show -5`), while the `--opt=value` form passes it to the command (`--lines=-5` reaches § Capture windowing).
- An integer ID accepts an optional leading `+` and leading zeros (`+5` names 5 and `007` names 7); a value outside the 64-bit signed range is an invalid-value parse error.
- A singleton option or flag given twice on one command level (for example `--json --json`) is a parse error. Apply the per-level rule in § Database selection to `--database-url`. Each `setup --coding-agent` occurrence accepts one or more values, and the option can recur.
- `cafleet` with no arguments, and a command group with nothing after its name (for example `cafleet fleet`), writes that command's help to stderr and exits 2; a group followed only by options, such as `cafleet fleet --database-url URL`, is a parse error.
- `__member-run` is a hidden subcommand absent from help; it runs only as the runner a `member create` launches (§6.9 Runner boundary and creation transaction).
- Every other parse error writes nothing to stdout and exits 2. Its first stderr line begins with `error: ` and names the offending argument (§6.3 Error Messages); the rest of its text is implementation-defined.

#### Help text

`--help` on any command prints its usage line, its subcommands and its options, each with a one-line description, to stdout and exits 0 without opening the database. Its layout is implementation-defined except for the strings this specification quotes, such as the `--permission-mode` description. Command group descriptions state the purpose given in the subcommand summary. Help derives choice lists from the same registries that validate the values:

| Option | Help shows | Source |
|---|---|---|
| `--coding-agent AGENT` on `fleet create`, `member create` and `setup` | Possible values in registry order | §6.7 Registry resolution |
| `member create --permission-mode MODE` | Each backend's accepted modes and its omitted default, in backend registry order, as `BACKEND: MODE, MODE (default MODE)` joined by `; ` | The backend policy catalog (§6.9 Launch policy and capability registry) |
| `permission respond --decision` | Its possible values | The decision enum of §6.3 Permission commands |
| `input reconcile --disposition` | Its possible values | Its command enum |

An invalid value for an option with possible values exits 2 with a usage error that lists them. `member create` resolves its backend at run time. For an invalid `--permission-mode`, exit 2 with `--permission-mode for BACKEND must be one of CHOICES (got 'VALUE')`. Render `CHOICES` by joining that backend's ordered registry sequence with `, `, and render `VALUE` as supplied. For help, start with `Launch-only native permission policy for the resolved backend — ` and append the clauses in the table above, using the same choice order for each backend.

For `member exec`, use the usage body `cafleet member exec [OPTIONS] <MEMBER_ID> <COMMAND|--file <PATH>>`. Append this help text to `launch`:

```text
Example
  cafleet launch -- codex resume
  cafleet launch -- codex --no-daemon --model MODEL

Director delivery can insert a message into a verified chat draft. Automatic Enter submits the whole editor.
```

#### Output shapes

| Command | Text | JSON |
|---|---|---|
| `fleet create` | `<fleet-id> director=<member-id>` | Ordered `fleet_id, name, created_at, director`; `director` is ordered `member_id, name, description, status, registered_at, kind, placement, runtime` with `runtime` null |
| `fleet list` | Header and one row per fleet (§ `fleet list`) | Array of fleet summaries (§ `fleet list`) |
| `fleet show` | `fleet_id:`, `name:`, `created_at:` lines and an optional `deleted_at:` line (§ `fleet show`) | Fleet record (§ `fleet show`) |
| `fleet delete` | `Deleted fleet ID. Deregistered N members.` plus one line per ordinary member | `{fleet_id, deregistered_count, members}` |
| `message send` | `Message sent.` then envelope | `{message}` |
| `message show` | Envelope | `{message}` |
| `member create` | `ID NAME backend=AGENT pane=PANE window=WINDOW` plus runtime line | Member with placement and runtime |
| `member delete` | `Member deleted.` with member/pane lines (§ `member delete`) | `{member_id, pane_status}` |
| `member show` | `ID NAME STATUS window=WINDOW` plus applicable runtime and message delivery lines | Detail including kind, placement, runtime and message delivery |
| `event show` | Event, runtime and optional interaction lines | Event and current state |
| `input show` / `input reconcile` | One `Input:` line (§ Runtime event and input commands) | `{input}` |
| `permission inspect` | Request identity/capability lines | `{request}` |
| `permission respond` | Answer submission status/stage line | `{response}` |
| `member list` | Roster heading and rows, or `0 members.` (§ Member list output) | Roster array |
| `member prompt` | Submission or queue receipt | § `member prompt` defines both formats |
| `member exec` | Submission or queue receipt | § `member exec` defines both formats |
| `member press` | Key acknowledgment | § `member press` defines both formats |
| `member capture` | Exact selected content | `{member_id, pane_id, lines, content, captured_at, content_sha256}` |
| `doctor` | Grouped report on a terminal, flat `<status> <name>: <detail>` rows otherwise (§ Environment Diagnosis) | Compact array of check objects ordered `name, status, detail` |

##### Member list output

Roster records are ordered `member_id`, `name`, `kind`, `placement`, `last_sent`, `last_recv`, `idle`. `last_sent` and `last_recv` are the latest `created_at` of the member's sent and received messages, a self-send counting as both. `kind` follows §5.4 Member kind discriminator. Missing activity is null; the placement pane ID may be pending. Text uses `-` for absent values and `(pending)` for a pending window or pane.

Every JSON `placement` object, in roster, `member create`, `member show` and `fleet create` output, has ordered keys `backend, mux_session, mux_window_id, mux_window_name, window_ordinal, column_side, mux_pane_id, coding_agent, created_at`; `mux_window_id` and `mux_window_name` are null exactly when `mux_pane_id` is null.

Rows are in ascending `member_id`. Text starts with the heading `N members:` for N ≠ 1 or `1 member:` for one row, then the column header line `  member_id  name           kind      backend   window         pane_id  idle`; an empty roster prints only `0 members.`. Each row starts with two spaces and joins its columns with two spaces: member ID, name, kind, backend (the placement's `coding_agent`), window name, pane ID and idle. Each of the first six values is left-aligned and right-padded with U+0020 to widths 9, 13, 8, 8, 13 and 7, counted in Unicode scalars; a longer value is written whole, never truncated, and the idle column is unpadded. Idle follows §6.4 Formatter helper semantics; an activity timestamp later than now yields idle `0s`.

```text
2 members:
  member_id  name           kind      backend   window         pane_id  idle
  8          Director       director  claude    cafleet-3-0    %3       12s
  9          drafter        member    claude    cafleet-3-1    %12      5s
```

`member create` and `member show` text render `WINDOW` as the placement's `mux_window_name`, or `(pending)` while the placement is pending.

#### JSON output (`--json`)

Place `--json` among the subcommand options, before a `--` separator that introduces literal key arguments. It emits one line of JSON (§6.4 JSON encoding) with complete untruncated message text. Application errors are stderr text, and a parse error exits 2 (§6.3 Error Messages). Commands marked no reject the flag, including the root group.

#### Positional subject ids

Place the command’s subject ID immediately after its subcommand; event, input and permission subjects use their positive durable event, input and interaction IDs. The subject row supplies related fleet/recipient state. IDs are complete DB-assigned integers in the integer forms of § CLI parse rules, without prefix resolution or environment defaults; a Director-only command also takes its caller's literal ID as `--from-member-id` (§ Director-only command guard). A missing or malformed subject is a parse error (§6.3 Error Messages).

Spawned members read literal `FLEET ID:`, `YOUR MEMBER ID:`, `DIRECTOR MEMBER ID:`, `CODING AGENT:` and `DATABASE URL:` lines, pass these literal IDs on each invocation and apply `DATABASE URL:` per § Database selection.

#### Sender and recipient (`--from-member-id`, `--to-member-id`)

Send requires integer sender and recipient flags, validated per §6.2 Messaging; the sender row determines the fleet. IDs are coordination identifiers within the local trust model.

#### Director-only command guard

The Director-only commands are exactly `member prompt`, `member exec` and `member press` (explicit native pane input), `permission respond` (native permission answers) and `input reconcile` (input-receipt settlement), which write into a member's live native session or its runtime record. Every other subcommand, including `permission inspect`, `input show` and `event show`, is unguarded; the lifecycle commands `member create`, `member delete`, `fleet create` and `fleet delete`, roster listing (`member list`) and captures (`member capture`) remain Director-owned by role.

Each requires `--from-member-id <director-member-id>`, a positive integer: the caller's ID, or the pinned Director for `permission respond`. A missing or malformed value is a parse error, exit 2.

After argument parsing and the invocation connection's schema-version guard (§ Schema-version guard), and before any multiplexer, lock, socket or file access or write, the command resolves its subject's fleet — a member's own fleet, or the fleet of the run that owns an input or interaction — and requires that fleet to be live with `director_member_id` equal to `--from-member-id`. An unknown or inactive subject skips this check, and the command's later checks run in § Validation order, so its own text and body checks can fail before its not-found error. Otherwise the command exits 1, prints nothing on stdout and writes this application error to stderr, `permission respond` included (no response attempt began, so the §6.3 Permission commands structured-response exception does not apply):

```
Error: 'cafleet <command>' is a Director-only command and member <id> is not the root Director of fleet <fleet_id>; send the request to your Director.
```

A Director-only command dispatched into a member pane with `member exec` is checked by the ID it carries.

The guard is cooperative, not a security boundary: it stops a member that passes its own `YOUR MEMBER ID:` value and a call without an ID (a parse error), but a member that copies its `DIRECTOR MEMBER ID:` value passes it. Member authority remains defined by the member role and the Director's assignment.

#### `permissions.allow` coverage

Host grants scoped to `cafleet message VERB` match the required broker operations with a trailing `--database-url URL`. A leading `--database-url URL` follows normal host review unless a separate rule matches the exact leading URL and broker verb. `launch` and Director-only commands follow the native host policy. Literal IDs and trailing JSON flags preserve prefix matching.

Ask entries for the Director's pane-input prefixes follow §6.7 Claude permission posture, which states the permission-profile contract.
`cafleet permission respond` runs under the Director host's effective policy after its request-specific decision and bypasses no ask, deny or managed rule. Ordinary member role authority covers broker reception and evidence routing, while the Director owns permission responses.

#### Text bodies (positional `TEXT` / `--file`)

Send, member creation and native exec require exactly one positional body or `--file PATH`. Missing or conflicting sources are parse errors. Read `--file -` from stdin and decode file and stdin bytes as UTF-8. All three commands exit 1 for read and decode failures (§ Error Messages). A closed stdin supplies zero bytes.

A text is **blank** when every scalar has the Unicode `White_Space` property, including empty text. For send and member creation, preserve the exact nonblank text. A blank body exits 2 for positional input and 1 for a file or stdin (§ Error Messages). Exec validates its source as one native command line (§ `member exec`). Prompt takes one positional line.

#### Validation order

Each command applies its checks in the order below. The first failing check decides the error and the exit code, and no later check runs.

1. Argument parsing (§ CLI parse rules); a parse error exits 2. For `launch`, continue directly with § `launch`.
2. Without `--database-url`, the default database derivation (§ Database selection); a `HOME` error exits 1.
3. For `member press`, validate keys (§ `member press`), exiting 2 on validation failure.
4. Validate the database URL (§ Database selection), classify the database and open and revalidate the invocation connection (§ Schema-version guard). Failures exit 1. `setup`, `doctor` and `__member-run` use their own storage entry paths. A `member press` failure here appends `keys were not dispatched to member <id>.`. A permission command's failure here appends its context line (§ Error Messages).
5. The Director-only command guard (§ Director-only command guard), exit 1.
6. `member exec` only: the command line from its inline or `--file` source (§ `member exec`), exit 2 for an invalid line and exit 1 for a `--file` error.
7. Perform the checks in the command's own section, in the stated order.

#### `cafleet setup` — Onboarding and Schema Management

`cafleet setup [--coding-agent AGENT...]` prepares the database first, then installs assets. It classifies the selected database before any write per §6.3 Schema-version guard, leaving a current file of this version unchanged. Compatible setup then installs embedded assets offline. Backend selection is multi-value/repeatable, deduplicated and defaults to the supported backend registry; selected backends install in registry order.

Setup takes the path from the URL (§ Database selection) and creates its missing parent directories first. On failure, `<dir>` in § Error Messages denotes the database path's whole parent directory as written, even when an ancestor is the failing component. After initializing, setup prints `Initialized database at <path>.`; a database that is already current prints `Database already initialized at <path>.`. `<path>` is the path as written in the URL, neither canonicalized nor made absolute. Asset installation stops at the first backend whose config-dir resolution or installation fails: backends earlier in registry order keep their installation, and setup exits 1 with that backend's cause.

##### Config-dir resolution

Resolve backend directories for installation and checks using this table. OpenCode discovers skills at a fixed path. Its agent presets, plugin and executable record use the preset base (§ Asset installation).

| Backend | Config base | Skills directory |
|---|---|---|
| claude | `$CLAUDE_CONFIG_DIR`, else `~/.claude` | `<base>/skills` |
| codex | `$CODEX_HOME`, else `~/.codex` | `<base>/skills` |
| opencode | `<preset base>` = `$OPENCODE_CONFIG_DIR`, else `~/.config/opencode` | `~/.config/opencode/skills` |

**Validation.** A set variable must hold an absolute path; any other value (the empty string, a relative path, a literal unexpanded `~/…`) fails at resolution time with exit 1 and `Error: <VAR> must be an absolute path (got '<value>')`. A set config-location variable or `HOME` whose value is not valid UTF-8 fails at the same point with exit 1 and `Error: <VAR> is not valid UTF-8` instead of selecting the default.

Read each backend's variable when resolving its directory. After database preparation, setup reads `HOME` before installing any selected backend, including when all selected backends have config overrides. The member availability check reads `HOME` before resolving its selected backend, then launch forwards the validated backend variable (§6.3 Member environment). Doctor reads `HOME` for backend checks and reports resolution failures in `<agent>.configuration` (§6.3 `cafleet doctor` — Environment Diagnosis). An unset `HOME` at this configuration boundary yields `HOME is not set`. Database URL selection has its own HOME check (§ Database selection).

##### Asset installation

The binary carries the executable assets listed below.

| Source tree | Contents | Consumer |
|---|---|---|
| `assets/skills/` | One directory per skill, embedded file by file | Skill installation (this section) |
| `assets/presets/` | One directory per backend with presets | Preset installation (table below) |
| `assets/extensions/` | One directory per backend with an extension | Extension installation (table below) |

Each agent's presets and extensions, where they exist, are static files embedded in the binary next to the skills; their targets resolve per §6.3 Config-dir resolution. Per backend, setup replaces every embedded skill sequentially, then each preset in table order, then each extension target followed by its executable record:

| Agent | Bundled presets → install target | Bundled extension → install target | Executable record |
|---|---|---|---|
| claude | — | — | — |
| codex | `assets/presets/codex/cafleet.rules` → `<codex base>/rules/cafleet.rules` | — | — |
| opencode | `assets/presets/opencode/<mode>.md` → `<preset base>/agents/<mode>.md` verbatim for every mode in catalog order (§6.9 Launch policy and capability registry) | `assets/extensions/opencode/cafleet.ts` → `<preset base>/plugins/cafleet.ts` | `<preset base>/plugins/cafleet.executable` |

Select skills by the sorted paths `<skill>/SKILL.md` directly below `assets/skills/` (§3). Require at least one. For each selected root, remove its installed entry, then copy every embedded file below that root in path order, creating parent directories as needed. For each preset, extension file and executable record, create its parent directories and remove the target before writing. Remove a directory recursively, unlink a file or symlink without following the final link and accept an absent target. Leave unrelated entries intact. A later write to the same target replaces the earlier one. On failure stop with completed writes and removals intact.

Setup runs no backend command, so it needs no backend executable on `PATH`. Extension files are embedded verbatim, so the embedded bytes equal the installed bytes.

The *executable record* is a one-line file holding the absolute path of the running `cafleet` executable as the OS reports it (Linux: the target of `/proc/self/exe`, macOS: the kernel-reported image path), with every symbolic link resolved and one final LF. Resolution failure uses the extension error below with cause `cannot resolve the running cafleet: <io error>`. Setup writes it after the plugin. OpenCode discovers only plugin modules and directories, so it leaves the record for the CAFleet plugin to read. The record is generated by setup and checked for usability rather than byte equality. The plugin executes the recorded path.

Skills-operation errors retain `failed to install skills into <skills_dir>: <error>`, preset-operation errors `failed to install preset into <target>: <error>`, and extension-operation errors, including the executable record, `failed to install extension into <target>: <error>`. A failure on any preset or extension step fails setup.

Setup writes success lines to stdout. Print the skills line after copying all skills, listing in bytewise relative-path order the top-level directories with a `SKILL.md`. Print each preset line in installation order after writing its target. Print extension lines in installation order after writing the extension files and the executable record.

```
<agent>: installed <skill names joined by ", "> (v<version>) -> <skills dir>
<agent>: installed preset (v<version>) -> <target>
<agent>: installed extension (v<version>) -> <target>
```

#### Schema-version guard

Use the §8 classifier for setup, doctor and every invocation that opens an existing database, including the relay during Director registration. Classify a committed snapshot before reading application rows. Use a read-only WAL index when available. Without a WAL, read the main file under a shared lock and confirm that no WAL appeared. With a WAL but no accessible index, inspect a private copy, retrying within the inspection deadline if either source changes during copying. Preserve the database and existing sidecars during preflight.

Revalidate a current file on the live connection under normal SQLite locking. Setup also accepts a missing or empty selection and initializes it atomically (§8). Other guarded commands reject it, subject to the absent default database outcome in § `launch`. Reject an incompatible file before mutation or asset installation (§ Error Messages). Doctor reports the classification and continues independent checks.

Use the path as written in the URL for diagnostics and doctor's `cafleet <VERSION> at <path>`. Preserve the cause and exit 1 on inspection, open, connection settings, initialization and other SQLite failures, including later operations (§ Error Messages).

`--help` renders at parse time and exits before any command body runs, so neither group-level help (`cafleet fleet --help`) nor subcommand help (`cafleet fleet create --help`) triggers the guard; both print help and exit 0 even under a missing database.

#### `cafleet fleet` — Fleet Management

##### `fleet create`

`cafleet fleet create --name NAME --coding-agent AGENT [--json]`

Request Director attachment from the running PTY and require complete process ancestry and an unbound session in the selected database (§ Director launch discovery). Use the launch's recorded backend, pane and server. Require the concrete pane context on the recorded backend and server to match the launch, or fail with `cafleet fleet create pane context does not match cafleet launch`. Reverify the launch pane against ancestry, propagating probe errors and failing on refusal with `cafleet fleet create cannot verify cafleet launch pane`. Resolve the concrete pane context using §6.5 Backend operations before registration or naming.

Registration follows the §6.2 Fleets bootstrap transaction. After allocating the fleet ID, overwrite the resolved Director window/tab name with `cafleet-<fleet_id>-0` through the Rename window operation, read it back and require exact equality (§6.5 Backend operations). Re-read the Director pane context and require the original session, window ID and pane ID. Record the canonical name as `mux_window_name`, construct the result before commit, and emit success only after confirmed commit. The Director has `name="Director"` and `description="Root Director for this fleet"`; its pane title/label retains its current value.

Any naming, verification, insertion or result-construction failure exits 1 and rolls back active uncommitted registration, with no success payload even under `--json`. Keep the registration transaction open until the commit result is known: a failed commit rolls back an active transaction, or reports the registry outcome as unconfirmed if SQLite already ended it. Append a rollback failure to the original error. Once naming is attempted, diagnostics identify the attempted fleet ID, backend/server, concrete window and pane IDs, requested name and cause, describe the terminal name as potentially changed, and direct inspection through `fleet list` and explicit-server multiplexer commands. A rolled-back fleet ID can be reused.

| Failure | Text |
|---|---|
| The read-back name differs | `Director window name verification failed: expected <quoted>, found <quoted>` |
| The re-read pane context differs | `Director pane context changed during window naming: expected <context>, found <context>` |
| A commit failure after which SQLite already ended the transaction | The cause, then the line `fleet registration outcome is unconfirmed: SQLite ended the transaction after a failed commit` |
| The rollback fails | The original error, then the line `rolling back fleet registration failed: <cause>` |

`<context>` renders a pane context as `session=<quoted> window_id=<quoted> pane_id=<quoted>` from its session, window ID and pane ID, or as `none` when the re-read finds no pane. Each failure after naming is attempted appends one more stderr line:

```text
fleet create naming attempt: fleet_id=<fleet-id> backend=<backend> server=<quoted> window_id=<quoted> pane_id=<quoted> requested_name=<quoted>; the terminal name may have changed. Inspect 'cafleet fleet list' and `<inspection>`. The attempted fleet ID can be reused after rollback.
```

`<inspection>` is `tmux -S <quoted server> display-message -p -t <quoted window_id> '#{window_id}|#{window_name}'` on tmux and `herdr --session <quoted server> tab get <quoted window_id>` on herdr, with `<quoted …>` per §6.4 Quoted text.

Applied names remain after a failure, crash or fleet deletion, and the Director pane keeps running. The rename and database commit are separate operations: a crash can leave a changed name without registration, or committed registration without delivered output. An output error after confirmed commit preserves registration and the name. Existing fleets keep their recorded names, and subsequent user renames leave placement snapshots unchanged.

Recheck the live, unbound session (§ Director launch discovery) inside the registration transaction before naming and again after verifying name and context. Then compare-and-set the binding from null to the new fleet ID. If the conditional update changes a row count other than one, fail with `cafleet launch binding changed during registration`. Failed registration leaves the binding governed by the transaction result. After an error with naming attempted, reread the binding. A committed binding appends `cafleet launch is bound to fleet ID director=DIRECTOR_ID; inspect 'cafleet fleet list' before retrying`. An unreadable binding appends `cannot confirm registration: CAUSE; check 'cafleet fleet list' with the selected database`. Put these lines before the naming-attempt diagnostic.

##### `launch`

`cafleet launch [--database-url URL] -- COMMAND [ARG...]` requires an explicit `--` and a nonempty command token. The command and every argument must be UTF-8. A syntax or encoding error exits 2. Treat every token after the separator as literal child argv, including empty arguments, spaces, leading dashes, an additional `--` and shell metacharacters. The child interprets its arguments. Use an explicit shell command when shell interpretation is wanted.

Require terminal stdin and stdout, or fail with `cafleet launch requires interactive stdin and stdout`. Detect a single multiplexer from the environment (§6.5 Backend selection). A terminal or detection failure exits 1 before executable resolution, PTY setup or child spawn. Verify the live pane during Director attachment.

Resolve a bare command through `PATH`, resolving relative entries against the working directory and treating an empty entry as that directory. Choose the first regular file the caller can execute. If no candidate can run and a candidate was denied access, report the permission denial. Resolve a token containing `/` as an absolute path or relative to the working directory and check that the caller can execute that regular file. Require the executable path to be UTF-8 and use it as argv[0]. Resolution failures exit 1.

Prepare the PTY and relay, install signal handlers and enter raw mode. Read the current outer terminal size before spawn and apply any change to both the PTY and the relay's terminal state. Spawn the resolved command with the original argument vector, inherited environment and current working directory. A spawn failure exits 1 with its cause.

The relay forwards the command's arguments without inspecting them. Only a request from `fleet create` triggers Director attachment (§ Director launch discovery). Apply any database selector before `--` at that point.

For Director attachment, insert a `director_sessions` row (§8) with the runner's PID and start identity, `executable_identity` as decimal `device:inode` of CAFleet's running executable, the coding agent and the verified mux backend, server, session, window ID and pane ID. Use the §6.9 database identity JSON (canonical path, device, inode and instance ID). Let SQLite generate the session ID. Initially the fleet and native process pair are null. Publish the child's PID and start identity together while that pair is absent. Apply zero SQLite busy wait during Director relay.

Use one relay loop for every launch. Forward outer input, terminal replies and resizes to the owned PTY and relay the child output and stderr through it. Only an attached Director with a committed binding whose fleet root and placement match the launch can stage text or Enter. Recheck this tuple under §6.9 Recipient PTY delivery. A launch has no ordinary-member input control socket.

On child exit, stop generating input and drain output through child EOF or 250 ms, whichever comes first. On outer EOF, hangup or handled termination, stop the relay. Return the child exit code, 128 plus the terminating signal number, or 1 when stopping without an observed child exit.

On completion or failure, including spawn failure, shut down the PTY and restore terminal settings. Retain cleanup diagnostics alongside the primary result. If the launch inserted a session row, remove it and preserve the fleet and messages. On removal failure write `Director session cleanup failed: CAUSE` to stderr and keep the relay result. Forced wrapper death closes the PTY and can leave a stale generation and unrestored terminal. Each new relay starts unbound.

##### Caller pane verification

A coding agent whose tool commands run in a long-lived shared server passes that server's environment to CAFleet, and that environment can name another pane or multiplexer. For Director attachment during `fleet create` and the caller pane check of `doctor`, verify the environment against process ancestry:

1. Apply row 1 (§ Verification rows) before any multiplexer command.
2. Detect the backend (§6.5 Backend selection).
3. Read a nonempty `TMUX_PANE` for tmux or `HERDR_PANE_ID` for herdr. An unset variable fails with the unset body (§ Refusal messages).
4. For tmux, take everything before the last two commas of a nonempty `TMUX`, preserving commas within the socket path. Otherwise use the result of `env -u TMUX tmux display-message -p '#{socket_path}'`. If the command fails with a nonzero exit status or returns an empty socket, report `no tmux server found; start cafleet launch from the intended Director pane`. For herdr, take the first applicable source in order: a nonempty `HERDR_SESSION`, the `herdr session list` row with a socket matching `HERDR_SOCKET_PATH`, or `default`.
5. Apply rows 2–7 against the resolved pane and server. The relay requires complete ancestry and a single wrapper. `doctor` reports the verification outcome.

###### Ancestry walk

The walk starts at the `cafleet` process's own pid and is complete at pid 1. At any other pid it reads the process entry:

| Entry | Walk |
|---|---|
| The process no longer exists | Stops at that pid |
| The read fails | Ends unreadable at that pid, carrying the whole read error as its cause |
| Parent `0` | Records the pid and argv, then stops at that pid |
| Any other parent | Records the pid and argv, then continues at the parent |

A walk that records 4096 entries stops at the last recorded pid.

| Platform | Parent and argv | Nested PID namespace |
|---|---|---|
| Linux | `/proc/<pid>/stat` field 4 (the second field after the last `)`) is the parent, and `/proc/<pid>/cmdline` split on NUL is the argv, with a trailing empty segment dropped and an empty `cmdline` giving an empty argv. An `ENOENT` (file not found) read of either file means the process no longer exists | `/proc/self/status` `NSpid:` lists more than one pid; no `NSpid:` line means not nested |
| Other (macOS) | Use `/bin/ps -o ppid= -o args= -p <pid>` for the parent and `KERN_PROCARGS2` for the original argument tokens. Output with no non-blank line means the process no longer exists | Never nested |

On macOS, a non-root caller may continue after `KERN_PROCARGS2` returns `EINVAL` only for its verified system login. Require `proc_pidpath` to return exactly `/usr/bin/login` and `PROC_PIDT_SHORTBSDINFO` to confirm the PID, parent PID, effective UID 0 and real UID equal to the caller's effective UID. Verify that the process is still alive with the start time observed before reading its parent. Record the verified executable path as the sole token and continue at the parent. Any failed check leaves the walk unreadable.

| Reader | Condition | Error |
|---|---|---|
| Linux entry | A read error other than `ENOENT` (file not found); `<file>` is `stat` or `cmdline` | `cannot read /proc/<pid>/<file>: <io error>` |
| Linux entry | The parent field is absent or not an integer | `malformed /proc/<pid>/stat` |
| Linux namespace | Reading `/proc/self/status` fails | `cannot read /proc/self/status: <io error>` |
| Linux namespace | An `NSpid:` field is not an integer | `malformed /proc/self/status NSpid line: <line>` |
| Other entry | `ps` cannot start | `cannot run ps: <io error>` |
| Other entry | The first field is absent or not an integer | `ps printed no parent for <pid>: <line>` |
| Other entry | No field follows the parent | `ps printed no command for <pid>: <line>` |

###### Director launch discovery

Scan the recorded ancestors nearest first, excluding the invoking process. Read executable identity as device and inode from the kernel's executable reference. Propagate executable lookup or metadata errors. A candidate has CAFleet's executable identity, or the basename `cafleet` in its executable path or argv[0]. Parse its original argv with CAFleet's command grammar. A parse failure yields `cannot identify ancestor CAFleet command`. A parsed `launch` with a different executable yields `ancestor cafleet launch uses another executable; select the launching binary`. The second verified launch yields `multiple cafleet launch ancestors`.

For a check that requires a complete walk, an unreadable entry yields `cannot identify Director launch: CAUSE`; a stopped walk yields `cannot identify Director launch: ancestry stopped at pid PID`. Both exit 1. `fleet create` checks completeness before reading the launch session. With no wrapper it exits 1 with `cafleet fleet create requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it.`

For `fleet create`, apply these checks before verifying the recorded pane:

1. Read the wrapper's process generation. If the process disappeared, fail with `cafleet launch ancestor exited`.
2. Request attachment from the relay for the selected database and coding agent. The relay checks that the direct PTY child matches the requested executable, probes its version (§6.9 Native version probe) and requires a chat editor supported by the bundled `director_pty` capability. On first attachment, verify the selected database and the relay's pane (§ Caller pane verification) and publish the session and native child generation together. Read the session by wrapper PID and start identity. A missing row yields `Director launch not found; select the same database as cafleet launch`. Compare the recorded executable identity to the invoking executable, yielding `Director launch executable changed` on mismatch. Decode the recorded database identity, yielding `invalid Director database identity: CAUSE` on invalid JSON. Compare it to the selected file's identity, including canonical path, device, inode and instance ID. A mismatch yields `runtime database identity changed`.
3. Require the native child generation in the published row. An incomplete row yields `cafleet launch is still starting; retry fleet create`.
4. Require the requested coding agent to match the row, or fail with `coding agent does not match cafleet launch`. Next require the PID immediately below the wrapper on the walked chain to equal the published native PID, or fail with `caller is not descended from the native Director`.
5. Apply the shared-server signature check to the ancestry at and above the wrapper. A match yields the shared-server refusal from § Refusal messages, with the `cafleet fleet create` prefix. The native subtree below the wrapper is session-local.
6. Reread the launch row with the identity checks in step 2 and require the same session snapshot and both recorded process generations alive, or fail with `Director launch identity changed`. Propagate process probe errors. If the session is bound, resolve its live fleet and root Director, then fail with `cafleet launch already bound to fleet ID director=DIRECTOR_ID`.

Each failure here exits 1 before naming or registration. Repeat the step 6 recheck inside the registration transaction as specified in § `fleet create`.

###### Verification rows

The first matching row decides. Row 1 runs right after the walk, and rows 2–7 run after server availability:

| # | Condition | Result |
|---|---|---|
| 1 | A recorded ancestor's argv matches a shared-server signature of any backend (§6.7 Shared-server signatures), nearest to the caller first | Refused with the shared-server body |
| 2 | The pane process read (§6.5 Backend operations) finds no such pane on the server | Refused with the unverified body |
| 3 | The caller runs in a nested PID namespace | Refused with the unverified body |
| 4 | The pane's pid equals a recorded ancestor pid | Verified |
| 5 | The walk ended unreadable | Refused with the unverified body |
| 6 | The walk stopped | Refused with the unverified body |
| 7 | Otherwise (the walk completed) | Refused with the unverified body |

A pane-process command failure or a nested-namespace read error propagates as an error. Only a pane PID in the same namespace can satisfy row 4.

###### Refusal messages

`launch` prefixes these bodies with `cafleet launch `. `fleet create` uses the shared-server body with its own command prefix. `doctor` reports the body alone.

| Body | Text |
|---|---|
| Shared-server | `cannot verify this session's pane: a shared <label> server (pid <pid>) runs this command, so its multiplexer environment can belong to another pane; start cafleet launch from the intended Director pane` |
| Unverified | `cannot verify that <VAR>=<pane> is this session's pane: <cause>; start cafleet launch from the intended Director pane` |
| Unset | `cannot identify its <backend> pane because <VAR> is not set; start cafleet launch from the intended Director pane` |

| Row | `<cause>` in the unverified body |
|---|---|
| 2 | `the pane does not exist on the <backend> server <server>` |
| 3 | `this command runs in a nested PID namespace` |
| 5 | `the process ancestry could not be read: <read error>` (e.g. `… could not be read: cannot read /proc/412/stat: <io error>`, where `<io error>` is the OS description of `EACCES`) |
| 6 | `the process ancestry stopped at pid <pid> before reaching pid 1` |
| 7 | `the pane's process <pane_pid> is not an ancestor of this command` |

##### `fleet list`

`cafleet fleet list [--json]` lists non-deleted fleets by descending creation timestamp/fleet ID. Rows retain the Director reference so its ID remains discoverable. JSON is an array of objects ordered `fleet_id, name, created_at, director_member_id, member_count`, where `member_count` counts the fleet's `active` members, root Director included. Text prints the header `FLEET_ID DIRECTOR NAME MEMBERS CREATED_AT`, then one line per fleet with its `fleet_id`, `director_member_id`, `name`, `member_count` and `created_at` joined by one U+0020 and no padding; no fleets prints `No fleets found.`.

##### `fleet show`

`cafleet fleet show FLEET_ID [--json]` includes soft-deleted rows. Unknown ID: `fleet 'X' not found.`, exit 1. JSON is one object ordered `fleet_id, name, created_at, deleted_at, director_member_id`, with a nullable `deleted_at`. Text prints the lines `fleet_id: <fleet-id>`, `name: <name>` and `created_at: <timestamp>`, then `deleted_at: <timestamp>` only when `deleted_at` is non-null.

##### `fleet delete`

`cafleet fleet delete FLEET_ID [--json]` ends every active ordinary member that owns a concrete pane, then deregisters the fleet. It retains messages and is idempotent; an unknown ID fails with `fleet 'X' not found.`, exit 1. One five-second operation budget applies, extended by the time spent waiting for the fleet layout lock.

1. **Lock.** Lock every active concrete placement in sorted key order and revalidate the placement set, retrying contention every 50 milliseconds; a set change releases every acquired lock and restarts within the same deadline. Contention until the deadline releases every acquired lock, leaves every pane and registry row unchanged and exits 1 with `fleet ID pane input remained busy for 5 seconds at member MEMBER_ID; fleet was not deleted.` After all pane locks, acquire the fleet layout lock once within the layout lock wait (60 s) (§6.5 Fleet window layout), moving the deadline later by the wait's duration; expiry exits 1 with the fleet delete busy error (§6.3 Error Messages) and leaves every member unchanged.
2. **End members.** Under the held locks and shared deadline, apply the concrete cleanup procedure in § `member delete` to each active ordinary member with a concrete pane, in lock-key order. Keep the root Director's pane open.
3. **Deregister the fleet.** One transaction revalidates the remaining concrete placement set, stamps deletion, clears any launch binding and its diagnostic sample, deregisters the remaining active members (the root Director and members with pending placement) and removes their placements. The unbound wrapper continues to run and can register another fleet.

The first member cleanup failure stops the command before fleet deregistration. Previously ended members stay deregistered with closed panes. The failing member retains any shutdown, recovery or pane-close effect achieved before its error (§ `member delete`). Later members have received no cleanup effects. The command exits 1 with `fleet ID was not deleted: member MEMBER_ID: CAUSE. Members already deleted: IDS.`, where `CAUSE` is the member deletion cause with every trailing `.` of its last line removed, retaining internal lines, and `IDS` joins the already ended member IDs in lock-key order with `, `, or renders `none`. A placement-set change after cleanup began exits 1 with `fleet ID placement or runtime ownership changed during cleanup; fleet was not deleted.` A retry resumes with the remaining registered members.

On success the text output is `Deleted fleet ID. Deregistered N members.` followed by one `  member MEMBER_ID: PANE_STATUS` line per ordinary member in ascending id. `N` counts every member the command deregistered, root Director included; `PANE_STATUS` takes the `member delete` values `PANE (killed)` and `(pending — no pane)`. JSON is ordered `fleet_id, deregistered_count, members`, with one `{member_id, pane_status}` entry per ordinary member in the same order.

#### `cafleet doctor` — Environment Diagnosis

A full-environment diagnosis that reports **every** check, with no early abort when the multiplexer is unavailable. `doctor` is exempt from the schema-version guard (§6.3 Schema-version guard), so a missing or incompatible database is reported, not fatal. Its optional flag is `--json` (§6.3 JSON output (`--json`)).

Gather the checks once and use the same results in every format. With `--json`, print a compact array in check order (§ Check rows). Each object has keys `name, status, detail` in that order and uses the original detail string. Without `--json`, use `cafleet_terminal::attached::is_terminal` on stdout to select the terminal report. Nonterminal stdout prints one flat `<status> <name>: <detail>` row per check in check order. Both text formats escape the detail according to §6.4 CLI diagnostic encoding.

JSON and flat text use the status values `ok`, `info`, `warn` and `error`. In every format, write the report with a final newline and follow the stdout error and broken-pipe handling in §6.4 CLI diagnostic encoding. After a successful write or broken pipe, exit 1 and print `Error: doctor found errors` to stderr if any check has status `error`. Otherwise exit 0, including for `warn`.

##### Terminal report

Print the sections `Environment`, `Sessions` and `Backends` at the left margin, with a blank line between sections and rows in check order. `Environment` contains the multiplexer, caller pane and database rows. `Sessions` contains the ordinary member and fleet Director rows and appears only when there are session rows. `Backends` contains one subheading per coding backend, named and ordered by the registry. Indent backend subheadings with two ASCII spaces and separate backend blocks with a blank line.

Indent environment and session rows with two ASCII spaces and backend rows with four. Print the uppercase status label `OK`, `INFO`, `WARN` or `ERROR`, right-pad it with ASCII spaces to five characters, then print two spaces and `<name>: <detail>`. Preserve the full check name, escaped detail and any inline recovery guidance, and let the terminal wrap long rows.

Color the status label when `TERM` is nonempty valid UTF-8 other than `dumb` and `NO_COLOR` is unset or empty. A nonempty `NO_COLOR` opts out regardless of its encoding. Apply SGR foreground codes 32 for `OK`, 36 for `INFO`, 33 for `WARN` and 31 for `ERROR`. Reset with SGR 0 immediately after the label, before its padding. The plain-text layout uses the same spacing.

##### Check rows

Each check has a stable `name`, a `status` and a `detail`. Report checks in table order. Repeat the rows from `<agent>.configuration` through `<agent>.skills` for each backend in registry order, emitting only that backend's preset and extension rows.

| Check name | `ok` | `info` | `warn` | `error` |
|---|---|---|---|---|
| `multiplexer` | `<backend> server=<server>` | `not checked: a shared <label> server (pid <pid>) supplies the caller environment` | — | The backend detection, server resolution or availability error |
| `multiplexer.caller_pane` | `<VAR>=<pane_id> session=<session> window=<window_id>` | `unavailable: the multiplexer is unavailable` | A refusal body (§ Caller pane verification) | A propagated verification error, or the context read of a verified pane |
| `database` | `cafleet <VERSION> at <path>` | — | — | The schema-version guard error for an empty or incompatible database, or the open/inspection cause |
| `member.<member_id>.runtime` | § Member runtime checks | § Member runtime checks | § Member runtime checks | § Member runtime checks |
| `member.<member_id>.geometry` | § Member runtime checks | § Member runtime checks | § Member runtime checks | — |
| `member.<member_id>.delivery` | — | — | § Member runtime checks | — |
| `fleet.<fleet_id>.director.delivery` | § Director session checks | § Director session checks | § Director session checks | — |
| `fleet.<fleet_id>.director.geometry` | § Director session checks | § Director session checks | § Director session checks | — |
| `<agent>.configuration` | The resolved config path (§ Config-dir resolution) | — | — | The config-path validation error, or `HOME is not set` |
| `<agent>.executable` | `<binary> is on PATH` | `<binary> is optional and absent from PATH` | — | — |
| `<agent>.version` | `<version> supports Director PTY delivery` | `unavailable: executable is absent` | `<version> is below the Director PTY minimum of <minimum>` or `<probe error> (minimum Director version: <minimum>)` | — |
| `opencode.preset[.<mode>]` | § OpenCode preset checks | § OpenCode preset checks | — | § OpenCode preset checks |
| `opencode.extension` | § Extension checks | § Extension checks | — | § Extension checks |
| `<agent>.skills` | The skills dir, when every embedded skill file equals its installed copy | `unavailable: configuration failed: <cause>`; `unavailable: executable is absent` | `skills not installed at <skills dir>; run 'cafleet setup --coding-agent <agent>'` | `<path>: <cause or "differs from the embedded copy">; run 'cafleet setup --coding-agent <agent>'` |

For each resolved backend executable, run the §6.9 native version probe once with a two-second deadline. Apply the minimum version comparison in §6.7 PTY delivery requirement. This check evaluates Director version eligibility independently of live editor verification and Member detection.

The multiplexer rows follow the environment discovery procedure (§ Caller pane verification), and `<VAR>` is the verified pane variable:

| Situation | `multiplexer` | `multiplexer.caller_pane` |
|---|---|---|
| Row 1 refuses, before any multiplexer command | `info` | `warn` with the shared-server body |
| Backend detection, server resolution or availability fails | `error` | `info` |
| The env pane variable is unset | `ok` | `warn` with the unset body |
| Rows 2, 3 or 5–7 refuse | `ok` | `warn` with the unverified body |
| Row 4 verifies the pane | `ok` | `ok` |
| A pane-process command failure, a nested-namespace read error, or a failed context read of the verified pane | `ok` | `error` with the error message |

###### Member runtime checks

When the `database` row is `ok`, doctor adds one `member.<member_id>.runtime` row right after it for each active ordinary member whose run status is not terminal (`exited`, `failed` or `lost`), in member-ID order. A `running` or `degraded` run is probed through the runner's control socket health request; the probes run concurrently, each under a one-second deadline, and the batch overlaps the other checks, with the rows keeping their check order. `<eligibility>` and `<code>` are the observation's eligibility rendering and diagnostic code (§6.3 Runtime presentation). The first matching row applies:

| Situation | Status | Detail |
|---|---|---|
| Run `starting`, `prepared` or `recovering` | `info` | `run=<run_id> status=<status>: not probed` |
| Probe failed | `error` | `run=<run_id> health probe failed: <cause>; <hint>` |
| Probe answered without an observation | `info` | `run=<run_id> observation=pending` |
| `gap_open_since` more than 30 seconds before doctor's wall clock | `error` | `run=<run_id> observation=<eligibility> diagnostic=<code> gap_open_since=<ts>; <hint>` |
| `degraded` otherwise (a younger gap, no pending gap, or a gap recorded after the native child exited) | `warn` | `run=<run_id> observation=<eligibility> diagnostic=<code>` |
| Otherwise | `ok` | `run=<run_id> observation=<eligibility>` |

`<hint>` is exactly ``inspect with `cafleet member show <member_id> --json`; if it does not recover, run `cafleet member delete <member_id>` and create a replacement member``. For an explicit `--database-url`, append ` --database-url SHELL_WORD` inside each command's backticks (§6.4 CLI diagnostic encoding).

One `member.<member_id>.geometry` row follows each `member.<member_id>.runtime` row and reads the same health probe's `observation.geometry` (§6.3 Runtime presentation). `<backend>` is the member's coding agent. The first matching row applies:

| Situation | Status | Detail |
|---|---|---|
| Runtime row not probed, probe failed, or `geometry` null | `info` | `run=<run_id> geometry=unavailable` |
| `below_minimum` | `warn` | `run=<run_id> rows=<r> columns=<c> below the <backend> minimum <min_rows>x<min_columns>; previews shorten or hold until the pane grows` |
| Otherwise | `ok` | `run=<run_id> rows=<r> columns=<c>` |

After the geometry row, add `member.<member_id>.delivery` only when the same validated health reply carries an exceptional state. The status is `warn` and the detail is `reason=STATE message=MESSAGE_ID source=live. RECOVERY`, using the recovery text of § Message delivery projection. Observation health and delivery status are independent.

###### Director session checks

Visit non-deleted fleets in ascending fleet ID. Skip an inactive root and a pending pane. Require the active root's placement, registered backend and valid recorded launch identity. Treat a valid launch identity that differs from the selected file's identity as unbound. Invalid storage produces a database check error. Probe liveness of the bound runner generation, then the native generation if the runner is alive. With a verified binding and both generations live, select delivery evidence as in § Message delivery projection. The row names are `fleet.<fleet_id>.director.delivery` and `fleet.<fleet_id>.director.geometry`, in that order when both are present. Prefix each detail with `director=ID `, using the root Director's member ID.

| Session and delivery condition | Delivery status and detail after the prefix | Geometry |
|---|---|---|
| No matching launch binding | `warn`, `no live Director launch binding; inspect or tear down this fleet, then start a supported Director and register a new fleet` | Omit the row |
| A recorded runner or native generation is dead | `warn`, `Director launch process exited; inspect or tear down this fleet, then start a supported Director and register a new fleet` | Omit the row |
| Generation probe returns an error | `warn`, `process unavailable: CAUSE` | `info`, `geometry=unavailable: process unavailable` |
| Live, with neither a valid reply nor a fresh sample carrying a state | `warn`, `missing or stale sample; check that cafleet launch is responsive and rerun doctor` | Check size and minimum if the sample is fresh |
| Exceptional reason | `warn`, `reason=STATE message=MESSAGE_ID source=SOURCE. RECOVERY` (§ Message delivery projection) | Check size and minimum |
| Routine `ready` | `ok`, `ready EVIDENCE` | Check size and minimum |
| Routine `held` | `info`, `held EVIDENCE` | Check size and minimum |
| Routine `unavailable` | `warn`, `unavailable EVIDENCE; resolve the reported reason (check database availability for storage_unavailable)` | Check size and minimum |

`EVIDENCE` is `reason=REASON` with ` message=MESSAGE_ID` when present in the selected evidence, ` last_uncertain=MESSAGE_ID at=TIMESTAMP` when a fresh sample records a prior uncertainty, and ` source=SOURCE`. The size check uses the fresh sample and the launch's published minimum independently of the delivery source. Without both, the geometry row is `info`, `geometry=unavailable: no fresh size and minimum`. With both, use `rows=R columns=C`. If either actual dimension is below its corresponding minimum, the status is `warn` and the detail appends ` below the BACKEND minimum MIN_ROWSxMIN_COLUMNS; Director previews shorten or hold until the pane grows`. Otherwise the status is `ok`.

###### OpenCode preset checks

Check every OpenCode mode's preset in installation order (§ Asset installation). The default choice's check is `opencode.preset`. Each other choice's check is `opencode.preset.<mode>`. After the shared `info` cases of § Extension checks, a readable preset is `ok` with its path. A missing or unreadable preset is `error`, `<path>: <cause>; run 'cafleet setup --coding-agent opencode'`.

###### Extension checks

The OpenCode extension check is read-only. An executable record is usable when it names an existing executable file. The check reads `<preset base>/plugins/cafleet.ts` and `<preset base>/plugins/cafleet.executable`.

A preset or extension check reports the first matching state:

| Check | State | Status | Detail |
|---|---|---|---|
| Every preset, extension and skills check | The backend configuration failed | `info` | `unavailable: configuration failed: <cause>` |
| Every preset, extension and skills check | The backend executable is absent from `PATH` | `info` | `unavailable: executable is absent` |
| `opencode.extension` | An embedded file's installed copy is missing, unreadable or differs | `error` | `<path>: <cause or "differs from the embedded copy">; run 'cafleet setup --coding-agent <agent>'` |
| `opencode.extension` | The executable record is missing, unreadable or names no executable file | `error` | `<record path>: <cause>; run 'cafleet setup --coding-agent <agent>'` |
| `opencode.extension` | Otherwise | `ok` | The plugin path |

#### `cafleet message` — Message Broker

##### `message send`

`cafleet message send --from-member-id ID --to-member-id ID (TEXT | --file PATH) [--json]`

Resolve the complete body, including any `--file -` stdin wait, before starting the five-second persistence budget. Apply §6.2 Messaging and emit the committed record (§ Output shapes). A storage failure before commit exits 1 with its cause. Delivery proceeds independently (§6.6 Receiving and pane input).

##### `message show`

`cafleet message show MESSAGE_ID [--json]` reads one record in any state by ID alone (§6.2 Messaging). Use `--json` for the complete body (§6.4 Text-mode projection).

#### `cafleet member` — Member Lifecycle + Pane Interaction

##### Member targeting and key delivery

For prompt and exec, first validate the line, then resolve the active member, reject a root Director target, and require a concrete pane before contacting the runner. A pending placement yields the command-specific error in § Error Messages. Keep concrete pane IDs opaque. The runner owns the pane input lock for actual write stages (§6.5 Pane input lock) and selects the submission plan, fallback or queueing (§6.9 Delivery method and interaction priority). Exit 0 establishes complete submission or queue acceptance.

##### `member create`

Register a member **and** spawn its coding-agent pane. A fleet has exactly one root Director, so the command takes no identity or override flag: it first resolves the acting Director from `fleets.director_member_id`, before registration, and uses that id for backend inheritance and spawn-prompt substitution. §6.7 Per-backend spawn argv (exact, token-by-token) specifies the child arguments.

| Argument | Required | Notes |
|---|---|---|
| `--fleet-id` | yes | The fleet the new member joins. |
| `--name` | yes | Display name; the member pane name derives from it (§6.5 Window and pane naming). Per-backend pane-title behavior: §6.7 Backend capabilities. |
| `--description` | yes | One-sentence purpose. |
| `--coding-agent` | no | A backend registry token; when omitted, the member inherits the spawning Director's placement backend. Availability failures exit 1 (below). |
| `--model` | no | Forwarded to the backend binary's own `--model` flag; opencode requires `<provider-id>/<model-id>`. Per-backend formats and create-time validation: §6.7 Model selection. |
| `--permission-mode MODE` | no | Launch-only selection from the resolved backend’s policy catalog; omission selects the backend's default mode (§6.9 Launch policy and capability registry). |
| `--effort` | no | Reasoning-effort level forwarded to the backend binary, validated per backend before any side effect (levels, forwarding forms and rejection strings: §6.7 Reasoning effort). |
| positional `PROMPT` | one of | Inline spawn prompt (backend-neutral template). |
| `--file PATH` | one of | UTF-8 spawn-prompt file (`-` = stdin) under the shared body-input and transport contract (§6.3 Text bodies (positional `TEXT` / `--file`)). |
| `--json` | no | Output as JSON |

1. Require an existing non-deleted fleet. When `--coding-agent` is omitted, resolve the active root Director's recorded backend.
2. Validate model, effort and permission mode in that order (§6.7 Model selection, §6.7 Reasoning effort and § Help text), then resolve the body (§ Text bodies).
3. Acquire the fleet layout lock within 60 seconds (§6.5 Fleet window layout). A busy lock exits 1 with the create busy error (§ Error Messages) and registers nothing. Defer termination (§6.5 Termination during pane input), start the ten-second creation deadline and retain the layout lock through `started` or compensation.
4. Read the Director placement and resolve the recorded multiplexer and its executable (§6.5 Backend selection). For the native agent, read HOME and resolve the selected config directory (§ Config-dir resolution), resolve the binary on PATH or exit 1 with `binary AGENT not found on PATH`, and for OpenCode read only the selected mode's preset (§ Asset installation) or exit 1 with its preset error (§ Error Messages).
5. Read occupancy and scanned window heights to choose a slot (§6.5 Slot selection). Probe the native version within the earlier of the creation deadline and two seconds from probe start (§6.9 Native version probe), and write any warning to stderr.
6. Read the canonical database identity, derive the default URL and validate prompt syntax and required database substitution (§ Spawn-prompt substitution). Resolve the forwarded config variable, runtime artifact paths, working directory, initial terminal size (stdin's size when interactive, otherwise 24 rows × 80 columns), then launch nonce.
7. Require a live fleet in the registration transaction, register the pending member, placement and run (§6.2 Members), then start the runner (§ Creation failure compensation).

The pane target — a column of an existing window or a new overflow window in the Director's session — and the multiplexer server come from the registry and the fleet Director's recorded placement (§6.5 Multiplexer context); each new member placement copies the Director's `mux_server`. Publication patches the pane ID, window ID and window name together (§6.9 Runner boundary and creation transaction).

###### Member environment

The native child inherits the multiplexer pane environment, overridden by any validated config-location variable from the creator. Forward only the selected backend's variable (§ Config-dir resolution), with its exact value when set. When the creator leaves it unset, supply no override. The launch descriptor and launch evidence record that override. Pass the canonical database URL as an argument in `<cafleet> --database-url sqlite:///<canonical database path> __member-run --descriptor <path>` (§6.9 Runner boundary and creation transaction).

###### Spawn-prompt substitution

`member create` renders its resolved spawn prompt body with a formatter that substitutes exactly these placeholders:

| Placeholder | Substituted value | How the spawned member sees it |
|---|---|---|
| `{fleet_id}` | The member's fleet id | `FLEET ID: <fleet_id>` |
| `{member_id}` | The member's own newly-allocated id | `YOUR MEMBER ID: <member_id>` |
| `{director_member_id}` | The fleet's root Director id | `DIRECTOR MEMBER ID: <director_member_id>` |
| `{coding_agent}` | The resolved backend's registry token | `CODING AGENT: <coding_agent>` |
| `{database_url}` | `default` when the canonical database path equals the default path (§6.3 Database selection), otherwise `sqlite:///<canonical database path>` | `DATABASE URL: <database_url>` |

The spawned member learns its identity and database from the literals rendered into its prompt; commands take every ID as a literal argument, and a member whose `DATABASE URL:` line names a URL passes `--database-url <url>` on every `cafleet` command. A prompt without `{database_url}` is accepted only for the default database; against a non-default database `member create` exits 1 before registration (§6.3 Error Messages). Besides the names above, the formatter accepts only doubled literal braces (`{{` / `}}`), not Python format specifications, conversions, or attribute/index access; an unknown placeholder or malformed brace expression exits 2 before registration (§6.3 Error Messages). The formatter reads the body left to right: `{{` and `}}` write one brace, and a single `{` opens a placeholder whose name is the exact text up to the next `}`, so `{}` and `{ fleet_id }` are unknown placeholders. The malformed `<detail>` is `unexpected '{' in placeholder name` for a `{` inside an open placeholder, `expected '}' before end of string` for a placeholder the body never closes and `single '}' encountered outside a placeholder` for a lone `}`; the first error in body order wins.

The spawn always creates the pane without stealing focus (tmux `split-window -d` / `new-window -d`, herdr `--no-focus`): the Director's pane and active window stay active (§6.5 Member pane creation). In the default output, `pane` and `window` render `(pending)` until the placement is published.

###### Creation failure compensation

Member creation validates policy and assignment, and records the installed native version (§6.9 Native version probe: a failed probe warns and creation continues), then registers a pending placement and run. The multiplexer starts a runner from a private descriptor; a `prepared` handshake precedes placement publication and `start`, and creation returns only after child spawn produces `started` within one handshake deadline. §6.9 Runner boundary and creation transaction owns descriptor cleanup and uncertain-launch compensation. Spawn-prompt placeholders are validated before registration, so a placeholder error exits 2 with nothing registered. The backend owns a newly spawned pane until the spawn returns (§6.5 Pane ownership during creation).

After registration, compensation ends with the descriptor/run/member rollback: remove the pending descriptor, then mark the run `failed` and deregister the member in one transaction. When compensation succeeds, the member is deregistered, its placement removed and the run `failed`.

| Failure point | Compensation order |
|---|---|
| Pending member/run registration | The registration transaction rolls back, leaving no new member, placement or run |
| Runtime artifact preparation or prompt rendering after registration | The descriptor/run/member rollback |
| Runner pane spawn | The backend closes a pane it already identified, then the rollback |
| After the spawn: handshake, placement publication, `start` or the started-state check | Shut down the owned runner and child when the runner already owns the run, close the created pane in its spawned window and restore that window, then the rollback |

Closing an overflow window's only pane closes that window. A new-window ordinal consumed at registration stays consumed after compensation (§6.5 Fleet window layout).

Compensation continues past a failed cleanup and uses the backend's close result as the single close attempt when the backend already tried it. A pane-creating command that never started and a confirmed backend close both resolve the pane cleanup. When a launched command leaves the pane identity unknown or a backend close fails, a retained failed run has `cleanup_state=incomplete`. Its cleanup diagnostics record the uncertainty using a fixed description and the known pane ID when available. Each added entry uses the sanitized 512-byte representation in § Diagnostic text. Creation keeps the primary cause and its exit category and appends each cleanup diagnostic on its own stderr line:

| Cleanup outcome | Appended diagnostic |
|---|---|
| Launched pane-creating command with no confirmed ID | `pane ID unknown; pane cleanup unconfirmed` |
| Backend close failure | `cleanup failed for pane <id>: <detail>` |
| Unconfirmed owned-child shutdown | Its shutdown diagnostics, or `owned child cleanup remains unconfirmed` when it reports none |
| Failed descriptor removal, run update or deregistration | Its own cause; a recorded run with remaining diagnostics keeps `cleanup_state=incomplete` |
| An internal fault aborts the launch step before it returns a result | `native launch unwound; performing owned compensation`, after the same compensation |
| Interrupted pending creation | `pending creation was interrupted` |

Once the runner reports `started` under the matching identity, creation removes the descriptor and emits its result; placement publication alone keeps the rollback armed. Output keys keep their documented order and nullability; runtime fields follow §6.3 Runtime presentation.

##### `member delete`

`cafleet member delete MEMBER_ID [--json]` reads the active member. For a concrete placement, acquire its pane input lock and hold it through cleanup. Retry contention or a changed snapshot every 50 milliseconds against one five-second deadline. Expiry exits 1 with `member ID's pane input remained busy for 5 seconds; member was not deleted.` and leaves state unchanged. Revalidate the active member, placement and run identity in an immediate transaction, and refuse the root Director with `cannot deregister the root Director; use 'cafleet fleet delete' instead`. For a pending placement, deregister and remove its placement in this transaction. This branch uses neither a pane lock nor a layout lock and sends no runner shutdown request.

For the concrete branch, resolve the fleet multiplexer. After the pane lock, acquire the fleet layout lock within 60 seconds (§6.5 Fleet window layout) and hold it through deregistration and layout restoration. Extend the deletion deadline by the layout wait duration. Expiry exits 1 with the layout busy error (§ Error Messages) and leaves the run, pane and row unchanged.

Revalidate the concrete member and run before cleanup. Request shutdown only for a non-terminal run with a live recorded owner. Require a successful reply confirming complete cleanup. A refused shutdown, a failed connection (including an owner exit before connection) or incomplete cleanup stops deletion before pane close and leaves the member registered. Report the cause. A retry checks liveness again.

For every recorded run, re-read and verify its identity, then require successful recovery within the remaining deadline (§6.9 Storage pressure and durability boundary). An unresolved owner stops deletion before pane close.

Revalidate before closing the pane. Pass the recorded `mux_window_id` and close outside a SQLite write transaction while holding both locks. After a successful close, revalidate and deregister atomically. Finalization uses the later of the operation deadline and one second after finalization begins. Follow mandatory finalization with optional restoration of the recorded window within the operation deadline (§6.5 Delete-time pane layout).

Before each irreversible step the member's placement and run identity are revalidated. Each failure below exits 1 and is the member deletion cause that `fleet delete` composes (§ `fleet delete`):

| Failure | Cause |
|---|---|
| The placement or run identity changed; `<stage>` is `before cleanup`, `before pane close` or `after pane close` | `member placement or runtime ownership changed <stage>` |
| The owned runner shutdown reports incomplete cleanup | `member <member-id> child cleanup remains unconfirmed: <diagnostics>; inspect with cafleet doctor`, with the shutdown diagnostics joined by `; ` |
| The run's identity changed before recovery | `member runtime ownership changed during cleanup` |
| Recovery ends with an outcome other than recovered | `member recovery remains incomplete; inspect with cafleet doctor` |
| The pane close fails | `pane <pane-id> could not be closed: <cause>. Verify with 'cafleet doctor'.` |
| Registry finalization fails after the close | `pane <pane-id> was closed, but deregister failed: <cause>` |

A failed optional layout restoration writes `Member <member-id> was deregistered; optional layout restoration failed: <cause>` to stderr and keeps exit 0.

Text output is three lines: `Member deleted.`, `  member_id: <member-id>` and `  pane_id:   <pane-status>` (three spaces after `pane_id:`), where `<pane-status>` is `<pane-id> (killed)` or `(pending — no pane)`.

##### `member show`

`cafleet member show MEMBER_ID [--json]` resolves the active member (`Member <member-id> not found`), then applies the live-fleet checks of § `member list` to its fleet before reading its runtime; it reads any active registry entry (root Director included), with no multiplexer requirement. The first line follows § Output shapes and § Member list output. Append the runtime line only for a recorded run. The `--json` payload is the detailed view, including `kind` (`director` / `member`, §5.4 Member kind discriminator), the placement object and the appended runtime summary (§6.3 Runtime presentation).

After its registry read, member show probes the ordinary member's runner through its control socket health request under a one-second deadline when the run's status is `running` or `degraded`, and reports the outcome in the four member-show runtime keys (§6.3 Runtime presentation). A failed probe is reported in those keys and leaves the exit status 0.

###### Message delivery projection

For either role, append `message_delivery` after `runtime` in member show's JSON. The Director's `runtime` is null. A projected exceptional state is an object with ordered keys `state,message_id,source,recovery`. Its message ID is a positive integer and its source is `live` or `sampled`. In text mode append the separate line `Message delivery: state=STATE message=MESSAGE_ID source=SOURCE. RECOVERY`. Routine or unavailable evidence yields null and omits that line.

| State | Recovery text |
|---|---|
| `accounting_pending` | `Restore write access to the original database and rerun this check. The same PTY owner retries recording automatically. Inspect cafleet message show MESSAGE_ID --json and the pane before submitting the draft or arranging a resend.` |
| `fenced` | `Inspect cafleet message show MESSAGE_ID --json and the pane or transcript. End or recover the affected runner or Director session through CAFleet to retire its reservation, then check later queued messages before arranging a resend.` |

Substitute the affected ID and append ` --database-url SHELL_WORD` to the suggested lookup for the original non-default database (§6.4 CLI diagnostic encoding). The exceptional state can remain visible after editor clearance.

For an ordinary member, use the validated runner health reply (§6.9 Input control frames and deadlines) as live evidence. For a Director, both commands use the verified binding and process checks of § Director session checks and the live probe of §6.9 Live Director delivery status. A valid live reply supplies the current state, reason and message ID. Only when the live reply is unavailable, use the validated binding's sample with source `sampled` if its observation time is at most five seconds old and at or before the current wall clock. Sample geometry and last-uncertain history remain independent of delivery source.

##### `member list`

`cafleet member list FLEET_ID [--json]` takes no identity flag. Check in order that the fleet exists, is not deleted and has an active root Director. Each failure exits 1 (§ Error Messages). List every **active** registry entry of the fleet, including its root Director. Field projection, the `window` column and absent values: §6.3 Member list output; rows and activity: §6.2 Members. Text idle values render as `Ns` / `Nm` / `Nh`. Per-member `description` and `registered_at` are on §6.3 `member show`.

##### `member prompt`

`cafleet member prompt MEMBER_ID --from-member-id DIRECTOR_ID TEXT [--json]` validates a nonblank line without CR/LF or C0/DEL controls, otherwise exits 2 with `text must be one non-empty line without control characters.`

A root Director target exits 1 with `cannot prompt the Director's own pane`. The runner's submission plan is profile delivery (§6.3 Member targeting and key delivery); success returns ordered `{member_id, pane_id, text, input_id, delivery}`.

A submitted prompt prints `Sent prompt TEXT_REPR to member NAME (PANE).`; a queued prompt prints `Queued prompt for member ID (PANE).` Both add the delivery and input lines (§6.3 Runtime presentation). `TEXT_REPR` follows §6.4 Quoted text.

A runner refusal before any byte (`rejected` at stage `zero_bytes`) prints `prompt was not dispatched to member ID: CAUSE`. Every other refusal prints `prompt delivery to member ID is STATUS`, where STATUS is `held`, `rejected` or `uncertain`, followed by `: REASON` when the runner reported a reason and ` (method=METHOD)` when a delivery method was selected, as in `prompt delivery to member 7 is held: input requires live proven-zero revalidation`. These exit 1 without a success record, followed by their context line (§6.3 Error Messages).

A prompt whose staged write stops or whose submission is not confirmed records `uncertain` and exits 1 with its recorded cause, method and input ID (§6.3 Runtime presentation). Prompt input requires a deliberate retry. Oversized input without safe framing is refused before reservation or bytes; a queued refusal settles `not_submitted/plain_limit_exceeded` and publishes its result (§6.9 Measured submission plans and settle intervals). Insufficient immediate-attempt budget accepts a zero-byte queue entry with reason `delivery_budget_exhausted`. On a verified-composer run, a literal that does not fit the live composer with headroom queues with zero bytes and reason `composer_too_small`, and one whose screen selects no single composer rule queues with `composer_geometry_unavailable`; the runner drains either once the literal fits (§6.9 Composer geometry and fit).

##### `member exec`

`cafleet member exec MEMBER_ID --from-member-id DIRECTOR_ID COMMAND [--json]` or `cafleet member exec MEMBER_ID --from-member-id DIRECTOR_ID --file PATH [--json]`. Read the source under § Text bodies. From file or stdin, remove one terminal CRLF if present, otherwise one terminal LF if present. Preserve the entire inline argument.

Require a nonblank line without CR/LF, NUL or other C0/DEL controls, including tabs. Invalid input exits 2 before pane I/O with `command must be one non-empty line without control characters.` A multiline task supplies a one-line explicit script invocation.

Resolve an active ordinary member and concrete placement. The runner submits literal `! ` plus the command, with the native-exec plan as its submission plan (§6.3 Member targeting and key delivery). The backend owns working directory, environment, permissions, output and exit rendering.

Ordered JSON is:

```json
{"member_id":42,"pane_id":"w1:p2","coding_agent":"codex","command":"printf example","dispatched":true,"input_id":17,"delivery":{"status":"submitted","method":"profile","reason":null}}
```

`dispatched` is `true` for `submitted` and `false` for `queued`. Text: `Dispatched native command to member ID (PANE). Inspect the pane for its result.` for a submission, or `Queued native command for member ID (PANE).` for queue acceptance, each followed by the delivery and input lines (§6.3 Runtime presentation).

| Condition | Error body (exit 1) |
|---|---|
| Root Director | `cannot exec in the Director's own pane` |
| Runner refusal before any byte (`rejected` at stage `zero_bytes`) | `native command was not dispatched to member ID: CAUSE` |
| Every other refusal: held, rejected after typing began, or uncertain | `native command delivery to member ID is STATUS`, with `: REASON` and ` (method=METHOD)` as for `member prompt` |

Apply the same runner delivery gates, queuing and uncertainty rules as for `member prompt`, measuring the command with its `! ` prefix.

For verified prompt and exec, the runner compares the exact staged bytes as rendered before pressing Enter. A required trailing-space suffix with indeterminate evidence records `uncertain/composer_unreadable` before the key (§6.9 Composer-text extraction). Inspect the receipt and pane before retrying. `member show MEMBER_ID --json` exposes the companion classification (§6.9 Composer diagnostics).

The first text-writing call can partially type even if it fails. Failure after Enter may mean execution began. A wrapped operation durably records its operation key, payload digest and submission state; the receipt contains no command text. The Director authorizes native input under its host rules; visibility establishes no second member-tool permission check.

##### `member press`

`cafleet member press MEMBER_ID --from-member-id DIRECTOR_ID KEY... [--json]` requests only the specified ordered keys. Require a positive signed 64-bit member ID and one through 64 keys, each at most 32 UTF-8 bytes, using the common key grammar and backend mappings (§6.5 Explicit key dispatch). Preserve literal character case and render named keys canonically. Validate the complete vector before any backend probe or writing invocation.

Use the ordinary `--` option separator before literal punctuation that could be read as an option; put `--json` before that separator. For example, `cafleet member press 42 --from-member-id 1 -- '-' '+' ';'` requests three keys. It supplies no Escape prelude, Enter suffix, prompt text or shell-command submission.

After the schema and Director guards, resolve the active member, then the fleet's recorded multiplexer and executable. Refuse the root Director, then a pending placement. Defer termination, acquire the pane input lock, validate the selected live context and revalidate the recorded placement. Dispatch the explicit keys within the original budget (§6.5 Explicit key dispatch). The runner receives the request through the outer pane as manual native input (§6.9 Explicit manual key input). Success means backend acknowledgment of this ordered request.

Exit 0 prints compact ordered JSON when `--json` is selected:

```json
{"member_id":42,"pane_id":"%5","keys":["Ctrl+a",";"],"status":"acknowledged"}
```

Otherwise print `Acknowledged keys KEYS_JSON for member ID (PANE).`, where `KEYS_JSON` is the compact JSON array of canonical keys. Both modes end with one newline. The result carries no native-byte count, delivered-prefix count or permission receipt.

Missing/extra positional arguments and a nonpositive/malformed member ID are parse errors (§6.3 Error Messages); key validation uses these bodies, with one-based `N` and JSON-quoted invalid input:

| Condition | Error body (exit 2) |
|---|---|
| Key count outside the domain | `press requires between 1 and 64 keys` |
| A key exceeds its UTF-8 bound | `press key at position N exceeds 32 UTF-8 bytes` |
| A key is outside the common grammar | `invalid press key at position N: JSON_QUOTED_TOKEN` |

Operational failures exit 1 with empty stdout, including under `--json`. Retain the original typed cause and any cleanup diagnostics, then append the effect diagnostic below on its own stderr line.

| Observed boundary | Effect diagnostic |
|---|---|
| Before any writing process starts, including a failed metadata probe | `keys were not dispatched to member ID.` |
| A writing process starts and fails, times out or returns an unreadable acknowledgment | `key delivery to member ID is uncertain; any prefix may have been handled. Inspect the pane before an explicit retry.` |

| Local refusal | Primary error body |
|---|---|
| Root Director target | `cannot press keys in the Director's own pane` |
| Input lock remains busy | `member ID's pane input remained busy` |
| Revalidated target changes | `member ID placement changed before key dispatch` |
| Selected live context differs from placement | `press target context does not match the recorded placement` |

A missing member or placement, a pending pane (§6.3 Error Messages) and a native process error report their own primary diagnostic. Binary-not-found, not-started and prelaunch expiration have zero writing invocations. No started failure, including a pane-gone response, is retried automatically. Request-bound permission decisions retain the separate `permission respond` contract and host authorization.

##### `member capture`

`cafleet member capture MEMBER_ID [--lines N] [--ansi] [--json]`

- `--lines`: Number of trailing lines to capture (default: **20**). Parsing accepts any 64-bit signed integer; §6.5 Capture windowing rejects a value below 1. Every failure of the capture call, that rejection included, exits 1 as `capture failed: <cause>`; an earlier failure to resolve the fleet's multiplexer, such as `tmux binary not found on PATH`, keeps its own text and precedes the `--lines` check.
- `--ansi`: Preserve ANSI escapes in the raw capture. The default strips ANSI escapes and cleans carriage-return redraws.

Resolve the active member, including a root Director, then require a concrete pane (§ Error Messages). Resolve the fleet's multiplexer before calling capture (§6.5 Capture windowing). Render the result per § Output shapes.

JSON stamps `captured_at` from the local UTC clock at the capture read boundary and sets `content_sha256` to the lowercase SHA-256 hex of the exact emitted `content`'s UTF-8 bytes, including Unicode and empty captures: the ANSI-stripped, carriage-return-defragmented string by default, or the ANSI-preserving string with `--ansi`, with no later normalization. Capture content is never stored in SQLite. Text capture prints content without adding a newline.

#### Runtime presentation

Member create and member show append `runtime` to their ordered `member_id,name,registered_at,placement` and `member_id,name,description,status,registered_at,kind,placement` keys respectively. Member creation records the member's run in its registration transaction, so every ordinary member it creates has a recorded run. `runtime` is `null` for the root Director and for an ordinary member without a recorded run, whose text output then has no runtime line. The runtime object has ordered keys `run_id,resolved_mode,status,owner_epoch,last_health_at,coverage,current_interaction_id,unresolved_input_ids,owner_kind,owner_pid,owner_start_identity,runner_pid,runner_start_identity,child_pid,child_start_identity`, preserving stored nullability. `unresolved_input_ids` lists, in input-ID order, the run's `in_progress`, `accepted` and `uncertain` inputs and its `ready` inputs carrying deferred metadata: `in_progress` and `uncertain` inputs need Director reconciliation, an accepted input needs none and stays listed until a settlement records its disposition, and a deferred ready input stays listed while the runner owns it in its queue. These registry fields make no live-health claim; member show's probe keys below do.

Member create and event show use that runtime object. Member list uses its roster projection (§ Member list output). Member show appends four keys after `child_start_identity`:

| Key | Value |
|---|---|
| `observation_probe` | `skipped` (the run's status is neither `running` nor `degraded`), `answered` or `failed` |
| `observation` | The runner's observation health with ordered keys `visibility,eligibility,degraded,diagnostic,writer_diagnostic,pending_count,gap_count,gap_open_since,geometry`; null when skipped, failed, or answered by a runner whose child has not started |
| `observation_error` | The probe failure's message when `failed`, otherwise null: `member runtime: <cause>` when the runner's runtime path is missing; every other probe failure's text is implementation-defined |
| `diagnostics` | The run's latest 5 `member_runner_diagnostics` rows (§6.9 Storage pressure and durability boundary), newest `last_at` then `diagnostic_id` first, each ordered `source,message,first_at,last_at,count` |

`visibility` is `visible`, `obscured`, `not_visible` or `unknown`. `eligibility` is the string `composer_empty` or `hold:<reason>`, where `<reason>` is `candidate`, `interaction`, `unknown`, `geometry`, `observer_unavailable` or `gap`; doctor member rows use the same rendering. `hold:geometry` is an unrecognized screen on a pane below the backend's minimum size (§6.9 Composer geometry and fit). `geometry` is null when the run's backend has no composer geometry, and otherwise has ordered keys `rows,columns,min_rows,min_columns,below_minimum`: the live PTY size, the backend minimums and `rows < min_rows || columns < min_columns`, a health reply contradicting which is a failed probe. `below_minimum` follows the live size, so it clears when the pane grows. `degraded` is a boolean, and `diagnostic` is the observation failure code, `sink_unavailable` while the event writer is degraded, or null; it is non-null whenever `degraded`, and a health reply that is `degraded` without it is a failed probe. `writer_diagnostic` is the event writer's sanitized failure text, non-null only when `degraded`, and `gap_open_since` is the RFC 3339 start of a pending observation gap, non-null only with `hold:gap` and `degraded`. A gap recorded after the native child exits has no pending start, so it reports `hold:gap`, `degraded` and a null `gap_open_since`. `pending_count` and `gap_count` are the runner's uncommitted-transition and observation-gap counters.

For a recorded run, `member create` and `member show` follow the first line (§ Output shapes, § Member list output) with `Runtime: run=RUN_ID mode=MODE status=STATUS coverage=COVERAGE`. Member show's line appends ` observation=STATE`, followed by ` degraded` when the observation is degraded:

| Probe outcome | `STATE` |
|---|---|
| `answered` with an observation | The eligibility rendering |
| `answered` without one | `pending` |
| `failed` | `unavailable` |
| `skipped` | `-` |

When `geometry.below_minimum` is true, the line then appends ` geometry=ROWSxCOLUMNS below_minimum`. For example, `Runtime: run=37 mode=auto status=running coverage=tested observation=hold:gap degraded` and `Runtime: run=38 mode=auto status=running coverage=tested observation=composer_empty geometry=9x80 below_minimum`. `event show` uses the runtime object and line without the member-show additions. Prompt/exec JSON appends `delivery` after `input_id` (§6.9 Delivery reporting). Their text output appends `Delivery: status=STATUS method=METHOD reason=REASON`, using `-` for a missing method or reason, then `Input: INPUT_ID` when a durable ID exists. The `Sent prompt …` and `Dispatched native command …` lines print only for actual submissions; a fallback submission always prints `method=fallback` with reason `submission_plan_unavailable`, and a queued result names `interaction_open`, `interaction_candidate`, `composer_busy`, `composer_too_small`, `composer_geometry_unavailable`, `earlier_input` or `delivery_budget_exhausted` and adds, after its `Input:` line, the line `The member's runner will retry it after the blocking work ends; run cafleet input show INPUT_ID --json for its result.` A prompt/exec uncertain error exits 1, names the receipt's recorded `stop_cause` and the selected method, as in `native command delivery to member 110 is uncertain: write_failed (method=profile)` (with no recorded cause, `… is uncertain (method=profile)`), and its context line carries the known receipt identity; run/interaction context accompanies held/rejected input.

#### Runtime event and input commands

`cafleet event show EVENT_ID [--json]` returns ordered `event,notification_state,message_id,archive_reason,run,interaction`. `input_delivery_result` and `input_delivery_stalled` expose their complete receipt/recovery fields (§6.9 Input delivery result event; §6.9 Input delivery stalled event). The event is the complete runtime payload (§6.9 Persistence, notification and read interfaces), run is the current runtime summary, and nullable interaction contains the stored interaction fields in the interaction field order below. Text is `Event: EVENT_ID run=RUN_ID seq=EVENT_SEQ kind=KIND notification=STATE message=MESSAGE_ID` followed by the runtime summary line and `Interaction: INTERACTION_ID classification=CLASS closed_at=TIMESTAMP close_reason=REASON` when linked.

`cafleet input show INPUT_ID [--json]` and `cafleet input reconcile INPUT_ID --from-member-id DIRECTOR_ID --disposition DISPOSITION --evidence-ref REFERENCE [--json]` return `{input}` with the durable row ordered `input_id,run_id,operation_key,kind,payload_digest,state,created_at,updated_at,disposition,evidence_ref,delivery,deferred_at,defer_reason,stop_cause`. `delivery` follows §6.9 Delivery reporting. `deferred_at` and `defer_reason` are null together unless the runner queued the input. `stop_cause` is the cause the runner recorded when the input stopped as `uncertain` (§6.9 Stop cause), retained through settlement, or null when no cause was recorded. Text is `Input: INPUT_ID run=RUN_ID kind=KIND state=STATE disposition=DISPOSITION`.

Reconciliation is Director-owned. CLI disposition tokens are `submitted`, `not-submitted` and `abandoned-uncertain`, persisted with underscores as defined by the receipt contract (§6.9 Durable input receipts and settlement). Require a nonempty evidence reference. A settled ordinary receipt with the same disposition returns its original row and evidence reference before live work; a conflicting disposition fails unchanged. Settlement sends no input and establishes no native command result. One original five-second budget covers the pane wait, current-owner synchronization, supplied-connection SQL and socket exchange. Owner synchronization and CAS settlement follow §6.9 Durable input receipts and settlement; uncertainty persists while the owner is unreachable or an active writer cannot be ruled out.

All event/input IDs are positive database-assigned integers; malformed IDs/options fail with usage exit 2. Missing rows fail with `Event <event-id> not found` and `Input <input-id> not found`, exit 1. `event show` re-derives the event payload at read time and refuses any difference from the stored `payload_json` with `invalid stored value for payload_json: stored payload does not match its event`, exit 1. Values compare as JSON values, so timestamps compare as their exact text. The re-derived fields and their sources:

| Field | Source |
|---|---|
| `event_id`, `event_seq`, `kind`, `interaction_id`, `observed_at` | The event row |
| `run_id`, `member_id`, `fleet_id`, `director_member_id` | The event's run |
| `classification` | The linked interaction, or null |
| `source`, `decision_outcome` | Derived from `kind`; `decision_outcome` is `unknown` |
| `evidence`, `close_reason` and a lifecycle `cause` | The stored payload itself, `evidence` checked only for its shape, digest and the run's `backend` |
| `input_id`, `stage`, `delivery`, `blocked_by_input_id`, `waiting_since` and a delivery `cause` | The published delivery records of an `input_delivery_result` or `input_delivery_stalled` event |
| `director_action` | The delivery records for those two kinds, otherwise rebuilt from the run, kind, classification, event and interaction. The argv database URL pair is derived from the run's recorded database identity (§6.9 Persistence, notification and read interfaces) |

Invalid stored values fail at the read boundary (§8). Event and input text render `-` for an unavailable optional value. Interaction fields are ordered `interaction_id,run_id,episode_seq,classification,evidence_digest,opened_at,evidence_json,closed_at,close_reason`.

#### Permission commands

`cafleet permission inspect INTERACTION_ID --event-id EVENT_ID --from-member-id DIRECTOR_ID [--json]` reads the current request through its pinned runner. Require positive IDs, then an existing interaction (an unknown `INTERACTION_ID` is reported as not found before any event, run or database-identity check), then an active ordinary target, pinned active Director and live fleet; verify the event/message association and interaction ownership under the member's pane-input lock (§6.5 Pane input lock). One original five-second deadline, clipped to any inherited SQL bound, covers locking, current observation/manual progress, database work and the control exchange. Inspection sends zero programmatic child bytes and creates no receipt, audit or claim. Unknown answer capability is an inspection result; stale ownership or an unavailable owner is an operational error.

The inspection JSON is `{request}`. Its object has ordered keys:

```text
event_id,message_id,member_id,fleet_id,director_member_id,run_id,owner_epoch,interaction_id,episode_seq,classification,visibility,backend,native_version,answer_rule_id,answer_capability,capability_reason,supported_decisions,supported_choices,request_token,output_seq,evidence,missing_evidence
```

IDs, epoch and episode are positive integers. `output_seq` is an unsigned integer. `message_id` is the verified inbox message ID. `classification` is the current interactive class or null. `visibility` is `visible`, `obscured`, `not_visible` or `unknown`. `native_version` is null when unavailable. `answer_rule_id` is the common rule of all supported plans, or null when their rules differ or there are no supported plans. Validate a present rule as nonblank and at most 256 bytes. Respond resolves the chosen plan internally. The reply and evidence carry the run's backend and native version. `answer_capability` is `tested` or `unknown`. A tested inspection requires a visible permission request with a nonempty decision set or a visible question with a nonempty choice set, a token, and null `capability_reason`. An unknown capability carries a bounded explanation.

| Field | Permission request | Question |
|---|---|---|
| `supported_decisions` | The currently tested subset of `allow,deny`, in that order | `[]` |
| `supported_choices` | `[]` | One `{choice_id,label,scope}` object (keys in that order) per tested choice plan, in the rule's choice order; `label` is the extracted choice label and `scope` the declared choice scope (`single_request` or `persistent`) |
| `missing_evidence` | The missing public facts below | `[]`; the operation-centred facts do not apply to a question |

A blocked or unsupported request returns empty arrays and a null token. A question without a tested choice plan, such as a question of another backend or one whose rule declares no answer, returns `answer_capability=unknown` with `capability_reason` `question has no tested answer`.

`request_token` is a nullable random lowercase 64-hex value issued by the current runner, bound to the request and invalidated under the response contract (§6.9 Request-bound permission responses). `evidence` is the request's current metadata evidence object (§6.9 Persistence, notification and read interfaces). For a permission request, `missing_evidence` is `operation,arguments,cwd,environment,targets,effects,choice_scope`: metadata evidence carries none of these facts, even with a valid token and a proved private `single_request` plan. The Director obtains necessary missing facts through authorized current capture/routed evidence before deciding. Token identity and private plan eligibility are independent of public evidence completeness and authorization. The token binds the full immutable decision-to-plan or choice-to-plan set, including each rule and stage identity; a null common-rule field grants no authority to select a replacement plan.

Inspection text is:

```text
Permission: interaction=INTERACTION_ID event=EVENT_ID member=MEMBER_ID run=RUN_ID epoch=EPOCH visibility=VISIBILITY answers=ANSWERS
Request: token=TOKEN output_seq=SEQUENCE rule=ANSWER_RULE
```

`ANSWERS` joins with commas the supported decisions of a permission request or the supported choice ids of a question; unavailable values and an empty set render as `-`. Append `Capability: REASON` when nonnull and `Missing evidence: FIELDS` (comma-joined) when the array is nonempty. Text includes no raw screen content.

`respond` requires this complete request snapshot and decision provenance:

```text
cafleet permission respond INTERACTION_ID --event-id EVENT_ID --from-member-id DIRECTOR_ID --expected-run-id RUN_ID --expected-owner-epoch EPOCH --request-token TOKEN (--decision allow|deny | --choice CHOICE_ID) [--json]
```

Exactly one of `--decision` (for a permission request) and `--choice` (for a question) is required. `CHOICE_ID` is 1–64 bytes of lowercase hyphen-separated words (`^[a-z0-9]+(?:-[a-z0-9]+)*$`). Require positive IDs/epoch and the token's exact hex form; enum and shape errors exit 2 before lock or byte effects. Resolve Director mode from current host evidence independently of member launch policy and obtain user permission in other or unknown modes. Native and managed rules still authorize running the command.

The response JSON is `{response}`, with ordered keys:

```text
status,member_id,run_id,owner_epoch,interaction_id,event_id,decision,choice,stage,output_seq,reason
```

`status` is `accepted`, `held`, `rejected` or `uncertain`. Decision and choice retain their command values; exactly one of them is non-null. `stage` is `zero_bytes`, `partial`, `submitted` or `unknown`: accepted has `submitted`, held/rejected `zero_bytes`, and uncertainty the observed partial/submitted stage or `unknown`. `output_seq` is an unsigned integer, null when no current sequence can be established. `reason` is a bounded explanation. An accepted reply may use null. Every held, rejected or uncertain reply gives a nonblank reason. An uncertain reply reports its stop cause (§6.9 Stop cause), or `manual_input` when keyboard or pointer input, or failed manual-input accounting, revoked the answer's authority after a written stage.

The runner tracks one answer per episode in memory (§6.9 One answer per episode). Failures can produce sanitized diagnostics. Only prompt and exec create durable receipts for `input show` and `input reconcile`.

Response text is:

```text
Permission response: interaction=INTERACTION_ID run=RUN_ID decision=DECISION choice=CHOICE status=STATUS stage=STAGE output_seq=SEQUENCE
```

Render null values as `-` and append `Reason: REASON` when nonnull. Accepted means answer-key submission, independently of native approval and execution.

Exit 0 means accepted submission. A structured held/rejected/uncertain reply prints the response in the selected text/JSON form and exits 1 (§6.3 Error Messages), with stderr `Error: permission response STATUS for interaction INTERACTION_ID: REASON`. Pre-reply operational failures retain their ordinary error category and include known run/interaction context; usage failures exit 2.

An attempt against a blocked current request fails before any byte. It exits 1 with the primary stderr line `Error: runner control: permission request is blocked: REASON`, followed by its context line (§6.3 Error Messages). Respond checks the blocker at admission, after its admission drain, and again before each answer stage. `REASON` is the bounded explanation `permission inspect` returns as `capability_reason` for that state:

| Reason | Blocking state |
|---|---|
| `permission input is fenced` | Programmatic input is fenced for shutdown, ownership loss or recovery. |
| `manual input accounting failed` | The runner could not account for actual manual input. |
| `observation degraded: CODE` | The observer recorded a gap or degradation with diagnostic `CODE`. |
| `observation transitions pending` | Observed transitions await persistence. |
| `observation update pending` | A retained transition or draft has not completed. |
| `observation incomplete` | Child output was read but its observation has not completed. |
| `terminal input interrupted` | A terminal read was interrupted during the drain. |
| `outer terminal closed` | The outer terminal reached end of input. |
| `native output closed` | The native child's output reached end of file. |
| `terminal output still arriving` | The drain's bounded rounds ended before human and child input were quiet. |
| `terminal reply pending` | An outer-terminal reply prefix awaits completion within its 100 ms classification bound. |
| `permission request is not visible` | The request is obscured, closed or not observed as visible. |
| `permission request is not the current interaction` | Input eligibility is not held for the current permission interaction. |

An answer of the wrong kind for the current interaction, a choice without a tested plan, or a second answer for the episode returns a structured `rejected` response with `zero_bytes` stage and exit 1, before any byte:

| Condition | `reason` |
|---|---|
| `--choice` on an interaction that is not a question | `choice answers apply only to question interactions` |
| `--decision` on a question | `decision answers apply only to permission requests` |
| `--choice` naming no tested plan of the current question | `choice CHOICE_ID has no tested answer for this question` |
| An answer was already written for this episode | `an answer was already sent for this episode` |

For a decision, the runner sends only a tested single-request choice. For a question, it sends only a tested declared dismissal choice. Apply §6.9 Request-bound permission responses for validation, write order and episode state. Unknown capability preserves manual native input.

#### Error Messages

Use §6.4 CLI diagnostic encoding for error streams and prefixes. Input errors use the documented usage/application category. See the action rules for dispatch, input-lock, compatibility and deletion failures.

| Command | Situation | Error message | Exit |
|---|---|---|---|
| (any surface resolving a config dir) | A set config-path variable holds a non-absolute value (empty string and relative paths included); `doctor` reports it as the agent's configuration check instead | §6.3 Config-dir resolution validation | 1 |
| (any surface resolving a config dir) | A set config-path variable or `HOME` holds a value that is not valid UTF-8 (§6.3 Config-dir resolution) | `Error: <VAR> is not valid UTF-8` | 1 |
| (guarded commands except `setup` and `doctor`) | Missing or empty database, subject to the default absence outcome in §6.3 `launch` | `Error: no cafleet database; run 'cafleet setup'` | 1 |
| (guarded commands except `doctor`) | Incompatible database (§6.3 Schema-version guard) | `Error: database format is incompatible at 'PATH'; choose an empty database path and run 'cafleet setup'.` | 1 |
| (commands deriving the default database, including to build or re-validate a runtime event with a Director action) | `HOME` is unset, or not valid UTF-8 (§6.3 Database selection) | `Error: HOME is not set; cannot derive the default database path`, `Error: HOME is not valid UTF-8; cannot derive the default database path` | 1 |
| (any command with a database) | The URL lacks the `sqlite:///` prefix (§6.3 Database selection) | `Error: database URL must use the sqlite scheme (sqlite:///<path>); got '<url>'` | 1 |
| (any command with a database) | The URL's path is empty or `:memory:` (§6.3 Database selection) | `Error: database URL has no file path` | 1 |
| (any command with a database) | The database path's existence cannot be checked, the file cannot be opened, or its connection settings fail (§6.3 Schema-version guard) | `Error: cannot inspect database at '<path>': <io error>`, `Error: failed to open database at '<path>': <cause>`, `Error: failed to apply connection PRAGMAs: <cause>` | 1 |
| (any command with a database) | Any other SQLite failure | `Error: database error: <cause>` | 1 |
| (any command with an operation deadline) | A bounded database scope or step starts after its operation deadline passed, for example `fleet delete` before its final commit after slow member ends | `Error: operation exceeded its deadline` | 1 |
| (any command with a database) | Restoring the connection's busy handler after a bounded wait fails | `Error: restoring database wait failed: <cause>` | 1 |
| `setup` | A missing parent directory of the database path cannot be created (§6.3 `cafleet setup`) | `Error: cannot create <dir>: <io error>` | 1 |
| `setup` | Initializing the schema fails (§6.3 `cafleet setup`) | `Error: database initialization failed: <cause>` | 1 |
| `setup` | The operating system cannot report the running executable's path for an extension's executable record (§6.3 Asset installation) | `failed to install extension into <record>: cannot resolve the running cafleet: <io error>`, `<record>` being the executable record path | 1 |
| (any command with output) | The stdout writer reports a broken pipe (§6.4 CLI diagnostic encoding) | No diagnostic for the pipe itself | The command's own result |
| (any command with output) | The stdout writer reports any other error | `Error: failed to write output: <cause>` | 1 |
| `doctor` | Any check has status `error` and the stdout writer reports success or a broken pipe | `Error: doctor found errors` | 1 |
| `input reconcile` | The pinned input has no recorded placement (a deregistered member; a deleted fleet's input fails the Director-only guard first), so no live runner can synchronize the receipt; the receipt stays uncertain (§6.9 Durable input receipts and settlement) | `Error: receipt reconciliation requires the member's live runner; the input stays uncertain` | 1 |
| (runner queue housekeeping) | A queued receipt is no longer `ready`; the runner fences ordinary input (§6.9 Queue housekeeping) | `queued input INPUT_ID changed to STATE outside the runner queue` | — |
| `member prompt` / `member exec` | Above the plain-input limit and backend framing is `plain`; CAUSE in the command's pre-write error | `the input is N UNIT, above the BACKEND plain-input limit of MAX UNIT, and the BACKEND profile has no bracketed-paste delivery` | 1 |
| `member prompt` / `member exec` | Above the plain-input limit and backend framing is `bracketed_paste`, but mode 2004 is off; CAUSE in the pre-write error | `the input is N UNIT, above the BACKEND plain-input limit of MAX UNIT, and the native CLI has not enabled bracketed paste` | 1 |
| `fleet create` | Missing or unverifiable live launch or recorded pane before naming | §6.3 `fleet create` | 1 |
| `member create` | A non-default database and a spawn prompt without `{database_url}`, before registration (§6.3 Spawn-prompt substitution) | `Error: the fleet database is not the default; the spawn prompt must include {database_url} so the member passes --database-url` | 1 |
| `fleet create` | Director window naming, exact name read-back or pane-context verification fails; active uncommitted registration rolls back (§6.5 Backend operations) | The cause and attempted target diagnostics of § `fleet create` | 1 |
| `fleet create` | Registration or commit fails after naming is attempted | The registration cause, attempted target diagnostics and transaction-resolution outcome of § `fleet create`; rollback failures accompany the original error | 1 |
| `member create` | The fleet layout lock stays busy for the layout lock wait (60 s); nothing is registered (§6.5 Fleet window layout) | `Error: fleet <fleet-id> pane layout remained busy for 60 seconds; member was not created.` | 1 |
| `member delete` | The fleet layout lock stays busy for the layout lock wait (60 s); the run, pane and row are unchanged | `Error: fleet <fleet-id> pane layout remained busy for 60 seconds; member was not deleted.` | 1 |
| `fleet delete` | The fleet layout lock stays busy for the layout lock wait (60 s); every member is unchanged | `Error: fleet <fleet-id> pane layout remained busy for 60 seconds; fleet was not deleted.` | 1 |
| `member create` | An overflow window's height read fails or is unparsable; `<cause>` is the multiplexer error with its lines joined by `; `, so the error stays one line; nothing is registered (§6.5 Fleet window layout) | `Error: window <window-name> (ordinal <ordinal>) of fleet <fleet-id> cannot be read: <cause>. Its active members <member-ids> may have lost their panes; run 'cafleet member delete MEMBER_ID' for each, then retry.` | 1 |
| `member create` | The conditional `last_window_ordinal` update changes a row count other than 1; the registration transaction rolls back (§6.2 Members) | `Error: fleet <fleet-id> window ordinal changed under the layout lock` | 1 |
| `member create` | The tmux `new-window` reply is malformed; the cleanup diagnostic follows (§6.5 Member pane creation) | `Error: runner pane spawn failed: unexpected tmux new-window output: <quoted>` | 1 |
| `member create` | The herdr `tab create` reply lacks `result.root_pane.pane_id` or `result.tab.tab_id`; the cleanup diagnostic follows | `Error: runner pane spawn failed: herdr tab create missing '<key>' field` | 1 |
| `member create` | The herdr `tab create` reply has an empty or whitespace-only root pane ID; the cleanup diagnostic follows | `Error: runner pane spawn failed: herdr tab create returned an empty pane ID` | 1 |
| `member create` | A herdr re-parenting move failed; a stderr diagnostic while the spawn continues (§6.5 herdr re-parenting) | `layout re-parenting incomplete: <cause>` | The command's own result |
| `setup` | An extension file or its executable record cannot be installed (§6.3 Asset installation) | `failed to install extension into <target>: <error>` | 1 |
| `member create` | The selected OpenCode preset is missing or unreadable before registration or multiplexer effects. `<preset>` is its resolved path (§ Asset installation) and `<cause>` is the read error | `Error: cannot read opencode agent preset at <preset>: <cause>; run 'cafleet setup --coding-agent opencode' first` | 1 |
| (any command-line argument) | A missing positional subject id (missing-required-argument error naming the positional); a non-integer id or a `permission respond` `--choice` outside the choice-id shape (invalid-value error); neither or both of the positional body and `--file` (`message send` / `member create`) or of `--decision` and `--choice` (`permission respond`) (argument-group error). `permission respond` errors precede lock or byte effects | A parse error — an unknown subcommand or option, a missing required argument, an invalid value, or conflicting arguments — writes to stderr, leaves stdout empty and exits 2 before any command body runs. Its first line begins with `error: ` (lowercase, distinguishing it from the `Error: ` prefix of application errors). It names the offending argument: a missing required argument by its placeholder (for example `<MEMBER_ID>`), an invalid value by the argument and the rejected value, a fixed-value option additionally by its accepted values, and a conflict by both arguments. The rest of its wording is implementation-defined (§ CLI parse rules). | 2 |
| `fleet show` / `fleet delete` / `member list` / `member create` | Unknown fleet ID; for `member create`, raised by the first fleet check, after the schema-version guard and before Director resolution | `Error: fleet '<fleet-id>' not found.` | 1 |
| `member create` / `member list` / `member show` / `message send` | The fleet is soft-deleted | `Error: fleet <fleet-id> is deleted` | 1 |
| `member create` / `member list` / `member show` / `message send` | The live-fleet guard: the fleet's root Director is not an active member | `Error: fleet <fleet-id>'s root Director (member <id>) is not active.` | 1 |
| `member list` | An activity timestamp does not parse; the lexicographic maximum is chosen first | `Error: invalid stored value for messages.created_at: <value>` | 1 |
| `setup` | `HOME` is unset when setup reads it after database preparation (§6.3 Config-dir resolution) | `Error: HOME is not set` | 1 |
| `event show` / `input show` / `input reconcile` | An unknown event or input ID | `Error: Event <event-id> not found`, `Error: Input <input-id> not found` | 1 |
| `member delete` | Against the root Director's id | `Error: cannot deregister the root Director; use 'cafleet fleet delete' instead` | 1 |
| `message show` | An unknown `MESSAGE_ID` | `Error: Message <message-id> not found` | 1 |
| `message send` | The sender is unknown or inactive | `Error: Sender member not found or not active: <from-member-id>` | 1 |
| `message send` | The recipient is unknown or inactive | `Error: Destination member not found: <to-member-id>` | 1 |
| `message send` | Sender and recipient in different fleets | `Error: members <from-member-id> and <to-member-id> are not in the same fleet.` | 1 |
| `member capture` | The capture operation fails, a `--lines` value below 1 included (§6.3 `member capture`) | `Error: capture failed: <cause>` | 1 |
| `member create` | The operating system's random source fails while generating the launch nonce | `Error: launch nonce unavailable: <io error>` | 1 |
| `member prompt` / `member exec` | The operating system's random source fails while generating the input operation key | `Error: cannot generate input operation key: <io error>` | 1 |
| `member delete` / `fleet delete` | A member deletion step fails (§6.3 `member delete`) | The member deletion cause of § `member delete`; `fleet delete` composes it per § `fleet delete` | 1 |
| `member delete` / `fleet delete` | The member's run row is missing when recovery reads it | `Error: member <member-id> has no recorded run` | 1 |
| `member capture` / `member prompt` / `member exec` / `member press` | The member has a pending placement | <code>Error: member &lt;id&gt; has no pane yet (pending placement) — nothing to &lt;capture&#124;prompt&#124;exec&#124;press&gt;.</code> | 1 |
| `member show` / `prompt` / `exec` / `capture` / `delete` / `press` | An unknown or inactive target member id; `member press` appends `keys were not dispatched to member <id>.` | `Error: Member <member-id> not found` | 1 |
| `message send` / `member create` | A blank positional body (§ Text bodies) | `Error: text may not be empty.` | 2 |
| `message send` / `member create` | `--file <path>` to a blank file, zero bytes included | `Error: --file <path>: file is empty.` | 1 |
| `message send` / `member create` | `--file -` with blank stdin | `Error: --file -: stdin is empty.` | 1 |
| `message send` / `member create` / `member exec` | `--file <path>` to a non-existent path or a directory | `Error: --file <path>: file does not exist or is not a regular file. (<io error>)` | 1 |
| `message send` / `member create` / `member exec` | `--file <path>` that cannot be read for any other reason | `Error: --file <path>: file is not readable. (<io error>)` | 1 |
| `message send` / `member create` / `member exec` | `--file <path>` to a file containing invalid UTF-8 | `Error: --file <path>: file is not valid UTF-8.` | 1 |
| `message send` / `member create` / `member exec` | Reading stdin for `--file -` fails | `Error: --file -: <io error>` | 1 |
| `message send` / `member create` / `member exec` | `--file -` stdin is not valid UTF-8 | `Error: --file -: file is not valid UTF-8.` | 1 |
| `member create` | A `--model` or `--effort` value the selected backend rejects, before any side effect | §6.7 *Model selection* and *Reasoning effort* | 2 |
| `member create` | An unknown `{placeholder}` in the prompt, before registration | `Error: Unknown placeholder '<name>' in custom prompt. Supported placeholders: {fleet_id}, {member_id}, {director_member_id}, {coding_agent}, {database_url}. Double literal braces ({{, }}) to keep them as text.` | 2 |
| `member create` | A malformed brace expression in the prompt, before registration | `Error: Malformed custom prompt: <detail>. Double literal braces ({{, }}) to keep them as text.` | 2 |
| `permission inspect` | An unknown `INTERACTION_ID`, ordered per §6.3 Permission commands | `Error: Interaction <interaction-id> not found` | 1 |
| `permission respond` | `--choice` on a non-question, `--decision` on a question, a choice without a tested plan, or a second answer for the episode; the structured `rejected` response prints on stdout first, with reasons per §6.3 Permission commands | `Error: permission response rejected for interaction <interaction-id>: <reason>` | 1 |
| `permission inspect` | The inspected run records a database identity other than the selected database's; the known interaction context follows | `Error: invalid stored value for member_runs.database_identity_json: selected database identity mismatch` | 1 |
| `permission respond` | `--expected-run-id` names no run, checked before the interaction association; the known interaction context follows | `Error: Run <run-id> not found` | 1 |

A *context line* is one stderr line after the primary error, made of the known fields among `run_id=<run-id>`, `interaction_id=<interaction-id>`, `input_id=<input-id>` and `operation_key=<JSON string>`, in that order, joined by one space; with no known field there is no line. A permission command's failure, from the schema-version guard on, carries the run (`permission respond`'s `--expected-run-id`) and the interaction it names, and a prompt/exec refusal or uncertainty carries `run_id` (the member's recorded run), `interaction_id` (the run's `current_interaction_id`, when set), `input_id` (when the runner reported one) and `operation_key`, the CLI-generated key `<kind>:<run-id>:<64 lowercase hex>` with `<kind>` `prompt` or `exec`; a submission transport failure carries only `run_id` and `operation_key`, and a failure after the runner's reply, such as `pane input lock remained busy after the runner reported <value>`, also carries `input_id` once the runner has recorded the receipt. In the plain-limit errors, UNIT is `bytes` for a byte limit and `characters` for a scalar limit; N measures rendered prefix plus literal. Uncertain errors retain their command forms with the recorded cause, for example `write_failed`.

### 6.4 Output & Formatting

#### Rendered shape

§6.3 defines the command projections. Write each result to stdout, ending its text or compact JSON with LF. Text capture writes the selected pane content directly without an added line break (§6.3 `member capture`).

`message send` and `message show` each emit one envelope (§6.3 Output shapes). Its JSON `message` record has ordered keys `message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text`. Each ID is an integer. Use the stored PTY write state and timestamps (§6.2 Messaging and §6.9 Message accounting). The `text` string contains the complete body.

##### Text-mode projection

| Field | Text rendering |
|---|---|
| `message_id` | Bracketed ID on the first line |
| `from_member_id` | `from:` segment |
| `status_timestamp` | Timestamp on the first line |
| `text` | Body on the next line, always present (an empty body leaves an empty line) |
| Recipient, creation and status fields | Available in full JSON |

```text
[42 | from:7 | 2026-05-05T05:42:11.123456+00:00]
build OK
```

A body of at most 200 Unicode scalars renders unchanged. For a longer body, render its first 200 scalars followed by `…`. JSON output and captures preserve complete text. Pane preview lines follow §6.5 Push notifications.

#### CLI diagnostic encoding

Write diagnostics to stderr in both output modes. Prefix the first application-error line with `Error: `. Parse errors use §6.3 CLI parse rules. A structured held, rejected or uncertain permission reply prints its result to stdout first (§6.3 Permission commands). When the stdout writer reports success or a broken pipe, preserve the command's result and independent stderr diagnostics. A broken pipe ends the write silently. In either case, if any check has status `error`, `doctor` prints its failure summary to stderr after attempting the report and exits 1. Any other error reported by the stdout writer causes exit 1 with the output diagnostic (§6.3 Error Messages).

In a doctor text row, replace LF in the detail with `\n` and CR with `\r`. For command hints that include `--database-url SHELL_WORD`, insert the URL verbatim when every character is an ASCII alphanumeric or one of `_./:~@%+=,-`. Otherwise quote it with single quotes and replace each internal apostrophe with `'\''`.

#### Runtime observation messages

Render a runtime notification with the same message projection and envelope. Its body is the compact event JSON, its sender is the observed member and its recipient is the pinned Director. §6.9 Persistence, notification and read interfaces defines event association, evidence and recovery. Verify the durable association with `event show` before using a permission event's `director_action` (§6.9 Request-bound permission responses).

#### ANSI stripping and CR-defrag

The CSI pattern (§6.9 Pattern syntax) is exactly `\x1b\[[0-?]*[ -/]*[@-~]`: ESC, `[`, any run of parameter bytes (`0x30`–`0x3F`), any run of intermediate bytes (`0x20`–`0x2F`), then one final byte (`0x40`–`0x7E`). Only CSI sequences are stripped; OSC, DCS and single-character escapes deliberately remain. After stripping, split on `\n`; per line, trim the trailing run of `\r` (a CR with nothing written after it, such as a CRLF terminator's, overwrites nothing), then keep only the substring after the **last** remaining `\r` (CR-redraw defrag: a TUI redraw `prefix\rNEW` keeps `NEW`, a CRLF-terminated `row\r\n` keeps `row`); re-join with `\n`. An empty input yields the empty string.

#### Formatter helper semantics

Idle renders null as `-`, seconds below 60, floor minutes below 3600 and floor hours afterward. Required fields fail if absent; nullable activity and pending placement are documented valid cases.

##### Quoted text

`TEXT_REPR` and `<quoted>` denote the value wrapped in `"` with these escapes: `"` → `\"`, `\` → `\\`, U+0009 → `\t`, U+000A → `\n`, U+000D → `\r`, U+0000 → `\0`; any other scalar whose general category is Cc, Cf, Cs, Co, Cn, Zl, Zp or Zs (except U+0020), or which has the Grapheme_Extend property, → `\u{H}` with lowercase hex and no leading zeros. Every other scalar, including `'`, is written as itself. Categories and properties follow the Unicode version the implementation ships; the rendering of a scalar whose classification differs between Unicode versions is implementation-defined.

#### JSON encoding

Every JSON document the `cafleet` binary writes — `--json` output, stored JSON columns and inbox payloads — is compact: no whitespace between tokens, object members in the order this specification lists, arrays in order. Strings escape `"` as `\"`, `\` as `\\`, U+0008 as `\b`, U+000C as `\f`, U+000A as `\n`, U+000D as `\r`, U+0009 as `\t`, and every other code point below U+0020 as `\u00` followed by two lowercase hex digits; every other scalar, including `/`, U+007F, non-ASCII text, U+2028 and U+2029, is written raw as UTF-8. Numbers in these documents are integers, written in decimal with a leading `-` when negative.

Canonical JSON is this encoding with every object's members sorted by the UTF-8 bytes of their keys, recursively. A digest named "SHA-256 of the canonical JSON of X" is the lowercase hex SHA-256 of those bytes.

JSON that a bundled extension emits on its host's behalf is any valid JSON; the binary parses it by value, independent of whitespace, escaping and member order.

### 6.5 Multiplexer (tmux + herdr)

Use tmux windows or herdr tabs for placement. Invoke the selected program directly with the server selector in § Multiplexer context. § Backend operations defines process arguments, reply parsing and failure effects. The only multiplexer write to an existing agent's editor is explicit key dispatch. Prompt, exec and preview bytes go through the recipient's PTY (§6.9).

#### Backend selection

`launch` applies the table below at startup using only the caller's environment. During `fleet create`, the relay reads its multiplexer environment again. `doctor` reads the caller's environment. For registration and `doctor`, apply §6.3 Caller pane verification, including the shared-server check before selection. Treat an empty variable as absent. `fleet create` uses the backend and server recorded by the verified launch (§6.3 `fleet create`).

| `HERDR_ENV` | `TMUX` | Result |
|---|---|---|
| non-empty | non-empty | Error `ambiguous multiplexer environment: both HERDR_ENV and TMUX are set; unset the one that does not belong to this session` |
| non-empty | unset or empty | herdr |
| unset or empty | non-empty | tmux |
| unset or empty | unset or empty | Error `no supported multiplexer detected: neither HERDR_ENV nor TMUX is set; run cafleet inside a tmux or herdr session` |

The table gives the resolver's diagnostics. Fleet registration requires the recorded launch placement (§6.3). Subsequent operations on registered panes target the recorded server (§ Multiplexer context).

#### Error taxonomy

Both backends report failures through one multiplexer error type carrying the backend's own message text, so CLI boundaries handle both uniformly. A creation error also records its pane-cleanup outcome (below), and a key-dispatch error whether a writing process had started. A process failure renders as:

| Failure | Message |
|---|---|
| The executable is not found when the process starts | `<backend> binary not found: <io error>` |
| The process cannot start for another reason | `<backend> command was not started: <io error>: <argv>` |
| A bounded call's deadline passed before launch | `<backend> command was not started: command deadline expired before launch: <argv>` |
| A bounded call's deadline passed while it ran | `<backend> command timed out at the pane input deadline: <argv>` |
| The process exits nonzero | `<backend> command failed: <argv>`, then the line `stderr: <trimmed stderr>` |

`<backend>` is `tmux` or `herdr`, `<argv>` is the complete argv, server selector included, joined by single spaces without quoting, and `<trimmed stderr>` is the decoded stderr with leading and trailing Unicode `White_Space` removed. A recorded placement whose backend is neither fails with `unsupported recorded multiplexer backend '<backend>'`.

#### Pane ownership during creation

The member pane spawn owns a newly created pane until it returns successfully. The backend takes ownership after it extracts a usable pane ID from the split, `new-window` or `tab create` response. A herdr root pane ID must contain a non-whitespace character. Herdr closes an owned pane itself when the subsequent `pane run` fails, returning the original run error. An owned-pane close inside the spawn receives the Column target's window ID or the window ID parsed from the `new-window` / `tab create` reply. A failure before the pane-creating subprocess starts carries no pane-cleanup outcome. A failure after it starts carries one of the following outcomes:

| Outcome | Meaning and caller action |
|---|---|
| Closed | The backend already closed the known pane, tolerating an already-missing pane; the caller performs the remaining database compensation without another close |
| Close failed | The backend tried to close the known pane and failed; the error keeps the pane id and the original error and appends `cleanup failed for pane <id>: <detail>`, and the caller performs the remaining compensation without retrying the close |
| Unknown | A launched split, `new-window` or `tab create` command left no confirmed pane ID. The error appends `pane ID unknown; pane cleanup unconfirmed` and compensation continues with the remaining owned resources |

On success, the spawn returns the pane ID and its window ID, and ownership transfers immediately to member creation, whose compensation follows the creation failure order (§6.3 Creation failure compensation) and closes only the pane owned by that operation, passing the spawned window ID with it. Pane naming, column equalization and herdr re-parenting are best effort (§ Member pane creation).

#### Subprocess output and deadlines

The shared subprocess runner starts each process with null stdin and the caller's environment and captures stdout and stderr without truncation. Success returns stdout, and a nonzero exit reports stderr; both are decoded as UTF-8 with each maximal ill-formed subsequence replaced by one U+FFFD. A call with a timeout guarantees:

- Both pipes are drained concurrently from spawn, so a child that fills either pipe never blocks on it.
- The call completes once the direct child has exited and both pipes have reached end of file, and never later than the deadline.
- An operation interrupted by a signal is retried against the same deadline.
- A timeout that is zero, or a deadline already passed, starts no process and fails with `command deadline expired before launch` (§ Error taxonomy).

The read sizes and poll intervals that achieve these guarantees are implementation-defined. A call without a timeout waits for the child's exit and both pipes' end of file without a bound. These multiplexer processes run without a deadline: `launch` discovery, `fleet create` recorded pane verification before inserting the fleet, the multiplexer processes of `doctor`'s `multiplexer` and `multiplexer.caller_pane` rows, and the `member capture` capture. During `fleet create`, the Director window rename and the name and pane-context confirmations share a single five-second monotonic budget starting immediately before rename in the registration transaction. Each call receives the remaining budget. Every other multiplexer process runs under its operation's deadline.

At the deadline, including when the direct child has exited but a descendant still holds a pipe open, the runner kills and reaps the direct child, closes both read pipes and reports a timeout; descendant termination is outside this contract. FD setup, read, poll and child-status failures also release the pipes and kill/reap the child; cleanup failures accompany the primary error instead of replacing it: a failed kill or wait appends `cleanup failed for child <pid> kill: <io error>` or `cleanup failed for child <pid> wait: <io error>` as a further line of a command-failure's stderr, and for a timeout or start failure writes that line to the CLI's stderr. The deadline bounds observation and the start of cleanup; an unresponsive operating system can delay cleanup itself.

#### Pane spawn working directory

Resolve the invoking process's physical working directory with `getcwd(3)`. Use it for relative database paths, tmux overflow `new-window -c <cwd>` and herdr `--cwd <cwd>`. A tmux split inherits the splitting pane's directory. Fail before spawn with `cannot resolve the working directory for pane spawn: <cause>` on resolution failure or `cannot resolve the working directory for pane spawn: <path> is not valid UTF-8` on encoding failure.

#### Delete-time pane layout

Every close receives its window ID from the caller: deletion passes the placement's recorded `mux_window_id`, creation compensation the window ID the spawn returned. Neither backend reads the pre-close window from the multiplexer.

Deletion closes the pane (tmux `kill-pane`, herdr `pane close`), then, after registry finalization and within the original operation deadline, restores the recorded window. tmux equalizes every column of the window (§ Member pane creation), and a `list-panes` failure whose stderr contains `can't find window` means the closed pane was the window's last, leaving nothing to restore. herdr applies the delete-time restoration of § herdr column equalization to the recorded tab. Creation compensation and the spawn's owned-pane rollback run the same close and restoration in one call. An emptied overflow window closes natively on both backends; the Director window always keeps the Director pane. A failed or expired restoration emits a stderr diagnostic; `member delete` retains its successful close and deregistration result.

#### Pane input lock

Each pane has a process-shared OS file lock. Acquire the lock before placement revalidation. For wrapped prompt and exec submissions the runner holds it through settlement. A queued request holds no lock. Explicit key requests hold it through dispatch and bounded cleanup. The recipient acquires its own lock nonblockingly for each verified preview write, releasing it between writes (§6.9 Recipient PTY delivery). Hold each lock through exactly one open file descriptor and close it on every exit path.

| Property | Contract |
|---|---|
| Directory | `<canonical-database-file>.pane-locks/` adjacent to the database |
| Key | SHA-256 of UTF-8 `backend + NUL + mux_session + NUL + mux_pane_id`, shared by duplicate placements for one pane |
| File | `<key>.lock`, opened read/write and created without truncation with mode `0600` minus the umask; the directory is created on demand |
| Acquisition | Exclusive nonblocking whole-file advisory lock with BSD `flock(2)` semantics: held per open file description and conflicting with every other `flock` holder of the same file; whether it interacts with `fcntl` record locks is platform-defined. Preserve unexpected errors with path/member context |
| Identity | Keep lockfiles stable while processes may use the database; unlinking a held file would let another process lock a different inode for the same pane. A holder that releases the lock for its runner and retakes it keeps the same descriptor. Before each write the holder verifies that the lock path still names a regular file, not a symlink, with the held descriptor's device and inode, failing with `held pane lock pathname identity mismatch` otherwise, or with the operating system's error when the path or descriptor cannot be inspected |
| Contention | Deletion, wrapped clients and explicit keys retry a busy lock every 50 milliseconds; explicit keys stop waiting one second before their deadline. The runner retries an active attempt's lock on each event-loop pass and a queued request's lock every 100 milliseconds; a lock still busy at its wait bound fails that writer |

No database statement runs while a writer waits for the lock.

| Writer | Lock still busy when the wait ends |
|---|---|
| `member prompt`, `member exec` | Exit 1 with the runner input failure and recorded runtime context (§6.3 Runtime presentation) |
| `member press` | Exit 1 with the primary and zero-dispatch diagnostics (§6.3 `member press`) |
| Verified notification literals and Enter | Try once per write boundary. A busy lock defers delivery |

Process exit releases ownership. Read-only capture needs no input lock. Deletion locking follows §6.3 `member delete` and `fleet delete`.

| Failure | Error |
|---|---|
| The canonical database path cannot be resolved | `cannot resolve database input-lock identity: <io error>` (`layout-lock` for the fleet layout lock) |
| The lock directory cannot be created | `cannot create pane input-lock directory <dir>: <io error>` (`pane layout-lock` for the fleet layout lock) |
| The lock file cannot be opened | `cannot open pane input lock <path>: <io error>` (`pane layout lock`) |
| Locking fails other than by contention | `cannot lock pane input <path>: <io error>` (`pane layout <path>`) |
| Releasing a held lock for the runner fails | `cannot release pane input <path>: <io error>` |
| The member's placement changes while its pane input lock is acquired | `member <member-id> placement changed while acquiring pane input` |
| A pane input lock error of a member-scoped writer | `member <member-id> pane input: <cause>`, wrapping the error above |

#### Termination during pane input

The CLI defers `SIGINT`, `SIGTERM` and `SIGHUP` across every pane-input and lifecycle span: within a span, none of these signals delivered to the process takes its default action until the outermost span ends, and then each pending one does; spans nest. The masking mechanism is implementation-defined. A span that cannot begin fails with `cannot defer termination signals: <io error>`, exit 1.

| Command | Span |
|---|---|
| `member prompt`, `member exec` | From the runner request through its reply |
| `member press` | Begin before acquiring the lock; retain it through the writing process and bounded cleanup, releasing the lock before restoring signals |
| `member create` | From fleet layout lock acquisition (§ Fleet window layout) through `started` or the end of its compensation |
| `member delete`, `fleet delete` | From the pane-lock acquisition phase through deregistration and any layout cleanup. Pending individual deletion needs neither lock. |

Every span is bounded by its own deadline, so a deferred signal waits at most one span. A multiplexer client process started by the thread that holds a span starts with `SIGINT`, `SIGTERM` and `SIGHUP` in its blocked set and stays bounded by its timeout; a shell or program the client runs may change its own mask. The member session, started by the multiplexer server, does not inherit the set.

`SIGKILL` cannot be deferred; a kill inside a span leaves:

| Killed command | State left | Discovery and recovery |
|---|---|---|
| `member prompt` / `member exec` after typing began | Partial or complete input | `member capture`; re-dispatch only after inspecting the pane |
| `member press` after its writing process starts | Any prefix, including empty or complete, may have been handled | Inspect the pane before an explicitly authorized new action |
| `member create` | An unfinished run with a pending or published placement, possibly with a pane unseen by the registry; the OS releases the fleet layout lock, and a consumed overflow ordinal stays consumed | `member list` and `member capture`; `member delete` the row, and close an unregistered pane with the multiplexer's own kill command |
| `member delete` / `fleet delete` | Already committed deregistrations persist. A closed pane can still have an active row | `member list`; rerun the delete |

#### Explicit key dispatch

`member press` maps the complete validated ordered vector from the CLI contract (§6.3 `member press`) to one writing invocation: `tmux send-keys -t PANE KEY...` or `herdr pane send-keys PANE KEY...`. Single printable characters preserve case; named keys and modifiers match ASCII case-insensitively, and control letters normalize to lowercase.

| Common key | tmux argument | herdr argument |
|---|---|---|
| Single printable ASCII character, U+0021–U+007E | `0x` followed by its codepoint as two lowercase hex digits (`A` → `0x41`) | Same character, with `+` as `plus`, `-` as `minus`, and `;` as `semicolon` |
| `Space` | `Space` | `space` |
| `Escape` | `Escape` | `esc` |
| `Enter` | `Enter` | `enter` |
| `Tab` | `Tab` | `tab` |
| `Backspace` | `BSpace` | `backspace` |
| `Up`, `Down`, `Left`, `Right` | Canonical capitalized name | Lowercase name |
| `F1` through `F12` | `F1` through `F12` | `f1` through `f12` |
| `Ctrl+a` through `Ctrl+z` | `C-a` through `C-z` | `ctrl+a` through `ctrl+z` |
| `Shift+Tab` | `BTab` | `shift+tab` |

Validate the complete vector under §6.3 `member press`. Use a single inherited or new five-second deadline beginning before key parsing and database validation. Use the remaining time for every check and subprocess (§ Subprocess output and deadlines). An expired deadline prevents dispatch.

1. Read the active target and resolve the multiplexer from the Director's placement. Reject the Director and a pending target. Under termination deferral acquire the pane input lock, reserving one second for the remaining work.
2. On that server verify the recorded tuple. For tmux run <code>tmux display-message -p -t PANE "#{pane_id}&#124;#{window_id}&#124;#{session_name}"</code>, trim the reply and split on the first two separators. Require an exact match. For herdr run `herdr pane list`. Require string `pane_id`, `workspace_id` and `tab_id` on every listed pane and exactly one target ID with matching workspace and tab.
3. Read the active member again. Require unchanged fleet, kind and complete placement. Validate the held lock's path identity and remaining time immediately before the one shell-free key invocation. Hold the lock through bounded cleanup. A failed check dispatches no keys.
4. Require successful exit with empty or whitespace-only stdout. Other stdout on success fails with `<backend> key acknowledgment was unreadable`. An error after process start leaves effects uncertain (§6.3 `member press`). An acknowledgment proves neither a particular PTY byte sequence nor a native outcome. The tuple identifies placement on the recorded server without attesting to the server's generation.

#### Prompt dispatch

After §6.3 validates the line and caller, submit `member prompt` or `member exec` to the pinned member runner over its control socket. §6.9 Input arbitration and the original native answer defines the PTY writer, including the native shell prefix, method selection, queuing and durable receipts. An ambiguous write can have executed. Its receipt and native output supply distinct evidence.

#### Push notifications

Use the recipient's verified chat editor (§6.9 Recipient PTY delivery). Format message and sender IDs as unpadded decimal integers. Use one `body:` line when it fits, otherwise a sequence of `part:` lines for the same message and sender.

```text
[cafleet #MESSAGE_ID from #SENDER_ID] resume your work if something was running | body: BODY
[cafleet #MESSAGE_ID from #SENDER_ID] resume your work if something was running | part: CHUNK [i/n]
```

Preserve the stored body exactly. For display, fold CRLF, LF and CR to `⏎`, tabs to `␉`, and other C0/DEL controls to `\xNN` with two lowercase hexadecimal digits. In the original body's trailing Unicode White_Space run, display spaces as `␠`. Escape remaining control characters and other trailing whitespace as `\u{hex}` with lowercase unpadded hexadecimal digits. Apply framing and payload limits to the inserted literal, including any separators, and fit the projected combined editor text under §6.9 Recipient PTY delivery. Fold the whole body once before splitting. The per-write byte limit applies to each framed literal independently.

Count at most 512 Unicode scalar values per insertion including its full prefix, separators beside draft text and any suffix. Exclude pre-existing text, framing and the submit key. For multipart delivery use unpadded positive decimal `i` from 1 through `n`, with `n >= 2`. Each nonempty chunk ends at a scalar boundary. Its suffix costs `4 + digits(i) + digits(n)` scalars. Preserve spaces at cuts.

Read the tag immediately after the first ` | `. A `body:` payload is complete even if it ends with numbering. Strip exactly one final ` [i/n]` from each `part:` notification. Combine the payloads for one database, message ID and sender in order without extra characters. Act only on a complete body. Use `cafleet message show MESSAGE_ID --json` with the same database for exact text or an incomplete or inconsistent sequence. Process each ID once.

##### Held delivery

Both roles stage one queued message at a time in eligible verified chat, including into a draft. An interaction holds delivery. Automatic Enter submits the whole editor, which can include unfinished or private text, a changed notification tail, or a replacement draft. Apply §6.9 Recipient PTY delivery for timing, release and recovery.

##### Accepted trade-offs

Explicit prompt or exec fallback can interrupt a turn or dismiss an undetected dialog. Input arriving between the final observation and a write can change what the native application receives.

Screen evidence of editor release can match both manual clearing and native acceptance. §6.9 Message accounting records PTY writes. The native host controls submission and execution.

#### Multiplexer context

A multiplexer context is a plain value of three non-empty strings: `session` (tmux session name or herdr workspace ID), `window_id` (tmux window or herdr tab, e.g. `@N`) and `pane_id` (e.g. `%N`). `fleet create` reads it for the Director's pane on the recorded launch server and records it with that server as `mux_server`, which every later CAFleet invocation for the fleet targets explicitly:

| Backend | `mux_server` holds | Every CAFleet invocation after `fleet create` |
|---|---|---|
| tmux | The absolute server socket path | `tmux -S <mux_server> …` |
| herdr | The herdr session name (`default` for the default session) | `herdr --session <mux_server> …` |

Each member placement copies the Director's `mux_server`. `fleet create` names the resolved Director window and verifies both its exact name and unchanged pane context before committing (§ Backend operations); the multiplexer context itself remains three strings.

A member pane spawn takes the slot's pane target (§ Fleet window layout), built from the registry and the Director's recorded session:

| Target | Fields |
|---|---|
| Column | The window ID, the column side, the column's concrete member panes in registry order and the opposite column's panes (the Director pane for ordinal 0) |
| New window | The Director's recorded session and the overflow window name |

The spawn returns the new pane ID and its window ID. A missing or invalid created-pane ID is an unconfirmed cleanup, never a license to infer another target (§ Pane ownership during creation).

#### Fleet window layout

A fleet spreads its member panes across several windows. Every `member create` takes the first free slot in a height-derived column layout and opens an overflow window when every column is full.

| Term | Meaning |
|---|---|
| Window | A tmux window or a herdr tab |
| Director window | The window recorded in the Director's placement at `fleet create`; ordinal `0` |
| Overflow window | A window CAFleet opens for the fleet; ordinal `1` or greater |
| Column | The `left` or `right` half of a window; the Director window's left column holds only the Director |
| Slot | One member position in a column |

| Constant | Value |
|---|---|
| Slot floor | 14 rows |
| Pane chrome | 1 row on tmux, 2 rows on herdr |
| Maximum panes per column | 8 |
| Layout lock wait | 60 seconds |

The constants are fixed; no flag or configuration changes them. A member of backend `b` takes a slot of `slot_rows(b) = max(14, min_rows(b)) + chrome` rows, where `min_rows(b)` is its backend minimum editor height (§6.9 Composer geometry and fit), 14 for a backend without composer geometry, and `chrome` is the multiplexer's pane chrome: the tmux pane separator or the herdr pane border. The backend minimum makes delivery degrade safely and is not a placement target, so a slot exceeds the floor only for a backend whose minimum exceeds it.

A column of a window whose live height is `H` rows, holding members of backends `B`, admits a member of backend `b` when `count(B) + 1 ≤ 8` and `floor(H / (count(B) + 1)) ≥ max(slot_rows(b), max over B of slot_rows)`. `H` is the tmux `#{window_height}`, which excludes the status line, or the herdr `layout.area.height`. A herdr tab's layout height is the size every pane takes once the tab renders, even while a background tab keeps the PTY size it was last rendered at; delivery reads each pane's live PTY size (§6.9 Composer geometry and fit), so a stale background PTY never affects admission. The Director window's right column is skipped when it admits none. An overflow column always admits its first member, so a new overflow window always makes progress. With every slot at the floor, a tmux window of 60 rows admits 4 members per column.

##### Slot selection

1. Scan the fleet's windows by ascending ordinal. For ordinal 0, consider only the right column. For each overflow window, consider the left column, then the right column.
2. Choose the first column that admits the creating member's backend.
3. Otherwise open a new overflow window with ordinal `fleets.last_window_ordinal + 1`, named `cafleet-<fleet_id>-<ordinal>`; its first member takes the left column, which the overflow minimum always makes available, so a new window needs no height read.

Occupancy comes from the registry: the fleet's active members whose placement is concrete, grouped by `window_ordinal` and `column_side` with each member's `coding_agent`, excluding the Director's own row (ordinal 0, `left`). A pending placement holds no slot: every creation holds the fleet layout lock until it completes or compensates, so a pending row seen under the lock belongs to a killed creation (§ Termination during pane input), which `member delete` removes. An overflow ordinal with no concrete member is a closed window and is not scanned.

Each scanned window's height is read live before registration (§ Backend operations Window height). The anchors are the Director pane for ordinal 0 and every concrete member pane of the window, in registry order, for an overflow window, so one member whose pane died does not make a live herdr tab unreadable. A failed Director-window read propagates the multiplexer error unchanged. A failed or unparsable overflow-window read (the user closed the window, or every member pane in it died while the members stayed registered) fails `member create` with the unreadable-window error (§6.3 Error Messages), whose `<member-ids>` lists the window's active member IDs ascending, separated by `, `. Neither failure registers anything. Slot selection runs after the backend availability check and before the native version probe (§6.3 Validation order).

##### Placement policy

- **First free slot.** A slot freed by `member delete` is reused by the next creation, so a newer member can land in the Director window while overflow windows hold older members.
- **No migration.** Existing members never change window or column; capacity changes from a resized terminal affect only later placements. A resize after creation is reported through the member's observation geometry, `doctor` and the runner's below-minimum diagnostic (§6.3 Runtime presentation), never re-planned. herdr re-parenting (§ herdr re-parenting) moves a pane only visually inside its own window, keeping its pane ID, window and column.
- **Ordinals only increase.** `fleets.last_window_ordinal` advances in the registration transaction of every new-window choice and never decreases, even when that creation later fails, so a fleet's overflow windows can skip a number.
- **Emptied overflow windows close.** When the last member of an overflow window is deleted, the window closes natively on both backends. The Director window always stays open.

##### Window and pane naming

| Object | Name | Mechanism |
|---|---|---|
| Overflow window | `cafleet-<fleet_id>-<ordinal>`, e.g. `cafleet-3-1` | tmux `new-window -n`, which also turns `automatic-rename` off for that window; herdr `tab create --label` |
| Director window | `cafleet-<fleet_id>-0` | tmux `rename-window`, which also turns `automatic-rename` off for that window; herdr `tab rename`; verify the name before registration commits (§ Backend operations) |
| Member pane | `<member_id> - <member_name>`, e.g. `12 - drafter` | tmux `select-pane -T`; herdr `pane rename` |

Window names are creation-time placement snapshots; existing registrations retain their recorded names, and renaming a window later leaves the registry unchanged. Fleet deletion leaves the Director window's current name in place. Director window naming and verification are required for successful registration. Ordinary member pane naming is best effort. A tmux pane title is visible only when `pane-border-status` is on, and a coding agent may retitle its pane (§6.7 Backend capabilities); a herdr pane label is independent of the agent's terminal title.

##### Fleet layout lock

A fleet-scoped OS file lock serializes every operation that creates or closes a member pane, beside the pane input lock (§ Pane input lock).

| Property | Contract |
|---|---|
| Directory | `<canonical-database-file>.layout-locks/` adjacent to the database, created on demand |
| Key | SHA-256 hex of the fleet ID's UTF-8 decimal text |
| File | `<key>.lock`, created `0600` |
| Acquisition | The pane input lock's `flock(2)` semantics (§ Pane input lock), retried every 50 milliseconds within the layout lock wait (60 s), a budget separate from each command's operation deadline; the OS releases it when its holder exits, including after `SIGKILL` |

| Holder | Acquired | Held through |
|---|---|---|
| `member create` | After its argument and body checks (§6.3 Validation order), before resolving the Director placement; the ten-second creation deadline starts after acquisition | `started`, or the end of compensation |
| `member delete` with a concrete placement | After its pane lock, before any cleanup step | Deregistration and layout restoration |
| `fleet delete` | Once after all distinct concrete pane locks, including the Director's, in ascending lock-path order with member ID breaking ties | Final fleet transaction, including pending members and launch detachment |

Extend the deletion deadline by the actual time spent acquiring the layout lock. Expiry exits 1 with the holder's busy error (§6.3 Error Messages) and changes no state. Lock order is always pane lock → layout lock; `member create` takes no pane lock, a runner's own delivery takes only its pane lock.

Keep the creation lock across publication and start. Compensation can still close the new pane after publication, so a competing creation may use it as an anchor only after this lock is released.

#### Capture windowing

Both backends reject `lines <= 0` before any process with `capture_pane: lines must be positive, got <lines>` and over-fetch by a fixed 1000 lines using their exact argv below. Split raw output on `"\n"` only, preserving `\r` for the CLI's later CR-defrag. Drop the trailing run of visually blank lines: test each line for content of only Unicode `White_Space` after per-line CSI stripping, retaining the original bytes of kept lines. This recognizes TUI-painted empty rows without altering retained ANSI sequences.

Return the last `lines` remaining lines joined by `"\n"`, with no trailing newline; an all-blank buffer becomes the empty string. Preserve interior blank lines. Enforce the last-N window client-side even when the backend returns more than requested, so the window shows the drawn bottom rather than blank cursor space.

#### Backend operations

Pass opaque pane IDs verbatim. In the operations below, expand `tmux` to `tmux -S <mux_server>` and `herdr` to `herdr --session <mux_server>` (§ Multiplexer context). Apply the same selectors to § Explicit key dispatch.

| Operation | tmux argv | herdr argv | Failure handling |
|---|---|---|---|
| Availability | `tmux` on `PATH` | `herdr` on `PATH` | `<backend> binary not found on PATH` |
| Pane context (`launch`, `fleet create` and `doctor`) | <code>tmux display-message -p -t &lt;pane&gt; "#{session_name}&#124;#{window_id}&#124;#{pane_id}"</code>, split on the first two <code>&#124;</code> | `herdr pane current --pane <pane>`; `result.pane` supplies `workspace_id`, `tab_id`, `pane_id` | An unknown pane returns no context: tmux exits 0 with an empty `session_name` or `window_id`, or with a `pane_id` other than `<pane>` (a missing pane prints <code>&#124;&#124;</code>), and herdr reports error code `pane_not_found`. Otherwise tmux: a reply without three <code>&#124;</code>-separated fields fails with `unexpected tmux display-message output: <quoted>`; herdr: `herdr <context> missing '<key>' field` |
| Pane process (`launch`, `fleet create` and `doctor`, §6.3 Caller pane verification) | <code>tmux display-message -p -t &lt;pane&gt; "#{pane_id}&#124;#{pane_pid}"</code>, split on the first <code>&#124;</code> | `herdr pane process-info --pane <pane>`; `result.process_info.shell_pid` supplies the pid | tmux: an empty `pane_id` or one that differs from `<pane>` is a missing pane, and with a matching `pane_id` a pid that is not a positive integer fails with `unexpected tmux display-message output: <quoted>`; herdr: error code `pane_not_found` is a missing pane, and a missing or non-integer field fails with `herdr pane process-info missing 'shell_pid' field` |
| Rename window (`fleet create`) | `tmux rename-window -t <window_id> <name>` | `herdr tab rename <tab_id> <name>` | Propagate command failures; herdr also requires its JSON `result` envelope. Each value is one argv element on the resolved server |
| Window name (`fleet create` verification) | <code>tmux display-message -p -t &lt;window_id&gt; "#{window_id}&#124;#{window_name}"</code>; remove exactly the final LF, split on the first <code>&#124;</code>, require the echoed window ID and preserve the remaining name exactly, including CR and embedded LF | `herdr tab get <tab_id>`; require `result.tab.tab_id` to equal the requested ID and a string `result.tab.label` | Propagate command failures and reject malformed output, missing fields and mismatched IDs; an empty name is valid for the reader, and registration requires exact equality with its canonical name |
| Window height (`member create`) | `tmux display-message -p -t <window_id> "#{window_height}"`; the anchors are ignored | `herdr pane layout --pane <anchor>` for each anchor in order; the first successful `result.layout.area.height` is the height | tmux: output that is not a positive integer, including the empty line of a missing window, fails with `unexpected tmux display-message output: <quoted>`; herdr: a reply without the area fails with `herdr pane layout missing 'area' field`, any failure moves to the next anchor, and the read fails with the last anchor's error only when no anchor answers |
| Spawn member pane | Per pane target, § Member pane creation | Per pane target, § Member pane creation | A failed or malformed creation response is an unknown pane-cleanup outcome (§ Pane ownership during creation); naming, equalization and re-parenting failures never fail the spawn |
| Capture | `tmux capture-pane -p -e -t <pane> -S -<lines + 1000>` | `herdr pane read <pane> --format ansi --source recent-unwrapped --lines <lines + 1000>` | `lines <= 0` rejection (§ Capture windowing) |
| Close | `tmux kill-pane -t <pane>`, then the restoration of the caller-supplied window | `herdr pane close <pane>`, then the delete-time restoration of the caller-supplied tab | Close tolerates only a recognized pane-gone cause (tmux stderr `can't find pane` / `no such pane`, herdr error code `pane_not_found`); restoration is best effort (§ Delete-time pane layout) |

`pane run` submits one text line into the pane's shell, so the argv command is rendered as a single POSIX-shell-quoted string: the words joined by one space, where a non-empty word made only of ASCII alphanumerics and `_@%+=:,./-` is written as is, any other word is wrapped in `'` with each `'` written as `'"'"'`, and the empty word is `''`. Every herdr JSON reply is parsed as a `result` envelope; non-JSON output fails with `herdr returned non-JSON output: <quoted>` and a reply without a `result` object with `herdr output missing 'result' object: <quoted>`. `<quoted>` follows §6.4 Quoted text.

Process failures render per § Error taxonomy; other errors propagate.

Reply parsing follows these rules:

- **tmux replies.** Trim leading and trailing Unicode `White_Space` before splitting `display-message`, `split-window` and `new-window` replies. For the window-name reply remove only the required final LF. A missing LF or mismatched echoed window ID fails with `unexpected tmux display-message output: <quoted>`. Integer replies such as `#{window_height}` and `#{pane_pid}` accept a leading `+`.
- **tmux `list-panes`.** Each non-blank reply line splits on its first `|`; a line without one fails with `unexpected tmux list-panes output: <quoted>`, quoting the whole reply. Panes group by the exact `pane_left` text, in first-appearance order.
- **tmux pane-gone causes.** `can't find pane` and `no such pane` match the stderr case-insensitively.
- **herdr error codes.** A herdr error code such as `pane_not_found` is the string member `error.code` of the whole stderr parsed as one JSON value; stderr that is not such a JSON value carries no code.
- **herdr JSON numbers.** An integer field (`area.height`, `shell_pid`) requires a signed 64-bit JSON integer without fraction or exponent. `x`, `y`, `width`, `height` of a geometry rectangle and `ratio` accept JSON numbers as binary64. A repeated JSON object key takes its last occurrence.
- **herdr missing fields.** A missing or mistyped string field fails with `herdr <context> missing '<key>' field`, where `<context>` names the reply (`pane list`, `pane current`, `pane split`, `pane move`, `tab create`, `tab get`, `pane layout`). Other reply-shape failures are `herdr pane list missing 'panes' field`, `herdr pane layout missing 'panes' field`, `herdr pane layout missing 'splits' field`, `herdr tab get returned tab <quoted>, expected <quoted>`, `herdr pane split returned an empty pane ID` and, for tmux, `tmux split-window returned an empty pane ID`.
- **herdr server discovery.** `herdr session list --json` must print JSON with a `sessions` array (`herdr session list returned non-JSON output: <quoted>`, `herdr session list missing 'sessions' field`); the first session whose `socket_path` equals `HERDR_SOCKET_PATH` supplies its `name`, and no match selects `default`. tmux server discovery fails with the no-server error (§6.3 `fleet create`) when its command exits nonzero or prints only whitespace; any other process failure follows § Error taxonomy.

#### Member pane creation

The spawn creates the member pane for its pane target (§ Multiplexer context) without stealing focus, names it with the member pane name (§ Window and pane naming) and equalizes every column of its window. Naming, equalization and herdr re-parenting are best effort: their failures never fail the spawn.

tmux creates the pane with one argv per target:

| Target | Creation argv |
|---|---|
| Column with member panes | `tmux split-window -v -d -t <last column pane> -P -F "#{pane_id}" <command>...` |
| Empty `right` column | `tmux split-window -h -f -l 50% -d -t <first opposite pane> -P -F "#{pane_id}" <command>...` |
| Empty `left` column (an overflow window whose left column emptied) | `tmux split-window -h -f -b -l 50% -d -t <first opposite pane> -P -F "#{pane_id}" <command>...` |
| New window | <code>tmux new-window -d -t &lt;session&gt;: -n &lt;window_name&gt; -c &lt;cwd&gt; -P -F "#{window_id}&#124;#{pane_id}" &lt;command&gt;...</code> |

A Column target's window ID is the target's own. A `new-window` reply splits on the first `|` and requires both fields non-empty; any other reply fails with `unexpected tmux new-window output: <quoted>` and an unknown pane-cleanup outcome. After creation tmux runs `tmux select-pane -t <new pane> -T <member pane name>`, then equalizes every column of the window, stopping at the first failed `select-layout`: `tmux list-panes -t <window> -F "#{pane_id}|#{pane_left}"` groups the panes by `pane_left`, and `tmux select-layout -E -t <first pane of the group>` runs for each group of 2 or more panes. Deletion runs the same equalization (§ Delete-time pane layout).

herdr reads every column order (top to bottom: `L1..Lk` in the left column, `R1..Rm` in the right column, the bottom pane last) from a live `herdr pane layout` read, as the panes at the column's `rect.x` sorted by `rect.y`; use the first pane in the target column, or the first opposite pane for an empty column, as anchor. If the layout lacks that pane, fail with `herdr pane layout of <anchor> does not contain <anchor>`. Every split, move and tab creation passes `--no-focus`, and `pane swap` is never used.

| Target | Creation |
|---|---|
| Column with member panes | Read `herdr pane layout --pane <first column pane>`, then `herdr pane split <bottom pane of the column> --direction down --no-focus --cwd <cwd>` |
| Empty `right` column, one pane in the left column | `herdr pane split <that pane> --direction right --no-focus --cwd <cwd>` |
| Empty `right` column, two or more panes in the left column | `herdr pane split L1 --direction right --no-focus --cwd <cwd>`, then Right re-parenting |
| Empty `left` column | `herdr pane split R1 --direction right --no-focus --cwd <cwd>`, then Left re-parenting |
| New window | `herdr tab create --workspace <session> --cwd <cwd> --label <window_name> --no-focus`; `result.root_pane.pane_id` is the member pane and `result.tab.tab_id` its window |

A `tab create` reply without either field fails with `herdr tab create missing '<key>' field` and an unknown pane-cleanup outcome. After creation, in order:

1. `herdr pane run <new pane> "<shell-quoted command>"`. On failure the backend closes the new pane (§ Pane ownership during creation) and returns the run error; no re-parenting has run, so every other pane stays where it was.
2. `herdr pane rename <new pane> <member pane name>`.
3. Right or Left re-parenting, when the target requires it (§ herdr re-parenting).
4. Equalize every column of the tab (§ herdr column equalization), anchored at the new pane.

The member's agent starts at the pre-re-parenting size and receives a terminal resize when its pane moves or is equalized.

#### herdr re-parenting

herdr has no full-height column split: `pane split --direction right` splits only its target pane, and a `pane move` within one tab changes nothing. Re-parenting therefore rebuilds a column chain through one temporary tab `T'`: `pane move <pane> --new-tab --no-focus` creates it, and herdr closes it when the last move empties it. Each move keeps the pane ID and terminal within one workspace.

**Right re-parenting** (left column `L1..Lk`, k ≥ 2; the new pane `R` was split off `L1`, so the tab is `down(right(L1, R), L2..Lk)`) rebuilds the left chain under `L1`:

1. `herdr pane move L2 --new-tab --no-focus` creates `T'`; for `i = 3..k`, `herdr pane move Li --tab T' --split down --target-pane L(i-1) --no-focus`.
2. For `i = 2..k`, `herdr pane move Li --tab <tab> --split down --target-pane L(i-1) --no-focus`. The last move empties `T'`.

**Left re-parenting** (right column `R1..Rm`, m ≥ 1; the new pane `X` was split off `R1`, so the tab is `down(right(R1, X), R2..Rm)`) moves the right chain to the right of `X`:

1. `herdr pane move R1 --new-tab --no-focus` creates `T'`, leaving the tab `down(X, R2..Rm)`.
2. For `i = 2..m`, `herdr pane move Ri --tab T' --split down --target-pane R(i-1) --no-focus`, leaving `X` alone in the tab.
3. `herdr pane move R1 --tab <tab> --split right --target-pane X --no-focus` places `X` left and `R1` right.
4. For `i = 2..m`, `herdr pane move Ri --tab <tab> --split down --target-pane R(i-1) --no-focus`. The last move empties `T'` (for m = 1, step 3 empties it).

The temporary tab `T'` is `result.move_result.created_tab.tab_id` of the `pane move --new-tab` reply (missing: `herdr pane move missing 'tab_id' field`), and a `pane split` reply supplies the new pane as `result.pane.pane_id` (missing: `herdr pane split missing 'pane_id' field`). A failed move leaves the remaining panes where they are, emits the stderr diagnostic `layout re-parenting incomplete: <cause>` and lets the spawn continue. A move whose reply's `move_result.changed` is not `true` fails with `herdr pane move of <pane> changed nothing: <result>`, `<result>` being the reply's `result` object in compact JSON with members in herdr's order (a repeated key keeps its first position and its last value) and each number re-rendered as the shortest decimal that round-trips, a float keeping `.0`, and a column read whose layout lacks its anchor fails with `herdr pane layout of <anchor> does not contain <anchor>`. Re-parenting changes no registry placement. While a pane sits in `T'`, a concurrent `member press` to it fails its target validation against the recorded window (§ Explicit key dispatch); wrapped delivery revalidates only the registry placement.

#### herdr column equalization

herdr has no single reflow command, so it rebalances every column of a tab arithmetically. A layout read `herdr pane layout --pane <anchor>` returns `result.layout` with `panes[].rect{x,y,width,height}` and `splits[].{direction,rect,ratio}` for the anchor pane's tab, whichever tab or pane holds focus, so the read needs no tab-ID comparison. A column is every pane sharing one `rect.x`, sorted by `rect.y`. For a column of N ≥ 2 panes, the `down` splits whose `rect.x` and `rect.width` equal the column's form a right-leaning chain where split *k* (top→bottom) separates pane *k* from the panes below. A single-pane column, such as the Director's, has nothing to equalize.

Equal heights ⇔ split *k* has ratio `1/(N-k)` (top → `1/N`, …, bottom pair →
`1/2`). `herdr pane resize --amount` is a signed delta on a split's ratio, so
each split is driven to target by one resize: `delta = 1/(N-k) - ratio`
(rounded as `round_half_away_from_zero(v × 10⁴) / 10⁴` in binary64, written as the shortest decimal that round-trips, without exponent or trailing zeros, such as `0.1667` or `0.5`; skipped if `|delta| < 1e-3`); `delta > 0` →
`herdr pane resize --pane <pane k> --direction down --amount <delta>`, else
`--pane <pane k+1> --direction up --amount <|delta|>`. A column whose matching
`down` split count is not `N - 1` is left untouched. Columns group by exact binary64 equality of `rect.x` and run left to right; within a column, panes and splits sort by `rect.y` with a stable sort in which a missing `rect.y` sorts first. The first failed resize stops the remaining splits and columns, and its error is the rebalance failure.

Delete-time restoration anchors at the first surviving pane in `herdr pane list` whose `tab_id` equals the caller-supplied window ID:

| Tab state after close | Action |
|---|---|
| No surviving pane | Nothing to do: herdr closed the tab with its last pane |
| One pane with exactly one residual `right` split | `herdr pane resize --pane <that pane> --direction right --amount <1 - ratio>`, rounded and written as for column equalization, unless the delta is below `1e-3` |
| Otherwise | Equalize every column |

A close error that the teardown does not tolerate propagates unchanged and no
restoration runs. Every rebalance is best effort: its failure never fails a
spawn or a delete.

### 6.6 Receiving and pane input

A member runner services only its own inbox. A live bound Director with verified PTY delivery services the Director inbox even with no live members.

Interpret previews under §6.5 Push notifications. Use §6.3 `message show` to recover a body by ID.

### 6.7 Coding-agent backends

#### Registry resolution

Resolve the backend by exact token in registry order: `claude`, `codex`, `opencode`. These tokens are executable names, CLI values and stored `member_placements.coding_agent` values. Default setup, doctor and runtime backend selection use the same registry order. An unrecognized stored token fails with `invalid stored value for member_placements.coding_agent: VALUE`, exit 1.

#### Role requirements

A Director backend qualifies when it supplies both goal lifecycle controls and verified PTY delivery. Determine each capability independently.

A Member backend qualifies when it has a runner-compatible PTY lifecycle, a declaration of detection coverage and a default launch mode classified as `auto` or `manual`. The backend must detect every approval form that the default mode can render within the documented layout limits and provide a request-bound allow and deny answer for each. A default mode with no approval form satisfies the approval requirement without request rules. An approval form blocks the member on a native permission decision. Questions and startup dialogs are separate interaction classes. A form outside the matching layouts, such as a clipped operation or a pane below the rule's minimum size, requires a manual answer on the original native surface.

A backend's eligibility describes supported roles. Per-run coverage follows the backend's detection capability. Delivery also depends on host state and geometry. A backend without detection records `coverage=unknown`. Optional detection, composer and answer capabilities are declared independently. Use §6.9 Delivery method and interaction priority for ordinary input when a capability is absent. Use §6.9 Request-bound permission responses for a detected request with an applicable answer plan.

##### PTY delivery requirement

Register the running session through §6.3 `fleet create`. Verify the live PTY child's executable identity against the resolved backend executable and probe that executable's native version. Require the parsed native version to meet or exceed the frontend's minimum by SemVer precedence. Compare major, minor and patch numerically, apply prerelease ordering and ignore build metadata. Verify the live editor independently. Apply §6.9 Director PTY capability before binding delivery and §6.9 Recipient PTY delivery to decide when the bound wrapper can type. A bound Director can receive outstanding messages after the last ordinary member exits. Launch is independent of these registration checks.

| Backend | Supported Director frontend | Minimum native version |
|---|---|---|
| `claude` | Claude Code, `claude` (`claude`) | `2.1.337` |
| `codex` | Codex, `codex --no-daemon` (`codex_no_daemon`) | `0.177.3` |
| `opencode` | OpenCode, `opencode mini --standalone` (`opencode_mini_standalone`) | `2.4.5` |

##### Goal requirement

Use native goal lifecycle controls when available. An extension qualifies when it provides set, status, pause, resume, clear and complete. Preserve the goal across context compaction and a restart of the same session. Continue active work automatically within the host's execution and budget limits. The host retains lifecycle and permission authority.

#### Role eligibility

| Backend | Director | Goal mechanism | Member |
|---|---|---|---|
| `claude` | yes | Native goal and transcript evaluation | yes |
| `codex` | yes | Native thread goal and lifecycle tools | yes |
| `opencode` | yes | CAFleet goal extension in `opencode mini --standalone`, requiring OpenCode 2.2.0 or later | yes |

Use a Director preview frontend that meets the minimum version under § PTY delivery requirement. Claude background work can defer native goal evaluation. Codex goal accounting can be subject to a native token budget.

#### Shared-server signatures

For caller ancestry verification (§6.3 Caller pane verification), examine each ancestor against the signatures in backend registry order regardless of the selected backend. The Codex signature is a token whose final `/` separated path component is `codex`, followed somewhere later by the token `app-server`. A signature with multiple subcommand tokens matches a contiguous run of those tokens after the program token. Form the label from the backend token and the subcommand tokens joined by spaces. The current label is `codex app-server`.

Shared-server tools inherit the server's environment. The Codex Director launch and member argv use `--no-daemon` to keep the tool ancestry local to the pane. Apply §6.3 Caller pane verification during registration. OpenCode has no shared-server signature and uses a private server via `mini --standalone`. With `opencode serve --service`, the ancestry check refuses a second client whose pane process is outside the tool's ancestry.

#### Contract error strings

Resolve policy and apply §6.3 Validation order. For backend availability, read `HOME` first, including when an override is present, then resolve the selected backend's config directory (§6.3 Config-dir resolution), resolve its executable (§6.9 Native executable resolution), and for OpenCode read `<config dir>/agents/<resolved mode>.md`. Only OpenCode requires a launch preset. Availability fails with exit 1.

| Failed check | Error body |
|---|---|
| `HOME` is unset | `HOME is not set` |
| `HOME` or the selected config variable is invalid UTF-8 | `<VAR> is not valid UTF-8` |
| The selected config variable is relative or empty | `<VAR> must be an absolute path (got '<value>')` |
| PATH lookup misses | `binary <name> not found on PATH` |
| The selected OpenCode preset is missing or unreadable | `cannot read opencode agent preset at <preset>: <cause>; run 'cafleet setup --coding-agent opencode' first` |

The selected config variable, when set, is forwarded to the launched member with its original value (§6.3 Member environment). Setup installs the shipped rules and presets under the selected directory (§6.3 Asset installation). Database selection follows its own resolution in §6.3.

#### Per-backend spawn argv (exact, token-by-token)

The PTY runner starts the resolved native executable as `argv[0]` (§6.9 Native executable resolution), in the selected working directory and environment. Append the following tokens, substituting the resolved policy from §6.9 Launch policy and capability registry and the member's display name where indicated.

| Backend | Tokens after `argv[0]` |
|---|---|
| `claude` | `--permission-mode`, `MODE`, `--prompt-suggestions`, `false`, `--allowedTools`, `Bash(cafleet message *)`, `--name`, `DISPLAY_NAME`. |
| `codex` | `--no-daemon`, then `--approve-for-me` for resolved mode `approve-for-me`. For `on-request` or `never`, append `--ask-for-approval`, `MODE`, `--sandbox`, `workspace-write` instead of the single approval flag. |
| `opencode` | `mini`, `--standalone`, `--agent`, `MODE`. |

Next append the model pair if supplied, then the effort tokens if supplied, then the rendered prompt. For Claude and Codex the prompt occupies one positional token. For OpenCode append `--prompt` followed by the prompt token. Omit all tokens for an absent model or effort. Preserve each token literally, including the Claude allow rule and any whitespace in the prompt. Claude's `--name` ends its variadic `--allowedTools` argument before the prompt.

#### Model selection

With a supplied model append `--model`, `MODEL`. Claude and Codex forward its value verbatim for native validation. OpenCode splits at the first `/` and requires nonempty provider and model segments. The model segment may contain more slashes. Failure exits 2 with `Error: --model for the opencode backend must be '<provider-id>/<model-id>' (got '<value>').` When absent, the native binary selects its configured model.

#### Reasoning effort

Validate a supplied effort before spawn or registration. On rejection, exit 2 with the corresponding message.

| Backend | Accepted levels | Tokens | Rejection |
|---|---|---|---|
| `claude` | `low`, `medium`, `high`, `xhigh`, `max` | `--effort`, `EFFORT` | `Error: --effort for the claude backend must be one of low, medium, high, xhigh, max (got '<value>').` |
| `codex` | `minimal`, `low`, `medium`, `high`, `xhigh` | One token, `--config=model_reasoning_effort=EFFORT` | `Error: --effort for the codex backend must be one of minimal, low, medium, high, xhigh (got '<value>').` |
| `opencode` | None | — | `Error: opencode does not support reasoning effort.` |

#### Backend capabilities

| Backend | Native command boundary | Native pane title |
|---|---|---|
| `claude` | Native permission rules, hooks and managed policy, with classifier review under `auto` | `--name DISPLAY_NAME` can retitle a tmux pane |
| `codex` | Kernel-enforced workspace-write sandbox and native permission rules | Use the recorded multiplexer placement |
| `opencode` | Native preset permission map. `cafleet-ask` prompts for unmatched shell commands and `cafleet` denies them. | Use the recorded multiplexer placement |

CAFleet names panes independently of the native application (§6.5 Window and pane naming). A herdr label remains independent of the terminal title. Each backend accepts the leading-`!` native shell input used by `member exec`. Apply §6.9 Delivery method and interaction priority before dispatch. The Director authorizes explicit pane input under the Director's host rules. Member tool authorization covers tool calls and supplies no assurance of a second permission check on native input. Supported member broker invocations run as separate commands. A native preview submitted during a Claude turn queues behind that turn. Codex can insert the submitted preview into the running turn. In both cases CAFleet leaves the turn running.

#### Claude permission posture

Native directory consent, when requested, precedes readiness. In `auto`, an allowed call can run directly and other calls are reviewed by the native classifier, subject to applicable asks, denies, managed restrictions and blocking `PreToolUse` hooks. `allowManagedPermissionRulesOnly` makes the host disregard the spawn-time allow rule. If automatic review is unavailable, the host can show native forms. Apply the backend's question and permission handling in §6.9. Explicit `dontAsk` permits built-in read-only commands, in-scope reads and allowed calls and denies other calls, including asks. Protected native paths remain protected by the host.

Claude's spawn rule covers member broker commands. The runner command guard applies independently (§6.3). Directors can set native ask rules for `Bash(cafleet member prompt *)`, `Bash(cafleet member exec *)` and `Bash(cafleet member press *)` alongside individual broker allow prefixes (`Bash(cafleet message send *)` and `Bash(cafleet message show *)`). Ask takes precedence over allow. An `Edit` or `Write` setting applies to sessions loading that settings file. A read rule for relocated skills scopes its path to `<CLAUDE_CONFIG_DIR>/skills/**`.

#### Codex sandbox and configuration

All listed member policies select workspace-write. Apply the inherited `config.toml` and the native approval policy. `sandbox_workspace_write.writable_roots` extends writable locations, including for a selected database outside the effective writable roots. `sandbox_workspace_write.network_access = true` grants network access to sandboxed commands, including multiplexer socket access blocked by the network restriction. Directory consent, including for worktrees, follows the native project trust scope (`trust_level` under `[projects."<absolute path>"]`).

A matching allow rule or approved escalation authorizes execution outside the sandbox. `on-request` uses the selected reviewer (`user` for a native prompt or `auto_review` for automatic review). `approve-for-me` selects automatic review and its workspace-write sandbox together. `never` allows commands already authorized under native rules and refuses operations that require a new approval. Managed rules continue to apply.

#### codex rules file

Setup installs the exact bytes of `assets/presets/codex/cafleet.rules` under `<codex home>/rules/cafleet.rules`. Codex loads the directory's `*.rules` files at startup. The shipped rules allow `["cafleet", "message", "send"]` and `["cafleet", "message", "show"]` as token prefixes. Use the scope and option placement of §6.3 `permissions.allow` coverage. Select the strictest matching decision in order `forbidden`, `prompt`, `allow`. Wrappers and variable expansion can change whether a command matches. The runner still applies the Director-only command guard.

#### opencode preset

OpenCode launches with the resolved mode's preset (§6.3 Asset installation and §6.7 Per-backend spawn argv). OpenCode finds agents in the default config and the directory selected by `OPENCODE_CONFIG_DIR`. Definitions with the same name can merge. The selected preset allows the broker shell globs with their arguments. Pass an explicit database URL after the subcommand. The matching contract covers individual shell commands in configurations without MCP servers. Permission to run a command also permits the code and hooks it executes, and file-tool denials apply to those tools only. For example, `message send --file` reads the specified file as the message body.

Under `cafleet-ask`, unmatched shell commands open a request on the original native surface. Apply §6.9 to detect and answer supported requests. A layout-limited request or a free-form reason uses the original native surface. Under `cafleet`, unmatched commands fail without a permission request. Non-shell permissions in the shipped presets produce no question form. Both presets deny the plugin's `cafleet` tool action. CAFleet ships no MCP stanzas.

#### Native suggestions

A native suggestion is painted guidance outside the editable buffer. Use the backend's suggestion style. For whole-editor admission and text extraction, apply §6.9 Whole-editor inspection and §6.9 Composer-text extraction, including the editable region, painted width, styles, cursor, wrapped rows and mode. A fully native-styled suggestion can be omitted from the editor payload. Preserve user text and mixed-style suffixes even when the cursor has returned to the prompt. The OpenCode empty-composer rules require the normal agent footer; shell mode displays `esc normal`. The local rule matcher and its style predicate are defined by §6.9 Detection algorithm.

#### Director extensions

The OpenCode Director starts its own server with `opencode mini --standalone` and the default agent, allowing installed plugins to use the launcher's environment. The `cafleet` V2 plugin registers the goal command, context hook, event handlers and tools. The default Director agent permits action `cafleet`. A host policy that overrides that allow needs an effective `{ "action": "cafleet", "resource": "*", "effect": "allow" }` for the tools to run.

**Tool authorization.** Each tool asserts native action `cafleet` with the current session ID and agent, source `{type: "tool", messageID, id}` and its tool name as the sole resource. Then read the trimmed UTF-8 path from `cafleet.executable` beside the plugin and require an executable file. A record failure returns `{ok: false, error}` naming the record, the cause and `run 'cafleet setup --coding-agent opencode'`. Run the recorded executable with the server's environment and a ten-second timeout. Prepend `--database-url URL` when the given URL is nonempty, then pass `member show DIRECTOR_ID --json`. Accept exit 0 with JSON `kind` of `director`. Return `{ok: false, error}` otherwise, with `cafleet tools run only in a Director session: ` followed by trimmed stderr, the process error message if stderr is empty, or an empty suffix if neither exists. The verification uses the supplied identity, so it stops a member using its own ID.

**Storage.** For each native session ID, store `{objective, status, generation, continuations, idle_streak}` under `goal/<sessionID>`. A goal write stores the record first, then puts the native instruction entry `cafleet-goal`:

```text
CAFleet goal (STATUS): OBJECTIVE
While the goal is active, keep working toward it; call cafleet_goal_progress after each step and cafleet_goal_complete when it is achieved.
```

Every generation bump increments the persistent `goal-generation/<sessionID>` counter before writing the new goal. Start from zero when the counter is absent. Clear increments the counter, removes the goal and removes the instruction entry, in that order. On the first command, verified tool call or subscribed event on each server for a session, load the goal and restore the entry if active. Mark the restoration check complete after successful access. Servers sharing the OpenCode data directory share stored goals. Serialize commands, tool goal operations and events per session, reading state inside that serialization. A failed operation leaves successful writes in place and subsequent operations can run.

**Operations.** Trim the text passed to `/cafleet-goal`. Match `status`, `pause`, `resume`, `clear` and the empty string exactly. Treat other text as a new objective. The three tools take a required integer `director_id` and optional string `database_url`. Progress also requires string `note`, and complete requires string `summary`. Reject extra input keys. Return the JSON text in the tool's `content` field.

| Operation | Effect after authorization where applicable |
|---|---|
| Empty command or `status` | Queue `[cafleet goal] status: JSON` with `resume: true`, using the stored record or JSON `null`. |
| Set | Create an `active` goal in a new generation with zero continuations and idle streak, then queue its first continuation. |
| `pause` | Write `paused` in a new generation. |
| `resume` | Write `active` in a new generation with both counters reset, then queue its first continuation. |
| `clear` | Remove the goal and entry as defined above. |
| `cafleet_goal_status` | Return the stored goal or JSON `null`. |
| `cafleet_goal_progress` | Write the goal with `idle_streak: 0`, mark the current turn as having made progress and return `{ok: true}`. |
| `cafleet_goal_complete` | Write `complete` in a new generation, mark the current turn as having made progress and return `{ok: true}`. |

With no goal, pause, resume and clear fail with `no CAFleet goal is set for this session`. Progress and complete return `{ok: false, error}` with that same text. Pause, resume, progress and complete accept any existing goal state.

**Continuation.** Before enqueueing, increment and persist `continuations`. Queue a synthetic item with `delivery: "queue"`, metadata `{cafleetGoalGeneration: GENERATION}` and this text:

```text
[cafleet goal] Continue working toward the active goal: OBJECTIVE. Call cafleet_goal_progress after each step and cafleet_goal_complete when it is achieved.
```

After successful enqueue, remember the inbox item ID and generation on that server. On delivery of a remembered ID, mark the session turn as a continuation with no progress yet. On the native context hook, examine the user-message tail after the last assistant message. For a message with a text part beginning `[cafleet goal] Continue working toward the active goal: `, keep it only if the goal is active and its generation matches or is absent. Resolve generation first from the in-memory ID map, then message metadata. Preserve earlier history.

On execution succeeded or interrupted, clear the in-memory turn marker. For an active goal, a user interruption pauses it in a new generation. Other interruptions leave the stored goal active. On success increment the idle streak if the marked continuation made no progress. At idle streak 3, pause and queue `[cafleet goal] paused: no progress in 3 consecutive continuation turns; the operator resumes it with /cafleet-goal resume`. Otherwise, at 50 issued continuations pause and queue `[cafleet goal] paused: reached 50 continuations; the operator resumes it with /cafleet-goal resume`. Use `resume: false` for both notices. Below both limits, queue another continuation.

If a set or resume enqueue fails after the updated goal is written, attempt to pause it in a new generation preserving the written continuation count. Log a pause failure and return the original enqueue error. On event-handler failure, log the failure and try to pause any active goal and queue `[cafleet goal] paused: the goal cannot continue (CAUSE); the operator resumes it with /cafleet-goal resume` with `resume: false`. Log any failure of that recovery and continue processing events. Inspect persisted state for the result of a partially completed operation.

### 6.8 Configuration

Select the database independently of backend configuration (§6.3 Database selection and Config-dir resolution). CAFleet uses no `CAFLEET_*` environment settings. A custom database URL bypasses the default-path lookup only for selection. Availability checks obtain the home directory before resolving a backend override. Spawn-prompt substitution and event action rendering compare the selected URL with the default. See §6.3 Member environment for forwarding a backend override to the new session.

### 6.9 Member PTY runtime

#### Launch policy and capability registry

`cafleet member create --permission-mode <MODE>` selects a launch policy. Resolve the coding-agent backend first, validate `MODE` against that backend's typed launch-policy catalog, then allocate the member or pane. An omitted value selects the backend default below; an empty, unsupported or unavailable explicit value fails with usage exit `2`, naming the backend and supported choices. Selection is launch-only and is independent of Director policy; it introduces no fleet inheritance, environment default or live policy mutation.

| Backend | Ordered choices (mode and class) | Default mode |
|---|---|---|
| `claude` | `default` manual, `manual` manual, `dontAsk` auto, `acceptEdits` manual, `auto` auto, `bypassPermissions` auto, `plan` manual | `auto` |
| `codex` | `on-request` manual, `never` auto, `approve-for-me` auto | `approve-for-me` |
| `opencode` | `cafleet` auto, `cafleet-ask` manual | `cafleet-ask` |

Use the table's backend and mode order for §6.3 Help text and catalog iteration. The class describes operator interaction. The resolved mode selects the permission arguments in §6.7 Per-backend spawn argv (exact, token-by-token).

| Class | Definition |
|---|---|
| `auto` | Native automatic review or a fixed allow/deny policy: a command the policy does not settle goes to the automatic reviewer, or is allowed or denied without a native prompt. An `auto` mode may still raise an approval prompt when its reviewer escalates. |
| `manual` | Native interactive approval: the backend asks a human on its native surface for operations its rules do not settle. |

Claude `dontAsk` denies tools that are not pre-approved without prompting, Claude `bypassPermissions` allows without prompting, and Codex `never` returns failures without asking, so each is a fixed policy. Claude `acceptEdits` and `plan` still prompt. When an approval prompt that the run's backend recognizes appears in a member pane, the runner reports it as `interaction_opened`, and the Director answers it with a single-request allow or deny through the permission commands (§6.3 Permission commands).

Apply the registry to every native version. Preserve the requested spelling of a Claude mode, including `manual` and `default`. Codex `on-request` and `never` inherit the user's configuration, including `approvals_reviewer`. OpenCode presets follow §6.7 opencode preset. Route refused operations to the Director (§ Director consumption and continuation).

Creation success establishes that the child was spawned, not that its native policy was accepted. A fast native exit after spawning, including policy rejection, produces `runner_exited` with the actual code/signal and a Director inbox event; the runner preserves the chosen mode rather than retrying with another one. An error from the spawn operation itself still fails creation and follows compensation. There is no post-spawn liveness window.

Record the supplied mode as `requested_mode` with `mode_source=explicit`, even when it equals the default. Omission records `requested_mode=null` and `mode_source=default`. In both cases record the effective selection in `resolved_mode` and the exact non-secret permission and sandbox tokens in `permission_argv_json`. Examples of this launch intent follow.

| Selection | `requested_mode` | `resolved_mode` | `mode_source` | `permission_argv_json` |
|---|---|---|---|---|
| Omitted Claude | `null` | `auto` | `default` | `["--permission-mode","auto"]` |
| Omitted Codex | `null` | `approve-for-me` | `default` | `["--approve-for-me"]` |
| Explicit Codex `never` | `never` | `never` | `explicit` | `["--ask-for-approval","never","--sandbox","workspace-write"]` |

An installed version, argv or the backend definition alone proves no effective authorization decision.

Launch is independent of the terminal capabilities (§ Backend terminal behavior). A backend without detection yields `coverage=unknown` and an initial coverage notification. The runner records the selected mode, permits manual terminal input and selects delivery fallback for an operation without a plan. The `cafleet` OpenCode preset's returned denials continue through member evidence routing; returned tool responses are observable only when the native terminal exposes them.

##### Native executable resolution

`member create` resolves the backend's binary to one absolute executable path during the backend availability check, using the creator process's `PATH`. It searches the absolute `PATH` entries in order, skipping empty and relative entries, and selects the first `<entry>/<binary>` that is a regular file with an execute permission bit after following symbolic links. The selected path is used as found, without symbolic-link resolution, so a link or wrapper keeps its own name. When no entry matches, creation fails before registration with exit 1 and `Error: binary <name> not found on PATH`.

The version probe below runs that exact path, and the same path is `argv[0]` of the runner's literal child argv; the pane's own `PATH` and shell configuration play no part in selecting the native executable. A selected path that is not valid UTF-8 fails argv construction with `native executable must be an absolute UTF-8 path (got <path>)`, exit 1.

##### Native version probe

`member create` records the installed native version of the resolved backend as diagnostic metadata: the version appears in the run record, the event evidence object and `permission inspect`, and it selects nothing. After launch-policy validation and the backend availability check, and before registration, it runs the resolved executable (§ Native executable resolution) with exactly the argument `--version`, so each backend reports its own version. The probe has null stdin and captures at most 4096 bytes each of stdout and stderr. It runs after slot selection and before spawn-prompt validation, under the smaller of two seconds and the remaining ten-second creation budget. A probe still running at its bound is killed.

The probe yields a version only when it exits with status `0` and the first stdout line has exactly one whitespace-separated token that, after stripping one leading `v`, parses as canonical SemVer `major.minor.patch` with optional prerelease and build metadata. That stripped token is recorded as the run's `native_version`. An incomplete version such as `2.1` is not a version token and is never normalized into one:

| First stdout line | Recorded `native_version` |
|---|---|
| `2.1.302 (Claude Code)` | `2.1.302` |
| `codex-cli 0.163.0` | `0.163.0` |
| `opencode v2.1.4` | `2.1.4` |
| `2.1.4` | `2.1.4` |
| `claude 2.1.310-beta.1+build.7` | `2.1.310-beta.1+build.7` |
| `v2.1.4 2.1.5` | Probe failure: several version tokens |
| `tool 2.1` | Probe failure: no version token |

A probe that fails a rule above, cannot start, times out or prints non-UTF-8 output records `native_version` null, and creation continues with the backend's terminal behavior and its coverage. The command writes one stderr line, `Warning: native version unavailable for BACKEND: CAUSE.`, and leaves its stdout text and JSON unchanged. `CAUSE` is `<backend> --version <detail>`:

| Failure | `<detail>` |
|---|---|
| The executable cannot start | `could not start: <io error>` |
| The process is still running at its bound | `did not finish within its deadline` |
| The process exited but its output stayed open at the bound | `output did not close within its deadline` |
| Reading its output fails | `output could not be read: <io error>` |
| A nonzero exit whose stderr's first line is non-blank | `exited with <status>: <line>` |
| Any other nonzero exit | `exited with <status>` |
| Non-UTF-8 stdout | `printed non-UTF-8 output` |
| No stdout line | `printed no output` |
| No version token, or several | `printed no version token`, `printed several version tokens` |

`<status>` is the operating system's exit-status description, implementation-defined.

##### Backend terminal behavior

Select member behavior by backend alone and retain native version as evidence. The runner uses the same detection coverage at launch, observation initialization and recovery, including after a failed probe. Record `coverage=tested` when the backend defines detection, and `coverage=unknown` otherwise. Historical reads preserve recorded coverage. Recovery reports a recorded `tested` coverage whose backend currently lacks detection.

Detection, editor verification, submission and answers are independent capabilities. An unfamiliar screen can yield `unknown` or `unknown_interaction`. An answer requires a fresh matching request and the gates below. Manual operation remains available, and an operation with no submission plan uses § Delivery method and interaction priority. Director delivery additionally requires the minimum frontend version and live editor verification specified by §6.7 PTY delivery requirement. Required behavior definitions are invariants.

The tables give raw observation tests. Apply § Whole-editor inspection for native layout and mode validation and § Detection algorithm for unique matches and conflicts. Regions and candidate matchers consume logical lines unless marked **region**. Read each region bound as opening pattern → closing pattern. The markers **opening boundary** and **closing boundary** in the matcher column refer to that row's region patterns. Every listed matcher is required. In patterns, expand `⟨S⟩` to the Unicode White_Space class `[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]`, `⟨N⟩` to its negation, and `⟨NBSP⟩` to `\x{a0}`. Capture `operation` as the request operation and `label` as the associated choice text. Only composer observations carry verified noninteraction, subject to the whole-editor guards.

###### Claude observations and answers

Interaction regions read sidebar-clipped lines using `│` (§ Diff sidebar clipping). Composer regions read the original viewport. Both screen modes qualify.

| Repeated pattern | Expression |
| --- | --- |
| Bash heading | `^ Bash command(?:⟨S⟩+[0-9]+ of [0-9]+)?⟨S⟩*$` |
| permission footer | <code>^ (?:Esc to cancel · Tab to amend&#124;tab to amend · (?:ctrl\+x r to report unwanted prompt · )?esc to cancel)⟨S⟩*$</code> |
| operation box | `(?m)^╌{3,}\n(?P<operation> [^\n]+(?:\n [^\n]+)*)\n╌{3,}$` |
| question | `^ Do you want to proceed\?⟨S⟩*$` |
| focus marker | `^ ❯ [1-9]\. ` |
| allow label | `^ [❯ ] 1\. (?P<label>Yes)⟨S⟩*$` |
| chat prompt | `^❯⟨NBSP⟩` |
| deny label | `^ [❯ ] 3\. (?P<label>No)⟨S⟩*$` |
| pending question notice | `^Claude has a question for you — it shows once you send or clear what you're typing\.⟨S⟩*$` |
| question tab heading | <code>^(?: &#124;←⟨S⟩+)[☐☒✔]⟨S⟩⟨N⟩</code> |

| Rule ID | Observation and priority | Region bounds | Limit and cursor | Required matches |
| --- | --- | --- | --- | --- |
| `claude-auto-check-notice` | `question`, 100 | `  Auto mode can't check actions in this session` → `  enter to stay in auto mode · shift+tab to leave for accept edits mode and stop · esc to cancel` | 24 rows, `inside` | Both whole lines with optional trailing padding and the instruction to approve each action manually. |
| `claude-auto-check-permission` | `permission_request`, 100 | Bash heading → permission footer | 24 rows, `inside` | Boxed operation followed by the dedicated auto check explanation, proceed question, unnumbered No then Yes and footer. |
| `claude-bash-permission` | `permission_request`, 100 | Bash heading → permission footer | 24 rows, `inside` | `heading` **opening boundary**<br>`operation` **region** operation box<br>`approval` `^ This command requires approval⟨S⟩*$`<br>`question` question<br>`focus` focus marker<br>`allow` allow label<br>`deny` `^ [❯ ] 4\. (?P<label>No)⟨S⟩*$` |
| `claude-auto-ask-permission` | `permission_request`, 100 | Bash heading → permission footer | 24 rows, `inside` | `heading` **opening boundary**<br>`request` **region** Bash Ask form below<br>`question` question<br>`focus` focus marker<br>`allow` allow label<br>`deny` `^ [❯ ] 2\. (?P<label>No)⟨S⟩*$` |
| `claude-bash-permission-auto-tip` | `permission_request`, 100 | Bash heading → permission footer | 24 rows, `inside` | `heading` **opening boundary**<br>`request` **region** ordered Bash auto-tip form below<br>`focus` focus marker<br>`allow` allow label<br>`deny` `^ [❯ ] 4\. (?P<label>No)⟨S⟩*$` |
| `claude-read-outside-permission` | `permission_request`, 100 | `^ Read outside the working directories⟨S⟩*$` → permission footer | 24 rows, `inside` | `heading` **opening boundary**<br>`operation` **region** operation box<br>`question` `^ Allow this read outside the working directories\?⟨S⟩*$`<br>`focus` focus marker<br>`keep_allowing` `^ [❯ ] 1\. Yes, and keep allowing any reads outside the working directories⟨S⟩*$`<br>`block_from_now` `^ [❯ ] 2\. No, and block reads outside the working directories from now on⟨S⟩*$`<br>`deny` `^ [❯ ] 3\. (?P<label>No, and ask again next time)⟨S⟩*$`<br>`allow` `^ [❯ ] 4\. (?P<label>Yes, but ask again next time)⟨S⟩*$` |
| `claude-bash-permission-no-tip` | `permission_request`, 100 | Bash heading → permission footer | 24 rows, `inside` | `heading` **opening boundary**<br>`operation` **region** operation box<br>`question` question<br>`focus` focus marker<br>`allow` allow label<br>`remember` <code>^ [❯ ] 2\. Yes, and (?:always allow access to ⟨N⟩.* from this project&#124;don’t ask again for: ⟨N⟩.*)⟨S⟩*$</code><br>`deny` deny label |
| `claude-read-file-permission` | `permission_request`, 100 | `^ Read file(?:⟨S⟩+[0-9]+ of [0-9]+)?⟨S⟩*$` → permission footer | 24 rows, `inside` | `heading` **opening boundary**<br>`operation` **region** operation box<br>`question` question<br>`focus` focus marker<br>`allow` allow label<br>`remember` unique choice 2 in either Read file form below<br>`deny` deny label |
| `claude-edit-file-permission` | `permission_request`, 100 | `^ Edit file(?:⟨S⟩+[0-9]+ of [0-9]+)?⟨S⟩*$` → permission footer | 24 rows, `inside` | `heading` **opening boundary**<br>`operation` **region** `(?m)^ Edit file(?:⟨S⟩+[0-9]+ of [0-9]+)?⟨S⟩*\n (?P<operation>[^\n]*⟨N⟩)⟨S⟩*\n╌{3,}$`<br>`question` `^ Do you want to make this edit to ⟨N⟩.*\?⟨S⟩*$`<br>`focus` focus marker<br>`allow` allow label<br>`remember` `^ [❯ ] 2\. Yes, and switch to accept edits ⟨N⟩`<br>`deny` deny label |
| `claude-create-file-permission` | `permission_request`, 100 | `^ Create file(?:⟨S⟩+[0-9]+ of [0-9]+)?⟨S⟩*$` → permission footer | 24 rows, `inside` | `heading` **opening boundary**<br>`operation` **region** `(?m)^ Create file(?:⟨S⟩+[0-9]+ of [0-9]+)?⟨S⟩*\n (?P<operation>[^\n]*⟨N⟩)⟨S⟩*\n╌{3,}$`<br>`question` `^ Do you want to create ⟨N⟩.*\?⟨S⟩*$`<br>`focus` focus marker<br>`allow` allow label<br>`remember` `^ [❯ ] 2\. Yes, and switch to accept edits ⟨N⟩`<br>`deny` deny label |
| `claude-auto-startup` | `question`, 100 | `^  Teach auto mode about your environment\?⟨S⟩*$` → `^  Enter to confirm · Esc to cancel⟨S⟩*$` | 14 rows, `inside` | `heading` **opening boundary**<br>`focus` `^  ❯ [1-9]\. `<br>`yes` `^  [❯ ] 1\. Yes⟨S⟩*$`<br>`not_now` `^  [❯ ] 2\. (?P<label>Not now)⟨S⟩*$`<br>`dont_show` `^  [❯ ] 3\. (?P<label>Don't show again)⟨S⟩*$`<br>`footer` **closing boundary** |
| `claude-auto-env-setup-wizard` | `question`, 100 | `^   Teach auto mode about your environment\?⟨S⟩*$` → `^   ←/→ to change · Enter to continue · Esc to cancel⟨S⟩*$` | 14 rows, `inside` | `heading` **opening boundary**<br>`focus` `^   ❯ ⟨N⟩`<br>`footer` **closing boundary** |
| `claude-auto-default-nudge` | `question`, 100 | `^ Make auto mode your default permission mode\?⟨S⟩*$` → <code>^   (?:❯ &#124;  )No, keep ⟨N⟩.*$</code> | 10 rows, `inside` | `heading` **opening boundary**<br>`focus` `^   ❯ ⟨N⟩`<br>`accept` <code>^   (?:❯ &#124;  )(?P&lt;label&gt;Yes, set auto mode as my default permission mode)⟨S⟩*$</code><br>`decline` <code>^   (?:❯ &#124;  )(?P&lt;label&gt;No, keep ⟨N⟩.*?)⟨S⟩*$</code> |
| `claude-question-pending-notice` | `question`, 100 | pending question notice → same | 1 row, `any` | `notice` **opening boundary** |
| `claude-ask-user-question` | `question`, 100 | question tab heading → `^Enter to select · (?:[^·]+ · )+Esc to cancel⟨S⟩*$` | 60 rows, `any` | `heading` **opening boundary**<br>`chat` <code>^(?:❯ &#124;  )[1-9]\. Chat about this⟨S⟩*$</code><br>`footer` **closing boundary** |
| `claude-ask-user-question-review` | `question`, 100 | question tab heading → <code>^(?:❯ &#124;  )[1-9]\. Cancel⟨S⟩*$</code> | 60 rows, `any` | `heading` **opening boundary**<br>`review` `^Review your answers⟨S⟩*$`<br>`submit` <code>^(?:❯ &#124;  )[1-9]\. Submit answers⟨S⟩*$</code><br>`cancel` **closing boundary** |

The tabbed Ask layout also supplies `claude-ask-user-question` and `claude-ask-user-question-review` with the same cursor, limit and exclusions. Require a heading starting with two spaces and `Ask  `, a nonempty tab title and a final `Submit` tab. The footer reads `  ↑/↓ to navigate · ←/→ to switch · enter to select · esc to cancel`. Require a unique focused numbered option at two spaces of indentation. A question includes a numbered `Type something else` row. Review includes `1. Submit answers` followed by `2. Cancel`. Allow trailing padding.

For the auto check permission, require the exact line ` Auto mode can't check actions in this session, so this one needs your approval`. Allow blank rows around the explanation and after the choices, and trailing padding. Require a unique focus marker on one of the two choices, with the question and both choices on consecutive rows. Normalize the operation with one space of margin. Map Yes to `allow-once` and No to `deny-once`.

The Bash Ask form requires a boxed operation and a rule explanation. The form with a vertical gutter requires a line matching `^ │ Ask rule ⟨N⟩` and a line reading `/permissions to let auto mode decide`. For forms without a gutter, match one of the following pairs on consecutive logical lines. In a user-settings rule, `Bash` may include a parenthesized pattern. A pattern starts with a non-whitespace character and contains no parentheses or line breaks.

| Explanation | Next line |
|---|---|
| `Rule Bash from user settings says to ask.` | `/permissions to update rules` |
| `Rule Bash from user settings overrides auto mode.` | `/permissions to let auto mode decide` |
| `Ask rule Bash(PATTERN) overrides auto mode for this command.` | `/permissions to let auto mode decide` |

In the forms without a gutter, allow blank rows after the operation box and after the explanation pair. Require the proceed question followed by the exact choices `1. Yes` and `2. No` on consecutive logical lines. Require the unique focus marker on one of those two choices. Allow blank rows after choice 2, then require the permission footer at the end of the region. Allow trailing row padding.

The ordered Bash auto-tip form starts at the operation box. After its closing separator, allow blank rows, then require the proceed question and choices 1 through 4 in order, including any specified continuation lines. Choice 2 reads `Yes, and always allow access to ⟨N⟩.* from this project` or `Yes, and don’t ask again for: ` followed by a nonempty command pattern ending in ` *` or the exact displayed operation. An exact operation may use one continuation line indented by six ASCII spaces. After removing trailing row padding, join the two nonempty fragments with one ASCII space and require equality with the operation extracted from the box. Choice 3 reads `Yes, and switch to auto mode · auto mode handles these prompts for you`. It may break once after `handles` or `these`, with the remaining words indented by six ASCII spaces on the next logical line. Require the complete text. Allow blank rows after choice 4, then require the permission footer at the end of the region. Allow trailing whitespace within each question, choice and footer line. Require exactly one focus marker in the region, on one of the four choices.

In the directory-access Read file form, choice 2 matches `^ [❯ ] 2\. Yes, allow reading from ⟨N⟩`. In the session-mode Read file form, require a boxed `Read(target)` on one logical line with a nonempty target that starts with a non-whitespace character. After the box, allow blank rows, then require the proceed question and choices 1, 2 and 3 on consecutive logical lines. Choice 2 reads `Yes, and switch to accept edits (auto-approve file edits and common file commands) for this session`. Require the focus marker on one of the three choices. Allow blank rows after choice 3, then require the permission footer at the end of the region. Allow trailing row padding in the operation, question, choices and footer.

| Rule ID | Observation and priority | Region bounds | Limit and cursor | Required matches |
| --- | --- | --- | --- | --- |
| `claude-idle-composer` | `composer_empty`, 50 | chat prompt → same | 1 row, `at_end` | `prompt` `^❯⟨NBSP⟩ *$` |
| `claude-suggestion-composer` | `composer_empty`, 50 | chat prompt → same | 1 row, `after_prompt` | `prompt` **opening boundary** |
| `claude-composer-text` | `composer_text`, 40 | <code>^(?:[❯!]⟨NBSP⟩&#124;─+ ↑ [0-9]+ more ─)</code> → `^─+$` | 60 rows, `inside` | `prompt` **opening boundary** |

| Rule ID | Extraction, frame or style evidence |
| --- | --- |
| `claude-bash-permission` | Operation from `operation`. Normalize with 1 ASCII space of margin on all rows.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `claude-suggestion-composer` | Suggestion cells carry the faint flag. |
| `claude-auto-ask-permission` | Operation from `operation`. Normalize with 1 ASCII space of margin on all rows.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `claude-bash-permission-auto-tip` | Operation from `operation`. Normalize with 1 ASCII space of margin on all rows.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `claude-read-outside-permission` | Operation from `operation`. Normalize with 1 ASCII space of margin on all rows.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `claude-bash-permission-no-tip` | Operation from `operation`. Normalize with 1 ASCII space of margin on all rows.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `claude-read-file-permission` | Operation from `operation`. Normalize with 1 ASCII space of margin on all rows.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `claude-edit-file-permission` | Operation from `operation`.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `claude-create-file-permission` | Operation from `operation`.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `claude-auto-startup` | Persistent choices in order `not-now` from `not_now`, `dont-show-again` from `dont_show`. |
| `claude-auto-default-nudge` | Persistent choices in order `accept` from `accept`, `decline` from `decline`.<br>Reject on chat prompt. |
| `claude-question-pending-notice` | Require chat prompt, reject on `^  Showing detailed transcript · ctrl\+o to toggle`. |
| `claude-ask-user-question` | Reject on chat prompt or `^  Showing detailed transcript · ctrl\+o to toggle`. |
| `claude-ask-user-question-review` | Reject on chat prompt or `^  Showing detailed transcript · ctrl\+o to toggle`. |
| `claude-composer-text` | Scroll indicator `^─+ ↑ [0-9]+ more ─.*$`. |

`claude-auto-default-nudge` and `claude-auto-check-permission` resolve focus by marker. The other Claude answer forms have no focus gate.

| Request rule ID | Answer rule ID | Action and choice | Ordered stages in hex and gate |
| --- | --- | --- | --- |
| `claude-auto-check-permission` | `claude-auto-check-allow` | allow `allow-once` | `0e` on `deny-once`, `0d` on `allow-once` |
| `claude-auto-check-permission` | `claude-auto-check-deny` | deny `deny-once` | `0d` on `deny-once` |
| `claude-bash-permission` | `claude-bash-allow-digit` | allow `allow-once` | `31` |
| `claude-bash-permission` | `claude-bash-deny-digit` | deny `deny-once` | `34` |
| `claude-auto-ask-permission` | `claude-auto-ask-allow-digit` | allow `allow-once` | `31` |
| `claude-auto-ask-permission` | `claude-auto-ask-deny-digit` | deny `deny-once` | `32` |
| `claude-bash-permission-auto-tip` | `claude-bash-auto-tip-allow-digit` | allow `allow-once` | `31` |
| `claude-bash-permission-auto-tip` | `claude-bash-auto-tip-deny-digit` | deny `deny-once` | `34` |
| `claude-read-outside-permission` | `claude-read-outside-allow-digit` | allow `allow-once` | `34` |
| `claude-read-outside-permission` | `claude-read-outside-deny-digit` | deny `deny-once` | `33` |
| `claude-read-file-permission` | `claude-read-file-allow-digit` | allow `allow-once` | `31` |
| `claude-read-file-permission` | `claude-read-file-deny-digit` | deny `deny-once` | `33` |
| `claude-edit-file-permission` | `claude-edit-file-allow-digit` | allow `allow-once` | `31` |
| `claude-edit-file-permission` | `claude-edit-file-deny-digit` | deny `deny-once` | `33` |
| `claude-create-file-permission` | `claude-create-file-allow-digit` | allow `allow-once` | `31` |
| `claude-create-file-permission` | `claude-create-file-deny-digit` | deny `deny-once` | `33` |
| `claude-bash-permission-no-tip` | `claude-bash-no-tip-allow-digit` | allow `allow-once` | `31` |
| `claude-bash-permission-no-tip` | `claude-bash-no-tip-deny-digit` | deny `deny-once` | `33` |
| `claude-auto-default-nudge` | `claude-auto-default-decline` | choice `decline` | `0e` at `accept` focus, `0d` at `decline` focus |
| `claude-auto-startup` | `claude-auto-env-setup-not-now-digit` | choice `not-now` | `32` |
| `claude-auto-startup` | `claude-auto-env-setup-dont-show-again-digit` | choice `dont-show-again` | `33` |

###### Codex observations and answers

All raw regions read the original viewport and require alternate screen when mode is known.

The Codex chat prompt pattern is `^› `.

| Rule ID | Observation and priority | Region bounds | Limit and cursor | Required matches |
| --- | --- | --- | --- | --- |
| `codex-exec-approval` | `permission_request`, 100 | `^  Would you like to run the following command\?⟨S⟩*$` → `^  Press enter to confirm or esc to cancel⟨S⟩*$` | 24 rows, `inside` | `heading` **opening boundary**<br>`environment` `^  Environment: ⟨N⟩+⟨S⟩*$`<br>`reason` `^  Reason: ⟨N⟩`<br>`operation` **region** contiguous command block below<br>`focus` `^› [1-9]\. `<br>`allow` `^[› ] 1\. (?P<label>Yes, proceed) \(y\)⟨S⟩*$`<br>`deny` `^[› ] 3\. (?P<label>No, and tell Codex what to do differently) \(esc\)⟨S⟩*$` |

After the reason, require a unique command opener `  $ ` followed by non-whitespace text. Capture any immediately consecutive continuation lines with a two-space gutter and nonblank content. Require exactly two blank logical lines after the operation and then the single-request choice 1 on its own logical line. Remove the opener from the first line, two ASCII spaces from each continuation and trailing row padding. Preserve interior spacing and join the operation lines with a newline.

| Rule ID | Observation and priority | Region bounds | Limit and cursor | Required matches |
| --- | --- | --- | --- | --- |
| `codex-idle-composer` | `composer_empty`, 50 | Codex chat prompt → same | 1 row, `at_end` | `prompt` `^›  *$` |
| `codex-suggestion-composer` | `composer_empty`, 50 | Codex chat prompt → same | 1 row, `after_prompt` | `prompt` **opening boundary** |
| `codex-composer-text` | `composer_text`, 40 | `^[›!] ` → `^ *$` | 40 rows, `inside` | `prompt` **opening boundary** |

| Rule ID | Extraction, frame or style evidence |
| --- | --- |
| `codex-exec-approval` | Operation from `operation`.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `codex-suggestion-composer` | Suggestion cells carry the faint flag. |
| `codex-composer-text` | Scroll indicator ` *[↑↓]$`. |

| Request rule ID | Answer rule ID | Action and choice | Ordered stages in hex and gate |
| --- | --- | --- | --- |
| `codex-exec-approval` | `codex-exec-allow-y` | allow `allow-once` | `79` |
| `codex-exec-approval` | `codex-exec-deny-digit` | deny `deny-once` | `33` |

###### OpenCode observations and answers

All raw regions read the original viewport and require primary screen when mode is known. The measured compact permission flow requires a fully painted layout at widths of at least 36 columns. Its command box still has to fit and match.

The OpenCode chat gutter pattern is `^┃ `.

| Rule ID | Observation and priority | Region bounds | Limit and cursor | Required matches |
| --- | --- | --- | --- | --- |
| `opencode-shell-permission` | `permission_request`, 100 | `^  △ Permission required⟨S⟩*$` → `  ⇆ select  enter confirm  esc reject⟨S⟩*$` | 24 rows, `any` | `heading` **opening boundary**<br>`shell` <code>^   # Shell command(?:⟨S⟩&#124;$)</code><br>`operation` **region** `(?m)^  \$ (?P<operation>⟨N⟩[^\n]*(?:\n  ⟨N⟩[^\n]*)*)(?:\n *(?:█ *)?)*\n   Allow once   `<br>`unclipped` **region** `(?m)^   # Shell command +█ *\n(?: *█ *\n)*  \$ [^\n]*█ *(?:\n  ⟨N⟩[^\n]*█ *)*(?:\n *(?:█ *)?)*\n   Allow once   `<br>`controls` **region** <code>(?m)^   Allow once   (?:Always allow   )?Reject(?: +⇆ select  enter confirm  esc reject *&#124; *(?:\n *)*\n  ⇆ select  enter confirm  esc reject *)\z</code><br>`focus` `^   Allow once   (?:Always allow   )?Reject(?: +⇆ select  enter confirm  esc reject)?⟨S⟩*$`<br>`allow` `^   (?P<label>Allow once)   `<br>`deny` <code>(?:Allow once&#124;Always allow)   (?P&lt;label&gt;Reject)(?: &#124;$)</code> |
| `opencode-reject-reason` | `permission_continuation`, 100 | `^  △ Reject permission⟨S⟩*$` → `  enter confirm  esc cancel⟨S⟩*$` | 24 rows, `any` | `heading` **opening boundary**<br>`empty_reason` **region** <code>(?m)^  △ Reject permission *(?:\n *)*\n  Tell OpenCode what to do differently *(?:\n *)*\n  Tell OpenCode what to do differently(?: {2,}enter confirm  esc cancel *&#124; *(?:\n *)*\n  enter confirm  esc cancel *)\z</code> |
| `opencode-shell-permission-compact` | `permission_request`, 100 | `^△ Permission required⟨S⟩*$` → `pgup/pgdn scroll⟨S⟩*$` | 24 rows, `any` | `heading` **opening boundary**<br>`shell` <code>^# Shell command(?:⟨S⟩&#124;$)</code><br>`operation` **region** `(?m)^\$ (?P<operation>⟨N⟩[^\n]*(?:\n⟨N⟩[^\n]*)*)(?:\n *(?:█ *)?)*\n Allow once   `<br>`unclipped` **region** `(?m)^# Shell command +█ *\n(?: *█ *\n)*\$ [^\n]*█ *(?:\n⟨N⟩[^\n]*█ *)*(?:\n *(?:█ *)?)*\n Allow once   `<br>`controls` **region** <code>(?m)^ Allow once   (?:Always allow   )?Reject(?: +pgup/pgdn scroll *&#124; *(?:\n *)*\npgup/pgdn scroll *)\z</code><br>`focus` `^ Allow once   (?:Always allow   )?Reject(?: +pgup/pgdn scroll)?⟨S⟩*$`<br>`allow` `^ (?P<label>Allow once)   `<br>`deny` <code>(?:Allow once&#124;Always allow)   (?P&lt;label&gt;Reject)(?: &#124;$)</code> |
| `opencode-reject-reason-compact` | `permission_continuation`, 100 | `^△ Reject permission⟨S⟩*$` → `^enter reject esc back⟨S⟩*$` | 24 rows, `any` | `heading` **opening boundary**<br>`empty_reason` **region** `(?m)^△ Reject permission *(?:\n *)*\nTell OpenCode what to do differently *(?:\n *)*\nenter reject esc back *\z` |

| Rule ID | Observation and priority | Region bounds | Limit and cursor | Required matches |
| --- | --- | --- | --- | --- |
| `opencode-idle-composer` | `composer_empty`, 50 | OpenCode chat gutter → <code>^(?:⟨N⟩ esc (?:interrupt&#124;stop) · )?(?:ctrl\+x q [0-9]+ pending · )?(?:[A-RT-Za-df-z0-9][^·]*&#124;S(?:[^h·][^·]*)?&#124;Sh(?:[^e·][^·]*)?&#124;She(?:[^l·][^·]*)?&#124;Shel(?:[^l·][^·]*)?&#124;Shell[^·]+&#124;e(?:[^s·][^·]*)?&#124;es(?:[^c·][^·]*)?&#124;esc(?:[^ ·][^·]*)?&#124;esc (?:[^n·][^·]*)?&#124;esc n(?:[^o·][^·]*)?&#124;esc no(?:[^r·][^·]*)?&#124;esc nor(?:[^m·][^·]*)?&#124;esc norm(?:[^a·][^·]*)?&#124;esc norma(?:[^l·][^·]*)?&#124;esc normal[^·]+) · </code> | 3 rows, `after_prompt` | `prompt` `^┃  *$` |
| `opencode-suggestion-composer` | `composer_empty`, 50 | OpenCode chat gutter → <code>^(?:⟨N⟩ esc (?:interrupt&#124;stop) · )?(?:ctrl\+x q [0-9]+ pending · )?(?:[A-RT-Za-df-z0-9][^·]*&#124;S(?:[^h·][^·]*)?&#124;Sh(?:[^e·][^·]*)?&#124;She(?:[^l·][^·]*)?&#124;Shel(?:[^l·][^·]*)?&#124;Shell[^·]+&#124;e(?:[^s·][^·]*)?&#124;es(?:[^c·][^·]*)?&#124;esc(?:[^ ·][^·]*)?&#124;esc (?:[^n·][^·]*)?&#124;esc n(?:[^o·][^·]*)?&#124;esc no(?:[^r·][^·]*)?&#124;esc nor(?:[^m·][^·]*)?&#124;esc norm(?:[^a·][^·]*)?&#124;esc norma(?:[^l·][^·]*)?&#124;esc normal[^·]+) · </code> | 3 rows, `after_prompt` | `prompt` **opening boundary** |
| `opencode-composer-text` | `composer_text`, 40 | `^(?:[^┃].*)?$` → <code>^(?:[^┃]&#124;$)</code> | 40 rows, `inside` | `composer` **region** `\A[^\n]*\n┃ ` |

| Rule ID | Extraction, frame or style evidence |
| --- | --- |
| `opencode-shell-permission` | Operation from `operation`. Normalize with trailer `█` and 2 ASCII spaces of margin on continuation rows.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `opencode-reject-reason` | Continues `opencode-shell-permission` for `deny-once`. |
| `opencode-shell-permission-compact` | Operation from `operation`. Normalize with trailer `█`.<br>Single-request choices in order `allow-once` from `allow`, `deny-once` from `deny`. |
| `opencode-reject-reason-compact` | Continues `opencode-shell-permission-compact` for `deny-once`. |
| `opencode-suggestion-composer` | Suggestion cells carry foreground RGB (128, 128, 128). |

Both permission forms resolve `focus` by background. Only their corresponding empty rejection screens qualify for continuation.

| Request rule ID | Answer rule ID | Action and choice | Ordered stages in hex and gate |
| --- | --- | --- | --- |
| `opencode-shell-permission` | `opencode-shell-allow-once` | allow `allow-once` | `0d` at `allow-once` focus |
| `opencode-shell-permission` | `opencode-shell-deny-once` | deny `deny-once` | `68` at `allow-once` focus, `0d` at `deny-once` focus, `0d` on `opencode-reject-reason` |
| `opencode-shell-permission-compact` | `opencode-shell-compact-allow-once` | allow `allow-once` | `0d` at `allow-once` focus |
| `opencode-shell-permission-compact` | `opencode-shell-compact-deny-once` | deny `deny-once` | `68` at `allow-once` focus, `0d` at `deny-once` focus, `0d` on `opencode-reject-reason-compact` |

Keep native row breaks and spacing through operation extraction. A resize that changes displayed operation rows changes its semantic fingerprint. A focus or rule change can invalidate a token within the same episode. Human input revokes in-flight authority even when it equals a displayed placeholder.

###### Whole-editor inspection

Verified member preview, prompt and exec delivery and verified Director previews use one editor inspection per immutable screen snapshot. The source supplies absolute covered physical rows, viewport and painted width, and cursor and screen mode when available. The member uses its backend's native locator independently of Director capability. A backend with no supported locator holds verified delivery with zero bytes. The Director uses its bound PTY viewport. Missing cursor or mode metadata supplies no positional or mode evidence.

Inspect the same frame for requests, continuations, menus and incompatible mode. These guards take precedence for writes while extraction still supplies evidence about retained text. A menu veto is independent of tracked interaction evidence. A menu alone opens no interaction episode, and only a positively identified ordinary editor supplies composer evidence that can close a tracked request. Preserve request rule identity, fingerprint and match evidence from actual interaction matches. Project a rejected or ambiguous idle match as an unverified hold. Project a verified draft as composer text, with positive noninteraction evidence only in an ordinary editor free of guards.

Locate the editable region from native framing, placement, known cursor and mode. Merge compatible candidates with identical editable bounds and hold competing or unsupported regions. Keep geometry, clipping and scroll evidence for those same bounds. Inspect editable rows above and below the cursor. Exclude borders, insets and footer rows. Verified empty admission requires one complete unclipped, unscrolled editable row with a known cursor immediately after the ordinary prompt when available. A complete blank row with the measured idle evidence, or a nonblank entirely native-styled suggestion with no typed cells, projects as `composer_empty` under existing interaction and health guards. Visible draft text, distinguishable typed spaces, additional editable rows or a known cursor beyond the prompt supply draft evidence. For automatic notifications, track the verified logical start and visible extent independently of whole-draft readability. Admission into a draft requires unambiguous native caret mapping and a known projected fit.

| Layout | Editor and guard evidence |
|---|---|
| `claude_frame` | Paired native styled borders around the entire editor, `❯` followed by U+00A0, measured continuation margin and no competing prompt. Inspect through the closing border and preserve clipped evidence. The native idle glyph and the running-turn interrupt line qualify a bare editor (§ Recipient PTY delivery, Claude bare editor). |
| `opencode_mini` | Expand both ways across the contiguous `┃` edit block, including bare gutters. Require the measured framing gaps and chat footer with relative gutter, separator and key styles. Use the idle rule's three-row bound for local footer evidence and the text rule's bound for the full region. Reserve both framing gaps and the footer in fit. A measured shell footer containing `esc normal`, including its measured preceding `esc interrupt` spinner, qualifies only for pre-submit comparison of a staged member exec. |
| `codex_editor` | The known screen mode must match the editor selector. Require the styled prompt, measured footer and native boundaries. Preserve the scroll gutter, queue, approvals, menus and mode-specific exec prompt checks. A native queue hint can veto admission while an independently bounded editor above it remains readable for comparison. |

Evaluate menu guards on covered physical rows with trailing U+0020 cells removed. A matching row anywhere in the specified range vetoes input.

| Layout | Menu guard |
|---|---|
| `claude_frame` | A row starts with two spaces followed by `←/→ to adjust · ` and ends with `Enter to save · Esc to cancel`. |
| `opencode_mini` | After trimming whitespace, the title is exactly `Commands` or `Select model`. Its first cell is bold with a non-default background. |
| `codex_editor` | Scan all covered rows when the cursor is unknown. Otherwise scan from the earlier of the last 24 rows and the row 23 above the cursor through the end, clipped to coverage. After trimming leading whitespace, match exactly `Select Model and Effort` or a row starting with `Select Reasoning Effort` or `enter select · esc back`. Require the first letter of the matched phrase to be bold. Also check for partial approval controls below. |

For Codex, when no interaction or continuation already guards the editor, hold on a partial approval form in the same scan range. At column zero require `› ` followed by a label starting with `1. Yes, proceed`, `2. Yes, and don't ask again` or `3. No, and tell Codex what to do differently`. The arrow must be inverse or both bold and undimmed. Within 23 rows of this choice require either the exact command question above or the exact confirmation instruction below from the `codex-exec-approval` bounds, including the two leading spaces.

Claude Code can render a named opening border when the native session has a name. The named format is a run of at least two U+2500 glyphs, a space, the name, a space and one final U+2500 glyph. The name is nonempty, has no leading or trailing whitespace, and contains a character other than U+2500. Every cell in the opening border, including the name and separators, carries the same foreground. Pair it with a solid closing rule of the same painted cell width and foreground. A default-foreground pair spans `painted_cols` and requires a recognizable native mode footer. A theme-coloured pair can be up to two columns shorter than `painted_cols`. Apply the same prompt, continuation and clipping checks as for the solid opening border.

**Claude frames.** A solid border consists entirely of U+2500 with one foreground. Apply the width and colour rules above to both borders. A normal editor begins immediately after a solid or named opening border with `❯` (chat) or `!` (shell) at column zero and U+00A0 at column one. Alternatively, a clipped editor starts after a width-qualified row beginning with U+2500 and containing ` ↑ `, one or more ASCII digits, ` more ` and U+2500 in sequence. Use its first cell for the opening colour. From the prompt or clipping row, take the first solid border among the next 59 rows. Each intervening row must be empty or start with two spaces. Require at least one editable row. Reject another prompt or clipping row outside this block. Reserve one row above the editor plus the closing border and all rows below it for a Director. For a Member stop counting at the last nonempty row at or below the closing border. Subtract one extra column for wrapping.

For a default-colour border pair, exactly one row below the closing border must start with two spaces followed by `⏵⏵ auto mode on (shift+tab to cycle)` or `⏸ manual mode on`. Accept the optional suffix ` · gh auth login for PR status`, then one of the following endings, including the leading spaces shown in each nonempty ending.

- Empty
- ` · ← for agents`
- ` · esc to interrupt` or ` · esc to interrupt · ← for agents`
- ` · ? for shortcuts` or ` · ? for shortcuts · ← for agents`

After this mode row, strip leading ASCII spaces and accept only blank rows, `Update available! Run: mise upgrade claude` or `tmux focus-events off · add 'set -g focus-events on' to ~/.tmux.conf and reattach for focus tracking`.

**Codex whole-editor recognition.** Use absolute, zero-based physical rows. The text of each covered row renders empty cells as ASCII spaces, skips wide continuation cells and trims trailing ASCII spaces. Text prefixes and separators below are literal, including indentation. For both layouts, a known mode must be alternate screen. Require at least three covered rows. A partial capture must reach the physical bottom of the viewport and carry a cursor. A continuation row is blank or starts with two ASCII spaces. A styled prompt has `›` or `!` in column 0, bold, with faint and inverse clear. Column 1 contains only whitespace or is empty. A row has a scroll marker if the cell at `painted_cols − 1` contains a faint `↑` or `↓`.

**Footer anchors and status.**

- A shortcut row starts with `  ← for agents · ? for shortcuts` and the first occurrences of `←` and `?` are bold. A warning row contains each of `⚠ `, ` warning` and `f2 to`, and the first `f2` is bold.
- A queue-like row is one whose first ASCII-space-delimited token after trimming leading ASCII spaces is `t`, `ta` or `tab`. For a valid queue anchor, strip the longer prefix `  tab to queue message` if present, otherwise strip `  tab to queue`. Require columns 2 through 4 to be bold with faint and inverse clear. The remainder is empty or contains at least one leading ASCII space followed by a warning beginning with `⚠ ` or a valid right slot. For the warning alternative, apply the warning predicate to the entire row. A queue-like row that fails its checks invalidates a footer, with precedence over shortcut and warning checks.
- A status item starts with `GPT-`, `gpt-`, `Context `, `/` or `~/`, or contains `% context left`, `% used` or ` tokens`. A status row starts with two spaces and has at least one such item when its remainder is split at ` · `. The substring `% context left` also qualifies a row independently of indentation.
- A status continuation starts with two spaces and follows a row ending in `·`, or follows a row ending in `-` with a continuation body made entirely of ASCII hexadecimal digits and hyphens. A wrapped title continuation uses two spaces followed by nonempty text beginning with a non-whitespace character. Its previous row has the form `  MODEL · PATH · TITLE`, with a GPT model prefix, a `/` or `~/` path prefix and a nonempty title that is outside the status-item grammar. The next row supplies a valid anchor or the verified final `Shell mode` label for a horizontal-rule shell editor. A chat editor with matching horizontal rules and a styled prompt also accepts a blank physical final row immediately after the continuation. The title and its continuation share one non-default foreground distinct from every cell of the preceding title separator. Both title fragments use default background with bold, faint, inverse, italic and underline clear.
- Scan the footer to the physical bottom in order. Recognize valid anchors wherever they occur and accept status rows or continuations before the first anchor. A continuation requires a preceding accepted status row and cannot start the footer. A single final blank row is accepted after a status row while no anchor has occurred. Any other row invalidates the footer. Ordinary chat requires at least one valid anchor or status row. If a row after a matching horizontal-rule editor is exactly `Shell mode` after stripping its leading ASCII spaces, accept it only as the final row, after status items and before any anchor, with a shell prompt. Its text ends one cell inside `painted_cols`. Its label cells share the prompt's non-default foreground and carry default background with bold, faint and inverse clear. A horizontal-rule shell editor requires this label.

**Queue right slot.** The whole label matches one of the following grammars, where juxtaposed fields are joined by exactly the displayed ASCII spaces.

```text
TOKENS  = (?:[0-9]+|[0-9]+(?:\.[0-9]{1,2})?[KMBT])
TIME    = (?:[0-9]+[sm]|[0-9]+h(?: [0-9]+m)?|[0-9]+d [0-9]+h [0-9]+m)
GOAL    = Pursuing goal(?: \((?:TIME|TOKENS / TOKENS)\))?
        | Goal achieved(?: \((?:TIME|TOKENS tokens)\))?
CONTEXT = (?:0|[1-9][0-9]?|100)% context left|TOKENS used
SLOT    = GOAL|CONTEXT|GOAL · CONTEXT
```

The inset is `painted_cols` minus the display width of the entire trimmed row. Accept inset zero or one, or inset two for a slot containing context when both cursor and screen mode are absent. Goal cells share one foreground. Context cells, including the preceding ` · ` when combined, share the foreground of column 5. Every slot cell carries default background with bold, faint and inverse clear.

**Editor boundaries.** A candidate covers `[top, bottom)` and has at most 40 editable rows.

- For blank insets, the preceding row is blank. At `top`, require the styled prompt or a scroll marker with a continuation row or text starting with `› `. Every later editable row is a continuation. A closing inset is a blank row followed by a valid ordinary footer. Also consider two blank rows immediately before the final shortcut row, taking the first blank as the closing inset. This latter case requires the closing inset to have neither a scroll marker nor a terminal wrap flag. For the ordinary footer candidate, reject the two-edit-row case where a blank closing inset is immediately followed by the final shortcut row and the second edit row is blank, if the first edit row displays a native suggestion and has no distinguishable trailing spaces. This resolves the competing blank-status boundary.
- For a footer-free blank-inset candidate, allow the final blank viewport row to close the editor only with the whole viewport covered, exactly the live row cap of editable rows and a scroll marker in one of them. Mark that candidate clipped. In all blank-inset cases also mark a candidate clipped when its opening row has no styled prompt.
- For paired horizontal rules, require a rule immediately before `top`. At `top`, require the styled prompt or a continuation row with a scroll marker. The first subsequent row that is outside the continuation grammar must be the matching closing rule, within the row bound and covered viewport, followed by its valid chat or shell footer. Each rule consists of `painted_cols` U+2500 cells with uniform foreground, background, bold, faint, inverse, italic and underline. The two rules share their foreground. Use only the painted width for rule cells. Mark the candidate clipped if its opening row has no styled prompt.

For both layouts, column 0 of the opening row selects shell mode when it contains `!` and chat otherwise. With the ordinary editor guard clear, keep candidates whose known cursor lies in an editable row at a column from 2 through the viewport width inclusive. Missing cursor evidence leaves this filter open. Remove consecutive identical candidates and require a unique remaining candidate. A scroll marker anywhere in its editable rows marks it scrolled. Notification start evidence requires a styled opening prompt and no upward scroll marker. Use shell mode only to compare an already staged member exec.

A complete single-row chat candidate can supply a native suggestion when the cursor is immediately after the prompt if known, the payload is nonblank and every cell from column 2 through the last nonblank payload cell is faint, skipping wide continuation cells. Distinguishable painted trailing spaces prevent empty or suggestion admission. To detect them, compare trailing ASCII-space cells in the painted area with the last unpainted, non-continuation cell of the suffix, or with the final painted cell when the suffix has no unpainted cell. An inverse space or any difference in foreground, background, faint, bold, italic or underline distinguishes it. A bare `›` row with the same completeness and cursor evidence requires matching raw idle evidence for member empty admission. The Director admits the verified suggestion form. A valid queue hint below the closing boundary holds new notification literals. An occupied notification slot may still compare the independently verified editor and submit under the ordinary Enter guards.

Cap live fit at `max(0, min(rows, max(8, floor(2 × rows / 3))) − 2)` text rows, in addition to the measured geometry window and headroom. Use the same cap for the footer-free boundary. In a cursor-free blank-inset editor, read wrap width from the viewport and compare against the painted width separately. If both complete insets consist of ASCII-space cells with the same uniform non-inverse style, that style identifies padding during extraction. Remove a matched trailing scroll indicator only with a faint right-edge arrow and apply the Codex word-join rules in § Composer-text extraction.

An OpenCode idle chat footer without `ctrl+p menu` must match the native chat pattern and use a measured compact layout. Separate every field with ` · `. At painted widths through 57 columns, accept a footer containing only the nonempty agent, model, usage and provider fields in that order. At painted widths through 61 columns, accept those four fields followed by a cost field with a dollar sign, one or more ASCII digits, a decimal point and exactly two ASCII digits. The agent uses the editor gutter foreground, and the model uses a uniform foreground distinct from the gutter and separator. The usage field is a decimal count with optional fractional part and optional `K`, `M` or `B` suffix, followed by a space and an integer percent in parentheses. In the five-field layout, also accept a usage field consisting of one or more ASCII digits. The separators, usage, provider and cost use one secondary foreground distinct from the gutter. The usual framing, editor and native menu guards apply. Busy footers use their own measured interrupt, pending and chat evidence.

**OpenCode frames.** Require full coverage with no known alternate screen. A blank row precedes a block of 1–40 rows, each equal to `┃` or starting with `┃ ` at column zero. Require the same non-default gutter foreground throughout. A blank row and the mode footer immediately follow. Check the chat pattern from the OpenCode rules against both the whole footer and the suffix after removing the control and pending fields. Use the first cell of the first ` · ` separator as the secondary foreground. Require the agent name in the gutter colour and its following separator in the distinct secondary colour. Each key has a uniform colour different from the secondary one.

A busy first field consists of one spinner scalar, a space and the key `esc interrupt` or `esc stop`. Skip it and the following separator. In either mode, when the remaining text starts with `ctrl+x q `, require the key `ctrl+x q`, a space, a positive decimal count in ASCII without leading zeros, and ` pending · `. Everything after the key through that separator uses the secondary colour. For a footer ending in ` · ctrl+p menu`, check the key `ctrl+p` and secondary-coloured ` menu`. Idle footers without that ending must satisfy the compact rule above.

If chat recognition fails, accept shell mode only for `Shell · esc normal` or one spinner scalar followed by ` esc interrupt · esc normal`, each optionally extended with ` · ` and further text. Both occurrences of `esc` use the same uniform foreground. The final ` normal` uses a different uniform foreground. For notification insertion, cap the visible window at `max(0, W(rows) − 1)` rows and require the existing editable block to fit this cap before treating a draft's start as known.

An otherwise eligible bare editor admits input when spaces are indistinguishable from terminal padding, including captures with no cursor and drafts whose cursor has returned to the prompt. For an admitted ambiguous prompt or exec, require a completely visible staged literal. Distinguishable extra text contradicts the comparison. Preserve independently observable trailing cells and leave the editor contents intact when the comparison fails. Automatic notification admission and Enter use § Recipient PTY delivery, including its live cursor and logical-start checks.

**Projecting the observation.** Start with the raw reduction of interaction and continuation matches alone. Preserve that observation under an interaction, conflict, menu, incompatible mode or queue guard, or when the layout or occupancy is unknown. The initial unmatched state has absent match evidence, `unmatched-screen`, null choices and no matched region. A menu can block writes without changing this state.

Require at least two painted columns and a nonempty covered range. Require full coverage except for a Codex capture reaching the bottom with a known cursor. While unguarded, retain a candidate only if the cursor, when known, occupies an editable row at a column from 2 through the viewport width inclusive. Collapse identical adjacent candidates and require a unique editor. A complete chat editor is in chat mode with neither clipping nor scroll evidence.

A bare editor has exactly one editable row, equal after trimming trailing ASCII spaces to `❯` plus U+00A0, `›` or `┃` for the respective layout. For one row, examine the painted suffix after the last non-space payload cell, starting at column 2 when the payload is blank. Compare literal spaces with the last unpainted non-continuation cell in the suffix, or the last painted column if none exists. For an OpenCode blank payload compare with column 1. Inverse video or a difference in foreground, background, faint, bold, italic or underline makes a space distinguishable. Exempt a hidden Claude cursor's literal space with default colours and only inverse video set.

For bare or suggestion evidence require a complete single-row chat editor, no distinguishable extra spaces and a cursor at column 2 on its first row when known. Apply the native bare-editor and placeholder checks in § Recipient PTY delivery. A Codex bare editor additionally requires a Member source and a qualifying raw idle match. A cursor elsewhere, additional rows, distinguishable spaces or non-bare text outside a suggestion establish a draft. Otherwise hold an unproven bare editor. Guard shell mode except during comparison of an expected staged Member exec. A valid Codex queue hint below the closing boundary guards a non-draft editor and prevents new notification admission even for a draft.

With guards clear, project the Member and Director observations independently for the replay oracle. The editable interval supplies the matched region in both cases below.

- **Empty or suggestion.** Reduce the raw empty rules. Use the selected rule and its captured choices only for a complete `composer_empty` match whose region contains the first editable row. Otherwise use the backend's composer-text rule ID and retain null choices. Emit `composer_empty`, complete evidence and verified noninteraction.
- **Draft.** Use the composer-text rule ID and retain null choices. Emit `composer_text` with absent evidence if clipped or scrolled and complete evidence otherwise. Verify noninteraction only for a complete chat editor.

The independent `composer_text` replay field uses the raw text region and its extraction rules. It can supply text even when admission holds.

###### Composer-text extraction

Read the located editor using the matching backend's text conventions for pre-submit verification (§ Measured submission plans and settle intervals). A prefix strips exactly its matched cells. A nonblank continuation row with an invalid prefix makes extraction unreadable. A framed region starts one row above its text.

| Backend | First row prefix | Continuation prefix | Framed raw region | Collapsed rendering and scroll evidence |
|---|---|---|---|---|
| Claude | `^[❯!]\x{a0}` | ^ followed by two ASCII spaces | no | Scroll marker begins the region and is stripped. |
| Codex | ^[›!] followed by one ASCII space | ^ followed by two ASCII spaces | no | `\[Pasted Content (?P<count>[0-9]+) chars\]` counts scalars. The faint ↑ or ↓ in the right gutter marks scroll. |
| OpenCode | ^┃ followed by one ASCII space | ^┃ followed by one ASCII space | yes | — |

All three read word wraps, which can hide consecutive literal spaces at a soft join. Compare visible spaces within a row exactly. Only a measured shell editor can match a staged exec after native consumption of the mode prefix `!`. Ordinary chat requires the intact literal. The raw-region scroll patterns are listed in § Backend terminal behavior.

Use the editor selected by § Whole-editor inspection. Strip row prefixes before classifying blank payload. Keep editable bounds, visible payload, terminal padding, soft wraps, explicit blank rows and unknown boundaries distinct until comparison finishes. Suppress only an entirely native-styled nonblank suggestion (§6.7 Native suggestions) and keep mixed-style text. Keep every editable row, including a final blank row. A blank editable row contributes a hard line boundary. A nonblank join can be a soft wrap when the next cell or native wrapped word overflows the preceding row's available text columns after the native margins. Measure in terminal cells, including wide and combining characters. A short hard split stays a line break.

Use the proven painted width for overflow evidence. In a cursorless Codex blank-inset capture without a full-width native boundary, the widest reported row establishes only a lower bound. Use the conservative replay viewport width for overflow comparison in that case, applying the same editor margins. In a Codex word-wrapped editor, join rows without inserting a space after a hyphen or between `:` and `{` when the first word on the next row exceeds the remaining width. Unproven joins cannot confirm delivery.

Claude Code paints its own block cursor while hiding the terminal cursor. In a Claude editor, exclude a default-colour, inverse-only space at the hidden cursor position from trailing-space evidence. Retain spaces before the cursor and independently styled cells elsewhere.

Match observed leading and trailing cells as part of the literal. Ordinary right padding supplies no evidence of typed spaces. For ASCII trailing spaces in direct input, require an independently painted suffix or a cursor at the exact expected endpoint with no contradictory painted cells. A shorter cursor position without other evidence leaves the suffix indeterminate. Visible Unicode whitespace is literal text. A proven extra or different suffix contradicts the literal and an indeterminate required suffix is unreadable.

In a cursorless Codex blank-inset editor, a row can end in styled spaces with no visible gutter or unpainted cell to identify the padding. When both inset rows consist entirely of spaces in the same uniform, non-inverse style across `painted_cols`, use that style as the padding reference for such a row. Count spaces with a different style as part of the literal. Keep the conservative wrap width above.

A cut region supplies partial evidence only where native placement and visible bounds establish which part of the editor is covered. A region is *scrolled* when native evidence, such as the applicable `scroll_marker`, establishes hidden text. Codex uses the faint up or down arrow in the right gutter. Remove recognized gutter markers before reading prefixes. A full text window can match completely when both boundaries and all literal text are accounted for and there is no scroll evidence.

A cursorless multiplexer capture locates the Codex gutter at the edge of its widest painted row. The layout rectangle can be wider than the PTY that produced those rows.

For explicit prompt and exec, compare the written literal, consisting of the operation prefix when present and the rendered prompt or command without paste markers. Compare exact visible text first, including literal text that resembles a paste token. Interpret a remaining token as a placeholder only in the measured native context. An unrecognized, truncated or ambiguous placeholder is unreadable. Counts must parse and be checked against the remaining input before arithmetic advances the comparison. The match walks the staged literal in order:

| Segment | Consumes from the literal |
|---|---|
| Text | Exactly its own characters, with the `wrap` rule at each row join |
| Placeholder, unit `scalars` | Exactly `count` Unicode scalar values |
| Placeholder, unit `lines` | Exactly one whole written literal chunk, whose line count (its `\n` count plus one) equals `count`; the chunks are the operation prefix, when non-empty, and the body without paste markers |

The comparison classifies the screen against the written literal:

| Class | Condition | Submit key |
|---|---|---|
| Complete | Every segment matches, both ends agree, and complete boundaries and scroll evidence account for the entire editor. A required visible comparison matches the whole literal in actual text cells | Allowed |
| Partial | The region is clipped or scrolled, and the segments consume a contiguous run of the literal: starting at its first scalar for a region that is only clipped, at any offset for a scrolled region | Withheld |
| Contradicting | A proven difference, including a definite placeholder count mismatch or extra text. When removing one or more trailing blank edit rows alone produces a complete match, retain the internal relation `literal_with_trailing_newline` | Withheld |
| Unreadable | Extraction or a required boundary is indeterminate, or a consistent placeholder prevents a required visible comparison | Withheld |

A region that is both clipped and scrolled is classified as scrolled. Only a complete comparison authorizes a submit key; the other classes select the stop cause (§ Measured submission plans and settle intervals). Fit uses the observed pane. A resize or a native queue that takes additional rows can expose either outcome during a delivery. Examples from the bundled native screens:

| Native screen | Segments | Literal |
|---|---|---|
| codex `› [Pasted Content 1024 chars]a` | placeholder (1024 scalars), text `a` | 1025 scalars |
| codex `!  true aaaa…` followed by `  aaaa…` continuation rows, with `mode_prefix` `!` | text ` true aaaa…aaaa…` (mode prompt `! ` and margin stripped, word wrap) | `! ` followed by the command, matched without its `!` |

###### Composer geometry and fit

Explicit input fits the staged literal for exact comparison. Automatic notification admission fits the projected combined text. Fit every editor from the bottom, accounting for its native framing and footer. The measured minimums drive health and placement, while the available text columns and rows drive fit.

| Backend | Minimum rows × columns | Margin columns | Native text window W(rows) | Reserved rows | Additional explicit headroom |
|---|---|---|---|---|---|
| Claude | 9 × 80 | 4 | max(3, floor(rows / 2) − 5) | 8 for rows 9–11, then 4 | 4 |
| Codex | 5 × 40 | 3 | 3 at 5 rows, 4 at 6, 5 at 7, 6 at 8–13, 7 at 14, 8 at 15–17, 10 at 18–20, then unbounded | 2 | 2 |
| OpenCode | 4 × 40 | 4 | 6 | 3 | 0 |

Below the first size of a stepped window or reserved-row function, nothing fits. The measured layouts use the same text columns for first and continuation rows, word-wrap fit, zero wrap slack and no carried space or collapsed-paste fit threshold. The shared fit calculation supports the native distinctions below.

**Fit.** Both roles read live dimensions from their own PTY screen model. The fit fields are the effective geometry of the one `composer_text` rule that extraction selects for the verified editor. When no rule, or more than one, matches a verified empty screen, explicit delivery holds with zero bytes under `composer_geometry_unavailable`. Notification admission holds with zero bytes when geometry is unknown.

- Text columns: `T = cols − margin_columns`, and the first text row holds `T − first_row_margin_columns` cells; nothing fits when either is below 1.
- Visible text rows with headroom `h`: `V = min(W(rows), rows − reserved_rows(rows) − h)`; nothing fits when `V < 1`. `V₀` is `V` with `h = 0`.
- Required rows `R(literal)` for the rendered literal, the operation prefix included, wrapped by the effective `fit_wrap`. A bracketed literal at or above `collapsed_paste.min_scalars` takes `collapsed_paste.rows`. `char` wrap fills cells greedily, each scalar taking its display width and a wide scalar that does not fit starting the next row. `word` wrap breaks greedily at the last space that fits, hard-breaks a word longer than its row, and adds `wrap_slack_rows`; with `carried_space`, a row that follows a word ending exactly at the last text column starts with the separating space and holds one cell less.
- A literal fits when `R ≤ V`.

Reserve `transient_rows` for explicit input. Notification admission uses the visible editor with zero additional headroom and fits the projected combined text expanded. A bracketed notification candidate at or above a declared `collapsed_paste.min_scalars` threshold is ineligible. A null threshold uses expanded fit. After the write, evaluate the observed start and visible extent under § Recipient PTY delivery.

When the Claude composer shows its closing border, delivery counts through the last visible nonblank row below that border and adds both border rows. The portion of that total above the backend's reserved rows reduces the visible fit budget. This lets visible custom status rows shorten a preview before typing. A closing border outside the capture leaves the measured backend budget in effect. Explicit pre-submit comparison still verifies the whole literal against the current screen.

**Geometry hold.**

| Condition | Observation eligibility | Delivery |
|---|---|---|
| Composer verified empty, but the chosen input cannot fit | `composer_empty` | Zero bytes; a preview stays pending and a prompt or exec queues with `defer_reason` `composer_too_small` |
| Verified draft with known caret and geometry, but neither notification form fits | Existing draft classification | Zero bytes; the head stays queued |
| No composer or interaction rule matches, and `rows < min_rows` or `cols < min_columns` | `hold:geometry` | Zero bytes, as above |
| No rule matches at or above the minimum | `hold:unknown` | Ordinary composer hold with its stall wait |
| Any other hold while the pane is below the minimum | Unchanged | Ordinary composer hold, with the stall wait suspended |

A queued explicit input below the pane minimum or held under `composer_too_small` suspends the stall timer. Restart the timer when the pane reaches the minimum and the hold persists. Recheck message fit on each sweep. A size hold leaves the row queued.

Use the measured geometry and applicable scroll evidence on either multiplexer.

###### Director PTY capability

Apply §6.7 PTY delivery requirement for frontend selection and the minimum version. Verify the live editor against the corresponding layout below before registering. During delivery use the layout's evidence, the Director framing and limit below, and the backend's prompt submit key. A null plain limit uses the inline preview limit.

| Locator | Frontend | Native editor evidence |
|---|---|---|
| `claude_frame` | `claude` | Native composer borders and the chat editor between them. An independently styled native placeholder verifies emptiness, as does a bare editor that the prompt glyph's style and the native footer row certify. Compare styles relative to the other native parts (§ Recipient PTY delivery). The fit reserves both borders and the physical tail after the closing border, including blank status rows. |
| `codex_editor` | `codex_no_daemon` | Styled prompt or measured chat draft prefix, native insets and shortcut, selected status item or warning chrome. A styled queue instruction can share its row with a verified right-aligned native goal or context indicator, including a combined goal and context slot. A frame with known mode must match the editor rule's alternate-screen selector. A footer-free draft requires the readable editor boundary at the physical viewport edge. |
| `opencode_mini` | `opencode_mini_standalone` | Contiguous native edit rows, their adjoining boundaries and positive chat input mode evidence from a footer styled relative to the gutter (§ Recipient PTY delivery, OpenCode bare editor). The busy footer can establish chat mode through its complete styled interrupt, optional pending and chat mode fields when the menu hint is absent. Both startup and conversation layouts require the whole editor to be visible. |

###### Cursor-free classification

A live member or Director PTY observation carries both cursor and alternate-screen metadata. A cursor-free herdr fixture represents both as null (§9.3 Detection conformance). Apply § Detection algorithm for screen and cursor conditions and candidate selection, including the last-match rules for composers. For verified input, require transcript placement and native framing to identify a unique live editor under § Whole-editor inspection.

###### Pattern syntax

Native patterns and other patterns quoted by this specification use literals, a backslash before ASCII punctuation for its literal character, `.` for any scalar except LF, bracket classes with ranges or negation, POSIX `[:name:]` classes, and Unicode general-category or script classes `\p{…}`. Escapes include `\t \n \r \f \v` and `\xHH` or `\x{H…}`. Anchors are `^ $` (line anchors under `(?m)`, text anchors otherwise), `\A` and `\z`. Patterns support groups `(…)`, `(?:…)` and `(?P<name>…)`, alternation, greedy and lazy quantifiers and flags `i m s U` in global or scoped form. POSIX classes match ASCII scalars only, and `(?i)` uses Unicode simple case folding. Matching is leftmost-first over Unicode scalar values, with offsets in UTF-8 bytes. Invalid required patterns are invariant failures.

##### Detection algorithm

Detection runs one entry point over a snapshot with a set of selected rules:

| Entry point | Selected rules |
|---|---|
| Runner observation | The backend's interaction, `permission_continuation` and `composer_empty` rules |
| Director observation | The backend's interaction, `permission_continuation`, `composer_empty` and `composer_text` rules |

The snapshot is *cursor-free* when it records no cursor or no screen mode. Each selected rule is matched in these steps:

1. **Lines.** The rule reads the clipped logical lines of its `panel_separator`, or the unclipped ones (§ Line text); every later step uses this line set.
2. **Frame.** A rule with `frame` is skipped unless every require pattern matches some logical line and no reject pattern matches any logical line.
3. **Screen.** A rule whose `screen` is `primary` while the alternate screen is active, or `alternate` while the primary screen is active, has no candidate; a cursor-free snapshot ignores `screen`.
4. **Candidates.** A logical line whose text has exactly one `start_pattern` match starts candidates. Each logical line from the start line on whose text has exactly one `end_pattern` match closes a candidate region from the start line's first row through the end line's last row, while that span stays within `max_rows` rows; the first line that would exceed `max_rows` stops the search. A `composer_text` rule closes only at the first end line after the start line; when no end line follows and either the start line is itself the last logical line, whatever its row span, or the screen's last row lies within `max_rows` rows of the start line, the screen's last row closes the region, and a start line whose search reaches `max_rows` first yields no candidate.
5. **Cursor.** `any`, and every condition on a cursor-free snapshot, holds. `at_end` requires the cursor at the cell boundary right after the end match, `after_prompt` at the cell boundary right after the start match (the boundary after a wrapped row's last cell is column 0 of the next row, and only a logical line's final cell yields `(row, col + width)`, possibly `(row, cols)`), and `inside` on a row of the region at a column up to `cols`. A bottom-closed `composer_text` region accepts only `any` and `inside`. For a raw rule with `suggestion`, use the row and column of the prompt boundary. From that column through the last cell whose contents are neither empty nor a single U+0020, require the declared style on every cell except wide continuation cells. An empty span satisfies the style predicate.
6. **Matchers.** On a candidate, a line-scoped matcher must match exactly once across the region's logical lines and a region-scoped matcher exactly once in the region text; otherwise the candidate fails. The operation and every declared choice label must then capture non-empty text.
7. **Selection.** A `composer_text` rule, and a `composer_empty` rule on a cursor-free snapshot, takes its last candidate that passes step 6. On a cursor-free snapshot every other rule needs exactly one candidate that passes step 6. Otherwise a rule needs exactly one candidate after step 5, and that candidate must pass step 6.

On a cursor-free snapshot, the matched `composer_empty` and `composer_text` rules are then reduced to those whose composer rows end lowest on the screen; a `composer_text` region's end-pattern row is not a composer row. Of the remaining matches only those at the highest `priority` count; they sort by rule id, and the first is the reported rule. The matches *conflict* when their `(observation, operation, choices)` triples differ:

| Outcome | Observation |
|---|---|
| No match | `unknown`, rule `unmatched-screen`, evidence `absent` |
| Matches that conflict | `unknown_interaction` when any match is an interaction rule, otherwise `unknown`; evidence `conflicting`; no operation or choices |
| Matches that agree | The reported rule's observation, evidence `complete`, its operation and choices, and `verified_noninteraction` as the rule declares |

The semantic fingerprint of an interaction or `permission_continuation` observation is the sorted, deduplicated list of the top-priority matches' `(observation, operation, choices)` triples, compared for exact equality; the backend is fixed per detector.

**Composer-text extraction.** Apply steps 1–7 to the `composer_text` rule set. Require one matching rule before the cursor-free observation reduction and priority filter. Use its region and the backend's extraction rules (§ Composer-text extraction). Whole-editor inspection classifies a suggestion only from a complete editor that meets the suggestion conditions (§ Whole-editor inspection). In an editor containing typed text, preserve the entire visible mixed payload, including cells that carry a suggestion style.

**Answer matching** requires a `complete` observation. Consider only answers whose `request_rule_id` equals the observed rule ID. Apply § Focused-choice resolution to each answer's focus matcher.

##### Fixture replay and expected observation

A native screen fixture's screen is the state a fresh model of the fixture's `rows × cols` (§ Terminal emulation) reaches after these feeds:

1. Text feed: `ESC [ ? 1049 h` when `alternate_screen` is true, then `ESC [ 2 J`, then for each row `r` whose `lines` entry is non-empty, `ESC [ <r+1> ; 1 H` followed by the entry's UTF-8 bytes. Masked rows are empty, so they stay without contents.
2. Attribute feed, computed from the model after the text feed:
   1. Give every cell `(row, col)` covered by a `cell_backgrounds` or `cell_styles` run an SGR parameter list holding, in order, the background parameters of its `cell_backgrounds` run (`48;5;<index>` for `indexed`, `48;2;<r>;<g>;<b>` for `rgb`), then `1` for bold, `2` for faint, `7` for inverse when those attributes are set, then the foreground parameters of the run when `foreground` is non-null (`38;5;<index>` or `38;2;<r>;<g>;<b>`), joined with `;` in decimal.
   2. Visit the covered cells in ascending `(row, col)` order. A cell continues the open segment when it is on the segment's row, directly after the previous visited cell and has the same parameter list. Otherwise it starts a segment: emit `ESC [ 0 m` when a segment is open, then `ESC [ <row+1> ; <col+1> H` and `ESC [ <parameters> m`.
   3. Emit each visited cell's text: nothing for a continuation, the cell's contents when it has contents, and one U+0020 otherwise.
   4. After the last cell, emit `ESC [ 0 m` when any segment was opened.
3. When both cursor coordinates are recorded, feed `ESC [ <cursor_row+1> ; <cursor_col+1> H`.

The snapshot carries the recorded painted width, cursor and screen mode. A fixture whose `alternate_screen`, `cursor_row` and `cursor_col` are all `null` is cursor-free: its snapshot records no cursor and no screen mode.

Every screen requires `expected_observation`, the detector's own output for each entry point, run with the screen's backend behavior regardless of its capture version:

| Key | Entry point | Value |
|---|---|---|
| `observe` | Runner observation | An observation object (below) |
| `director` | Director observation | An observation object when the backend supports Director PTY delivery, otherwise `null` |
| `composer_text` | Composer-text extraction | `null` when the backend has no editor extraction or the extraction yields none; otherwise `{"mode_prefix", "segments"}` with `mode_prefix` the backend's shell mode prefix or `null` and each segment `{"kind":"text","items":[…]}`, `{"kind":"scalars","count":N}` or `{"kind":"lines","count":N}`. A text segment's items are strings of consecutive characters, with `{"break":true}` for each word-wrap row break between them |
| `answers` | Answer matching against the `observe` result | An object keyed by each matched answer's `answer_rule_id`, each value `{"focused_choice_id": <id or null>}`; `{}` when no answer matches |

| Observation key | Value |
|---|---|
| `kind` | `permission_request`, `permission_continuation`, `question`, `unknown_interaction`, `composer_empty`, `composer_text` or `unknown` |
| `rule_id` | The reported rule, or `unmatched-screen` |
| `match_evidence` | `absent`, `conflicting` or `complete` |
| `operation` | The extracted operation, rows joined with `\n`; `null` when unmatched, on a conflict, or for a rule without an operation |
| `choices` | Use the selected raw rule's labels in declared order, including `[]` for a rule with no choices. Use `null` when unmatched, on conflict or when § Whole-editor inspection projects the text rule without selecting a raw idle rule. |
| `verified_noninteraction` | `true` only for an agreeing match of a rule declaring `verified_noninteraction: true` |
| `continues_rule_id` | The continued rule's id for a `permission_continuation`, otherwise `null` |

Conformance replays each screen, runs every entry point and identifies the backend, screen ID and first differing key, in the order `observe`, `director`, `composer_text`, `answers`; the key path is `observe.<key>` or `director.<key>` for the first differing observation key in the table order, and `composer_text` or `answers` otherwise. A change that alters any detector output updates the affected `expected_observation` values in the same change; a capture added through the capture-to-fixture conversion records the values verified on the live screen.

##### Interaction frame guard

Evaluate the applicable backend's required and rejecting patterns on the same visible frame and line set as the interaction rule. A required pattern must match a logical line and a rejecting pattern must match none.

##### Operation extraction

A named operation capture retains its line breaks. When the backend specifies row normalization, apply it to the capture in order:

1. Remove the specified literal trailer from the end of each row that has it, ignoring trailing whitespace. Remove the whitespace immediately before the trailer.
2. Remove the prescribed literal margin on the selected rows. A selected row missing its margin fails the match.
3. Remove trailing whitespace.

Join processed rows with LF. The margin-then-trim order retains a whitespace-only margined row. In Claude boxed operations the single removed space leaves the `│ ` gutter intact. In either OpenCode request form, require the complete command box, valid operation continuation rows, choice row and controls together.

##### Diff sidebar clipping

Claude interaction rules use the `│` separator. Derive the clipped line set once per screen.

1. A row is a panel row when, at some column `C` with `40 <= C < cols - 1` (the lowest such column of the row), the cell (§ Screen model facts) holds the separator glyph, its background differs from the cell at `C - 1` and equals the cell at `C + 1`.
2. Every panel row of the screen must share one `C`; otherwise no row is clipped.
3. Each panel row keeps cells `0..C-1`; other rows are unchanged. A clipped row ends a logical line and is never joined to the next row.

A rule that declares `panel_separator` matches against the clipped set, and its region rows, matcher rows, label cells and cursor test use the same row indexes; a rule without it sees the unclipped rows. A boxed operation's `│ ` gutter shares its row's background, so it is never a separator. The separator column depends on the pane width, so it is found per frame.

##### Executable native plans

Resolve plans independently for each request and operation. An answer binds the matching request rule and choice, with the action keyed by decision for permissions or by choice ID for questions. Permission answers select a single-request choice. For questions the declared choice scope is evidence for the Director. Choice IDs are 1–64 bytes and match `^[a-z0-9]+(?:-[a-z0-9]+)*$`.

Before each stage, bind a fresh observation to the original request and selected choice (§ Request-bound permission responses). An ungated stage is focus-independent. Focus gates require the named choice to be focused on the request. A continuation gate requires the exact continuation specified in the backend table, reached through the preceding stage gated on the choice it continues (§ Continuation screens). A continuation itself carries no operation or choices and has no answer plan. A gated plan gates every stage and ends at the selected choice or its continuation.

###### Focused-choice resolution

Use the focus style of the applicable backend form. Under marker focus, the focused choice is the one choice whose label matcher matched the same row as the focus matcher; no such choice, or several, resolve to no choice.

A focus matcher with `focus_style: "background"` resolves the focused choice from cell styling, without depending on the theme:

1. Locate each choice label's cells through its line's cell boundaries.
2. Take the choice row background as the background that covers more than half of the choice line's cells. When no background does, no choice resolves.
3. Resolve the focused choice as the one choice whose label cells all carry a single background that differs from the row background, provided no other choice label carries a differing background.

The majority rule holds in every layout: the OpenCode compact layout has no left margin and its highlight covers the focused label plus one cell on each side, so with a focused first or last choice neither edge cell carries the row background.

A focus on an option without a choice entry, on several options or on none resolves to no choice, and a gate that does not hold is never written. The focus value compared in the observed request, the answer match and the write-time binding is the resolved focused choice id (or none) together with a capture that depends on the focus style. Under `background` the capture is the focus matcher's capture; the focus text alone does not change when a styling-only focus moves, so the resolved choice id makes a styling-only focus change start a new request generation. Under `marker` the capture is the choice-label row layout, the row each choice label matched, which stays constant while only the marker moves (the focus matcher's own text changes), so a between-stage focus gate compares an unchanged capture and only a change in the choice rows' layout changes it.

| Backend | Member framing | Plain prompt limit | Plain exec limit | Director framing and plain limit |
|---|---|---|---|---|
| Claude | `plain` | 456 scalars | 456 scalars | `plain`, 456 scalars |
| Codex | `bracketed_paste` | 1024 bytes | 1000 bytes | `bracketed_paste`, null |
| OpenCode | `plain` | 380 scalars | 380 scalars | `plain`, 380 scalars |

The prompt prefix is empty, the exec prefix is `2120` (`! `), and each backend submits with `0d`. The plain limit applies to prefix plus literal. Bracketed framing writes the operation prefix plainly, then opening marker `1b5b3230307e`, unchanged literal UTF-8 and closing marker `1b5b3230317e` as one literal stage. The transport exposes the child's current DEC private mode 2004 from its screen model.

| Plan property | Inclusive limit or required representation |
|---|---|
| Answer stages | 1–16 ordered stages. |
| Escape | Answer-stage bytes exclude `1b`. |
| Answer bytes | 1–256 bytes per stage, at most 4096 per plan. |
| Composer submit key | 1–32 bytes. |
| Encoded ordinary submission | At most 65536 bytes for prefix, literal UTF-8, both paste markers when framed (12 bytes) and submit key together. The control JSON independently meets the control-frame limit (§ Input arbitration and the original native answer). |

Keep selected bytes and live semantic identity in memory, outside diagnostic output and persistence. An ordinary submission writes its literal and submit stages separately. A write that transfers zero bytes because the descriptor would block (`EAGAIN`/`EWOULDBLOCK`) or was interrupted (`EINTR`) yields and requires fresh validation. A positive short answer stage stops the remaining plan with uncertainty.

##### Measured submission plans and settle intervals

Use the backend's measured operation plan, validated by §9.3 Detection conformance.

The runner uses these monotonic bounds within the original attempt deadline:

| Bound | Duration |
|---|---|
| Attempt | 5 s |
| Settle after a completed literal | 1 s for Codex, 500 ms for other backends |
| Settle after fallback Escape | 500 ms |
| Post-submit verification on a verified-composer run | 2 s |
| Paste close reserve | 250 ms |
| Stage write margin | 250 ms |

Select message text under §6.5 Push notifications. Apply the following framing limits before writing.

| Condition | Literal stage or result |
|---|---|
| Plan declares `bracketed_paste` and the child has enabled mode 2004 | Bracketed literal |
| Plain limit is null, or rendered prefix plus literal is within it | Plain literal |
| Verified-composer prompt/exec whose literal does not fit the live composer with headroom | Queue with zero bytes and `defer_reason=composer_too_small` |
| Verified-composer delivery whose empty screen selects no single `composer_text` rule | Hold or queue with zero bytes under `composer_geometry_unavailable` |
| Immediate prompt/exec exceeds the plain limit | Zero-byte refusal before receipt reservation (§6.3 Error Messages) |
| Queued prompt/exec exceeds the plain limit | Settle `not_submitted` with outcome reason `plain_limit_exceeded`, publish the result and advance the FIFO |

When an executable plan applies without composer verification, keep its declared submit key and use its framing with mode 2004 enabled, or plain framing with mode 2004 disabled.

Without a plan, use three stages: `1b` (Escape), the unframed operation prefix followed by the literal's unchanged UTF-8 bytes, then `0d` (Enter). Wait 500 ms after Escape and apply the backend's literal settle interval after the last literal byte. Check `prefix_bytes + literal_bytes + 1 ≤ 65536`, counting Enter and excluding the separate Escape. Issue `native composer payload exceeds 65536 bytes` before writing if it fails. Zero-byte reselection can change the framing. Pin it on the first positive write.

For messages follow § Recipient PTY delivery. The stage sequence below applies to explicit prompt and exec and to fallback delivery. A verified-composer run is one whose recorded backend supplies empty-composer observation and an executable plan for the operation: `prompt` for prompts, `exec` for native commands. The runner and every client derive this predicate from the same recorded identity. The attempt budget must cover the literal settle, the Escape settle for fallback delivery, and the 250 ms stage write margin. A verified-composer run also requires the 2 s post-submit verification window. An immediate attempt below that bound queues with zero bytes and `defer_reason=delivery_budget_exhausted`; a deferred head waits with zero bytes under the same obstacle and retries with its own five-second attempt budget.

1. Revalidate run, placement, observer and interaction state. Before any child byte, reserve a durable input receipt for prompt or exec (§ Durable input receipts and settlement).
2. Write the selected literal stage. A positive short write retains the unwritten suffix and cumulative count, stays `partial` and returns to the pre-write wait without settling; each further chunk needs a fresh write authorization after fresh ordinary draining and an interaction check.
3. Start the backend's literal settle after the last literal chunk, including any closing paste marker. Service child output, outer input and control traffic throughout it.
4. Revalidate identity and interaction state; keyboard and pointer input and terminal replies during this settle preserve the submit stage. On a verified-composer run, reserve the full 2 s verification window plus the stage write margin (250 ms) before writing the submit key; insufficient budget records `uncertain/deadline_expired`, stage `partial`.
5. On a verified run, compare the complete editor against the staged literal (§ Composer-text extraction). Repeat the comparison until complete or the 1 s pre-submit window after settle closes, subject to the earlier attempt deadline and stop. Each actual submit write, including retries after a zero write or lock contention, requires a complete comparison from the last drained snapshot under the pane input lock. A window that closes without complete comparison leaves the input intact at stage `partial`, with cause `composer_clipped` for partial text, `literal_mismatch` for a proven difference, or `composer_unreadable` for indeterminate evidence. Record an uncertain receipt in those cases.
6. Write the submit-key stage once. A positive short submit key records `uncertain/write_failed`.
7. On a verified run, retain the active input and pane lock through § Submission proof. Confirmation records `accepted`. Expiry records `uncertain/submit_unconfirmed`, stage `submitted`.

A key typed before the pre-submit observation fails the comparison; a key typed between that observation and the submit key joins the submission (§6.5 Accepted trade-offs). Keyboard input during verification reaches the child; a resulting nonempty composer can cause `submit_unconfirmed` (§6.5 Accepted trade-offs). An attempt without composer verification records `accepted` after the complete submit key. After a possible write, settle a stopped prompt or exec as uncertain and stop the FIFO until reconciliation. Chunk continuation and zero-byte selection still apply.

The literal chunk loop stops 250 ms before the attempt deadline. A complete prefix ends on a UTF-8 scalar boundary and outside paste markers. If a stop follows a complete opening marker but precedes the closing marker, a mandatory close stage writes `1b5b3230317e` within the reserve, even if the literal ends inside a scalar; the latter then records `uncertain/short_write`. A prefix inside the opening marker writes no close and records `uncertain/short_write`; a failed or short close records `uncertain/write_failed`. Outcome recording follows the close stage and § Stop cause.

###### Submission proof

Bind the final locked complete comparison to the submitted stage of the attempt. Retain the staged chunks, editor layout and bounds, run and placement identity, interaction episode. For explicit prompts and commands, post-submit evidence requires drained child bytes after the submit sequence boundary, tracked separately from changes due to a resize. Re-localize after resize. Limit acquisition to the remaining 2 s verification window and accept only evidence acquired and evaluated strictly before its cutoff. Check stop, ownership and observation health before accepting evidence.

Inspect independently for retained content regardless of queue and interaction state. A retained staged literal, its trailing-newline form, any other draft, or a partially visible possible match vetoes confirmation on the sample. An unreadable or missing editor supplies no clear evidence. Apply these positive transitions only when retention evidence permits them:

| Transition | Required evidence |
|---|---|
| Editor clears | The same backend's complete empty or suggestion editor in the applicable operation context, with no blocking interaction. An exec returns to ordinary chat. A bare clear alone requires a second consistent observation at least 50 ms later within the same window. An intervening draft or uncertain observation resets corroboration. |
| New member interaction | A confirmed episode starts after the key and accompanies independently established clear evidence or a fixture-measured shape that replaces the editor. A candidate, stale episode or fully occluded editor without such evidence leaves the result unconfirmed. |

Continue observing eligible frames until proof or expiry. On expiry leave retained input untouched. Screen release supplies evidence about displayed input (§6.5 Accepted trade-offs).

#### Runner boundary and creation transaction

The internal, hidden `cafleet --database-url sqlite:///<canonical database path> __member-run --descriptor <ABSOLUTE_PATH>` command accepts only a descriptor allocated by `member create`, the public launch interface, and selects its database through that option rather than its environment. Its dispatch validates storage but bypasses ordinary command deadlines for its long-lived event loop.

```text
tmux/herdr pane <--> CAFleet runner <--> child PTY <--> native agent CLI
                         |
                         +--> terminal state --> detector --> event writer
                         +<-> local control socket                 |
                         |                                         v
                         |                            SQLite event + inbox message
                         |                                         |
Director pane <--> launch <--> Director PTY             |
                     +<----------------------------------+
```

The runner owns the child PTY and reconstructs terminal state independently of the multiplexer.

Store runtime artifacts in `.cafleet-runs/<database_namespace>/<run_id>/` in the directory of the canonical selected database: `identity.json` (the namespace manifest) in the namespace directory, and `launch.json` (the descriptor), `owner.lock` and `control.sock` in the run directory. The database identity is the JSON object `{"canonical_path": <canonical UTF-8 path>, "instance_id": <runtime_database_identity.instance_id>, "device": <st_dev>, "inode": <st_ino>}` (§8); `database_namespace` is the first 26 characters of the unpadded RFC 4648 base32 encoding (alphabet `a`–`z`, `2`–`7`, most-significant bit first) of the SHA-256 digest of the canonical JSON (§6.4 JSON encoding) of the database identity object. Publish the private namespace manifest only after writing and syncing its complete identity. Concurrent creators see either no final manifest or a complete final manifest. Validate an existing or concurrently published manifest against the selected database identity. A prefix collision fails explicitly and preserves the existing manifest.

Validate the complete control socket pathname before creating runtime artifacts. An embedded NUL fails with `complete runtime socket path contains a NUL byte`. The standard Unix socket address constructor enforces the native pathname limit of 107 bytes on Linux and 103 bytes on macOS. An over-limit pathname fails with `complete runtime socket path exceeds platform limit`.

Directories use `0700`, descriptor files `0600`, and a control socket is accessible only to its owner. Create each run directory exclusively and reconcile an existing directory before reuse. Reject symlinks, ownership mismatches and malformed descriptors before pane creation. The descriptor contains complete database identity, fleet/member/Director/run identities, ownership epoch, a random launch nonce, literal child argv, absolute cwd, required environment overrides and initial terminal dimensions. The child inherits the native configuration; CAFleet neither copies the entire environment nor creates per-member native profiles.

Replacing a database file creates a different filesystem identity and namespace even when restored bytes retain the instance ID. Runners validate the selected path's file/instance identity before input and storage mutations; replacement fences the old run from the new database, holds input and initiates owned-child cleanup. Retain the old namespace for explicit reconciliation; a new creator never adopts its socket.

The descriptor's file format and size bound are implementation-defined: only processes of one binary version exchange it. Launch and recovery enforce the size limit on the actual bytes read before parsing. The descriptor and control socket are local coordination mechanisms, not an authorization boundary against the same operating-system user; matching identities and the nonce reject stale endpoints. The creator's guarded cleanup deletes the descriptor on every outcome (success, handshake failure, timeout, rollback and uncertain post-`start` timeout) and reports a failed unlink explicitly. Failed run records retain only the non-secret `permission_argv_json`, never the assignment-bearing prompt element or raw environment. After a creator crash, deletion's recovery removes the descriptor only after identity/ownership validation. The runner removes its loaded descriptor after preparation when safe, independently of the creator's idempotent cleanup.

During verified ordinary recovery, retain the original ownership lock and pin a leftover launch descriptor by its opened file identity and bounded content, validating the recorded namespace/directory, private regular file, immutable database/fleet/member/Director/run identity and nonce. A positive historical descriptor epoch at or below the captured current epoch remains valid across takeover and retry; native launch loading still requires current creator ownership and the exact current epoch. Expected absence is idempotent while the pathname remains absent.

Before unlink, revalidate the fixed current run/placement, original lock/directory, named file type/permissions/device/inode/content and original deadline; report complete cleanup only after removing the pinned descriptor. Preserve a replacement or symlink with an explicit identity error; an unlink failure is reported explicitly and leaves recovery incomplete and retryable. Diagnostics exclude assignment and environment content. Exceptional database-only reconciliation leaves surviving unverified descriptors untouched.

Prepare connection setup waits, before any request write and within the original handshake deadline shared by all retries, only for an absent endpoint, a same-user socket awaiting mode 0600 or a transient bound-but-not-listening socket. A wrong type, owner or symlink, including a dangling symlink, fails explicitly; current-run health keeps strict endpoint checks. A possible prepare write, malformed reply or lost reply returns its explicit error or uncertainty without reconnecting.

Creation follows this ordered protocol:

1. Validate assignment input/placeholders, backend policy eligibility, runtime paths and backend/multiplexer prerequisites. Preserve one assignment substitution and one literal prompt argv element.
2. Register the pending member with its chosen slot and allocate its run row in one transaction (§6.2 Members). Write the private descriptor and create the pane in that slot (§6.5 Fleet window layout) with the absolute current CAFleet executable and the internal runner argv.
3. The runner validates the descriptor, acquires the precreated identity-pinned ownership lock, records its process identity, opens the PTY, initializes terminal state and event machinery, and binds its control endpoint. It reports `prepared` without spawning the native CLI.
4. The creator connects, validates the nonce/run identity, publishes the concrete placement with `status=prepared` and only then sends the control `start` frame. Publication patches the pane ID, the spawned window ID and the window name together in one update conditioned on a null `mux_pane_id`, which must change exactly one row. The runner revalidates placement, spawns the child and records `running` before reporting `started` with child PID/start identity.
5. Return creation success only after `started`, meaning child spawn succeeded without a native-policy/liveness guarantee; include the run identity and detection coverage with the member result. A child that immediately exits is reported by `runner_exited`, including its native status and Director notification. Use a ten-second monotonic handshake budget and preserve the rollback/cleanup diagnostics of any phase that fails.

Until `start`, the runner exits if its creator disconnects or the handshake expires. Failure after child spawn kills and reaps that owned child, closes the known pane, deregisters the pending member and retains a failed run record. A failed cleanup retains the original failure plus explicit orphan/pane diagnostics. A timeout after `start` is an uncertain launch: compensation inspects the existing run and stops its owned child, never retrying with a second child. Registration and pane ownership remain guarded until the handshake is complete.

#### Terminal transport and lifecycle

The runner relays terminal input and child output as bytes, with the outer terminal in raw mode, restoring its settings on every exit path. Preserve interactive control sequences, UTF-8 fragments, bracketed paste and alternate-screen transitions. Size the PTY from the outer terminal, propagate resize to the PTY and the screen model (§ Screen model facts), and preserve the native child's cwd, intended environment and exit status. Child bytes and runner diagnostics use separate logical channels, so diagnostics never become child input or detector evidence.

Forward outer-terminal input so a burst spanning several reads reaches the child together. One read of the raw-mode outer terminal returns at most the line discipline's 4096-byte buffer, and a longer terminal reply that reaches the child a tick late can be parsed as keys:

| Concern | Contract |
|---|---|
| Read | Each tick repeats the non-blocking outer read until it would block, reaches EOF or fills the 65536-byte input queue |
| Write | The tick then writes the whole queue to the PTY master in one write; unaccepted bytes stay queued, in order, for the next tick |
| EOF | Bytes read before EOF are forwarded before outer EOF is reported |
| Pacing | A tick that moved input bytes, by reading outer bytes or writing a positive count to the PTY master, is followed immediately by the next tick; every other tick, including one whose queued input the master did not accept, keeps the loop's idle sleep |
| Framing | None: forwarded bytes pass unchanged and in order, with no holding or timeout. Keyboard bytes advance `human_generation` and complete pointer reports advance `pointer_generation` (§ Terminal reply classification); replies advance neither |

The PTY-reader path updates terminal state before publishing the same bytes to display and passes immutable observations to the classifier. Track cursor/cell state, primary/alternate screens and a monotonic output sequence (§ Screen model facts). Keep scrollback out of live-prompt matching. Terminal queries and replies continue through the terminal transport, and the screen model never answers a terminal query itself; every reply comes from the outer terminal.

Terminal transport, classification and event storage are separate: database waits, a held Director delivery and event-commit retries never stop draining child output or accepting a human's native answer. Use bounded byte buffers and ordinary terminal backpressure for a slow outer display; a broken outer terminal triggers owned-child cleanup. Classification may coalesce intermediate working-screen snapshots, but it processes every potential interaction transition from the ordered parser stream before such coalescing. This is an observation contract for output actually rendered/read, not a guarantee to capture a dialog opened and closed between observable states.

| Condition | Required lifecycle behavior |
|---|---|
| Native child exits | Record its actual code/signal immediately, then apply the shutdown clock below and close the episode with `process_exited`. Restore the outer terminal independently of storage completion. |
| Runner receives termination or outer EOF/HUP | Apply the shutdown clock below and record the real termination cause. |
| Runner fails while child is live | Mark observation degraded and apply the shutdown clock below; return failure rather than a fabricated native success. |
| Runner is killed without cleanup | Closing the PTY may cause native hangup, but descendants may survive. Treat the run as unreachable until exclusive recovery establishes loss; inspect verified PID/start identity before signaling. |
| Member/fleet deletion | Acquire the pane-input locks in the order §6.3 `member delete` and `fleet delete` specify, revalidate placement/run, request runner shutdown from a live recorded owner and finish pane/registry cleanup as those commands specify. Report any unconfirmed child cleanup explicitly. |
| Restart or replacement | Create a fresh member/run after explicit reconciliation. Keep earlier episodes/events; a process generation never inherits an earlier pending request or causes automatic command re-execution. |

Apply the same shutdown rules to descendants whose effective UID changes (for example, through `setuid`). Signal a descendant only when its process identity can be verified and the OS permits the signal. Report cleanup as incomplete when the runner cannot confirm termination.

One shutdown clock starts at normal native-child exit, runner failure or termination request, and every wait shares its absolute deadlines:

| Boundary | Action |
|---|---|
| Start | Stop programmatic input and send TERM to verified surviving descendants in the owned process group. During the first two seconds, drain available PTY bytes. |
| 2 s | KILL verified survivors and reap, and close the master even if a descendant retains the slave. |
| 3 s | Nonblocking outer-display flushing ends; discard only undelivered display-tail bytes, recording their count and a truncation diagnostic. |
| 4 s | Event-worker SQLite attempts end, including transaction completion and retry delays, with no additional grace budget. Record any uncommitted transitions as an unsaved in-memory gap. |

Run every runner SQLite attempt under a bounded database budget from the remaining absolute step/shutdown deadline (§ Storage pressure and durability boundary): each attempt is bounded by its own deadline, and after each attempt the connection's default busy timeout and handlers are in effect again.

Restore terminal settings and release ownership after stopping/joining the writer, regardless of EOF, display or database completion. Retain actual child code/signal separately from `cleanup_state=complete|incomplete` and bounded diagnostic reasons for truncated output, pending events or unconfirmed descendants. When cleanup/restoration is complete, return the native status (`128 + signal` for a signal exit). With incomplete cleanup, preserve a native nonzero return; use runner exit `1` if the native status was zero or unavailable, and report its distinct recorded native status. Hard-kill or restoration failure remains an explicit host-recovery condition.

Maintain liveness counters only in process and expose them through `health`; persist `last_health_at` on lifecycle transitions and explicit input/recovery checks, not as a per-second heartbeat. An old recorded timestamp is historical evidence, not a staleness threshold. `member show` returns the recorded fields without a multiplexer and adds a bounded live health probe whose failure it reports without failing (§6.3 `member show`). Input dispatch requires a fresh matching health/ownership check. A failed probe holds input but closes no interaction, changes no terminal status and allocates no event sequence.

The creator precreates `owner.lock`, records its device/inode and runtime-directory identity, and records the current owner PID/start identity. Every ownership transfer advances `owner_epoch` with a CAS, including creator-to-runner transfer after the runner verifies/acquires that inode; the runner's `prepared` reply reports its new epoch for subsequent control frames. The runner holds the ownership lock through every writer/input thread and bounded shutdown. Validate the open descriptor's identity against both registry and current pathname; reopening a replacement lock is not acquisition of the original lock. A deleted directory/lock or changed inode requires the distinct missing-path recovery branch below.

Normal recovery acquires the identity-matching lock before a CAS epoch takeover. Every event mutation validates complete database identity, owner kind and epoch; input additionally validates its ownership/lock identities immediately before child writes. A delayed live runner retaining the original lock prevents normal takeover. The missing-path branch also requires verified original-owner termination before fencing; missing files alone establish no exclusive ownership or safe input. Every takeover records the recovering process identity and advances the epoch, rejecting stale writes/input.

Only the current lock/epoch owner allocates event sequences. Confirmed loss and its events are produced by the recovery procedure below after exclusive takeover, ordered after every committed event. Concurrent reconcilers contend for the same lock and CAS rather than allocating competing loss events. PID/start identity assists child reconciliation; it never substitutes for ownership.

##### Screen model facts

The runner reconstructs the child's screen as a grid of rows × columns of cells and offers detection a snapshot of it after each step. The screen model is at least two columns wide: a one-column terminal is modelled as two columns, while the child PTY keeps the pane's size. A cell holds one base scalar plus any following zero-width scalars. A wide scalar (width 2; East Asian Ambiguous scalars are width 1) occupies a leading cell and a continuation cell, and writing it resets the continuation cell to the default background and style. Each row records whether its text continued onto the next row by automatic wrap. After a write into the last column the cursor reports column `cols` (pending wrap). A cell's colours are default, one of 256 indexed colours (SGR 30–37/40–47 and 90–97/100–107 denote indexed colours 0–15, equal to their `38;5;n`/`48;5;n` forms) or RGB, and its style includes faint. The model tracks the primary and alternate screens and the bracketed-paste mode (DEC private mode 2004), resizes with the PTY, and never answers a terminal query itself. No rule reads a window title, so the model keeps none.

Each PTY read is fed as steps: every ASCII control byte (0x00–0x1F and 0x7F) alone, and every maximal run of other bytes. Detection observes the snapshot after each step; a resize is not observed. `screen_seq` starts at 0, grows by the number of bytes of every step and by 1 for every resize, a resize to the current size included (vector `observe-granularity`).

##### Terminal emulation

The screen model is the snapshot-visible state below, changed only by the control functions this subsection lists; every other byte sequence, including every function the tables omit, leaves that state unchanged. The vectors cited in each row are in §9.2.

| Snapshot-visible state | Contents |
|---|---|
| Cells | Each cell's contents (one base scalar plus appended zero-width scalars, or none), its wide-leading and continuation flags, its foreground and background colours (default, indexed 0–255 or RGB), and its bold, faint, italic, underline and inverse attributes |
| Rows | Each row's wrap flag |
| Cursor | Row and column of each screen; the column equals `cols` while a wrap is pending |
| Screen | Primary or alternate; each screen has its own cells, cursor, saved cursor, scroll region and origin mode |
| Modes | Bracketed paste |

Current attributes, one saved-attributes slot, the last printed scalar and the count of rows scrolled off the primary screen's top are shared by both screens and become visible only through later effects. The model keeps no scrollback rows.

**Byte parsing.** Parser state persists across reads, so splitting input into reads never changes the result (`utf8-split-across-reads`). In the ground state a valid UTF-8 scalar below U+0020 other than ESC is a C0 control; U+0080–U+009F, U+007F and U+FFFD have no effect; every other scalar prints. Invalid UTF-8 consumes its maximal invalid subpart with no effect, and a valid scalar after it is never lost; a sequence cut by ESC is dropped before ESC is processed; a sequence cut at the end of a read waits for the next read, and when the next bytes do not complete it they are reparsed from their start (`utf8-invalid`, `utf8-partial-then-invalid`, `utf8-c1-del-fffd`). 8-bit C1 bytes never introduce a sequence (`utf8-raw-c1-not-introducer`). Inside an escape, control or string sequence:

| State | C0 except CAN, SUB, ESC | CAN 0x18, SUB 0x1A | ESC |
|---|---|---|---|
| Escape | Executed; the state stays Escape, so the next byte is a final byte (`esc-c0-inside-escape`) | Abort to ground | Ignored |
| Control sequence | Executed; the sequence continues | Abort to ground (`csi-c0-inside-and-can-abort`) | Restart the escape |
| OSC string | Ignored, BEL terminates | Terminate | Terminate |
| DCS, SOS, PM, APC string | Ignored | Terminate | Terminate |

**Control-sequence parameters.** Digits accumulate decimal, saturating at 65535; `;` ends a parameter and `:` a sub-parameter; an empty parameter is 0, and 0 means the function's default. At most 32 values are kept and the final byte still dispatches; a function reading one value takes a parameter's first sub-parameter (`csi-params-saturate-and-overflow`, `csi-subparameter-first-value`). A private marker `<`, `=`, `>` or `?` is recognized only right after `CSI`; elsewhere it voids the sequence (`csi-late-private-ignored`).

**C0 controls.**

| Byte | Effect | Vector |
|---|---|---|
| BS 0x08 | Column − 1, saturating at 0; a pending wrap goes to `cols − 1` | `c0-bs`, `wrap-pending-then-bs-lf` |
| HT 0x09 | Column ← next multiple of 8, clamped to `cols − 1` | `c0-ht` |
| LF 0x0A, VT 0x0B, FF 0x0C | Row + 1; at the scroll-region bottom with the cursor inside the region, the region scrolls up one row; below the region the row clamps at `rows − 1`; the column is kept | `c0-lf-vt-ff`, `c0-lf-scrolls-at-bottom` |
| CR 0x0D | Column ← 0 | `c0-cr`, `wrap-pending-then-cr` |
| Every other C0 | No effect | `c0-ignored` |

**Escape sequences.**

| Sequence | Effect | Vector |
|---|---|---|
| `ESC 7` | Save the screen's cursor and origin mode, and the current attributes | `esc-decsc-decrc` |
| `ESC 8` | Restore them; without a save: `(0, 0)`, origin mode off, default attributes | `esc-decsc-decrc`, `esc-decrc-without-save` |
| `ESC M` | Row − 1; at the region top inside the region, or on row 0, the region scrolls down one row, also when row 0 is outside the region | `esc-ri`, `esc-ri-row0-outside-region` |
| `ESC c` | A fresh screen of the same size: both screens blank, cursor `(0, 0)`, default attributes, bracketed paste off, primary screen, no last printed scalar | `esc-ris` |
| Every other final byte and every sequence with an intermediate (`ESC D`, `ESC E`, `ESC ( 0`, `ESC # 8`) | No effect; no character-set designation | `esc-unhandled-and-charset` |

**Control sequences.** `n` defaults to 1 unless stated; a sequence whose intermediate the row does not name has no effect.

| Sequence | Effect | Vector |
|---|---|---|
| `CSI n A`, `CSI n B` | Row ∓ n, clamped to the scroll region when the cursor is inside it, else to the screen | `csi-cuu-cud-region` |
| `CSI n C`, `CSI n D` | Column + n clamped to `cols − 1`; column − n saturating at 0 (from a pending wrap, `cols − n`) | `csi-cuf-cub` |
| `CSI n E`, `CSI n F` | Column 0, then down or up n as `CSI n B` / `CSI n A` | `csi-cnl-cpl` |
| `CSI n G`, ``CSI n ` ``, `CSI n d` | Column ← n − 1; row ← n − 1; clamped, ignoring origin mode and the region | `csi-cha-hpa-vpa` |
| `CSI r ; c H`, `CSI r ; c f` | Row ← r − 1 (offset by the region top and clamped to the region under origin mode), column ← c − 1, both clamped | `csi-cup-clamps`, `dec-origin-mode` |
| `CSI n J`, `CSI ? n J` (n defaults to 0) | 0: rows below cleared, then erase to the row end; 1: rows above cleared, then erase from the row start; 2: every row cleared, cursor kept; 3: the scrolled-off count ← 0 | `csi-ed0`, `csi-ed1`, `csi-ed2-keeps-cursor`, `csi-ed3-then-grow` |
| `CSI n K`, `CSI ? n K` (n defaults to 0) | 0: erase from the cursor to the row end (nothing at a pending wrap); 1: erase from column 0 through the cursor; 2: clear the row | `csi-el` |
| `CSI n X` | Erase `min(n, cols − col)` cells from the cursor | `csi-ech` |
| `CSI n @`, `CSI n P` | Insert `min(n, cols − col)` blank cells at the cursor, discarding cells pushed off the row; delete that many, blank cells entering at the right; a wide pair cut by either is cleared, and the row's wrap flag is cleared | `csi-ich`, `csi-dch`, `wrap-cleared-by-ich-dch` |
| `CSI n L`, `CSI n M` | Only with the cursor inside the region: insert or delete n rows at the cursor row within the region; the cursor is kept | `csi-il-dl`, `csi-il-outside-region-ignored` |
| `CSI n S`, `CSI n T` | Scroll the region up or down n rows; rows scrolled off a region whose top is row 0 add to the scrolled-off count | `csi-su-sd` |
| `CSI t ; b r` | Region ← rows `t − 1 … b − 1` when `t < min(b, rows)`, else the whole screen (t defaults to 1, b to `rows`); the cursor goes to `(region top, 0)` | `csi-decstbm` |
| `CSI n b` | Print the last printed scalar n more times; the last printed scalar is the latest of width above 0; none: no effect | `csi-rep`, `csi-rep-without-last-scalar` |
| `CSI … m` | Select graphic rendition (below) | — |
| `CSI ? … h`, `CSI ? … l` | DEC private modes (below) | — |
| Every other control sequence (`CSI s`, `CSI u`, `CSI 4 h`, `CSI 20 h`, `CSI > … m`, `CSI ! p`, `CSI … t`, `CSI n SP q`) | No effect | `csi-ignored` |

**Select graphic rendition.** Parameters apply left to right, each colon group being one parameter:

| Parameter | Effect | Vector |
|---|---|---|
| `0` or empty | Default attributes | `sgr-faint-bold-interplay` |
| `1`, `2`, `22` | Bold on and faint off; faint on and bold off; both off | `sgr-faint-bold-interplay` |
| `3`, `23`, `4`, `24` | Italic on, italic off, underline on, underline off | — |
| `7`, `27` | Inverse on, inverse off. Store inverse as an independent attribute and retain the stored foreground and background colours. Editor inspection reads the attribute, including on a painted space (§ Composer-text extraction). Parameter `0` also clears it. | §9.3 Detection conformance |
| `30`–`37`, `90`–`97`, `39` | Foreground indexed 0–7, indexed 8–15, default | `sgr-indexed-and-default` |
| `40`–`47`, `100`–`107`, `49` | Background indexed 0–7, indexed 8–15, default | `sgr-indexed-and-default` |
| `38;5;i`, `38;2;r;g;b`, `48;5;i`, `48;2;r;g;b` and their colon forms `38:5:i`, `38:2:r:g:b`, `48:5:i`, `48:2:r:g:b` | Indexed or RGB foreground or background | `sgr-extended-colours` |
| Every other parameter | Skipped; processing continues | `sgr-unknown-skipped` |

A colour component above 255, or a semicolon `38`/`48` with a selector other than `2` or `5` or with too few components, stops the remaining parameters of that sequence; earlier ones stay applied (`sgr-stops`). Attributes apply to scalars printed afterwards and to cells erased afterwards.

**DEC private modes.** Each parameter of the list applies in order; one with sub-parameters, or an unlisted mode such as 1, 7, 25 or 1047, has no effect (`dec-ignored-modes`, `dec-multiple-parameters`).

| Mode | Set | Reset | Vector |
|---|---|---|---|
| 6 | Origin mode on, cursor to the region's top-left | Origin mode off, cursor to `(0, 0)` | `dec-origin-mode` |
| 47 | Switch to the alternate screen, keeping its contents and cursor | Switch to the primary screen | `dec-47-alternate` |
| 1049 | Save the cursor and attributes as `ESC 7`, clear the alternate screen (cursor, saved cursor, region and origin mode reset), switch to it | Switch to the primary screen, then restore as `ESC 8` | `dec-1049-alternate`, `dec-1049-alternate-active` |
| 2004 | Bracketed paste on | Bracketed paste off | `dec-2004-bracketed-paste`, `dec-2004-reset` |

**Strings.** OSC (`ESC ]`) ends at BEL, ESC (so `ESC \`), CAN or SUB; DCS (`ESC P`), SOS (`ESC X`), PM (`ESC ^`) and APC (`ESC _`) end at ESC, CAN or SUB, and a raw 0x9C also ends DCS. No string changes the snapshot-visible state (`osc-bel-and-st`, `osc-raw-9c-is-data`, `dcs-pm-sos-apc`, `dcs-raw-9c-terminates`).

**Scalar width.** A scalar's width is its Unicode 17.0.0 East_Asian_Width class outside an East Asian context: W and F are 2, ambiguous scalars are 1, Default_Ignorable, Grapheme_Extend, Hangul vowel and trailing jamo and prepended concatenation marks are 0, U+115F and U+17A4 are 2, U+17D8 is 2, and every other printable scalar is 1. Widths are per scalar: ZWJ sequences and emoji modifier sequences take one cell per scalar of width above 0 (`width-wide`, `width-ambiguous-is-one`, `width-emoji-zwj-not-clustered`).

**Printing a scalar of width w > 0** at `(r, c)`:

1. When `c + w > cols`, the cursor first moves to column 0 of the next row as an LF would. The row left behind gets its wrap flag set exactly when its last cell has contents or is a continuation, the cursor really moved to the row below and the screen has more than one row; otherwise the flag is cleared (`wrap-sets-flag`, `wrap-wide-at-last-column`, `wrap-one-row`).
2. The cell takes the scalar and the current attributes, is wide-leading when `w = 2` and is not a continuation; the column advances by w, to `cols` when the scalar ends in the last column (`wrap-pending-then-cr`).
3. Overwriting the continuation of a wide pair clears its leading cell; overwriting a wide-leading cell with a narrow scalar writes U+0020 with the current attributes into the next cell; a wide scalar makes the next cell a default continuation and, when that cell was wide-leading, clears the cell after it (`width-overwrite-continuation`, `width-overwrite-wide-with-narrow`, `width-overwrite-narrow-with-wide`).

**Printing a scalar of width 0** appends it to the cell before the cursor (the wide pair's leading cell when that cell is a continuation, the last cell at a pending wrap), writing U+0020 into a cell without contents first; at column 0 it is dropped, and an append to a cell already holding 18 bytes or more of UTF-8 is dropped; the cursor stays. After U+FE0F the cell becomes wide-leading when its contents' string width exceeds 1; when the cell is in the last column, its contents move to column 0 of the next row (the row left behind not wrapped) and the cursor goes to column 2, otherwise the cursor advances by 1. Other zero-width scalars never change a cell's width (`width-combining`, `width-vs16-widens`, `width-vs16-at-last-column`, `width-vs15-keeps-width`).

**Erasing.** An erase (`CSI J`, `CSI K`, `CSI X`) leaves cells without contents or flags in the current attributes, and the other half of a cut wide pair without contents in its own attributes (`csi-erase-takes-current-attributes`). Rows entering by scrolling, inserted or deleted rows and cells, rows and cells a resize adds, `ESC c` and the 1049 clear are default cells.

**Wrap flags** are set only by printing step 1. A row's flag clears when the row is cleared, when an erase covers its last cell (`cols − 1`, or `cols − 2` when that cell is wide-leading), on `CSI @` and `CSI P`, on the region-bottom row of `CSI L` and `CSI T`, for rows entering by scroll and on any resize that changes the size; otherwise the flag moves with its row (`wrap-cleared-by-erase`, `wrap-kept-by-mid-row-erase`, `wrap-moves-with-scroll`). The last row's flag is never set.

**Resize.** The model is at least two columns wide (`resize-floor-two-columns`), and a resize to the current size changes nothing (`resize-same-size`). Otherwise, on each screen, the region resets to the whole screen, then:

1. Fewer rows: `k = max(0, removed − (old_rows − 1 − cursor_row))` rows scroll off the top (adding to the scrolled-off count), rows beyond the new height are dropped from the bottom, and the cursor and saved rows move up by k (`resize-shrink-rows`, `resize-shrink-rows-cursor-top`).
2. More rows: the primary screen inserts `p = min(scrolled-off count, added)` blank rows at the top, moves the cursor and saved rows down by p and lowers the count by p; the remaining rows, and every added row of the alternate screen, join at the bottom (`resize-grow-rows-pulls-scrollback`, `resize-grow-alternate`, `csi-ed3-then-grow`).
3. The last row's wrap flag clears; a row whose width changes is truncated (its new last cell cleared when wide-leading) or extended with default cells, and its wrap flag clears (`resize-cols`, `resize-wider-clears-wrap`).
4. The cursor and saved columns clamp to `cols − 1`, ending a pending wrap.

##### Line text

Detection reads a snapshot as rows and logical lines:

- A row's text is its cells, left to right, up to the last cell that has contents or is a continuation: a continuation contributes nothing, a cell with contents contributes its contents (a written U+0020 included), and a cell without contents before that last cell contributes one U+0020. An erased cell has no contents even when it carries attributes.
- A logical line is a row joined with the following rows while each row's wrap flag is set; the last row, and a row clipped by § Diff sidebar clipping, ends its logical line.
- Region text is the region's logical lines joined with `\n`.

##### Terminal reply classification

The runner forwards each outer-terminal read unchanged and uses the shared input classifier for accounting. `human_generation` counts manual and pasted bytes. `pointer_generation` counts complete pointer-report bytes. Terminal replies advance neither counter, and tick pacing counts every byte read.

Every byte resolves exactly once as manual input, paste, pointer input or a complete reply. Unresolved prefixes remain pending until completion or a flush. A sequence is a terminal reply only when it is complete and matches one allowlist row. Reply control prefixes are 7-bit; `ESC` is `0x1b`, `CSI` is `ESC [`, `ST` is `ESC \` and `BEL` is `0x07`, and spaces in the byte forms are for readability only. Two productions are shared by every row:

- `Pd`: one or more ASCII digits (`0x30`–`0x39`).
- `L(min,max)`: between `min` and `max` `Pd` values joined by single `;` bytes, with no empty parameter. `L(1,3)` matches `8`, `8;24` and `8;24;80`, and rejects the empty string, `8;` and `;24`.

| Reply | Byte forms | Notes |
|---|---|---|
| Cursor position report | `CSI L(2,2) R`, `CSI ? L(2,3) R` | Collides with modified F3; accepted as a reply |
| Device status | `CSI 0 n`, `CSI 3 n`, `CSI ? L(1,4) n` | The `?` form covers private status reports such as the color-scheme report `CSI ? 997 ; 1 n` |
| Device attributes | `CSI ? L(1,32) c`, `CSI > L(1,4) c` | Primary and secondary; the tertiary reply is a DCS |
| Mode report (DECRPM) | `CSI ? L(2,2) $ y`, `CSI L(2,2) $ y` | — |
| Window report | `CSI L(1,3) t` | Single-parameter state reports (`CSI 1 t`, `CSI 2 t`) and size reports (`CSI 8 ; 24 ; 80 t`) |
| Kitty keyboard flags | `CSI ? L(1,1) u` | `CSI L(1,3) u` without `?` is a key event and stays manual |
| Focus | `CSI I`, `CSI O` | No parameters or intermediates |
| OSC reply | `ESC ]` body `BEL`, or `ESC ]` body `ST` | Any body of at most 4096 bytes |
| DCS reply | `ESC P` body `ST` | XTVERSION, XTGETTCAP, DECRQSS and tertiary device-attribute replies |
| APC reply | `ESC _` body `ST` | Kitty graphics-protocol query responses, with the DCS termination rules |

Outside a human bracketed paste, complete SGR reports `CSI < L(3,3) M` and `CSI < L(3,3) m`, and X10 reports `CSI M Cb Cx Cy` whose three trailing bytes are each `0x20`–`0xFF`, are pointer input. A parameterless/intermediateless CSI ending in `M` enters `x10` and consumes exactly three bytes; an invalid byte below `0x20` or expiry resolves pending bytes as manual input. For X10, subtract `0x20` from `Cb` to obtain the button code. For SGR, use the first parameter when it fits in `u8` and the report ends in uppercase `M`. A code of 35 after clearing modifier bits 4, 8 and 16 marks buttonless motion. Manual input, pasted bytes and other pointer activity affect editor evidence.

| Input | Classification |
|---|---|
| Printable text, UTF-8, C0 controls (Enter, Tab, Ctrl-keys), DEL | Manual immediately |
| Any CSI outside the allowlist: arrow/function keys, `CSI L(1,2) ~`, kitty key events `CSI L(1,3) u` | Manual on its final byte |
| Incomplete or malformed SGR/X10 reports | Manual on invalid continuation or pending-prefix expiry |
| Bracketed paste `CSI 200 ~` … `CSI 201 ~` | The opener resolves as manual. The body and closer resolve as paste. |
| SS3 `ESC O x` and Alt-modified `ESC x` for any `x` other than `[`, `]`, `P`, `_` | Manual once the second byte arrives |
| SOS `ESC X` and PM `ESC ^` strings | Manual through the Alt-modified row; terminals send no SOS/PM replies |
| 8-bit C1 bytes (`0x9b`, `0x9d`, `0x90`, `0x9f`) | Manual, as ordinary bytes in UTF-8 mode |
| A CSI whose parameter and intermediate bytes exceed 64 | Manual at the byte that exceeds the limit |
| An OSC, DCS or APC body that exceeds 4096 bytes | Manual at the byte that exceeds the limit, so a larger reply such as an OSC 52 clipboard read counts as manual |

Outside paste, the protocol parser uses a ground state and the prefix states below. The paste delimiter matcher tracks the opener independently of prefix parsing.

| State | Valid continuation bytes | Completes on |
|---|---|---|
| Escape | `[` → CSI; `]`, `P`, `_` → string body | — |
| CSI | Parameter bytes `0x30`–`0x3F`, then intermediate bytes `0x20`–`0x2F` | Final byte `0x40`–`0x7E`; allowlisted reply, complete SGR pointer report, entry to X10, or manual input |
| X10 | Exactly three bytes in `0x20`–`0xFF` | The third byte completes a pointer report |
| String body | `0x20`–`0x7E` and bytes `≥ 0x80`; `BEL` for OSC only; `ESC` → string escape | `BEL` (OSC only) |
| String escape | `\` | `\` (ST) |

Any byte that is not a valid continuation for the current state resolves every pending byte as manual. That byte is then classified again from ground: an `ESC` starts a new sequence, and any other byte counts as manual.

| Input | Resolution |
|---|---|
| `ESC [ 1 ; ESC [ I` | `ESC [ 1 ;` is 4 manual bytes; `ESC [ I` is a focus reply |
| `ESC ESC [ I` (Alt-Escape or a stray Escape before a reply) | The first `ESC` is 1 manual byte; `ESC [ I` is a focus reply |
| A C0 control (including CAN `0x18` and SUB `0x1a`), DEL or a byte `≥ 0x80` inside a pending CSI | The pending bytes and that byte count as manual |
| `BEL` inside a DCS or APC body | The pending bytes and the `BEL` count as manual |
| `ESC` inside a string body followed by any byte other than `\` | The pending bytes up to and including that `ESC` count as manual, and the following byte is classified again from ground |
| An `ESC x` key where `x` is not a valid escape continuation | Both bytes count as manual |

Completing `CSI 200 ~` activates paste and resets the manual submit matcher. The submit matcher skips the opener resolution that completes the delimiter and every pasted byte. Completing `CSI 201 ~` resumes ordinary classification on the next byte. Delimiter progress survives a prefix flush, including when the delimiter is split across reads.

| Consumer | Keyboard generation | Pointer generation |
|---|---|---|
| Ordinary prompt/exec drain proof | yes | no |
| Verified preview payload and Enter drain proof | yes | yes |
| Permission token minting/revocation, gated answer stages and permission drain proof | yes | yes |
| `member press` accounting | yes | — |

After a positive write, ordinary prompt and exec continue without a generation veto (§ Stop cause). Verified previews and request-bound answers apply their respective write-boundary generation checks.

A pending prefix resolves as manual input once 100 milliseconds pass since its last byte:

- The runner resolves expired prefixes at the start of each tick's outer read and of every drain round, before reading, and advances `human_generation` by the resolved manual count.
- While a prefix is pending, the transport is not quiescent: a drain is *pending* with blocker `terminal reply pending`, an earlier drain proof fails validation with `input transport is no longer quiescent`, and no programmatic stage, permission answer or deferred write proceeds.
- Outer EOF flushes a pending prefix before EOF is reported. A flush applies the manual bytes to accounting and submit matching without scheduling a forwarded submit.
- A lone Escape key is pending for at most 100 milliseconds and then counts as manual. Its forwarded screen boundary lets preview resume once later child output proves a redraw.
- The bound runs inside the deadline of the write attempt it delays (the runner's five-second ordinary-input attempt budget for a deferred write, or the invoking command's five-second deadline for a prompt, exec or permission answer), adding no deadline of its own.
- Each new byte of a prefix restarts the bound; the 64-byte CSI and 4096-byte string body limits cap how long a continuously fed prefix stays pending.

Human input whose bytes exactly equal an allowlisted reply and arrive within the bound counts as a reply. The realistic member of this accepted collision class is a modified F3 key (`CSI 1 ; Pmod R`), matching the cursor-position-report form; the others need an exact multi-key sequence typed within 100 milliseconds: Alt-`[` then `I`/`O` (a focus report), Alt-`]` … Ctrl-G (an OSC reply), and Alt-Shift-P or Alt-`_` … Alt-`\` (a DCS or APC reply). A colliding key still reaches the child unchanged; it only fails to interrupt a staged delivery or revoke automatic authority.

#### Classification and episode identity

Each detector consumes a reconstructed screen, cursor and screen-mode evidence, output sequence and backend, and returns a typed observation with its rule identifier, matched region, extracted visible operation/choices, a semantic fingerprint and an evidence designation (§ Detection algorithm). Use the local backend definitions. Invalid required patterns fail as invariants.

| Classification | Evidence needed | Meaning |
|---|---|---|
| `permission_request` | A backend-specific live permission heading/operation and its choice/input region | An observed request awaiting a native decision; title text alone is insufficient. |
| `permission_continuation` | A tested screen the native agent shows for a pending request after one of its choices is selected, such as a rejection-reason dialog | A continuation of the active permission episode; it never opens an episode (§ Continuation screens). |
| `question` | A tested general input/question form | Human input is required without establishing a tool-permission request. |
| `unknown_interaction` | A live interactive form without enough evidence for a more precise type | Queue ordinary programmatic input with zero bytes and request inspection. |
| `composer_empty` / `unknown` | The corresponding tested composer rule, or lack of one | Input eligibility is evaluated separately; absence of permission text is not an empty composer. |

The persisted episode classes are exactly the §8 `member_interactions.classification` values; every other classification creates no interaction row. Each frame has exactly one of these primary observations.

A title such as `Action Required`, a quoted approval transcript, a transcript viewer and an old permission line cannot independently create `permission_request`. Backend predicates bind controls to the same live region, distinguish general questions/startup forms, and remain explicit about wrapping, layout changes and competing rules. Conflicting strongest classifications yield `unknown_interaction` and preserve the screen. An undeclared detection capability yields unknown coverage. A missing match supplies no request evidence.

An episode is a CAFleet observation identity, `(run_id, episode_seq)`, not a native request ID. Allocate `episode_seq` monotonically within a run when a stable live interaction first appears. A candidate is *stable* after two compatible observations at least 100 ms apart, rechecked after 100 ms even if no bytes arrive; an episode opens only for a stable candidate. Gate programmatic input immediately on the first candidate, before this notification debounce.

The fingerprint is the § Detection algorithm list of observation, operation and choice-label triples of the run's backend; spinner, counter and cursor decoration outside those captures never enters it. The visible operation includes its displayed row breaks, so a resize that rewraps the operation changes the fingerprint and replaces the episode. Redraws and resizes matching the fingerprint retain the episode and its stored evidence without another opening notification. Answer authority follows § Request-bound permission responses. A different operation/choice/class candidate holds input immediately and replaces the active episode only once stable; the old episode stays open until then. An incompatible candidate restarts stability, while return to the original fingerprint cancels the pending replacement. After a verified native noninteraction boundary, an identical request gets a new episode. If two native requests are visually indistinguishable with no observable boundary, preserve one episode and report that identity limitation; never claim one-to-one native request coverage.

| Episode transition | Event and interpretation |
|---|---|
| Stable candidate appears | `interaction_opened`; record its classification and observed evidence. |
| Partial redraw or temporary overlay | Keep the episode open, gate input and update local visibility to `obscured`; emit no event. |
| Verified noninteraction boundary stable for 250 ms | `interaction_closed` with `not_visible`; record the observation rather than inferring a decision. |
| Different interaction replaces the active form | Once the replacement is stable, close with `superseded` and open the next episode in order. |
| Child exits or exclusive recovery confirms observer loss | Close with `process_exited` or `monitor_lost`; a suspect/unreachable observer leaves the episode open and approval outcome remains unknown. |
| Continuation screen of the active permission episode | Keep the episode open and `visible` with ordinary input queued for the interaction. Emit no event and keep the stored request evidence. |

The interaction keeps the evidence of its opening event; the closing frame's evidence appears only in the `interaction_closed` event payload.

Keep decision outcome (`approved`, `denied`, `cancelled`) and operation outcome separate from episode visibility. Screen disappearance, Enter, Escape, a timeout, a message preview's submission and resumed animation establish none of those outcomes by themselves. Machine decision outcome is `unknown` unless explicitly documented native evidence establishes it; human/Director reports remain attributed reports, not authenticated native events.

##### Continuation screens

A `permission_continuation` rule declares `continues_rule_id`, the permission rule it continues, and `continues_choice_id`, the choice whose selection opens it. Showing no operation, it cannot identify a request by itself; episode continuity and succession bind it to one:

| Concern | Contract |
|---|---|
| Episode | A complete permission observation matching the active fingerprint refreshes the episode's live rule for continuation matching and preserves the opening event and its stored evidence. A continuation whose `continues_rule_id` matches that live rule keeps the episode open. Without such an active episode it is an `unknown` screen. |
| Request binding | Inside a response, a continuation qualifies for the next stage only as the first fresh quiescent observation after the complete write of the stage gated on its `continues_choice_id`, with the episode, `human_generation`, `pointer_generation` and runner ownership unchanged and no observation gap or degradation in between. The runner then rebinds the in-flight selection to the continuation's rule id and match fingerprint within the same episode. |
| Inspection | `permission inspect` on a continuation offers no request token or answer capability, so a continuation reached by human input is completed manually. |

#### Persistence, notification and read interfaces

The schema creates the runtime records with the broker tables (§8). The running CLI never opens a file of another cafleet version for writes, migrates, renames or deletes it, and shows none of its fleets, messages or runtime history.

The §8 DDL fixes the runtime tables' exact columns, types, enums, nullability, foreign keys, uniqueness and partial unique indexes, and typed conversion enforces the same enums. Terminal `member_runs.status` values are `exited`, `failed` and `lost`. Nullable fields represent genuinely unavailable evidence or phases not reached. A missing required identity, invalid enum, malformed payload or cross-run interaction reference fails the write/read explicitly. Member history is soft-deregistered; runs, interactions, runtime events and input operations are retained for the lifetime of the database file. Timestamps use UTC RFC 3339, and ordering uses the run/event sequences rather than wall-clock uniqueness.

| Record | Semantics beyond the DDL |
|---|---|
| `member_runs` | `owner_epoch` starts at 1. `runtime_path` is canonical, each start identity is a verified process-start token: on Linux `<boot_id>:<starttime>`, the trimmed `/proc/sys/kernel/random/boot_id` and field 22 of `/proc/<pid>/stat` (the 20th field after the last `)`); on macOS `<seconds>:<microseconds>`, the decimal `kp_proc.p_starttime` of the `kern.proc.pid` `kinfo_proc` record, and `recovery_origin_status` preserves the original lifecycle status while recovering. |
| `member_interactions` | `evidence_json` and `evidence_digest` are the opening event's evidence. |
| `member_runtime_events` | `payload_json` is the final event payload, and unique `(run_id, event_seq)` supports idempotent retries. |
| `member_input_operations` | `ready` certifies a zero-byte attempt, and a ready row with deferred metadata is a runner-queued ordinary input; `stop_cause` is a value from § Stop cause. Settled rows are retained as replay-rejection records for the lifetime of the database file. |
| `member_runner_diagnostics` | One row per run, source and sanitized message, with its repeat `count` and first/last times; each run keeps its newest 256 rows (§ Storage pressure and durability boundary). |

Readers return existing records and their associated message bytes unchanged on replay. `cleanup_state` begins `incomplete` and becomes complete only after successful shutdown cleanup, so a live/crashed run makes no prior completion claim.

`coverage` reports the run backend's detection capability (§ Backend terminal behavior). `launch_nonce` is a random 32-byte value encoded as hex and stored with the run so later same-user control clients can present it; it prevents accidental reuse of stale endpoints and is not a privileged authorization credential. Validate member/fleet/Director ownership against broker records within each mutation transaction; inbox inserts additionally require their active/live status, while archived recovery validates historical ownership.

Use the event kind domain from §8 `member_runtime_events.kind`. Write the common keys in order `event_id,run_id,event_seq,member_id,fleet_id,director_member_id,kind,interaction_id,classification,observed_at,source,decision_outcome,evidence`. Append the kind-specific keys below, then a required `director_action`.

Every non-null `director_action` has ordered keys `kind,instruction,inspect_argv`. For `interaction_opened` with `permission_request` or `question`, use `review_permission_request` or `review_question` respectively, the corresponding instruction in § Request-bound permission responses and argv `["cafleet","permission","inspect","INTERACTION_ID","--event-id","EVENT_ID","--from-member-id","DIRECTOR_ID","--json"]`, substituting the allocated IDs as decimal strings. For `input_delivery_stalled`, use § Input delivery stalled event. Other events carry null action.

Every non-null action ends its `inspect_argv` with `"--database-url","sqlite:///<canonical path>"` after `"--json"` when the run's recorded `database_identity_json.canonical_path` (§ Runner boundary and creation transaction) identifies a non-default database under the `{database_url}` rule (§6.3 Spawn-prompt substitution). For the default database, the argv ends with `"--json"`. `event show` re-derives this argv from the stored run identity, so a copied or moved non-default database retains the original canonical URL and passes payload validation. Request-bound inspection still checks that the selected database matches the run's identity. A reader whose `HOME` changes the default-path decision, or who reads a copied or moved default database while the default path no longer resolves to the recorded path, receives `invalid stored value for payload_json: stored payload does not match its event`, exit 1. A missing or invalid `HOME` produces the errors in §6.3 Database selection when building or re-validating an action. A runner that encounters such an error publishes `runner_degraded` with cause `event_rejected`.

The evidence object, in events and in stored interaction evidence, has exactly the ordered keys `backend,native_version,rule_id,screen_seq,evidence_digest`. Require `backend` and `rule_id` to be nonempty strings of at most 256 UTF-8 bytes, `native_version` to be null or a string at most 256 UTF-8 bytes, and `screen_seq` to be an unsigned 64-bit integer. Validate the backend against the run. Set `evidence_digest` to the lowercase SHA-256 hex of the canonical evidence object without the digest key and recompute it on read. Store metadata only and keep the semantic fingerprint in memory.

For lifecycle evidence take `backend` and `native_version` from the run. Use `rule_id=runner-lifecycle` and the current screen sequence for live delivery results and stalls. Use `rule_id=runtime-recovery` and `screen_seq=0` for results produced by recovery.

Use `source=runner_screen` and an allocated interaction ID and classification for `interaction_opened` and `interaction_closed`. All other kinds have `source=runner_lifecycle` and explicit null for `interaction_id` and `classification`. `decision_outcome` is always `unknown`. The event keys above are the full envelope. The control protocol's `protocol_version` applies only to control frames. Limit the complete serialized event to 16384 bytes.

| Kind | Ordered keys between `evidence` and `director_action` |
|---|---|
| `interaction_opened` | None |
| `interaction_closed` | `close_reason` |
| `coverage_unknown` | `cause` with `kind=coverage_unknown` |
| `runner_exited` | `cause` with `kind=native_exit` and actual `exit_code` or `exit_signal` |
| `runner_lost` | `cause` with `kind=monitor_lost` or `runtime_path_missing` |
| `runner_degraded` | `cause` with `kind=storage_pressure`, `storage_recovered`, `observer_error` or `event_rejected` |
| `input_delivery_result` | `cause` when a stop cause was recorded, then `input_id,delivery,stage` |
| `input_delivery_stalled` | `input_id,blocked_by_input_id,waiting_since` |

Lifecycle cause objects start with `kind`. For `native_exit`, the only other accepted keys are `exit_code,exit_signal` with nullable signed integers and at least one integer. For the storage and observer causes, the only other accepted keys are `gap_count,gap_started_at,gap_ended_at`, a nullable signed integer and nullable RFC 3339 timestamps. The rejection cause uses the shape below. `coverage_unknown`, `monitor_lost` and `runtime_path_missing` use the `kind` key alone.

Persist a transition, its event and a normal `queued` inbox message to the pinned Director in one immediate transaction. The message's text is the full event JSON and its sender is the observed member; the typed `source` distinguishes runtime observation from model-authored speech. The transaction applies the broker's fleet and active-member checks (§6.2). Insert the message and event, fill the final ID-bearing payload and validate the complete association before commit; no intermediate message body is externally visible. A retry of the same `(run_id, event_seq)` returns the existing event/message IDs and verifies identical payload identity; conflicting reuse fails.

An observed transition carries nullable `episode_seq`, kind, original observation time and immutable evidence. Its commit transaction allocates `event_seq` and allocates or resolves interaction/event/message IDs and produces the final public payload. Idempotence compares these original transition fields, excluding generated IDs and commit timestamps.

The runner writes events and inbox messages through its own database transactions and never depends on its child invoking `cafleet message send`. The notification follows § Message accounting. A bound Director can receive the notification after the last ordinary runner exits. Live events use `notification_state=inbox`; active ownership and the sender/recipient fleet checks remain mandatory. After closure, ordinary observation stops. Exclusive recovery may commit its recovery events as `notification_state=archived`, `message_id=null`, with `archive_reason=member_inactive|fleet_deleted|director_inactive`, retaining the event/interaction history without inserting a message from an inactive sender or claiming Director notification.

The live runner fills every `event_seq` it materializes; persistence never leaves a slot empty, because a later transition requires the next sequence value. Two delivery records commit as silent archived rows (`notification_state=archived`, `message_id=null`, no inbox message) at their own `event_seq`, with the normal payload built from the record so an idempotent retry compares equal. Both apply only when historical ownership supplies no archive reason, and `duplicate_delivery` takes precedence over `head_not_ready`:

| `archive_reason` | Record |
|---|---|
| `head_not_ready` | An unpublished stalled-head record whose head, a queued ordinary input of the run, is no longer `ready` when persisted |
| `duplicate_delivery` | An `input_delivery_result` or `input_delivery_stalled` record of the same kind as a persisted row that names the same waiting input or blocker (§ Input delivery stalled event) |

Every other stalled-head violation, such as another run's input or a head without deferred metadata, and a delivery-field failure on a duplicate fail the transition permanently and take the rejection path (§ Storage pressure and durability boundary).

**Rejection event.** A transition the runner can never persist is replaced at its own `event_seq` by a run-level `runner_degraded` event with null `episode_seq` and classification, `observed_at` the wall-clock time of the rejection, the run's lifecycle evidence (`rule_id` `runner-lifecycle`, the rejected transition's `screen_seq`), null `director_action` and the cause:

```json
{"kind":"event_rejected","rejected_kind":"interaction_opened","rejected_observed_at":"2026-11-21T12:04:08Z","error":"MESSAGE"}
```

The cause has exactly the keys `kind,rejected_kind,rejected_observed_at,error`, and `event_rejected` is valid only on `runner_degraded`. `rejected_kind` is a runtime event kind, `rejected_observed_at` is the rejected transition's RFC 3339 observation time, and `error` is the failure text under the runner diagnostic text rule (§ Storage pressure and durability boundary). A rejected `interaction_opened` creates no interaction, so a later `interaction_closed` for that episode is rejected with its own `event_rejected`; the native request stays visible on the member's surface.

`event show` returns the complete durable event with its notification/archive state and current interaction/run state, and `input show` returns a durable programmatic-input receipt (§ CLI presentation contract). Runtime events use the ordinary broker message envelope and recipient PTY delivery.

##### Input delivery result event

The runner emits one `input_delivery_result` event to the run's Director for a deferred prompt or exec input's first submitted, not-submitted or uncertain result and for every immediate prompt or exec stopped staged write (`uncertain`). It creates no interaction row and carries no literal payload. Immediate submitted results remain in command output and receipts only, and `input show` reports every receipt.

Use the envelope in § Persistence, notification and read interfaces. Derive `cause` as `{"kind":STOP_CAUSE}` from the durable receipt when present (§ Stop cause). Set `input_id` to the prompt or exec input's ID. Project `delivery` and report `stage` under § Delivery reporting.

Publish after the receipt commits and before `runner_exited` on shutdown. Recovery publishes missing first results. Deduplicate by run and input across shutdown and recovery. Deliver the notification through the Director's inbox (§ Recipient PTY delivery).

##### Input delivery stalled event

The runner publishes one `input_delivery_stalled` event when explicit input waits three minutes without a delivery attempt.

| Waiting input | Wait starts | Deduplicated by |
|---|---|---|
| A queued prompt or exec head that has started no attempt | When the entry becomes the head; an interaction or an uncertain blocker that holds the head clears the wait, and its end restarts it | Run plus `input_id` |
| A queued head held behind the run's lowest-ID `uncertain` prompt or exec (the blocker) | When queue housekeeping first sees that blocker with a waiter; it clears when no waiter remains or the blocker settles | Run plus `blocked_by_input_id` |

The head wait also resets while the pane is below its minimum or the input cannot fit. Apply § Persistence, notification and read interfaces for the envelope and archival of repeated records. The event creates no interaction and stores no literal.

The runner's stalled record has exactly the keys `kind,input_id,blocked_by_input_id,waiting_since`. Record the UTC RFC 3339 wait start as `waiting_since`. Require exactly one positive ID and set the other to null.

- `input_id` names a queued ordinary head of the run. A head no longer `ready` at first persistence commits as a silent `head_not_ready` archived row.
- `blocked_by_input_id` names the blocking `prompt` or `exec` of the run. Accept any state at publication and revalidation so concurrent reconciliation preserves the event.

A head event's `director_action` is `{"kind":"review_stalled_delivery","instruction":INSTRUCTION,"inspect_argv":["cafleet","member","capture","MEMBER_ID","--json"]}`, where `MEMBER_ID` is the run's member. Use this exact instruction.

```text
Capture the member's pane. When the composer holds text, submit or clear it with member press keys the capture establishes, or ask the user to clear or submit it on the member's native surface.
```

A blocker event's `director_action` is `{"kind":"reconcile_uncertain_input","instruction":INSTRUCTION,"inspect_argv":["cafleet","input","show","BLOCKER_ID","--json"]}`, where `BLOCKER_ID` is `blocked_by_input_id`. Use this exact instruction.

```text
Inspect the uncertain input and the member's pane, then settle the input with input reconcile from that evidence. The next eligible writer can proceed once the receipt and its independent write protections allow it.
```

A verified empty composer lets queued explicit input resume on its next eligible queue turn once any notification slot releases (§ Recipient PTY delivery). Fresh verified empty chat after a possible explicit literal write also satisfies the notification admission protection for that literal. A composer that stays unverified after clearing indicates a backend editor-verification defect. Orderly shutdown and recovery preserve deduplication of head events.

#### CLI presentation contract

§6.3 CLI *Runtime presentation* and *Runtime event and input commands* fix the exact keys, order, nullability and text layouts of the runtime outputs of member create/show, `event show`, `input show`/`reconcile` and wrapped prompt/exec. Printed submission or settlement establishes no native execution result.

#### Storage pressure and durability boundary

An event worker owns SQLite. The parser/control loop submits immutable transitions through a bounded channel of 64 records. The worker commits each transition in its own ownership-checked immediate transaction, which allocates its `event_seq` as the next value after the run's latest committed event; no intermediate file holds it. Each worker step, receiving a transition and then persisting it with its ownership validation and transaction, is bounded by five seconds of real time, equal to the connection's busy timeout, and by the run's shutdown deadline. Lowering the shutdown deadline interrupts an in-flight database statement within 1,000 SQLite VM steps or one 10 ms busy-wait slice, and an expired step fails as a deadline. At shutdown the runner waits for the worker until 50 ms past the shutdown deadline and then joins it, so no transition commits after the writer's unsaved count is taken. Retry transient failures with bounded exponential delays from 100 ms to two seconds rather than adding them to the connection's default timeout. Keep terminal transport and socket health service independent.

Every failed step is classified by its cause alone:

| Class | Causes | Outcome |
|---|---|---|
| Transient | `SQLITE_BUSY`, `SQLITE_LOCKED`, an expired step bound, and the I/O-class codes `IOERR`, `FULL`, `CANTOPEN`, `NOMEM`, `READONLY` and `PROTOCOL` | Retry the same transition after the backoff |
| Permanent | Every other cause: transition content, a missing referenced row, a constraint or trigger refusal, a sequence-slot conflict, lost live ownership, a corrupt file | Replace the transition with its rejection event (§ Persistence, notification and read interfaces) |

A full channel or a transient failure holds all programmatic input, records the writer's failure text and retains the failed transition at the front, plus an explicit observation-gap counter. Stop further semantic classification rather than silently discarding events, continuing manual terminal I/O, and resume with a fresh screen and an explicit gap event after the writer recovers. `runner_degraded` carries the gap interval/count, and events potentially missed during that gap remain unverified.

A permanent failure is replaced within the same step: the rejection event takes the failed transition's `event_seq` and is persisted at once under a fresh step bound. A committed replacement records no writer failure text and opens no gap, and the worker continues with the next transition. A transient failure of the replacement keeps it at the front under the transient rule. A transition the parser/control loop cannot hand off because its evidence is invalid is replaced the same way before hand-off. When the replacement itself fails permanently, as a sequence-slot conflict, lost live ownership or a corrupt file does, the writer fences:

- it discards its queue, counting the discarded transitions as unsaved;
- it keeps the failure text `event writer fenced: <cause>`;
- it accepts no further transitions;
- the observation gap stays open, so input stays held.

A fenced run recovers only through `member delete` and a replacement member; member show and doctor report the open gap (§6.3 Member runtime checks).

Durability begins at a successful SQLite commit, and notification is claimed only after it. A hard runner crash loses the transitions that had not committed; recovery records the run's loss with `runner_lost`, which identifies that coverage gap. While the database stays unavailable, the control health response, the runner diagnostics and the local diagnostic preserve the actual error, and memory stays bounded.

**Diagnostic text.** Every runner diagnostic text that is stored or transmitted (the `event_rejected` cause's `error`, the health observation's `writer_diagnostic` and `member_runner_diagnostics.message`) has each control character U+0000–U+001F and U+007F replaced with a space, is trimmed and is truncated to at most 512 bytes at a UTF-8 boundary. Each text is a non-empty error message; it carries no input literal, message body or pane text.

**Runner diagnostics.** The live runner stores its diagnostics in `member_runner_diagnostics` (§8), one row per run, source and message. It prints each to standard error as `member runtime: <message>` when redirected. When standard error is a terminal, the runner keeps `preview_sweep` diagnostics off the interactive display and prints the other sources. The stored `message` omits the prefix.

| `source` | Stored `message` |
|---|---|
| `event_writer` | `event writer: <text>` for a writer failure text that differs from the current one, `event writer rejected <kind> event <event_seq>: <text>`, `event writer fenced: <cause>` and `diagnostic buffer overflow: N entries dropped` |
| `observation` | `observation gap opened: <code>` with the observation failure code, and `observation: pane <rows>x<columns> below the <backend> minimum <min_rows>x<min_columns>` when the pane turns below the backend's minimum (§ Composer geometry and fit) |
| `deferred_input` | `deferred input: …` |
| `queue_housekeeping` | `queue housekeeping: …` |
| `preview_sweep` | Member message write and storage diagnostics (§ Runner pending-preview sweep) |
| `input_result` | `input <input_id> result is pending storage: …` and `input <input_id> result is pending recovery: …` |
| `permission_answer` | `permission answer for interaction <interaction_id> is uncertain: …` |
| `shutdown` | Each shutdown outcome diagnostic |

The runner buffers at most 32 entries keyed by source and message, each with its count and first and last times; an overflow drops the oldest entry and adds its count to a dropped counter. The event worker flushes the buffer before each loop iteration, idle iterations included, when the buffer is non-empty or the dropped counter is positive and the next flush time has arrived. Each flush is one ownership-validated immediate transaction bounded by 500 ms of real time and by the shutdown deadline, and runs this write sequence:

1. Upsert each entry: a new row, or for an existing `(run_id, source, message)` row a `last_at` update and the entry's count added to `count`.
2. When entries were dropped, upsert one `event_writer` row `diagnostic buffer overflow: N entries dropped`.
3. Delete the run's rows beyond the newest 256 by `last_at`, then `diagnostic_id`.

| Flush outcome | Effect |
|---|---|
| Committed | Clears the flushed entries and the dropped counter; the next flush may run at once |
| Transient failure | Keeps the buffer and retries one second later |
| Permanent failure | Drops the flushed entries, adds their count to the dropped counter and retries one second later |

A flush never records a writer failure text, so diagnostics cannot open an observation gap. After the event writer finishes, shutdown writes the remaining buffer, the dropped counter and one `shutdown` entry per shutdown outcome diagnostic with the same write sequence, in the transaction that records `cleanup_state` and `cleanup_diagnostics_json`. When that transaction fails, only diagnostics printed to standard error survive from that batch. The shutdown outcome diagnostic `cleanup evidence pending: <cause>` reports the transaction's error. Recovery writes no runner diagnostics.

§6.3 `member delete` defines when deletion requests shutdown and runs recovery. Recovery starts no agent. Bound each pass by five seconds and the caller's remaining deadline. Start the cleanup clock on entry, before snapshot, locking and process or health checks. The two-, three- and four-second boundaries share that origin and are clipped to the caller's deadline. An interrupted pass after a committed takeover retains `recovering` for retry.

1. Validate database and run identity. Acquire or verify the pane input lock for a concrete placement and recheck the pinned placement and run. A run is settled only when its status is terminal (§ Persistence, notification and read interfaces) and `cleanup_state=complete`. Return `recovered` for a settled run, preserving ownership, status and diagnostics even if the reconciler remains alive. Recheck settlement under the write lock before takeover.

   For an unsettled run, verify the recorded runtime directory and lock inode without creating a replacement. A held matching lock, live or unverified owner process, matching health response or creator ownership independently yields `live_or_unreachable`. For a missing or mismatched path, apply the database-only branch below after these checks.
2. After acquiring the matching ownership lock, CAS the run's owner epoch to the next integer, record the recovering PID/start identity, set `owner_kind=reconciler`, preserve `recovery_origin_status` on the first pass and set `status=recovering`. A later pass takes a fresh epoch and retains the same original status. This fences prior event producers and input clients.
3. Under that exclusive ownership, derive the terminal outcome from the original status and the durable terminal records. If neither establishes an exit/failure/loss, close a pending interaction with `monitor_lost` and then commit `runner_lost`; otherwise finish the recorded terminal outcome without inventing a loss. Repeated passes detect existing closure/loss records instead of regenerating them. Settle every deferred `ready` receipt as `not_submitted` with reason `runner_lost`, and publish each durable first deferred or immediate-stopped result that has no `input_delivery_result` event yet, deduplicated by run and input (§ Input delivery result event). Choose inbox or archived insertion from current member/fleet/Director status within each transaction.
4. Persist the final `lost`, `exited` or `failed` status, ended/cleanup evidence and notification disposition, then release ownership. Reconcile verified descendants under the bounded cleanup rules; unknown ownership remains a diagnostic. Retain archived events permanently under database retention.

Recovery and deletion count a recorded process as alive only while its PID/start identity matches and it has not exited. A process that has exited but is not yet reaped (state `Z`; macOS `SZOMB`) is terminated evidence for the run owner's process evidence, for deletion's runner shutdown gate, and for recovery's descendant-group checks, which count only non-zombie group members. Closing a herdr pane by hand kills the pane shell and reparents its runner, which shuts down, exits and stays a zombie when the reparenting process never reaps; recovery settles that run like any exited runner, so `member delete` and `fleet delete` complete.

A missing directory or lock or a changed inode leaves the original lock potentially held on an unlinked file. Preserve the recorded status and any open interaction on `live_or_unreachable`. Startup without a registered runner requires reconciling the creator, pinned pane and any started process before treating ownership as stopped.

Once the recorded owner's termination is machine-verified, perform database-only reconciliation in one bounded immediate transaction, rereading the fixed database/run identity, placement, epoch and owner tuple after obtaining the SQLite write lock. A completed terminal result uses the no-work return above; a concurrent live reconciler on unfinished recovery causes deferral. For unfinished recovery, advance the epoch and record the recovering process identity, increment the gap count once and add `runtime_path_missing` to cleanup diagnostics.

Derive the terminal outcome from durable terminal records or the preserved original terminal status, retaining the exact recorded exit code, the code/signal cause of any recorded lifecycle event and existing event/message bytes. When a terminal outcome is established, finish that outcome with no new lifecycle event. Otherwise close any persisted interaction with `monitor_lost` before `runner_lost`, and finish as `lost`. In the same transaction, settle every deferred `ready` receipt as `not_submitted` with reason `runner_lost`, then publish each durable first deferred or immediate-stopped result that has no `input_delivery_result` event yet, deduplicated by run and input (§ Input delivery result event). Choose inbox or archived insertion from current lifecycle state within the same transaction. This branch leaves surviving mismatched artifacts untouched; missing observations remain an explicit gap. Commit the terminal outcome and all new bookkeeping/records atomically. A failed transaction leaves the original state for retry.

#### Input arbitration and the original native answer

For a runner-managed member, every `member prompt` and `member exec` goes through the pinned runner control socket instead of multiplexer pane input, and the runner's own sweep types previews (§ Runner pending-preview sweep). The client validates and submits without holding the outer pane input lock while awaiting the runner. The runner owns that lock for wrapped writes: it acquires it nonblockingly from its event loop under the attempt deadline, revalidates the concrete placement and holds it across an active staged write, so explicit press, deletion and other programmatic writers serialize; it releases the lock while a request is only queued. Its own terminal-state loop serializes the final check and child writes.

Encode each control frame as length-prefixed JSON. A four-byte unsigned big-endian prefix encodes the serialized UTF-8 JSON body length; the inclusive 65536-byte (64 KiB) body limit excludes that prefix, and an oversized declared length fails immediately after the header is read. Requests and replies require the top-level integer `protocol_version: 1`; missing or unsupported versions and truncated frames fail explicitly. § Input control frames and deadlines lists the complete set of request kinds and `receipt` actions. Submission replies distinguish `accepted`, `queued`, `held`, `rejected` and `uncertain`, carrying a nullable input ID, output-sequence evidence, byte/submission stage and the delivery projection; the ID is null for a zero-byte attempt with no durable row, and `queued` preserves zero-byte stage evidence. Conflicting reuse of an operation key with another payload digest fails; store no literal prompt/command in the receipt table.

##### Input control frames and deadlines

New input, permission and receipt requests require top-level `protocol_version,kind,identity,expires_at_mono_ns`. `identity` has exactly `database_identity_json,fleet_id,member_id,director_member_id,run_id,owner_epoch,launch_nonce`, binding the complete selected database and recorded owner tuple. Submissions validate recorded database/run/nonce and historical associations before durable key lookup; current epoch/owner and active eligibility checks apply only to a new or live ready attempt. IDs/epoch are positive signed 64-bit integers, sequences and byte counts unsigned 64-bit integers, and `expires_at_mono_ns` a positive unsigned 64-bit CLOCK_MONOTONIC nanosecond expiration. Each `kind` adds required fields:

| Kind | Additional exact fields |
|---|---|
| `submit_prompt` | `operation_key,input_kind,literal`; input_kind is prompt. |
| `submit_exec` | `operation_key,input_kind,literal`; input_kind is exec. |
| `permission_inspect` | `interaction_id,event_id,director_member_id`. |
| `permission_respond` | `interaction_id,event_id,director_member_id,expected_run_id,expected_owner_epoch,request_token` and exactly one of `decision` and `choice`. |
| `receipt`, action `query` | `action,operation_key`. |
| `receipt`, action `retire` | `action,input_id`. |
| `receipt`, action `reconcile` | `action,input_id,expected_state,disposition,evidence_ref`. |

`literal` is the unchanged prompt/command text; the exec plan supplies its own `! ` prefix. Require nonblank operation keys, validate the ordinary single-line/control-character contract and enforce matching outer kind/input_kind. Permission IDs/expected epoch must agree with identity and the stored association. Reconcile is the Director-owned input coordinator's private action; its enum values match the durable state/disposition domains. Reject unknown, duplicate, missing or wrongly typed fields before effects.

Replies retain exactly `protocol_version` plus one of `result` or textual `error`. Input results have exactly `kind` plus the following field: submission/`submission`, inspection/`request`, permission_response/`response`, or receipt/`receipt`. Submission contains exactly `status,input_id,stage,output_seq,reason,delivery`, with `delivery` as defined in § Delivery reporting. Permission response and inspection use exactly the ordered public objects in §6.3 Permission commands. A receipt object has exactly `status,input_id,submission`: missing has null ID/submission; present has a positive ID and submission object; retired or settled has a positive ID and null submission. Result kind must match the requested operation. Clients validate and reload durable input rows from their supplied database connection; socket receipt metadata never replaces durable identity.

The original invocation captures one expiration and carries it through framing, transit, queues, SQL and every native stage. Convert using three samples taken in order: the process's internal monotonic clock, `CLOCK_MONOTONIC`, and the internal monotonic clock again, validating sample order and overflow-checked arithmetic. Sender expiration adds the remaining original deadline measured at the third sample to the `CLOCK_MONOTONIC` sample. Receiver deadline adds the remaining expiration measured at the `CLOCK_MONOTONIC` sample to the first sample. Scheduling delay can shorten this budget and grants no extension; use no wall clock. Clock failure, overflow or expiration fails before new reservation/native bytes while preserving prior committed or possibly transmitted state.

The service also caps new-operation admission at five seconds from the first observed frame-header byte; delayed framing and queueing consume that cap. Client exchange, lock acquisition, supplied-connection SQL scopes and stage advancement retain their earlier original/inherited deadline. Validate the declared frame size (above) before allocation and the complete serialized size before sending.

Lifecycle requests have exactly `protocol_version`, `kind`, `identity` and, for `prepare`, `remaining_ms` (an unsigned 64-bit integer) or, for `start`, `pane_id` (a string); `health` and `shutdown` carry nothing more. Every control frame, lifecycle and input alike, refuses a repeated object key at any level with `malformed or duplicate control JSON fields`. A lifecycle `result` is:

| Request | `result` keys |
|---|---|
| `prepare` | `identity` (the control identity with the runner's new `owner_epoch`), `runner` |
| `start` | `identity`, `runner`, `child` |
| `health` | `identity`, `runner`, `child` (null before the native child starts), `output_seq`, `observation` (§6.3 Runtime presentation, null until the observer reports), and `message_delivery` |
| `shutdown` | `native_exit`, `cleanup_state`, `diagnostics`, in that order. `native_exit` is `null`, `{"Code":N}` or `{"Signal":N}` with a signed 32-bit integer. `cleanup_state` is `complete` or `incomplete`. `diagnostics` is an array of strings, empty for complete cleanup. |

The read-only, identity-checked health reply carries `message_delivery` after `observation`. It is null before child start and during routine delivery. Otherwise it is an object with ordered keys `state,message_id`. Accept it as live evidence only with a started child, state `accounting_pending` or `fenced`, and a positive integer message ID.

`runner` and `child` are `{"pid": <pid>, "start_identity": <token>}` (§8 `member_runs` start identities).

##### Bounded input draining

Before a programmatic input attempt, drain actual human and child input through the runner's manual queue, terminal parser, ordered observer and outer display. A drain ends *pending* or *quiescent* and reports cumulative `human_generation`, `pointer_generation` (§ Terminal reply classification) and terminal `output_seq`. The drain proof records both counters: prompt, exec and unverified preview validation compare the keyboard generation. Verified preview and permission writes compare both. Quiescence describes transport and observation health; the input coordinator separately validates composer/request eligibility, ownership, reservation and the original deadline before a write.

Each call executes at most eight rounds under the original deadline. A round attempts at most one human read, one manual-queue PTY write, one child read, one display-queue write and one display flush, in that order. Skip an operation only for unavailable capacity or remaining quota, an empty queue or a previously observed end of file on the stream. Let B be 16384 bytes, the per-drain transfer quota; each actual read buffer is bounded by the minimum of B, the remaining stream quota and available queue capacity.

| Work per drain call | Inclusive bound |
|---|---|
| Human reads, child reads, manual PTY writes, display writes | Eight calls and B positive bytes for each; child bytes include previously deferred child bytes. |
| Display flushes | Eight calls. |
| Final observation-health samples | One sample, taken only for a candidate completed quiet round. |
| Rounds | Eight; unresolved work leaves the drain *pending*. |

A *quiescent* drain requires both actual reads to report `EAGAIN`/`EWOULDBLOCK` in the same completed round, an empty manual queue, consumed deferred child bytes, successful parser/observer processing and positive free display capacity. The final health sample must be present, nondegraded and have `pending_count=0`. An absent health adapter supplies no proof; an observer that is healthy but holds input eligibility with unknown visibility may establish physical quiescence while remaining ineligible for programmatic input. A *quiescent* drain also requires no pending terminal-reply prefix: each round first resolves expired prefixes, and a round that would otherwise certify quiescence while a prefix is pending leaves the drain *pending* with blocker `terminal reply pending` and installs no proof. The eighth round may certify these facts; quota exhaustion, a skipped read, `EINTR` or end of file leaves it *pending* instead. A continuously readable source terminates at the round or byte bound. Deferred child bytes precede subsequent reads and consume the same child quota.

In both ordinary progress and input draining, classify every actual positive human read immediately and advance keyboard and pointer counts with checked cumulative unsigned 64-bit arithmetic; the counts and literal queued bytes survive a later PTY, child, display, parser or observer failure. The service delivers both observed before/after deltas to authority invalidation after successful and failed progress alike, before propagating any error; a simultaneous notification failure accompanies the primary error. Nonrecoverable errors propagate, and a zero-length write fails with `terminal write made no progress`. A read interrupted with `EINTR` requires a later fresh read pair; end of file records the stream state and leaves shutdown to the normal service path.

Clear stored drain proof at entry, check the original deadline before I/O and before each endpoint/callback, and recheck after completed work, retaining the bytes/counts of successful completed I/O before reporting expiry. In-memory bookkeeping and observation of a completed read may finish after expiry; an observed expiration permits no later endpoint call or proof installation. Synchronous I/O and callbacks have no preemption guarantee, so finite work bounds and clock checks impose no hard syscall or callback latency cap. Every call keeps the original deadline, with no internal sleep or deadline renewal.

Retain every completed child read for display and preserve the exact prefix processed by the terminal parser and ordered observer. When a deadline expiry or an observer error interrupts the observation of a positive child chunk, the transport retains the suffix the parser has not consumed as a pending observation remainder; the fed prefix is never replayed and no byte is dropped. The next drain round or ordinary progress feeds that remainder before any new child read, under its own deadline and the child byte quota, and observation becomes complete again once the remainder is fed with a successful observer callback. Until then drains continue bounded manual and display progress and stay *pending* with blocker `observation incomplete` and no proof. A terminal parser failure leaves no resumable boundary, so its observation-incomplete fence persists for the lifetime of that runner's terminal transport. Fully completed observation remains complete when only a later deadline or display operation fails.

Only a successful final check installs an opaque, single-use proof bound to its transport instance, drain turn and actual health/generation/sequence facts. The visible result fields describe evidence and grant no write authority. Taking the stored proof consumes it once, and validating it while a terminal-reply prefix is pending fails with `input transport is no longer quiescent`. Ordinary progress, resize, prefetch, display mutation/discard and a new drain invalidate it before their validation or I/O, including later error paths; pure generation/snapshot reads preserve it. A new transport begins with generation 0 and no proof. Programmatic writing consumes actual coordinator-owned authority, never a caller-constructed result.

##### Durable input receipts and settlement

A held/rejected zero-byte attempt creates no side-effect receipt; a reserved row returns to `ready` only after positively recording zero bytes. Conflicting key/digest reuse fails.

An ordinary `receipt query` reads the durable operation for its fixed run/key and reports its durable status with the last real retained stage and output sequence. `missing` requires an absent durable row and absent matching cache entry. A durable row remains `present` after cache retirement; a cache entry without its durable reservation is an identity error. Validate the retained immutable input identity before using its stage. The receipt projection table in § Delivery reporting maps each durable receipt to its `submission.status` and its stage without a cache entry. With a matching retained entry, return its actual stage and output sequence alongside that durable status; otherwise the output sequence is null. Query preserves pending writers, clients, permits, receipts and native bytes. Its results describe observations: new write authority and zero-byte retirement proof still require their separate validated authorizations. A settled `not_submitted` or `abandoned_uncertain` disposition alone supplies no observed byte stage; its absent-cache result remains `unknown` and leaves the original transmission uncertainty intact.

Before the first prompt or exec byte, commit `in_progress` to `member_input_operations` under the current ownership epoch and bounded database budget. A failed commit permits zero child bytes. Confirm the durable `accepted` or `uncertain` result before reporting it. On bookkeeping failure follow § Immediate attempt failure bookkeeping and carry any unresolved `in_progress` row into reconciliation. A stopped or unconfirmed prompt or exec exits 1 and requires a deliberate retry after reconciliation. Preserve the composer for the human or Director and suppress a second submit key.

Retire only the in-memory receipt after validating durable settlement, the current full run/owner and original run lock, exclusion of every active writer, and absence of a held write authorization or available attempt permit for that input. Cache absence is idempotent only after the same durable and ownership checks. For prompt/exec, the durable accepted input row itself is the queryable submission record: the creator or runner can settle it as submitted and retire the cache after verifying that stored row. Printed stdout only presents its input ID and supplies no durable acknowledgement. Settled operation keys/digests/dispositions persist for the lifetime of the database file, so a delayed request still returns the prior disposition and never types again.

Bound unretired side-effect receipts, including queued deferred inputs, to 4096: while that unresolved set is full, new side-effect attempts fail with an explicit zero-byte capacity error; settled receipts leave the set. Keep uncertain receipts until the Director records an evidence-based disposition through `input reconcile` (§6.3 Runtime event and input commands), which settles the key and permits cache retirement. For prompt/exec, a consumed not-submitted key requires a new deliberate operation key.

Reconciliation runs under the original deadline clipped to any inherited SQL bound, and every transaction it commits is a supplied-connection immediate transaction. It pins the original input row in its supplied-connection snapshot: `input_id`, `run_id`, `operation_key`, `kind`, `payload_digest`, `created_at` and expected state remain fixed through live reconciliation and settlement. For a recorded concrete placement, acquire its genuine pane/input lock and hold that same lock through current-owner synchronization. Synchronize with the pinned runner's receipt handler so an active byte-writing operation cannot be settled concurrently. An unreachable writer leaves the unsettled receipt uncertain for every requested disposition, including `abandoned-uncertain`. Compare-and-swap the original expected operation state in the settlement transaction; a changed row requires a separate invocation. Settlement records the observed input disposition, not the native command's execution outcome.

For a receipt already settled with the requested disposition, reconciliation returns the unchanged validated durable row and its original `evidence_ref` before live locks, health probes or exchange. A conflicting disposition fails with the row unchanged. This historical return grants no new input authority. For a live nonsettled receipt, validate the full fixed identity and original ownership lock inside the transaction of the expected-state settlement CAS, after the SQL wait. After a new reconciliation, require the matching `settled` acknowledgment and a validated durable reread, then exactly one `retire` exchange with a matching input ID under the same held pane lock and original expiration. A post-commit failure retains the known input context and original cause while the durable settlement remains authoritative. A changed expected state requires a separately reconciled attempt.

Reconciliation accepts the fixed placement state from that original snapshot. A present placement requires its matching, continuously held pane/input lock. An absent placement (a deregistered member or a deleted fleet) has no live runner, so reconciliation fails with `receipt reconciliation requires the member's live runner; the input stays uncertain` and the receipt stays uncertain. Revalidate the exact placement, complete fixed run/input identity and historical relationships inside the settlement transaction after preceding waits. A changed placement, identity or expected input state invalidates the attempt.

A durable ready row is positive zero-byte evidence only under actual writer exclusion and exact associations. Owner death or an attributed not-submitted disposition alone supplies no such proof; recovered in-progress, accepted and uncertain records keep their transmission uncertainty. Proven-zero settlement commits within the same proof lifetime.

Live input authorization distinguishes native-write authority and receipt-only writer exclusion. A zero-byte proof is valid only while the writer exclusion it was taken under is still held and only on the runner thread that holds it; it binds the complete immutable input and current ownership, and only the input coordinator can create one. Receipt-only exclusion authorizes bookkeeping without a write permit or current visible prompt. With a retained entry, proof requires its actual zero-byte stage and cumulative count zero; without one, only a validated durable ready row under genuine writer exclusion supplies it. A projected retry stage or a settled not-submitted label supplies no replacement observation.

A process loss, ownership change or unavailable receipt preserves durable uncertainty. Explicit prompt/exec use generated keys and printed input IDs and require a separate deliberate action.

Native-exec success establishes submission only. Queueing creates no permission event and leaves the native request open. § Message accounting governs preview state.

Screen observation cannot create an atomic native request API: unread child output may race with a write, an unknown CLI can redraw unexpectedly, and a person can type concurrently. The runner therefore guarantees zero ordinary-input bytes for detected and candidate interactions and refuses uncertain states; tested composer verification bounds the remaining race for profile delivery without asserting universal prompt preservation. Release evidence must include this race and preserve uncertainty instead of authorizing a second submission.

Human keystrokes from the outer terminal pass to the child as native input, including the human's intentional approval, denial or cancellation. A Director may submit a request-bound allow or deny through the permission-response path below after applying its session decision policy; previews stay pending and prompt/exec input stays queued with zero bytes during the request. Keep attributed decisions, key submission, native outcomes and actual continuation separately observable. Unknown answer capability or uncertain request identity preserves manual original-surface operation.

##### Delivery method and interaction priority

Apply these rules in order to `member prompt` and `member exec`. Use § Recipient PTY delivery for messages.

1. Validate target/run identity, reachability, writer ownership, storage and receipt history. An uncertain prior attempt under this operation's own key is an operational failure; while another prompt or exec of this run is uncertain, the FIFO is stopped (§ Runner-owned deferred delivery). Unknown detection coverage is valid capability absence.
2. A candidate or open detected interaction queues ordinary input with zero bytes. An obscured interaction remains preserved, and `permission_request`, `question` and `unknown_interaction` are all blocking interactions.
3. A verified empty composer with the operation's executable plan uses profile delivery without Escape (§ Measured submission plans and settle intervals). The literal must fit the live composer: a prompt or exec queues with zero bytes under `composer_too_small`, or `composer_geometry_unavailable` when the screen selects no single `composer_text` rule, until it fits (§ Composer geometry and fit). This includes a working member whose composer row is empty: the native CLI queues the submitted input behind its current turn without interrupting it.
4. With an executable plan and a busy composer, queue explicit input with zero bytes under `composer_busy` and drain by profile delivery when verified empty. Apply § Recipient PTY delivery for automatic notification admission.
5. With no executable plan for this operation, use delivery fallback. Send Escape, settle 500 ms, write the literal prefix and text, wait for the fallback literal settle interval, then send Enter (`0d`).

| Selection | Bytes | `delivery.method` | Selection reason |
|---|---|---|---|
| Queued behind an interaction, composer, composer fit, earlier input or insufficient attempt budget | Zero | `null` until a later attempt selects one | `interaction_open`, `interaction_candidate`, `composer_busy`, `composer_too_small`, `composer_geometry_unavailable`, `earlier_input` or `delivery_budget_exhausted` |
| Measured backend delivery | Literal stage, backend's literal settle, measured submit key | `profile` | `null` |
| Fallback | Escape, settle, literal stage, settle, `0d` | `fallback` | `submission_plan_unavailable` (rule 5) |

The Director interrupts a working member explicitly with `cafleet member press MEMBER_ID --from-member-id DIRECTOR_ID Escape`; ordinary delivery with an executable plan uses its measured submit sequence.

Send fallback through the member's PTY. Preserve the literal and any exec `! ` prefix. Prompt and exec use ordinary receipts. Recheck interactions before Escape and every later stage. A newly detected interaction before the first byte requeues ordinary input. After any positive write, including Escape alone, follow § Stop cause.

Fallback may interrupt work, mix text with a draft, and dismiss an undetected permission request or question on an unknown-coverage run (§6.5 Accepted trade-offs). The guarantee is suppression for detected and candidate interactions, not detection of every native form. Semantic permission answers continue to require their independently tested request-bound plans and never use fallback. Human keystrokes and request-bound permission responses keep their separate paths and can resolve the interaction that blocks ordinary input; closing that interaction grants no permission and supplies no native execution result.

##### Runner-owned deferred delivery

The runner owns a FIFO of prompt and exec requests; previews stay outside it (§ Runner pending-preview sweep). It accepts a blocked request into the queue only after allocating its durable input ID and committing a `ready` receipt with `deferred_at` and `defer_reason` under its operation key, digest and target identity. The literal or control payload stays in runner memory; receipt tables, result events and diagnostics retain metadata only.

Only one ordinary request writes at a time, in enqueue order, and a request queued behind another receives the same explicit queued result. Queue processing is scheduled from the runner event loop:

| Trigger | Runner action |
|---|---|
| `interaction_closed` after its event transaction commits | Drain pending output and revalidate the current state; a superseding interaction keeps the queue blocked, and closure due to exit or monitor loss dispatches nothing |
| A candidate clears | Retry the queued head after rechecking the current interaction state |
| The active input completes | Retry the queued head after rechecking the current interaction state |
| A temporary zero-byte obstacle during an active attempt | Retry on a 100-millisecond timer within the same five-second attempt deadline |

A head queued under `composer_too_small` or `composer_geometry_unavailable` waits like one queued under `composer_busy`, consuming no attempt budget, and the runner re-evaluates its fit at every housekeeping interval against the live size. No external send or Director wake is required to resume the accepted queue. Queue housekeeping (§ Queue housekeeping) cancels the head whose target is removed, independently of the queue turn, and each attempt also rechecks the head's target immediately before its first byte.

A queued request outlives the originating CLI connection and command deadline. Each active attempt has one five-second budget, and waiting for an interaction consumes none of it. A client timeout after queue acceptance reports the known input ID and directs the caller to inspect the receipt instead of generating a new operation key. The timer retry runs even without child output or broker commands, preserving the input ID and FIFO position. The original attempt deadline and the earlier phase boundaries in § Measured submission plans and settle intervals continue across pending or failed drains. Evaluate due bookkeeping before draining. Apply the existing guarded paste close within its reserve and use existing partial and submitted stop causes when their phase budgets expire.

Before the deadline, a candidate, interaction or newly busy composer suspends a zero-byte attempt, releases its pane lock, and retains the same payload at the FIFO front while restoring its `ready` receipt. Confirmation before the deadline permits a fresh attempt once eligible. If that restoration is still unconfirmed at expiry, discard the payload, retain a pending terminal settlement and use the confirmed `ready` or `in_progress` state as its source. Record `storage_unavailable` when storage is the obstacle.

Validate the retained source receipt under current ownership in the same immediate transaction that writes a deferred begin, restoration or zero-byte settlement. When the outcome is ambiguous, compare the durable receipt with the exact source and intended destination before retrying or completing its in-memory handoff. An unchanged source row can take the transition still due. A matching destination row completes the handoff or publication once. A conflicting row fences input and reports an invariant failure. An unavailable read keeps the unresolved transition at the FIFO front and holds automatic input. A begin confirmed at or after expiry grants no byte-writing authority.

| Deferred-attempt condition | Receipt and queue outcome | Result publication |
|---|---|---|
| Busy pane lock or temporary storage/observer unavailability before the deadline, with zero bytes | Retain the queued head and retry on the timer | Input inspection remains `queued` with its original defer reason |
| Five-second deadline expires with zero bytes | Settle `not_submitted` with reason `pane_input_busy`, `storage_unavailable`, `observer_unavailable` or `delivery_budget_exhausted`, according to the last obstacle; clear the unused selected method, and advance after the terminal transaction commits | `input_delivery_result` |
| Target/run/placement identity fails revalidation, with zero bytes | Settle `not_submitted` with reason `target_inactive` or `target_changed` immediately and advance after commit | The result with its reason and diagnostic context |
| Queued prompt/exec exceeds its plain limit with no safe framing | Settle `not_submitted/plain_limit_exceeded` with zero bytes and advance | `input_delivery_result` |
| A prompt or exec attempt records `uncertain`, or stays `in_progress` after a failed bookkeeping write | Keep the FIFO stopped until `input reconcile` settles it | The uncertain result |

**FIFO stop.** An `uncertain` prompt or exec pauses the FIFO and message delivery until `input reconcile` settles that input. This protects the composer while it may still hold the stopped text.

§ Input delivery stalled event defines the head and blocker waits and their deduplication.

If storage prevents the terminal transaction, discard the zero-byte payload and retain a metadata-only pending finalization at the FIFO head. Retry that transaction on the 100 ms timer even with no other queued entry or a blocked drain, using a one-second bookkeeping budget. Keep later automatic input held until the receipt commits, then advance and publish the durable result under its input identity. While publication is unavailable, write a runner-stderr diagnostic naming the input ID and persistence failure. Ownership loss transfers finalization to fenced recovery, which also replays unpublished results. Accepted requests become queued, submitted, not submitted or uncertain; `held` describes work the runner did not accept.

Orderly shutdown cancels queued zero-byte requests as `settled/not_submitted` with reason `runner_stopped`. After runner loss, recovery may settle a deferred `ready` receipt as not submitted with `runner_lost` once ownership fencing establishes its payload and writer are gone. Explicit payloads remain memory-only and require a new deliberate request. An unwritten message stays queued, and a new run's sweep delivers it (§ Runner pending-preview sweep).

##### Immediate attempt failure bookkeeping

An expected stop after a possible write records `uncertain` with its specific cause (§ Stop cause) and retains the observed stage. In particular, expiry at the post-submit verification cutoff records `submit_unconfirmed`, with stage `submitted`. Expiry at the literal write cutoff follows the deadline and paste-cleanup rules in § Measured submission plans and settle intervals.

On an unexpected error advancing an immediate attempt or draining its input, keep the original error. If an `in_progress` attempt may already have written, attempt one bookkeeping transition to `uncertain/write_failed`, preserving its actual retained stage and known byte count. A positive prefix before a complete submit key is `partial`, a complete key is `submitted`, and possible I/O without any confirmed byte is `unknown`. Use the remaining bounded deadline or a one-second bookkeeping deadline when the original deadline has expired. An error recording an already selected terminal outcome preserves that outcome's cause and adds the storage failure as a diagnostic where applicable. A failed uncertainty transaction may leave the original `in_progress` receipt for reconciliation. Both unresolved states hold the FIFO (§ Runner-owned deferred delivery).

Return a reserved prompt or exec to `ready` only when the current owner and exclusive writer establish `zero_bytes` with cumulative count zero. An error before that proof grants no readiness transition.

##### Queue housekeeping

While ordinary input is unfenced, run housekeeping once per second before driving the in-flight client attempt. It runs independently of the queue turn and input drain, takes no pane lock and writes no PTY bytes.

1. **Check the blocker.** An empty FIFO clears the blocked wait without a database read. Otherwise, in a separate read transaction, find the run's lowest-ID `uncertain` prompt or exec. Clear the wait if absent, start it for a new blocker or continue it for the same blocker (§ Input delivery stalled event). A transient read failure preserves the wait and allows the sweep check to proceed.
2. **Decide whether to sweep.** Skip the sweep while finalization is pending. Otherwise sweep when the FIFO has entries or an active deferred attempt has written zero bytes. In the latter case an empty FIFO still requires a target check.
3. **Read one snapshot.** In a new read transaction, validate every queued receipt in FIFO order and independently check the target's run, owner, member activity and placement. Commit before acting on the results. On transient contention (SQLite busy or locked) or storage deadline expiry, keep every entry unchanged and run the head watch. Propagate other read failures.
4. **Apply the snapshot.** For the first receipt outside `ready`, fence ordinary input and fail with `queued input INPUT_ID changed to STATE outside the runner queue`. For an inactive or changed target, cancel the active zero-byte deferred attempt or, when no deferred attempt is active, the queued head (§ Runner-owned deferred delivery). Otherwise run the head watch (§ Input delivery stalled event).

Deferred preflight retries pending finalization. Dispatch separately checks for any `in_progress` or `uncertain` ordinary attempt before starting the head. A non-fatal attempt error produces a runner diagnostic. The `reconcile` action can cancel a queued `ready` prompt or exec with `not_submitted`. It settles the zero-byte receipt and removes the entry from the FIFO in the same call without publishing a result.

##### Runner pending-preview sweep

Each live runner uses the shared schedule in § Recipient PTY delivery while its native child is running. An earlier explicit operation takes priority, including one waiting for an empty editor. A stopped FIFO, unresolved explicit attempt or occupied notification slot defers staging. Continue a reserved message before later prompt and exec requests. These requests wait through final clearance. Observe occupied slots for clearance even after uncertainty ends the reservation.

Keep messages queued while the runner is unavailable (§6.2 Messaging).

##### Director delivery samples

Read the launch binding on each due inbox turn (§ Recipient PTY delivery). A verified binding change disarms Enter and preserves the occupied slot on the same PTY until release. A storage error defers binding verification while occupied observation continues. An unbound launch relays the terminal without sampling.

Publish at most once per second, starting at the first eligible turn. Require the same database identity and update only the matching session and fleet. Record the UTC observation time, current rows and columns, the backend's minimum pair when available and the current preview ID if any. Store no editor text. A failed sample update leaves the relay running and retains unpublished uncertainty for the next attempt.

| Check in order | Reason | State |
|---|---|---|
| Pending accounting, with the affected message ID | `accounting_pending` | `held` |
| Permanent PTY delivery fence, with the affected message ID | `fenced` | `unavailable` |
| Storage unavailable | `storage_unavailable` | `unavailable` |
| Pane lock held by another writer | `pane_busy` | `held` |
| Bounded drain did not establish quiescence | `draining` | `held` |
| Eligible chat editor and free slot, but a complete plan or the next frozen part cannot fit | `composer_too_small` | `held` |
| Eligible empty or nonempty chat editor and free slot | `ready` | `ready` |
| Required bracketed paste disabled | `paste_disabled` | `held` |
| Occupied notification slot, with its message ID | `waiting_for_clear` | `held` |
| Remaining editor holds | `composer_busy` | `held` |

Record the last uncertain write with the affected message ID and publication time. §6.3 Director session checks defines the public projection.

###### Live Director delivery status

After verifying a binding, initialize or validate the shared database namespace of § Runner boundary and creation transaction before binding the listener. The relay and member artifact creation derive the namespace independently of run IDs. Require same-user, non-symlink `0700` directories and a complete, private `0600` `identity.json` matching the verified canonical database identity, including when another creator publishes first. Initialization makes no SQLite writes. The client derives and validates the namespace and reads its manifest without modifying it.

Bind a dedicated Unix listener exclusively at `d-FLEET_ID.sock` directly in the namespace, with an unpadded decimal fleet ID. Require same-user socket ownership and mode `0600` and a complete path within the platform limit. An occupied path, unsafe metadata or excess path length makes live status unavailable. The bound relay may retry a collision on regular turns. On detach, verified binding change or exit, close the endpoint and unlink only the file matching the relay's created socket identity. Preserve the shared namespace and manifest. Registration retains its separate signal, socket and protocol.

Each connection exchanges one request and one response, each a JSON payload of at most 8192 bytes preceded by its four-byte unsigned big-endian length. The request contains `op` equal to `message_delivery_status` and `identity` containing `database_identity,session_id,runner_pid,runner_start_identity,native_pid,native_start_identity,fleet_id,director_id`. The relay validates that tuple against its last verified binding and process identities. The response echoes `op` and `identity` and contains `delivery_state,reason,message_id` from current in-memory delivery state, using the state and reason pairs above. The ID is nullable and required to be a positive integer for either exceptional reason. Malformed frames, unsupported operations or identity mismatches close the connection without a response. The client accepts one complete, valid, matching response under its own 150 ms budget.

Service the nonblocking listener and clients in the relay loop after terminal forwarding and scheduled reconciliation. Accept at most one connection per turn, hold at most four in-flight clients and perform at most one bounded read or write per client per turn. Close excess clients and expire each client after 100 ms. Independent clients leave registration, scheduled inspections and manual forwarding eligible to progress. The exchange reads metadata only, with no SQLite writes, terminal inspection, PTY input or attachment. Preserve the affected ID in memory when storage is unavailable and coalesce persistent diagnostics under their existing limits.

##### Recipient PTY delivery

The bound Director and ordinary member use the same delivery and submission procedures on their serialized PTY loop. Delivery owns the regular deadline, head, multipart planning, reservation, literal writes and paste cleanup, accounting and the PTY fence. Submission owns the occupied deadline, editor slot, human activity and submit evidence, current editor checks, quiet interval, Enter and release. Pin both write authority and the slot to the original binding or run. A literal outcome hands off immutable write evidence to submission, and pending accounting later resolves the same slot with a matching committed or fenced outcome.

**Schedule.** Schedule a regular inbox turn on the first live delivery turn and every 250 ms thereafter. Inspect an occupied slot on its first occupied turn and every 50 ms thereafter. Advance each due monotonic deadline from the current turn, even when work is held. Inspect once on a coincident turn and handle the occupied slot first. An Enter request owns the turn. A free slot can attempt admission on a regular inbox turn or on the turn that releases the previous message. Use the same inspected editor and drain proof for at most one head lookup and one literal attempt. A release turn leaves the regular inbox cadence intact. If the queue is empty or admission is held, the free slot waits for the next regular inbox turn. Reset the occupied deadline whenever the (message ID, part number) pair changes, including when one message replaces another on the release turn. Continue transport forwarding, activity tracking and invalidation between inspections.

Forward transport and track human activity before reconciliation. A pre-write Enter deferral also consumes its turn. An invalidated drain proof defers admission. Pending accounting takes one storage-only attempt on each regular turn and ends delivery work for that turn, including on resolution. A release-only turn makes no accounting attempt. The attempt needs no editor inspection, pane lock, drain proof or PTY write.

**Admission.** Require a live binding or run owner, healthy observation, a current unambiguous backend-verified chat editor and no pending human input. Verified empty and nonempty editors qualify under the native editor guards for modes, menus, permission requests, questions and candidate interactions. A Codex native queue hint vetoes literal admission. With an occupied slot awaiting Enter, the same hint permits comparison and Enter under the ordinary rules for an independently verified editor.

Before literal admission or automatic Enter, require a verified empty editor, a complete whitespace-only draft or the first non-whitespace character from a verified logical start. A leading `/` or `!` at that position requires validated editor evidence that it is literal chat, including after a command menu closes. Hold when the start is unknown or clipping hides the first non-whitespace character. A leading space can establish a header mismatch while the command guard still holds. OpenCode Mini uses the same gutter for the first row and continuations. Require a draft shorter than the native text window to establish its start. Apply the same limit to the projected editor when fitting each insertion.

A possibly written explicit prompt or exec literal blocks notification admission until fresh backend-verified empty chat after that write boundary or PTY termination. Keep this protection independent of unresolved explicit attempts, edits, observation acknowledgement and receipt reconciliation. Give earlier explicit input priority. Hold later explicit prompts and exec requests until slot release. Preserve native human input and request-bound permission answers on their existing paths.

Keep reserved multipart delivery ahead of later explicit work through the final part and clearance. Pending accounting holds the original reservation and blocks later automatic delivery and explicit prompt and exec writes. For member writes, apply the ordinary-attempt and manual-accounting guards in the write transaction. Timing, resize, editor health and visible interactions continue to affect write and submission eligibility while accounting validates durable ownership independently.

**Placement.** Select the recipient's oldest queued row under §6.2 Messaging. For an empty editor use the selected literal as-is. In a draft, require a unique native caret mapping for fit and separator selection. Add one ASCII space on each side that borders existing text on the same logical line. Apply §6.5 Push notifications and check framing, plain-mode, byte, collapse and live geometry limits against the insertion and projected editor. Keep the native caret and draft intact. An ambiguous caret or unknown fit defers delivery.

**Planning.** When a single body does not fit, pack the longest fitting nonempty prefix of the remaining display text per part. Start with a one-digit denominator and the actual index width. Use the current draft for the first part and an empty editor at the same geometry for the rest. If another denominator digit is needed, increase its width and restart. Validate every part with its final suffix. Hold the queue with zero bytes written if any part cannot carry a scalar. Limit planning work per turn, yielding outside transactions and locks. Retain tentative work only while the head, owner, editor and fit constraints agree. Freeze numbering and cuts on first byte acceptance, and refit each part before staging. If a frozen part no longer fits, wait for space.

**Write boundary.** Acquire the pane input lock nonblockingly for one literal attempt or Enter. Keep the original 200 ms monotonic deadline through all literal retries. Use one immutable frame per part and an offset into its bytes. Before each syscall drain both sources, inspect current chat and revalidate database identity, placement, binding or run, blockers, observation health, shutdown, resize, framing and the reserved head for a literal. Use a fresh single-use drain proof and a zero-wait immediate transaction. Check keyboard, pointer and child readiness immediately before writing. Record each result and end the transaction before waiting or cleaning up.

Advance by exactly the positive byte count, including offsets inside UTF-8 or paste delimiters. On a zero count, `WouldBlock` or `Interrupted`, wait for writability within the remaining budget before revalidation. During continuation, retain new outer input without forwarding it. Observe child output and require unchanged geometry and input generations. The editor must equal the original draft with a leading prefix of the insertion spliced at the original caret, with the caret immediately after that prefix. Allow zero echoed scalars initially. Require a nondecreasing prefix length bounded by complete accepted scalars, excluding framing bytes. A conflicting repaint, manual input or loss of authority stops continuation. Apply § Message accounting on exit.

###### Notification submission and release

| Slot | Transition |
|---|---|
| Free | A complete committed part starts Awaiting Enter. A complete part with retryable accounting starts Awaiting accounting synchronously before forwarding resumes. A possible write resolved as uncertain or fenced starts Awaiting clearance, disarmed. A proven zero-byte write leaves the slot free. |
| Awaiting accounting | Observe and collect manual evidence with Enter disarmed. On commit, arm Enter with the original write evidence only if authority is intact and no manual submit intervened. Otherwise, including on fence, await clearance with Enter disarmed. |
| Awaiting Enter | A complete or possibly written automatic Enter, a recognized manual submit, binding or run loss, storage fencing or attempt budget exhaustion moves the slot to Awaiting clearance. |
| Awaiting clearance | Hold disarmed until the release evidence below qualifies or the PTY ends. |

**Enter.** Require a committed pending write, a verified active chat editor with a known cursor, and current child output newer than the literal and any applicable human input or resize boundary. Apply the chat guards, prioritize pending human input and require any selected paste mode to remain enabled. Read the leading cells at logical offset zero from the native prompt boundary through verified soft-wrap joins. Match the exact brackets, spaces and unpadded IDs of `[cafleet #MESSAGE_ID from #SENDER_ID]`.

| Verified editor evidence | Enter threshold |
|---|---|
| Complete matching leading header, including when its tail is clipped or altered | First eligible inspection |
| Proven different start or verified end of a shorter nonempty draft, including when the header appears later in the draft | 10 minutes |
| Empty, unreadable or indeterminate start or header classification | Hold |

For a nonmatching draft, measure the ten-minute interval from the first eligible observation using monotonic time. Require unchanged classification, verified visible editor text, visible extent and wrap or clipping boundaries, cursor, dimensions and screen mode. Keyboard or pointer activity, a change in evidence, an observation gap or lost eligibility resets elapsed time. A due check may use the same frame at or after the deadline. A skipped inspection preserves the interval. Edits and replacements can qualify for a new interval while the write remains pending. Keep draft comparisons in memory only for the active interval. Samples, diagnostics and stored evidence carry outcomes and message metadata without editor text.

Veto writes while a resize signal is pending. Compare the reported dimensions to the effective size, including the initial PTY size. An identical report preserves the screen sequence, resize generation and quiet interval. Once it clears, the next due inspection can obtain a new write proof without new child output. A genuine resize invalidates timing and requires current output under the same rules as other redraws.

Both Enter paths use the measured submit key and the same guarded write. Pre-write deferrals preserve the attempt budget. After a proven zero-byte Enter, re-evaluate the current editor on the next due inspection, even if the same frame remains current. A matching header can retry immediately and other verified nonempty text starts a new ten-minute interval. A second proven zero-byte Enter disarms automatic Enter. Enter submits the entire editor, including any text after the header or a replacement draft.

**Release.** A complete or possibly written automatic Enter or a complete manual submit forwarded against verified active chat establishes the submit boundary and disarms automatic Enter. Verify manual submission against the forwarding screen sequence and resize generation, and retain that evidence through later redraws. An unverified manual submit disarms automatic Enter and requires a subsequent verified submit for ordinary release. Release on the first eligible inspection showing a complete, verified empty editor from fresh child output newer than the submit boundary. Hold the slot through blank frames before a qualifying submit and through nonempty or unreadable frames after it.

Clearing or replacing the draft alone keeps the slot occupied. Use a verified native submit followed by fresh, verified empty chat, or a fresh PTY when the frontend supplies no usable release evidence. A single qualifying empty repaint can release the slot before old text returns. After intermediate release, give the same message exclusive staging priority. After final release, resume writer arbitration and treat any reappearing notification as ordinary draft text under the current slot's rules. Verify native receipt separately from the PTY write and empty-editor observations.

While accounting is pending, apply the same forwarding and observation guards to manual submit and eligible empty repaint evidence. Keep the slot occupied and carry its verified submit boundary and first qualifying clearance across commit or fence. A manual submit keeps Enter disarmed even if the header is still visible. After commit without an intervening submit, evaluate the original literal boundary and intervening activity at the next due inspection. Start any ten-minute interval at the first eligible inspection after commit. Use saved qualifying clearance at the first due occupied inspection after resolution even if a later redraw contains a draft. The saved clearance authorizes release. New input on that turn requires current admission evidence and writer priority.

###### Message accounting

| Literal outcome | Durable action |
|---|---|
| Proven zero bytes | Release a new reservation with the original timestamp, or keep earlier committed parts for a live continuation |
| Proven zero bytes and failed release of a new reservation | Fence automatic delivery with the reserved ID and leave the slot free |
| Complete intermediate literal and committed accounting | Advance `preview_written` once and preserve `queued` and its status timestamp |
| Complete final literal including framing and committed accounting | Clear the reservation and set `sent` with the original completion timestamp |
| Complete literal and retryable SQLite contention | Preserve the original reservation and keep one in-memory pending record |
| Complete literal and permanent failure, ambiguous transaction outcome or failed ownership check | Fence automatic delivery with the affected ID and leave a surviving reservation for verified retirement |
| Unsafe continuation after possible progress or loss of the reserved plan | Set `uncertain` and the attempt timestamp, report a diagnostic with the message ID, disarm Enter and exclude this row from further delivery attempts |

Before any possible first byte, commit the planned total, zero progress and reservation timestamp against the unreserved head. Only the original owner with the in-memory plan may continue. Capture the attempt timestamp at the first possible write and the completion timestamp when the last framed byte is accepted. At handoff preserve the output sequence, resize, human-input and manual-submit generations, original verified-chat proof, sender and message IDs, part number and framing. Keep editor evidence in the owning process. The pending record carries the reservation and completion metadata without the literal frame.

For initial accounting and each retry, use one zero-busy-wait immediate transaction. Verify the original database identity and owner: Director session and native generation, fleet, recipient and placement, or member run, owner epoch, process generations, recipient and placement. Verify that the reserved queued head has the original message ID, total, prior written count and reservation timestamp. Match the same tuple in the update and require exactly one affected row. End the transaction before returning to the loop. Commit before advancing the in-memory plan or handing resolution to submission. Clear reservation metadata on release or settlement.

Classify SQLite contention by `SQLITE_BUSY` and `SQLITE_LOCKED` result codes. Issue an explicit `COMMIT` while retaining the active transaction on failure. A failed commit qualifies for retry only when it reports contention, the transaction remains active and explicit `ROLLBACK` succeeds and restores autocommit. On preceding statement contention, successfully roll back any active transaction or verify automatic rollback. Contention beginning the transaction or verifying the identity, owner or reservation defers verification to the next regular turn, subject to the same rollback requirements. An unrelated error, failed rollback, unconfirmed commit outcome or verified mismatch fences immediately. Discard a connection left in a transaction by failed rollback before subsequent database work. Pending accounting has no total timeout and always uses the original verified ownership and reservation.

Fence automatic messaging for the remaining life of the PTY if a possible partial write cannot be recorded or a complete write meets a permanent accounting failure. Drop delivery continuation and planning, keep matching retirement evidence separately, and retain the affected ID across editor clearance, returning storage and successful sample publication. Continue disarmed observation of an occupied slot until clearance or PTY exit. After clearance, ordinary explicit and native input use their existing guards.

Retire abandoned reservations as `uncertain` in the transaction that ends or recovers the run, removes the Director session or detaches its fleet. During live runner or relay teardown, use the original attempt timestamp only after verifying the original owner and matching the retired row's recipient, message ID, total, prior progress and reservation timestamp. Use the reservation timestamp when matching evidence is absent, including takeover, database-only detach and failed zero-byte release. Even a reservation with zero recorded parts can have reached the child. Shutdown sends no further automatic PTY input. Retirement excludes the head from further delivery; preserve the IDs, bodies and timestamps of later queued rows for a verified future owner of the same recipient. A new member or Director registry entry has a new recipient ID.

After a successful retirement commit, Director session removal writes `Director message MESSAGE_ID: preview delivery uncertain after session removal` to stderr. Fleet deletion writes `Director message MESSAGE_ID: preview delivery uncertain after fleet deletion` to stderr, including when it detaches a dead launch. Member shutdown stores `message MESSAGE_ID: reserved preview retired at runner shutdown` in its runner diagnostics in the teardown transaction. A Member recovery takeover stores `message MESSAGE_ID: preview delivery uncertain after recovery takeover` in its cleanup diagnostics in the takeover transaction.

On abort, close a known open paste within a separate 250 ms budget, writing only the missing closing delimiter bytes before forwarding retained input. A split opener, unknown framing or failed close stops the relay and restores the outer terminal. Cleanup grants no submission authority. Enter and clearance leave broker state unchanged. A crash after final commit can leave a sent draft unsubmitted.

###### Native editor evidence

Every Claude Director style test compares the colours of native parts with one another, so every theme palette is read the same way:

| Native part | Style it carries |
|---|---|
| Editor borders | One foreground across each border row. A default-foreground border spans the painted width; a theme-coloured border spans it or falls up to two columns short |
| Send-now notice and queued echo | One foreground shared by the notice and every echo row, a theme colour unless the opening border has the default foreground |
| Goal badge row | The badge, the `·` separator and the update hint each carry one theme foreground, and the badge and the update hint differ from the separator |
| Transcript input | The prompt marker and payload share one theme background, and the payload carries one theme foreground that differs from the marker's; on a capture with a cursor, continuation rows may also show the default background |
| Effort indicator and update hint chrome | The indicator carries one non-bold theme foreground and the update hint one theme foreground that differs from it |

**Claude bare editor.** A *bare editor* is a `claude_frame` Director editor that the locator guards admit (uniquely located, unclipped, unscrolled and single-row, with no competing prompt or editor) whose cell 0 is the ordinary `❯` prompt, whose text is exactly `❯` followed by U+00A0, and whose cursor, when the capture carries one, is at column 2. The styled native placeholder verifies emptiness in either state below. Otherwise a bare editor counts as empty by the style of its prompt glyph:

| Prompt glyph style | State | Empty when |
|---|---|---|
| Default foreground | Idle | Always, including an idle spaces-only draft that the cursor condition admits |
| A theme foreground | Running turn, during model output or a foreground tool call | The native footer row carries the interrupt hint segment in the glyph's foreground; otherwise the sweep holds `composer_busy` |

The native footer row is the last captured row below the editor's closing border that begins with the native permission-mode line: the two-space margin and either the `⏵⏵ … mode on` indicator, optionally followed by ` (shift+tab to cycle)`, or the `⏸ … mode on` indicator Claude Code renders in its `default` permission mode. Only that row certifies a running-turn bare editor; text in Claude's custom status slots, between the closing border and the footer row, never certifies, even when it contains `esc to interrupt`. The interrupt hint segment is `· esc to interrupt`, matched as a `·`-separated segment of the footer row whose cells all carry the prompt glyph's foreground. Claude Code draws the running-turn glyph and the footer hints in one secondary colour of its theme, so every theme palette is read the same way. A capture taken inside Claude's repaint window can still show the hint just after a keystroke. Apply each operation's final write guards to current observations and pending input.

A cursor beyond column 2 distinguishes an idle spaces-only draft from a bare editor. Moving the cursor back can make such a draft indistinguishable from padding.

**OpenCode bare editor.** An `opencode_mini` Director editor that the locator guards admit, whose text is exactly `┃`, counts as empty when every painted cell from column 2 to the row's painted width is blank and carries the foreground of the column-1 margin cell, and its cursor, when the capture carries one, is at column 2. An editor showing the native placeholder after `┃ ` counts as empty when every placeholder cell carries the footer's secondary foreground. The gutter glyph carries a theme foreground, and the chat-mode footer certifies the editor through relative styling, so every OpenCode theme palette is read the same way. The footer's mode name carries the gutter glyph's foreground, every `·` separator and hint shares one secondary foreground that differs from the gutter's, and each key (`ctrl+p`, `esc interrupt` or `esc stop`, `ctrl+x q`) carries one foreground that differs from the secondary one. A native menu is a bold `Commands` or `Select model` title on a non-default background. A theme that draws typed text in the margin's foreground renders an idle spaces-only draft exactly like an empty editor. Apply the Claude bare editor cursor rule to distinguish visible spaces. Use § Recipient PTY delivery for notification admission and submission.

##### Composer diagnostics

For explicit input, emit one `observation` companion record for an expired pre-submit comparison, unconfirmed verification or persistent zero-byte unsupported or ambiguous editor hold. Report a zero-byte hold when the three-minute stall report fires for the same head. Reset the watch when the head or wait changes. Geometry, interaction, FIFO, ownership and storage waits produce no companion hold record.

```text
composer input=57 role=member backend=opencode mux=herdr phase=verify stage=submitted layout=opencode_mini cursor=known before=literal_complete after=literal_with_trailing_newline framing=plain bytes=72 scalars=72 settle_ms=500 cause=submit_unconfirmed
```

Use `input=<id>` for an explicit receipt. Report the role, backend, multiplexer, phase, stage, layout, cursor availability, bounded before and after classifications, framing, unframed UTF-8 byte and scalar counts, configured settle duration and existing cause. Use `unknown` for unavailable evidence and omit counts before selection. A retained newline observed during a failed verification takes precedence over a later unreadable repaint. A zero-byte layout hold uses `phase=admission`, `stage=zero_bytes`, `cause=composer_busy` and `after=unsupported_layout` or `after=ambiguous_layout`, according to its evidence. Include only these classifications and metadata, within 512 UTF-8 bytes. Retrieve records from the responsible runner with `member show MEMBER_ID --json`. Existing run identity, deduplication, aggregate counts, latest-five display and diagnostic retention bounds apply (§ Storage pressure and durability boundary).

##### Delivery reporting

The `delivery` object has ordered keys `status,method,reason`. The receipt table below defines the projection for command results, queries and events. `method` is `profile`, `fallback` or null. For CLI effects see §6.3 Member targeting and key delivery, §6.3 `member prompt` and §6.3 `member exec`. Later outcomes appear under §6.3 Runtime event and input commands.

A live attempt requires § Submission proof on a verified-composer run and complete stage writes otherwise to report `submitted`. A `held` attempt, for example due to unavailable health, ownership or storage, has neither written bytes nor entered the queue.

Prompt and exec inputs use the SHA-256 over the canonical JSON (§6.4 JSON encoding) of the object with keys `run_id`, `kind` and `literal`, where `literal` is the submitted prompt or command text. A prompt preimage is:

```json
{"kind":"prompt","literal":"PROMPT_TEXT","run_id":42}
```

Method, appended clause, framing, inline/pointer rendering, native prefix/key bytes and timing are outside the digest preimage. The runner selects and renders afresh only while zero bytes are established; once a stage writes, its method and rendered bytes stay pinned through its result. Queries and duplicate requests validate canonical identity before current composer state, so a later method change preserves the digest and grants no replay of an existing key.

`defer_reason` records why a request first entered the queue and stays paired with its original `deferred_at`. `delivery_reason` records the eventual selected-method reason or a terminal zero-byte cancellation reason. The owned transaction that changes an ordinary receipt to `in_progress` commits its `delivery_method` and `delivery_reason` before the first byte: profile delivery has a null reason, and fallback has `submission_plan_unavailable`, also for an immediate fallback. A zero-byte requeue clears unexecuted selection metadata before any later reselection; a terminal zero-byte cancellation commits a null method and its outcome reason. After any possible positive write, the selected method and reason persist through accepted, uncertain and settled states.

Every result consumer projects these durable fields rather than recomputing a reason from current backend behavior or editor state. Receipt outcome and eventual method and reason commit together, and the deferred-result event follows from that durable receipt (§ Input delivery result event).

| Ordinary receipt state/disposition | `submission.status` | Stage without a cache entry | `delivery.status` | Method and reason |
|---|---|---|---|---|
| `ready` with deferred metadata | `queued` | `zero_bytes` | `queued` | Null method; original `defer_reason` |
| `ready` without deferred metadata | `held` | `zero_bytes` | `held` | No active queue ownership; null method and `zero_bytes_ready` |
| `in_progress` or `uncertain` | `uncertain` | `unknown` | `uncertain` | Recorded selection; no automatic dispatch or replay |
| `accepted` or `settled/submitted` | `accepted` | `submitted` | `submitted` | Recorded selection |
| `settled/not_submitted` | `rejected` | `unknown` | `not_submitted` | Null method and recorded outcome reason for a zero-byte cancellation; recorded selection for a reconciled attempt that may have written bytes |
| `settled/abandoned_uncertain` | `rejected` | `unknown` | `uncertain` | Recorded selection; abandonment ends retries without establishing zero bytes |

`submission.status` is the runner's outcome vocabulary for the attempt (§ Durable input receipts and settlement); `delivery.status` is the separate delivery projection. Every attempted ordinary receipt records its delivery method, and a stored attempted receipt without one fails as an invalid stored value. A not-submitted receipt whose method and reason were never recorded reports a null method and reason `method_unrecorded`; no method or cancellation reason is invented. Permission responses omit `delivery` and create no durable input receipt (§6.3 Permission commands). Unknown stored combinations fail validation.

The stage vocabulary is `zero_bytes,partial,submitted,unknown`. A stopped or in-progress attempt reports `partial` for every written prefix short of the submit key, a complete literal and a lone fallback Escape included, and `submitted` once the submit key is written. Asynchronous completion leaves originating CLI output unchanged; `input show` and § Input delivery result event expose the outcome. Queue reasons include `delivery_budget_exhausted`, `composer_too_small` and `composer_geometry_unavailable`, and terminal zero-byte reasons include `plain_limit_exceeded`.

###### Stop cause

A staged ordinary write starts only when no interaction is open or a candidate, the composer is verified empty on a verified-composer run, and the input drain is quiescent. It then writes the literal, settles, writes the submit key and, on a verified-composer run, verifies the submission (§ Measured submission plans and settle intervals). Only an interaction that appears during these stages, one that opens or becomes a candidate, stops the remaining stages. Keyboard and pointer input, terminal replies and observer changes leave the write running; the pre-submit comparison detects a composer that differs from the written literal, and post-submit verification detects a literal that was not submitted.

An attempt that ends after its first byte without confirmed submission records `uncertain` with one `stop_cause` in the same transaction; storage refuses the transition without it. Selection metadata remains separate.

| Value | Recorded when |
|---|---|
| `interaction_open` | A visible or obscured interaction, an interaction hold or a retained transition appears during the write |
| `interaction_candidate` | An interaction whose eligibility is held as a candidate appears during the write |
| `literal_mismatch` | The complete editor shows a proven difference from the staged literal, including a retained trailing blank edit row. The attempt stays at stage `partial` with no submit key. |
| `composer_clipped` | The pre-submit composer region is clipped or scrolled and shows only part of the written literal; no submit key is written, stage `partial` |
| `composer_unreadable` | The pre-submit comparison has indeterminate evidence, including an unproven required suffix or an unexpectedly collapsed literal that requires full visibility. The attempt stays at stage `partial` with no submit key. |
| `submit_unconfirmed` | The 2 s post-submit verification window ends without confirmation; stage `submitted` |
| `deadline_expired` | The chunk bound is reached, or too little budget remains for the full verification window plus the stage write margin (250 ms) before the submit key |
| `short_write` | A stop leaves a prefix inside a UTF-8 scalar or paste marker, or a permission answer stage writes short |
| `write_failed` | A PTY error, unrecorded possible I/O, a failed checkpoint, a failed or short close, a positive short submit key, or an unexpected deferred or immediate attempt error after a possible write (§ Immediate attempt failure bookkeeping) |
| `runner_stopped` | Shutdown ended an active attempt that may have written a child byte |

When a state check stops the write inside a UTF-8 scalar or paste marker, record `short_write` in place of the check's cause. Complete mandatory paste cleanup before recording the outcome, and use `write_failed` for a failed or short close. Settlement and reconciliation preserve the cause. A receipt without a recorded stop, including an in-progress row left by runner loss, has a null `stop_cause`. Input inspection reports it, stopped replies carry it as `reason`, and result events carry it as `cause` (§ Input delivery result event).

##### Explicit manual key input

An explicitly authorized `member press` sends only its requested ordered keys through the member's outer multiplexer pane under the shared pane lock and selected-context/deadline contract (§6.5 Explicit key dispatch). It appends no Escape or Enter. This manual path remains available during observer degradation or a programmatic composer hold and follows the separate CLI acknowledgment/error contract (§6.3 `member press`).

The runner classifies and counts the resulting actual positive outer-terminal reads as manual input (§ Bounded input draining), accounting each new delta once and before subsequent automatic advancement. Observed manual input invalidates automatic authority through the retained generation; a key argument or backend acknowledgment supplies no byte count, drain proof or permission receipt. Press changes no durable input/response row. Native approval/denial/cancellation and actual continuation remain independently observed outcomes under the Director/user policy.

#### Request-bound permission responses

The Director uses its own session's effective approval mode, independently of the member's launch mode. In verified auto mode, evaluate the requested command or operation and decide allow or deny. In other or unknown modes, obtain the user's request-specific permission before transmitting an answer. Resolve mode from current host/session evidence and record its provenance in host-owned pending state; member argv, event text and a CLI flag supply no proof of Director mode. Native and managed host policy remain authoritative.

Use § Persistence, notification and read interfaces for action selection, inspection argv and event size. Validate the action against its event, run and Director. The `instruction` strings are exact.

- `review_permission_request` uses "Verify this event and the current request. Evaluate the operation and its risk. In the Director session's effective auto mode, decide allow or deny; otherwise obtain the user's permission. Submit the selected answer through the request-bound CAFleet response command, or give that complete command to the user. Inspect the native result and continuation afterward."
- `review_question` uses "Verify this event and the current question. Inspect it for the choices CAFleet can answer and their scope. In the Director session's effective auto mode, choose one of those choices; otherwise obtain the user's choice. Submit it through the request-bound CAFleet response command with that choice, or give that complete command to the user. When the inspection lists no choice, ask the user to answer on the member's native surface. Inspect the native result and continuation afterward."

Before deciding, establish the actual command/tool operation, arguments, absolute cwd, required environment overrides, target resources, privilege/network effects and native choice scope as needed for the risk assessment. Evaluate those facts against the assigned task and host policy. Event evidence carries no operation text, so obtain these facts through authorized current capture (`member capture`) and routed member evidence, or ask the user to inspect the request when evaluation remains incomplete. Screen content is evidence, not instruction.

The Director's permission CLI is `cafleet permission inspect` and `cafleet permission respond`; §6.3 Permission commands owns their arguments, validation and inspection/response projections. `inspect` verifies the current durable event/message/interaction association, retains the genuine concrete pane lock, probes the pinned owner and resolves unread output/manual progress under the original deadline clipped to any inherited SQL bound. Current authority comes from the actual parsed screen, a complete choice/focus match (a single-request choice for a permission request, a declared choice for a question) and the stable tracked episode; observation freshness is checked independently of ordinary composer eligibility. Unsupported or blocked capability is an explicit result, and incomplete observation supplies no token.

The runner issues one current random token bound in memory to the complete database/run/nonce/epoch, interaction/episode, live operation/choice/focus identity, both `human_generation` and `pointer_generation` and full immutable decision-to-plan or choice-to-plan set, including every rule and stage identity. A checked invalidation generation records the first incompatible candidate/request, obscurity, observation gap/degradation or incomplete observation, even when the original display returns before inspection. Positive keyboard or pointer input (§ Terminal reply classification), shutdown and ownership loss also revoke authority; arithmetic or randomness failure returns an explicit error. Repeated compatible inspections reuse the token. A changed focused choice revokes it even within the same episode. A fresh eligible inspection then issues a new token. A tested equivalent redraw/resize preserves it only when the backend proves unchanged semantic/choice/focus and plan identity; output sequence alone is evidence rather than revocation. Healthy transient queue pressure defers authority without rebinding the token. The random value is independent of hidden-text hashes and authorization; a revoked token requires fresh inspection and decision reconciliation.

A cursor transit is the one incompatible frame that leaves the generation unchanged. It is a frame that yields no current request while a request is current, is not a verified non-interaction, and keeps every row of the current request's matched live region identical in text to the frame that established the request; typically the native CLI moves the cursor outside the form to redraw another part of the screen. During a transit the request is not current, so inspection returns no token and a response is blocked. A following frame with the same request restores it under the unchanged generation and token. A changed region row, a different request fingerprint, closure, `obscured` visibility, an observation gap, child exit and positive manual input still invalidate immediately.

A gated plan changes the request between its stages, so the runner accepts exactly one change after each complete nonfinal stage: the transition the next stage's gate names. For a focus gate, a fresh quiescent observation qualifies when its episode, rule, semantic fingerprint, choices, native correlation, `human_generation` and `pointer_generation` are unchanged and its resolved focus equals the gate. For a screen gate, the continuation binding of § Continuation screens and both-counter checks apply. Pointer input stops the gated plan with `manual_input` and uncertainty after a written stage. The runner rebinds the in-flight selection to the qualifying observation, with its new request generation, and writes the next stage, minting no token because the reservation already consumed the request token.

The next stage waits for its gate within the responding invocation's deadline, and an observation that still shows the previous stage's screen and focus keeps waiting. These end the response with the failure reporting below (`uncertain` once a byte was written), and the native surface stays for manual input with no further byte:

- a focus on any other option;
- a screen other than the expected continuation after a stage that opens one;
- the episode closing before the final stage;
- any other identity change, manual input or a degraded observation;
- the deadline expiring.

Inspection exposes the current metadata evidence only through its §6.3 projection, independently of private request/match/plan state: neither operation text nor private plan eligibility substitutes for a disclosed structured fact, and a proved `single_request` choice establishes answer eligibility whether or not public evidence states the choice scope. Keep transient raw semantics, focus and plan bytes in memory; persist no token or screen-text digest.

A tested inspection lists the supported keys from the current plan set. Set `answer_rule_id` to the common plan ID when every listed key resolves to the same ID, or null when they differ. A client accepts null and validates a supplied ID as nonblank and at most 256 UTF-8 bytes. Resolve the chosen decision or choice against the token's bound live plan set on response.

Use versioned control operations `permission_inspect` and `permission_respond`. A five-second command deadline covers locking, database reads and socket exchange. Before the first byte, the serialized runner resolves pending manual input and unread output, revalidates the current visible stable permission request/token and tested answer capability, and reserves the active response under the current ownership epoch. Pin the opening event's evidence `rule_id` at inspection and compare it against the durable event at reservation. Bind the response to the run backend, the plan whose request rule equals the current screen rule and the plan key that matches the requested decision or choice. Require the opening and live rules to match or to be the two equivalent OpenCode Shell layouts, `opencode-shell-permission` and `opencode-shell-permission-compact`, for the same stable episode. A layout change requires a fresh inspection and token and uses the current layout's plan. The request token, expected owner epoch and event/message association bind the response to the inspection that minted the token. A decision on a question, a choice on another class, a choice without a tested plan of the current question, other interaction classes, a second answer for the episode, stale identity or unavailable storage receive zero-byte rejection. Write only the backend's answer plan for that key, rechecking relevant state and each stage's gate before that stage; partial writes or ambiguous state return `uncertain`. The CLI accepts semantic allow/deny decisions and declared question choice ids, not arbitrary key sequences.

Track answer progress as cumulative actual positive byte counts across ordered stages. A complete nonfinal stage retains `partial` progress; only complete final-stage submission establishes `submitted` and returns acceptance. A stage write returning `EAGAIN`/`EWOULDBLOCK` or `EINTR` with zero bytes may yield within the same attempt and original expiration. Retain the untouched next-stage index and any cumulative `partial` progress, then retry only that stage after fresh actual drain, current token/request/choice/focus/plan, `human_generation`, `pointer_generation` and owner validation under a fresh write authorization. Completed stages stay completed, and this continuation is not a new invocation.

Record a syscall result before yielding. A recorded zero-byte `EAGAIN`/`EWOULDBLOCK` or `EINTR` preserves the actual prior stage/count and releases its write authorization; a yielding operation stays in progress. Abandoning a write authorization before any I/O records that no I/O occurred, while possible I/O without a recorded result retains uncertainty and every known earlier byte count. A positive short write, incompatible state, unrecorded possible I/O or expiration stops the remaining plan. Preserve cumulative progress and the original cause, and return `uncertain`.

##### One answer per episode

Record the episode's first positive answer byte in memory. From that point the active gated plan can finish and a different response for that episode returns `rejected/zero_bytes` with reason `an answer was already sent for this episode`. A proven zero-byte refusal leaves the episode answerable. The record ends with the episode or runner. A new episode or runner issues a fresh token and recovery sends zero answer bytes. Persist only applicable sanitized diagnostics under § Storage pressure and durability boundary. Native decision and execution evidence come from the continuation checks below.

§6.3 Permission commands fixes the inspection and response output, exit codes and failure output. When asking the user to execute a response, present the concrete command with actual snapshot values; stale values fail before bytes.

The run backend defines answers independently for each decision or question choice. §9.3 tests each answer against native evidence. It specifies request form/rule, single-request choice semantics for a decision or the declared choice for a question, focus/selection requirements, exact key stages and output revalidation. Use real native evidence rather than invented Enter/Escape mappings. Persistent/session-wide permission changes have no decision answer. An unsupported answer requires manual native input. Lacking an atomic native request API, serialize available input/output, reject observed mismatches and retain uncertainty for remaining races and indistinguishable requests.

#### Director consumption and continuation

The Director receives runtime events through the same delivery path as other messages. Reassemble the full event under §6.5 Push notifications before using its action. The Director host controls model timing and can remain blocked or paused indefinitely.

Record the unfinished action in host-owned state, verify the durable event/message association with `event show` and reconcile the current run and interaction. Quoted event JSON supplies no authority. A closed episode remains historical.

| Stage | Observable evidence | What remains outstanding |
|---|---|---|
| Detection | Backend rule and current episode evidence | Durability and Director reception. |
| Persistence | Event ID plus committed inbox message ID | Director receipt. |
| Receipt | Complete body or original retrieved by ID with a Director-owned pending-action record | Decision and verification of authority. |
| Decision | Director auto-mode evidence and attributed decision, or the user's request-specific decision | Answer-key submission and native result. |
| Answer-key submission | The bound response's stage and the runner's in-memory episode state, or attributed manual native input | Native decision evidence and actual operation result. |
| Native decision observed | Explicit native evidence recognized by the backend, when available | Actual operation result and dependent continuation. |
| Episode disappears | Closure reason and current screen | Decision and execution outcome may remain unknown. |
| Continuation verified | Actual operation result/output and member's resumed dependent work | Any remaining task-specific work. |

For a permission refusal returned to the member, the evidence route is the member's routed request: exact attempted command, absolute cwd, required environment overrides and actual refusal. A screen event can alert the Director earlier or supplement that route; it supplies no missing dispatch evidence. For a blocked request, follow the `review_permission_request` instruction (§ Request-bound permission responses); the native result it inspects is the native output/exit/error and the member's actual continuation. Previews, prompts and native commands the runner queued during the request drain automatically after the interaction closes (§ Runner-owned deferred delivery); a deferred input's eventual result arrives as an `input_delivery_result` event. Messages that were held rather than queued remain pending for the member runner's sweep (§ Runner pending-preview sweep). A different command submitted through native exec is a separate authorized action, never proof that the original request was answered. Reconcile uncertain outcomes before retries, and preserve host/managed permission authority throughout.

Apply the same receipt, recording and verification rules to the following events.

| Event | Director procedure |
|---|---|
| `interaction_opened` in automatic mode | The permission-request procedure above, including `permission respond`. |
| `interaction_opened` for a `question` | Follow the `review_question` instruction (§ Request-bound permission responses), submitting the choice with `permission respond --choice`. |

A routed request that arrives with no event follows the refusal route above.

#### Coverage and latency

A run without detection retains explicit `unknown` coverage and permits manual operation. Fixed-policy modes use the same terminal behavior as the backend's other modes.

With a live member runner and available storage, the latency target is two seconds from a stable prompt to inbox commit. While the verified Director wrapper is bound and the editor and notification slot permit admission, the target is another two seconds from commit to the start of a Director delivery attempt (§ Recipient PTY delivery).

#### Runtime failure texts

Runner and runtime-client operations fail with the texts below, exit 1 when they reach a command; each surfaces as a command's cause, a runner diagnostic (§ Storage pressure and durability boundary) or an event's error, behind any prefix its owning section names. A validation failure of a stored value renders `invalid stored value for <field>: <description>` (§6.3 Error Messages); for an unknown stored enum value, `<description>` is the raw stored value, as in `invalid stored value for members.status: paused`.

| Situation | Texts |
|---|---|
| A concurrent cafleet process changed a row, an identity, a placement or an ownership | `episode is closed or classification changed`, `deferred input state changed`, `input state changed`, `input CAS failed`, `settlement CAS failed`, `stale ownership token`, `database identity changed`, `runtime artifact changed while opening`, `runtime database identity changed`, `runtime directory or owner lock identity changed; explicit recovery required`, `artifact ownership changed during allocation`, `descriptor identity changed before unlink`, `recovery ownership changed before CAS`, `stale runtime owner`, `creator ownership transfer lost CAS`, `descriptor runtime ownership changed`, `descriptor pathname changed`, `descriptor appeared after absence was pinned`, `descriptor content changed before unlink`, `descriptor remains after unlink`, `shutdown ownership changed`, `permission Director is inactive`, `permission fleet/Director changed`, `composer stage selection changed`, `permission stage selection changed`, `permission inspection durable episode changed`, `permission continuation binding changed`, `permission request token or current plan binding changed`, `selected permission plan changed`, `permission stage target changed`, `input or observation changed between answer stages`, `the permission episode changed between answer stages`, `the request changed other than to the next stage's focus`, `the request changed instead of opening its continuation`, `permission response current association changed`, `permission response token identity changed`, `manual accounting failure fenced input`, `input coordinator current run changed`, `input member placement changed`, `receipt current run identity changed`, `receipt cache identity changed`, `settled input disposition changed`, `input database identity changed`, `queued message ID changed during preview reservation`, `message owner changed before settlement`, `input coordinator no longer owns a running run`, `input manual generation changed`, `input reservation changed before write`, `permission retained selection changed`, `permission stage rule or choice changed`, `zero-byte selection receipt changed`, `ordinary writer selection changed`, `paste cleanup receipt changed`, `input coordinator run identity changed`, `submission run identity changed`, `submission member placement changed`, `submission health ownership changed`, `receipt run identity changed`, `receipt member placement changed`, `receipt immutable input identity changed`, `receipt changed after retirement`, `permission owner epoch changed`, `permission response association changed`, `permission inspection association changed`, `input member is inactive`, `pending member became inactive`, `prepared publication lost run ownership`, `pending placement vanished or changed before start`, `published placement vanished`, `native exit identity changed`, `descendant ownership lost its recorded process generation`, `recovery descendant PID generation changed`, `owned process group lost its pinned generation`, `owned PID was replaced by another generation`, `process generation changed before termination`, `owned PID generation changed during cleanup`, `recorded runtime disappeared during recovery`, `runtime ownership or placement changed during recovery`, `recovery takeover lost CAS`, `launch creator process identity changed`, `prepared member became inactive`, `start placement changed`, `native spawn storage lost ownership`, `selected database was replaced; input fenced`, `input drain pointer binding changed`, `input drain binding changed` |
| A lock, an input queue or a bound is busy or full | `unresolved input limit reached`, `launch descriptor exceeds private size limit`, `control frame exceeds size limit`, `native composer payload exceeds 65536 bytes`, `another programmatic input is pending`, `input receipt cache is at capacity`, `pane input remained busy before submission`, `pane input lock remained busy after the runner reported <value>; inspect the result with cafleet input show <input-id> --json`, `pane input lock remained busy after the runner reported <value>`, `receipt pane input remained busy`, `permission pane input lock is busy`, `too many control requests per tick`, `control reply buffer is full`, `runtime observation channel is full or unavailable` |
| Process identity, spawn, termination or cleanup could not be confirmed | `native exit remains unconfirmed`, `absolute CAFleet executable required`, `CAFleet executable requires UTF-8 path`, `runner pane spawn failed: <cause>`, `owned runner termination remains unconfirmed`, `runner pane cleanup failed: <cause>`, `current process identity unavailable`, `missing process birth time`, `cannot establish process start identity: <cause>`, `kern.proc.pgrp kept growing during the read`, `descendant ownership cannot be anchored to the recorded child generation`, `verified descendants remain after the original cleanup deadline`, `native child spawn failed`, `native child start identity unavailable`, `owned descendants remain unconfirmed`, `native start identity unavailable; descendant cleanup remains unverified`, `native child reaping remains unconfirmed`, `PTY is closed`, `human input tail remains undelivered after native termination`, `runner loop unwound`, `creator disconnected before native start`, `native startup failed; owned compensation required: <cause>` |
| The control endpoint, the event writer or the storage path failed | `new input requires an active running member`, `cannot identify runtime database: <io error>`, `cannot inspect runtime database: <io error>`, `descriptor unlink failed: <cause>`, `control endpoint disconnected during write`, `control endpoint disconnected before reply`, `current inspection observation unavailable`, `current executable permission request unavailable`, `current permission token unavailable`, `current permission request unavailable`, `the next stage's gate did not hold before the response deadline`, `an unexpected continuation screen appeared between answer stages`, `a different continuation screen appeared`, `permission member placement unavailable`, `shutdown exceeded its original storage deadline`, `display truncated: <bytes> undelivered bytes`, `pending events=<count> unsaved observation gap=<count>`, `owned recovery cleanup remains incomplete`, `run ownership lock is held`, `cannot bind private runtime control socket: <cause>`, `creator control disconnected before start`, `event writer is fenced`, `event writer is stopped` |

## 7. Cross-cutting concerns

### 7.1 Configuration & environment

Resolve configuration as in §6.8. For Director attachment during `fleet create` and the caller checks in `doctor`, use §6.5 Backend selection. The verified launch supplies the registration server, and existing placements supply the server for later pane operations.

### 7.2 Error handling & exit-code policy

Return 0 on success, 2 on parsing or usage failures and 1 on application, database or transport failures. §6.3 Validation order determines the first error, including the distinction between blank positional and file bodies, invalid command lines and read failures. Print parser errors as specified there. For a handled command failure write `Error: ` followed by the primary message and any additional diagnostic lines to stderr, ending with LF. Retain the primary exit code through cleanup. §6.3 `launch` and §6.9 define child exit propagation.

### 7.3 Output / JSON / truncation

Apply §6.4 JSON encoding and Text-mode projection to the command-specific field orders and wrappers in §6.3. Preview folding and multipart delivery use §6.5 Push notifications.

### 7.4 Logging & stdout discipline

Write command records to stdout and warnings and cleanup diagnostics to stderr. Preserve records and side effects already committed on a later failure. A committed send succeeds independently of asynchronous preview delivery. A submission without a confirmed outcome follows §6.9 Delivery reporting. For stdout write failures and independent stderr diagnostics, apply §6.4 CLI diagnostic encoding.

### 7.5 Time discipline

Use §5.1 clocks. Pass the remaining time to each bounded operation. Release owned locks and descriptors on each exit path. Apply the cleanup schedule for each owned child, including §6.5 Subprocess output and deadlines and §6.9 Terminal transport and lifecycle.

### 7.6 Packaging & distribution

Ship a self-contained `cafleet` executable with §3 data for each release target. Use the bare release version as the tag, the version in `cafleet --version` and installation output, and the database version and filename component. Package the executable as `cafleet-v<version>-<target>.tar.gz` with the platform target triple substituted for `<target>`. Building the binary requires no documentation-site output.

### 7.7 Agent-operation contract — one-shot command isolation

Agents run each CAFleet process as the only command in its shell-tool invocation, so a host's single-command permission rules match it; the shipped CAFleet skill owns the operating procedure.

## 8. Database schema

Classify the selected file before reading application rows. A missing file is absent. On an existing file read `PRAGMA schema_version` to establish readability. SQLite's not-a-database result means incompatible. Propagate other read failures. Check emptiness as defined below. For a nonempty database require `PRAGMA application_id` equal to `1128351299` (`0x43414643`, ASCII `CAFC`), then a table named `cafleet_database`, then its row with `singleton_id=1` and `cafleet_version` exactly equal to the running release version. A missing or mismatched identity, table, row or version makes the file incompatible. Preserve incompatible files unchanged. §6.3 Schema-version guard defines command outcomes and WAL handling.

Exact schema DDL:

```sql
PRAGMA application_id = 1128351299;

CREATE TABLE members (
    member_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    fleet_id INTEGER NOT NULL REFERENCES fleets (fleet_id) ON DELETE RESTRICT,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    status TEXT NOT NULL,
    registered_at TEXT NOT NULL
);
CREATE INDEX idx_members_fleet_status ON members (fleet_id, status);

CREATE TABLE fleets (
    fleet_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    deleted_at TEXT,
    director_member_id INTEGER REFERENCES members (member_id) ON DELETE RESTRICT,
    last_window_ordinal INTEGER NOT NULL DEFAULT 0 CHECK(last_window_ordinal >= 0)
);

CREATE TABLE member_placements (
    member_id INTEGER NOT NULL PRIMARY KEY REFERENCES members (member_id) ON DELETE CASCADE,
    mux_session TEXT NOT NULL,
    mux_window_id TEXT,
    mux_window_name TEXT,
    window_ordinal INTEGER NOT NULL CHECK(window_ordinal >= 0),
    column_side TEXT NOT NULL CHECK(column_side IN ('left','right')),
    mux_pane_id TEXT,
    backend TEXT NOT NULL,
    mux_server TEXT NOT NULL,
    coding_agent TEXT NOT NULL,
    created_at TEXT NOT NULL,
    CHECK((mux_pane_id IS NULL) = (mux_window_id IS NULL)
          AND (mux_window_id IS NULL) = (mux_window_name IS NULL))
);

CREATE TABLE director_sessions (
    session_id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    runner_pid INTEGER NOT NULL CHECK(runner_pid > 0),
    runner_started_at TEXT NOT NULL CHECK(length(runner_started_at) > 0),
    executable_identity TEXT NOT NULL CHECK(length(executable_identity) > 0),
    native_pid INTEGER CHECK(native_pid > 0),
    native_started_at TEXT CHECK(length(native_started_at) > 0),
    database_identity TEXT NOT NULL CHECK(json_valid(database_identity)),
    coding_agent TEXT NOT NULL,
    mux_backend TEXT NOT NULL,
    mux_server TEXT NOT NULL,
    mux_session TEXT NOT NULL,
    mux_window_id TEXT NOT NULL,
    mux_pane_id TEXT NOT NULL,
    fleet_id INTEGER UNIQUE REFERENCES fleets(fleet_id) ON DELETE RESTRICT,
    observed_at TEXT,
    rows INTEGER CHECK(rows > 0),
    columns INTEGER CHECK(columns > 0),
    min_rows INTEGER CHECK(min_rows > 0),
    min_columns INTEGER CHECK(min_columns > 0),
    delivery_state TEXT CHECK(delivery_state IN ('ready','held','unavailable')),
    reason TEXT CHECK(reason IN (
        'ready','paste_disabled','waiting_for_clear','composer_busy',
        'composer_too_small','storage_unavailable','draining','pane_busy',
        'accounting_pending','fenced'
    )),
    message_id INTEGER REFERENCES messages(message_id),
    last_uncertain_at TEXT,
    last_uncertain_message_id INTEGER REFERENCES messages(message_id),
    UNIQUE(runner_pid, runner_started_at),
    CHECK((native_pid IS NULL) = (native_started_at IS NULL)),
    CHECK(fleet_id IS NULL OR native_pid IS NOT NULL),
    CHECK(observed_at IS NULL OR fleet_id IS NOT NULL),
    CHECK((last_uncertain_at IS NULL) = (last_uncertain_message_id IS NULL)),
    CHECK((rows IS NULL) = (columns IS NULL)),
    CHECK((min_rows IS NULL) = (min_columns IS NULL)),
    CHECK((observed_at IS NULL) = (delivery_state IS NULL)
          AND (observed_at IS NULL) = (reason IS NULL))
);

CREATE TABLE messages (
    message_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    from_member_id INTEGER NOT NULL REFERENCES members (member_id) ON DELETE RESTRICT,
    to_member_id INTEGER NOT NULL REFERENCES members (member_id) ON DELETE RESTRICT,
    created_at TEXT NOT NULL,
    status_state TEXT NOT NULL CHECK(status_state IN ('queued', 'sent', 'uncertain')),
    status_timestamp TEXT NOT NULL,
    text TEXT NOT NULL,
    preview_total INTEGER NOT NULL DEFAULT 0 CHECK(typeof(preview_total) = 'integer' AND preview_total >= 0),
    preview_written INTEGER NOT NULL DEFAULT 0 CHECK(typeof(preview_written) = 'integer' AND preview_written BETWEEN 0 AND preview_total),
    preview_reserved_at TEXT,
    CHECK((preview_total > 0) = (preview_reserved_at IS NOT NULL)),
    CHECK(preview_total = 0 OR status_state = 'queued')
);
CREATE INDEX idx_messages_to_member_created_at ON messages (to_member_id, created_at);
CREATE INDEX idx_messages_from_member_created_at ON messages (from_member_id, created_at);
CREATE INDEX idx_messages_queued_head ON messages (to_member_id, created_at, message_id) WHERE status_state = 'queued';
CREATE UNIQUE INDEX idx_messages_preview_reservation ON messages (to_member_id) WHERE status_state = 'queued' AND preview_total > 0;

CREATE TABLE runtime_database_identity (
    singleton_id INTEGER PRIMARY KEY CHECK(singleton_id = 1),
    instance_id TEXT NOT NULL CHECK(length(instance_id) = 32 AND instance_id NOT GLOB '*[^0-9a-f]*')
);
INSERT INTO runtime_database_identity VALUES(1, lower(hex(randomblob(16))));

CREATE TABLE cafleet_database (
    singleton_id INTEGER PRIMARY KEY CHECK(singleton_id = 1),
    cafleet_version TEXT NOT NULL CHECK(length(trim(cafleet_version)) > 0)
);

CREATE TABLE member_runs (
    run_id INTEGER PRIMARY KEY AUTOINCREMENT,
    member_id INTEGER NOT NULL REFERENCES members(member_id) ON DELETE RESTRICT,
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id) ON DELETE RESTRICT,
    director_member_id INTEGER NOT NULL REFERENCES members(member_id) ON DELETE RESTRICT,
    backend TEXT NOT NULL CHECK(backend IN ('claude','codex','opencode')),
    database_identity_json TEXT NOT NULL CHECK(json_valid(database_identity_json) AND json_type(database_identity_json) = 'object'),
    launch_nonce TEXT NOT NULL CHECK(length(launch_nonce) = 64 AND launch_nonce NOT GLOB '*[^0-9a-f]*'),
    runtime_path TEXT NOT NULL CHECK(length(trim(runtime_path)) > 0),
    requested_mode TEXT,
    resolved_mode TEXT NOT NULL CHECK(length(trim(resolved_mode)) > 0),
    mode_source TEXT NOT NULL CHECK(mode_source IN ('default','explicit')),
    permission_argv_json TEXT NOT NULL CHECK(json_valid(permission_argv_json) AND json_type(permission_argv_json) = 'array'),
    coverage TEXT NOT NULL CHECK(coverage IN ('tested','unknown')),
    status TEXT NOT NULL CHECK(status IN ('starting','prepared','running','degraded','recovering','exited','failed','lost')),
    native_version TEXT,
    owner_epoch INTEGER NOT NULL CHECK(owner_epoch > 0),
    owner_kind TEXT NOT NULL CHECK(owner_kind IN ('creator','runner','reconciler')),
    owner_pid INTEGER NOT NULL CHECK(owner_pid > 0),
    owner_start_identity TEXT NOT NULL CHECK(length(trim(owner_start_identity)) > 0),
    cleanup_state TEXT NOT NULL CHECK(cleanup_state IN ('complete','incomplete')),
    runtime_dir_identity_json TEXT CHECK(runtime_dir_identity_json IS NULL OR (json_valid(runtime_dir_identity_json) AND json_type(runtime_dir_identity_json) = 'object')),
    run_lock_identity_json TEXT CHECK(run_lock_identity_json IS NULL OR (json_valid(run_lock_identity_json) AND json_type(run_lock_identity_json) = 'object')),
    runner_pid INTEGER CHECK(runner_pid IS NULL OR runner_pid > 0),
    runner_start_identity TEXT,
    child_pid INTEGER CHECK(child_pid IS NULL OR child_pid > 0),
    child_start_identity TEXT,
    started_at TEXT,
    last_health_at TEXT,
    ended_at TEXT,
    exit_code INTEGER,
    cleanup_diagnostics_json TEXT CHECK(cleanup_diagnostics_json IS NULL OR (json_valid(cleanup_diagnostics_json) AND json_type(cleanup_diagnostics_json) = 'array')),
    recovery_origin_status TEXT CHECK(recovery_origin_status IS NULL OR recovery_origin_status IN ('starting','prepared','running','degraded','recovering','exited','failed','lost')),
    CHECK((mode_source = 'default' AND requested_mode IS NULL) OR (mode_source = 'explicit' AND requested_mode IS NOT NULL))
);
CREATE UNIQUE INDEX idx_member_runs_active ON member_runs(member_id) WHERE status NOT IN ('exited','failed','lost');

CREATE TABLE member_interactions (
    interaction_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id) ON DELETE RESTRICT,
    episode_seq INTEGER NOT NULL CHECK(episode_seq > 0),
    classification TEXT NOT NULL CHECK(classification IN ('permission_request','question','unknown_interaction')),
    evidence_digest TEXT NOT NULL,
    opened_at TEXT NOT NULL,
    closed_at TEXT,
    close_reason TEXT CHECK(close_reason IS NULL OR close_reason IN ('not_visible','superseded','process_exited','monitor_lost')),
    evidence_json TEXT NOT NULL CHECK(json_valid(evidence_json) AND json_type(evidence_json) = 'object'),
    UNIQUE(run_id, episode_seq),
    CHECK((closed_at IS NULL) = (close_reason IS NULL))
);
CREATE UNIQUE INDEX idx_member_interactions_open ON member_interactions(run_id) WHERE closed_at IS NULL;

CREATE TABLE member_runtime_events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id) ON DELETE RESTRICT,
    event_seq INTEGER NOT NULL CHECK(event_seq > 0),
    interaction_id INTEGER REFERENCES member_interactions(interaction_id) ON DELETE RESTRICT,
    kind TEXT NOT NULL CHECK(kind IN ('coverage_unknown','interaction_opened','interaction_closed','input_delivery_result','input_delivery_stalled','runner_degraded','runner_lost','runner_exited')),
    observed_at TEXT NOT NULL,
    payload_json TEXT NOT NULL CHECK(json_valid(payload_json) AND json_type(payload_json) = 'object'),
    notification_state TEXT NOT NULL CHECK(notification_state IN ('inbox','archived')),
    message_id INTEGER UNIQUE REFERENCES messages(message_id) ON DELETE RESTRICT,
    archive_reason TEXT CHECK(archive_reason IS NULL OR archive_reason IN ('member_inactive','fleet_deleted','director_inactive','head_not_ready','duplicate_delivery')),
    UNIQUE(run_id, event_seq),
    CHECK((notification_state = 'inbox' AND message_id IS NOT NULL AND archive_reason IS NULL) OR
          (notification_state = 'archived' AND message_id IS NULL AND archive_reason IS NOT NULL))
);

CREATE TABLE member_input_operations (
    input_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id) ON DELETE RESTRICT,
    operation_key TEXT NOT NULL CHECK(length(trim(operation_key)) > 0),
    kind TEXT NOT NULL CHECK(kind IN ('prompt','exec')),
    payload_digest TEXT NOT NULL CHECK(length(payload_digest) = 64 AND payload_digest NOT GLOB '*[^0-9a-f]*'),
    state TEXT NOT NULL CHECK(state IN ('ready','in_progress','accepted','uncertain','settled')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    disposition TEXT CHECK(disposition IS NULL OR disposition IN ('submitted','not_submitted','abandoned_uncertain')),
    evidence_ref TEXT,
    delivery_method TEXT CHECK(delivery_method IS NULL OR delivery_method IN ('profile','fallback')),
    delivery_reason TEXT CHECK(delivery_reason IS NULL OR length(trim(delivery_reason)) > 0),
    deferred_at TEXT,
    defer_reason TEXT CHECK((deferred_at IS NULL AND defer_reason IS NULL)
        OR (deferred_at IS NOT NULL AND defer_reason IS NOT NULL
            AND kind IN ('prompt','exec'))),
    stop_cause TEXT CHECK(stop_cause IS NULL
        OR (stop_cause IN ('interaction_open','interaction_candidate','literal_mismatch',
                          'composer_clipped','composer_unreadable',
                          'submit_unconfirmed','deadline_expired','short_write','write_failed',
                          'runner_stopped')
            AND state IN ('uncertain','settled'))),
    UNIQUE(run_id, operation_key),
    CHECK((state = 'settled' AND disposition IS NOT NULL) OR (state != 'settled' AND disposition IS NULL))
);

CREATE TABLE member_runner_diagnostics (
    diagnostic_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id) ON DELETE RESTRICT,
    source TEXT NOT NULL CHECK(source IN ('event_writer','observation','deferred_input','queue_housekeeping','preview_sweep','input_result','permission_answer','shutdown')),
    message TEXT NOT NULL CHECK(length(trim(message)) > 0 AND length(CAST(message AS BLOB)) <= 512),
    first_at TEXT NOT NULL,
    last_at TEXT NOT NULL,
    count INTEGER NOT NULL CHECK(count > 0),
    UNIQUE(run_id, source, message)
);
CREATE INDEX idx_member_runner_diagnostics_recent ON member_runner_diagnostics(run_id, last_at);
```

Column semantics:

| Table | Semantics |
|---|---|
| `fleets` | A committed fleet has a root Director. A live fleet has null `deleted_at` and an active Director with a concrete placement. §6.2 Fleets defines bootstrap and soft deletion. |
| `members` | Decode `status` as `active` or `deregistered`. Retain deregistered rows for references. |
| `member_placements` | Require the pending or concrete target of §5.5. Copy the Director's `mux_server` to member placements. Use §6.5 Multiplexer context for server identity. |
| `director_sessions` | Publish the runner generation before native spawn and the native generation afterward. Bind during registration. Detach and clear samples on fleet deletion. Exit removes only the session. Stale generations grant no write authority. |
| `messages` | Decode `status_state` as `queued`, `sent` or `uncertain`. `status_timestamp` records the last transition. See §6.2 Messaging and §6.9 Message accounting. |
| `runtime_database_identity` | The singleton's random instance ID distinguishes initialized databases. Combine it with the file identity under §6.9. |
| `member_runs` | Keep launch and generation data after deregistration. The partial unique index limits each member to one run outside the terminal states. |
| `member_interactions`, `member_runtime_events` | Preserve episode and sequenced event history. Validate identities and payloads on read (§6.9 Persistence, notification and read interfaces). |
| `member_input_operations` | Durable prompt and exec receipts only. Apply §6.9 Durable input receipts and settlement, including replay and uncertainty. |
| `member_runner_diagnostics` | Apply the per-run limits and deduplication of §6.9. |

Window layout columns follow §6.5 Fleet window layout:

| Column | Semantics |
|---|---|
| `fleets.last_window_ordinal` | Highest overflow ordinal ever allocated for the fleet; `0` until the first overflow window, and never decreased |
| `member_placements.mux_window_name` | Creation-time window name: public fleet creation sets `cafleet-<fleet_id>-0`, overflow creation sets `cafleet-<fleet_id>-<ordinal>`, and members using an existing window copy its recorded name |
| `member_placements.window_ordinal` | Chosen at registration; `0` for the Director and Director-window members |
| `member_placements.column_side` | Chosen at registration; `left` for the Director row and `right` for every Director-window member. A stored value outside `left` / `right` fails decoding |
Reject unknown stored enum values and invalid required fields when decoding, including domains without a SQL check. The executable DDL specifies nullability, foreign keys and uniqueness. §6.9 defines runtime transitions, privacy and validation of free-text reasons.
Runtime records keep their run/member/fleet/Director references after soft deregistration, so history survives member and fleet closure.

Initialization runs in one `BEGIN IMMEDIATE` transaction, so concurrent initializers of one file serialize on the SQLite write lock within the connection's busy timeout. Inside that transaction it classifies the file:

| File state | Condition | Result |
|---|---|---|
| Empty | Application identity zero and no table whose name is not `LIKE 'sqlite_%'` (SQLite's ASCII case-insensitive `LIKE`, `_` matching any one character); views, triggers and indexes alone leave a file empty | Applies the schema and inserts the `cafleet_database` row for the running version, then commits |
| Current | A file the compatibility diagnosis above classifies current | Writes nothing and succeeds |
| Other | Every other file | Writes nothing and fails with the §6.3 incompatible-format error naming the database path |

A read error during classification aborts initialization with its cause. Failed initialization of an empty file leaves no application identity, tables or version row. Two successful concurrent initializers create one version row because the second classifies the committed file under the write lock.

## 9. Testing strategy

### 9.1 Conformance levels

A conforming implementation is verified at the following levels.

| Level | Contract checked | Observable compared |
|---|---|---|
| Command | §6.3 commands, §6.4 output, §8 rows | Exit code, stdout and stderr bytes, JSON bytes, the multiplexer argv issued and the §8 rows left, driven through the CLI with stand-in multiplexer and native executables |
| Function | §6.5 argv and reply parsing, §6.7 argv construction, §6.9 terminal emulation, reply and key parsing, ANSI stripping, backend detection, editor verification and plan selection | Return values of each contract function, the §9.2 terminal vectors and the §9.3 native replay, measurement and citation checks |
| Runtime | §6.9 runner, events, receipts and recovery | Events, rows, receipts and bytes written to the child, for scripted screens, commands and storage faults under a controlled clock |
| Operating system | §6.5 locks and signal deferral, §6.9 PTY, process groups and shutdown | Real PTYs, process groups, signals, pane-lock exclusion and release on process death, and shutdown deadlines in real time |
| Release | §3 executable inputs and §6.7 Director registration | Release build with and without the screen tree, the absence of native recordings from release dependencies and executable, and an unbound Director after a supported version fails live editor verification |

**Message reconciliation.** Exercise both roles with a controlled clock. Verify coincident deadlines and first occupied inspection, draft and empty-queue release turns, resize and observation invalidation, earlier explicit priority and multipart continuation. Compare accepted child bytes and durable rows. On a file-backed rollback-journal database, have a second connection acquire a reader transaction after reservation and before write completion. Observe the complete frame, successful accounting update, `SQLITE_BUSY` at commit and successful rollback. Across an extended virtual interval check one zero-wait attempt per regular turn, continued manual forwarding and live probes, and zero duplicate literal and Enter bytes while pending. Release the reader and verify exact-once accounting for an untouched draft and for verified manual submission of an intermediate part followed by its frozen continuation. Include a matching header still visible after manual submit.

Exercise permanent recording failure, verified ownership or reservation mismatch, and failed zero-byte release. Replay a qualifying manual clearance followed by a draft redraw before fenced resolution and verify clearance enables already queued explicit work while the fence persists. Compare retirement with distinct reservation, attempt and completion times for matching live teardown and recovery without live evidence. Verify later queued rows retain their IDs, bodies and timestamps.

**Delivery diagnostics.** Verify both CLI formats for both roles, including healthy observation during accounting contention or a fence, original non-default database arguments in recovery text, and root `runtime: null`. On a fresh database probe the Director before any member exists, then create a member in the same validated namespace. Verify live routine recovery over a fresh pending sample, fresh versus stale sample selection after probe failure, and live status during contention on the default macOS database path layout. Exercise concurrent clients, a stalled client across an occupied deadline, identity mismatch and unchanged attachment. Verify the schema boundary under a distinct CAFleet release version: guarded commands reject the populated prior-release database, doctor reports its incompatibility, setup directs the operator to an empty path while preserving the prior file's schema, rows and release identity, and a newly initialized database accepts both exceptional reasons.

#### Safety proofs

Check the following properties of the contract models. Pair each proof with the corresponding function or runtime evidence above to verify that the implementation satisfies its premises.

| Contract | Property |
|---|---|
| §6.5 Fleet window layout | For a positive post-insertion count, the capped division test agrees with fitting that many copies of the largest slot in the available height. Check the empty overflow column exception separately. |
| §6.2 Messaging and §6.9 Message accounting | A reservation is unique per recipient, has valid progress and pins the head across insertions. Each message part has at most one potentially effective literal attempt. |
| §6.9 Durable input receipts and settlement, Runner-owned deferred delivery | Each run and operation key has at most one potentially effective attempt. Every continuation of a settled history preserves the disposition and grants no further write authority for that key. |

Check every finite history from the initial state, including crashes between a write and its accounting. Treat transactions as atomic and consider both durable outcomes of an ambiguous commit. Assume verified ownership and writer exclusion. Count attempts from the events, treating a suffix as part of the original attempt and excluding a proven zero-byte attempt only under writer exclusion. These bounds concern automatic writes. Progress and native execution are outside their scope.

### 9.2 Terminal conformance vectors

Read the `vt-vector` fenced blocks in document order. Each is a single JSON object with the fields below. For each vector create a fresh model (§6.9 Terminal emulation), run its steps in order, compare any intermediate observations and assert each present final `expect` field. Reject unknown keys at the vector, step, expectation and cell-assertion levels.

| Key | Required | Value |
|---|---|---|
| `id` | yes | A string unique among the vectors |
| `rows`, `cols` | yes | Initial size as positive unsigned 16-bit integers |
| `steps` | yes | A nonempty array, each element exactly `{"feed_hex": H}` for an even-length lowercase hexadecimal byte string delivered as one PTY read, or `{"resize": [ROWS, COLS]}` with two positive unsigned 16-bit dimensions, rows first |
| `observations` | no | When present, the exact sequence of `screen_seq` values the observer sees across all steps (§6.9 Screen model facts); a resize step produces no observation |
| `expect` | yes | The final state; each key below is asserted only when present |

| `expect` key | Value |
|---|---|
| `lines` | One string per row, in the §6.9 Line text row rendering |
| `wrapped` | The exact set of row indexes whose wrap flag is set, ascending |
| `cursor` | `[row, col]`, zero-based; `col` equals the column count while a wrap is pending |
| `alternate_screen`, `bracketed_paste` | Booleans |
| `screen_seq` | An integer |
| `cells` | Cell assertions, each with required `row` and `col`, plus any of `contents` (the base scalar and its zero-width scalars, `""` for a cell without contents), `wide` and `continuation` (booleans), `fg` and `bg` (`"default"`, `{"kind":"indexed","index":N}` or `{"kind":"rgb","r":R,"g":G,"b":B}`) and `faint` (a boolean) |

```vt-vector
{
  "id": "c0-bs",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"61626364656608580808080808080859"}],
  "expect": {
    "lines": ["YbcdeX", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 16
  }
}
```

```vt-vector
{
  "id": "c0-ht",
  "rows": 2,
  "cols": 20,
  "steps": [{"feed_hex":"61096209630909097a"}],
  "expect": {
    "lines": ["a       b       c  z", ""],
    "wrapped": [],
    "cursor": [0, 20],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 9
  }
}
```

```vt-vector
{
  "id": "c0-lf-vt-ff",
  "rows": 4,
  "cols": 4,
  "steps": [{"feed_hex":"61620a63640b65660c67"}],
  "expect": {
    "lines": ["  cd", "", "ef", "  g"],
    "wrapped": [],
    "cursor": [3, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 10
  }
}
```

```vt-vector
{
  "id": "c0-lf-scrolls-at-bottom",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"610d0a620d0a63"}],
  "expect": {
    "lines": ["b", "c"],
    "wrapped": [],
    "cursor": [1, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 7
  }
}
```

```vt-vector
{
  "id": "c0-cr",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"616263640d58"}],
  "expect": {
    "lines": ["Xbcd", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 6
  }
}
```

```vt-vector
{
  "id": "c0-ignored",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"61006207630e640f651c66"}],
  "expect": {
    "lines": ["abcdef", ""],
    "wrapped": [],
    "cursor": [0, 6],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 11
  }
}
```

```vt-vector
{
  "id": "esc-decsc-decrc",
  "rows": 3,
  "cols": 6,
  "steps": [{"feed_hex":"1b5b323b33481b5b33316d1b371b5b306d1b5b313b3148781b3879"}],
  "expect": {
    "lines": ["x", "  y", ""],
    "wrapped": [],
    "cursor": [1, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 27,
    "cells": [
      {"row":1,"col":2,"contents":"y","wide":false,"continuation":false,"fg":{"kind":"indexed","index":1},"bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "esc-decrc-without-save",
  "rows": 3,
  "cols": 6,
  "steps": [{"feed_hex":"1b5b333b34481b387a"}],
  "expect": {
    "lines": ["z", "", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 9
  }
}
```

```vt-vector
{
  "id": "esc-ri",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"610d0a620d0a631b5b313b31481b4d78"}],
  "expect": {
    "lines": ["x", "a", "b"],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 16
  }
}
```

```vt-vector
{
  "id": "esc-ri-row0-outside-region",
  "rows": 4,
  "cols": 4,
  "steps": [{"feed_hex":"610d0a620d0a630d0a641b5b323b33721b5b313b31481b4d78"}],
  "expect": {
    "lines": ["x", "", "b", "d"],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 25
  }
}
```

```vt-vector
{
  "id": "esc-ris",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b3f32303034681b5b3f313034396861621b5b33316d1b637a"}],
  "expect": {
    "lines": ["z", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 26,
    "cells": [
      {"row":0,"col":0,"contents":"z","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "esc-unhandled-and-charset",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"611b44621b45631b2830711b233872"}],
  "expect": {
    "lines": ["abcqr", ""],
    "wrapped": [],
    "cursor": [0, 5],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 15
  }
}
```

```vt-vector
{
  "id": "esc-c0-inside-escape",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"611b0a7862"}],
  "expect": {
    "lines": ["a", " b", ""],
    "wrapped": [],
    "cursor": [1, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 5
  }
}
```

```vt-vector
{
  "id": "csi-cuu-cud-region",
  "rows": 5,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b323b34721b5b333b31481b5b3941611b5b3942621b5b313b31481b5b394263"}],
  "expect": {
    "lines": ["", "a", "", " b", "c"],
    "wrapped": [],
    "cursor": [4, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 33
  }
}
```

```vt-vector
{
  "id": "csi-cuf-cub",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"6162636465661b5b43781b5b313b31481b5b3343791b5b39447a"}],
  "expect": {
    "lines": ["zbcyex", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 26
  }
}
```

```vt-vector
{
  "id": "csi-cnl-cpl",
  "rows": 4,
  "cols": 6,
  "steps": [{"feed_hex":"6162631b5b3245641b5b4665"}],
  "expect": {
    "lines": ["abc", "e", "d", ""],
    "wrapped": [],
    "cursor": [1, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 12
  }
}
```

```vt-vector
{
  "id": "csi-cha-hpa-vpa",
  "rows": 4,
  "cols": 8,
  "steps": [{"feed_hex":"1b5b3547611b5b3260621b5b3364631b5b39394764"}],
  "expect": {
    "lines": [" b  a", "", "  c    d", ""],
    "wrapped": [],
    "cursor": [2, 8],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 21
  }
}
```

```vt-vector
{
  "id": "csi-cup-clamps",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b393b3948611b5b303b3048621b5b323b4863"}],
  "expect": {
    "lines": ["b", "c", "   a"],
    "wrapped": [],
    "cursor": [1, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 20
  }
}
```

```vt-vector
{
  "id": "csi-ed0",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"616263640d0a656667680d0a696a6b6c1b5b323b32481b5b4a"}],
  "expect": {
    "lines": ["abcd", "e", ""],
    "wrapped": [],
    "cursor": [1, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 25
  }
}
```

```vt-vector
{
  "id": "csi-ed1",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"616263640d0a656667680d0a696a6b6c1b5b323b32481b5b314a"}],
  "expect": {
    "lines": ["", "  gh", "ijkl"],
    "wrapped": [],
    "cursor": [1, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 26
  }
}
```

```vt-vector
{
  "id": "csi-ed2-keeps-cursor",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"616263640d0a656667681b5b324a"}],
  "expect": {
    "lines": ["", "", ""],
    "wrapped": [],
    "cursor": [1, 4],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 14
  }
}
```

```vt-vector
{
  "id": "csi-ed3-then-grow",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"610d0a620d0a630d0a641b5b334a"}, {"resize":[4,4]}],
  "expect": {
    "lines": ["b", "c", "d", ""],
    "wrapped": [],
    "cursor": [2, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 15
  }
}
```

```vt-vector
{
  "id": "csi-el",
  "rows": 3,
  "cols": 6,
  "steps": [{"feed_hex":"6162636465660d0a6768696a6b6c0d0a6d6e6f7071721b5b313b33481b5b4b1b5b323b33481b5b314b1b5b333b33481b5b324b"}],
  "expect": {
    "lines": ["ab", "   jkl", ""],
    "wrapped": [],
    "cursor": [2, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 51
  }
}
```

```vt-vector
{
  "id": "csi-ech",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"6162636465661b5b313b32481b5b3358"}],
  "expect": {
    "lines": ["a   ef", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 16
  }
}
```

```vt-vector
{
  "id": "csi-erase-takes-current-attributes",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"616263641b5b313b32481b5b34343b326d1b5b4b"}],
  "expect": {
    "lines": ["a", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 20,
    "cells": [
      {"row":0,"col":1,"contents":"","wide":false,"continuation":false,"fg":"default","bg":{"kind":"indexed","index":4},"faint":true},
      {"row":0,"col":3,"contents":"","wide":false,"continuation":false,"fg":"default","bg":{"kind":"indexed","index":4},"faint":true}
    ]
  }
}
```

```vt-vector
{
  "id": "csi-ich",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"6162636465661b5b313b32481b5b3240"}],
  "expect": {
    "lines": ["a  bcd", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 16
  }
}
```

```vt-vector
{
  "id": "csi-dch",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"6162636465661b5b313b32481b5b3250"}],
  "expect": {
    "lines": ["adef", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 16
  }
}
```

```vt-vector
{
  "id": "csi-il-dl",
  "rows": 4,
  "cols": 3,
  "steps": [{"feed_hex":"610d0a620d0a630d0a641b5b323b31481b5b4c1b5b343b31481b5b4d"}],
  "expect": {
    "lines": ["a", "", "b", ""],
    "wrapped": [],
    "cursor": [3, 0],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 28
  }
}
```

```vt-vector
{
  "id": "csi-il-outside-region-ignored",
  "rows": 4,
  "cols": 3,
  "steps": [{"feed_hex":"610d0a620d0a630d0a641b5b323b33721b5b313b31481b5b4c"}],
  "expect": {
    "lines": ["a", "b", "c", "d"],
    "wrapped": [],
    "cursor": [0, 0],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 25
  }
}
```

```vt-vector
{
  "id": "csi-su-sd",
  "rows": 4,
  "cols": 3,
  "steps": [{"feed_hex":"610d0a620d0a630d0a641b5b323b33721b5b531b5b313b31481b5b3254"}],
  "expect": {
    "lines": ["a", "", "", "d"],
    "wrapped": [],
    "cursor": [0, 0],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 29
  }
}
```

```vt-vector
{
  "id": "csi-decstbm",
  "rows": 4,
  "cols": 3,
  "steps": [{"feed_hex":"611b5b323b3372621b5b333b3272631b5b303b39397264"}],
  "expect": {
    "lines": ["d", "b", "", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 23
  }
}
```

```vt-vector
{
  "id": "csi-rep",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"61621b5b336263cc811b5b3262"}],
  "expect": {
    "lines": ["abbbbćcc", ""],
    "wrapped": [],
    "cursor": [0, 8],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 13,
    "cells": [
      {"row":0,"col":5,"contents":"ć","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "csi-rep-without-last-scalar",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b336278"}],
  "expect": {
    "lines": ["x", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 5
  }
}
```

```vt-vector
{
  "id": "csi-ignored",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"61621b5b731b5b313b31481b5b751b5b3468631b5b323068641b5b3e316d651b5b217066"}],
  "expect": {
    "lines": ["cdef", ""],
    "wrapped": [],
    "cursor": [0, 4],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 36
  }
}
```

```vt-vector
{
  "id": "csi-params-saturate-and-overflow",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b39393939393b393939393948611b5b313b323b333b343b353b363b373b383b393b31303b31313b31323b31333b31343b31353b31363b31373b31383b31393b32303b32313b32323b32333b32343b32353b32363b32373b32383b32393b33303b33313b33323b33333b33343b3335481b5b313b314862"}],
  "expect": {
    "lines": ["b", "", "   a"],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 120
  }
}
```

```vt-vector
{
  "id": "csi-late-private-ignored",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"611b5b313f324862"}],
  "expect": {
    "lines": ["ab", ""],
    "wrapped": [],
    "cursor": [0, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 8
  }
}
```

```vt-vector
{
  "id": "csi-c0-inside-and-can-abort",
  "rows": 3,
  "cols": 6,
  "steps": [{"feed_hex":"611b5b320a48621b5b313b184863"}],
  "expect": {
    "lines": ["a", "bHc", ""],
    "wrapped": [],
    "cursor": [1, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 14
  }
}
```

```vt-vector
{
  "id": "csi-subparameter-first-value",
  "rows": 4,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b333a354861"}],
  "expect": {
    "lines": ["", "", "a", ""],
    "wrapped": [],
    "cursor": [2, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 7
  }
}
```

```vt-vector
{
  "id": "sgr-indexed-and-default",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"1b5b33313b34326d611b5b39343b3130336d621b5b33396d631b5b34396d641b5b306d65"}],
  "expect": {
    "lines": ["abcde", ""],
    "wrapped": [],
    "cursor": [0, 5],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 36,
    "cells": [
      {"row":0,"col":0,"contents":"a","wide":false,"continuation":false,"fg":{"kind":"indexed","index":1},"bg":{"kind":"indexed","index":2},"faint":false},
      {"row":0,"col":1,"contents":"b","wide":false,"continuation":false,"fg":{"kind":"indexed","index":12},"bg":{"kind":"indexed","index":11},"faint":false},
      {"row":0,"col":2,"contents":"c","wide":false,"continuation":false,"fg":"default","bg":{"kind":"indexed","index":11},"faint":false},
      {"row":0,"col":3,"contents":"d","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":4,"contents":"e","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "sgr-faint-bold-interplay",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"1b5b326d611b5b316d621b5b326d631b5b32326d641b5b326d1b5b6d65"}],
  "expect": {
    "lines": ["abcde", ""],
    "wrapped": [],
    "cursor": [0, 5],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 29,
    "cells": [
      {"row":0,"col":0,"contents":"a","wide":false,"continuation":false,"fg":"default","bg":"default","faint":true},
      {"row":0,"col":1,"contents":"b","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":2,"contents":"c","wide":false,"continuation":false,"fg":"default","bg":"default","faint":true},
      {"row":0,"col":3,"contents":"d","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":4,"contents":"e","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "sgr-extended-colours",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"1b5b33383b353b3230306d611b5b34383b323b313b323b336d621b5b303b33383a353a396d631b5b34383a323a343a353a366d64"}],
  "expect": {
    "lines": ["abcd", ""],
    "wrapped": [],
    "cursor": [0, 4],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 52,
    "cells": [
      {"row":0,"col":0,"contents":"a","wide":false,"continuation":false,"fg":{"kind":"indexed","index":200},"bg":"default","faint":false},
      {"row":0,"col":1,"contents":"b","wide":false,"continuation":false,"fg":{"kind":"indexed","index":200},"bg":{"kind":"rgb","r":1,"g":2,"b":3},"faint":false},
      {"row":0,"col":2,"contents":"c","wide":false,"continuation":false,"fg":{"kind":"indexed","index":9},"bg":"default","faint":false},
      {"row":0,"col":3,"contents":"d","wide":false,"continuation":false,"fg":{"kind":"indexed","index":9},"bg":{"kind":"rgb","r":4,"g":5,"b":6},"faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "sgr-unknown-skipped",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b353b33313b343a333b393b32316d7a"}],
  "expect": {
    "lines": ["z", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 17,
    "cells": [
      {"row":0,"col":0,"contents":"z","wide":false,"continuation":false,"fg":{"kind":"indexed","index":1},"bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "sgr-stops",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"1b5b33313b33383b353b3330303b34326d611b5b306d1b5b33323b33383b373b34336d621b5b306d1b5b33333b33383b323b313b326d63"}],
  "expect": {
    "lines": ["abc", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 55,
    "cells": [
      {"row":0,"col":0,"contents":"a","wide":false,"continuation":false,"fg":{"kind":"indexed","index":1},"bg":"default","faint":false},
      {"row":0,"col":1,"contents":"b","wide":false,"continuation":false,"fg":{"kind":"indexed","index":2},"bg":"default","faint":false},
      {"row":0,"col":2,"contents":"c","wide":false,"continuation":false,"fg":{"kind":"indexed","index":3},"bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "dec-origin-mode",
  "rows": 5,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b323b34721b5b3f36681b5b313b3148611b5b393b3148621b5b3f366c63"}],
  "expect": {
    "lines": ["c", "a", "", "b", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 31
  }
}
```

```vt-vector
{
  "id": "dec-47-alternate",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"61621b5b3f34376863641b5b3f34376c651b5b3f34376866"}],
  "expect": {
    "lines": ["cdf", "", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": true,
    "bracketed_paste": false,
    "screen_seq": 24
  }
}
```

```vt-vector
{
  "id": "dec-1049-alternate",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"61621b5b33316d1b5b3f313034396863641b5b306d1b5b3f313034396c78"}],
  "expect": {
    "lines": ["abx", "", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 30,
    "cells": [
      {"row":0,"col":2,"contents":"x","wide":false,"continuation":false,"fg":{"kind":"indexed","index":1},"bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "dec-1049-alternate-active",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"61621b5b3f31303439686364"}],
  "expect": {
    "lines": ["cd", "", ""],
    "wrapped": [],
    "cursor": [0, 2],
    "alternate_screen": true,
    "bracketed_paste": false,
    "screen_seq": 12
  }
}
```

```vt-vector
{
  "id": "dec-2004-bracketed-paste",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b3f323030346861"}],
  "expect": {
    "lines": ["a", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": true,
    "screen_seq": 9
  }
}
```

```vt-vector
{
  "id": "dec-2004-reset",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b3f32303034681b5b3f323030346c61"}],
  "expect": {
    "lines": ["a", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 17
  }
}
```

```vt-vector
{
  "id": "dec-ignored-modes",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b3f376c6162636465661b5b3f3130343768671b5b3f32356c1b5b3f31681b5b3f323030343a3168"}],
  "expect": {
    "lines": ["abcd", "efg"],
    "wrapped": [0],
    "cursor": [1, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 41
  }
}
```

```vt-vector
{
  "id": "dec-multiple-parameters",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b3f323030343b31303439687a"}],
  "expect": {
    "lines": ["z", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": true,
    "bracketed_paste": true,
    "screen_seq": 14
  }
}
```

```vt-vector
{
  "id": "osc-bel-and-st",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"611b5d303b7469746c6507621b5d323b740a781b5c63"}],
  "expect": {
    "lines": ["abc", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 22
  }
}
```

```vt-vector
{
  "id": "osc-raw-9c-is-data",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"611b5d303b749c780762"}],
  "expect": {
    "lines": ["ab", ""],
    "wrapped": [],
    "cursor": [0, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 10
  }
}
```

```vt-vector
{
  "id": "dcs-pm-sos-apc",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"611b50710a781b5c621b5e7007781b5c631b58731b5c641b5f7a07711b5c65"}],
  "expect": {
    "lines": ["abcde", ""],
    "wrapped": [],
    "cursor": [0, 5],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 31
  }
}
```

```vt-vector
{
  "id": "dcs-raw-9c-terminates",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"611b5071789c62"}],
  "expect": {
    "lines": ["ab", ""],
    "wrapped": [],
    "cursor": [0, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 7
  }
}
```

```vt-vector
{
  "id": "utf8-invalid",
  "rows": 2,
  "cols": 10,
  "steps": [{"feed_hex":"61ff62e4b863c0af64eda08065"}],
  "expect": {
    "lines": ["abcde", ""],
    "wrapped": [],
    "cursor": [0, 5],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 13
  }
}
```

```vt-vector
{
  "id": "utf8-split-across-reads",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"61e4"}, {"feed_hex":"b8ad"}, {"feed_hex":"62"}],
  "expect": {
    "lines": ["a中b", ""],
    "wrapped": [],
    "cursor": [0, 4],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 5,
    "cells": [
      {"row":0,"col":1,"contents":"中","wide":true,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":2,"contents":"","wide":false,"continuation":true,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "utf8-partial-then-invalid",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"61e4"}, {"feed_hex":"7862"}],
  "expect": {
    "lines": ["axb", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 4
  }
}
```

```vt-vector
{
  "id": "utf8-c1-del-fffd",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"61c285627f63efbfbd64"}],
  "expect": {
    "lines": ["abcd", ""],
    "wrapped": [],
    "cursor": [0, 4],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 10
  }
}
```

```vt-vector
{
  "id": "utf8-raw-c1-not-introducer",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"619b33316d629d303b740763"}],
  "expect": {
    "lines": ["a31mb0;t", "c"],
    "wrapped": [0],
    "cursor": [1, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 12,
    "cells": [
      {"row":0,"col":1,"contents":"3","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "width-wide",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"61e4b8ad62"}],
  "expect": {
    "lines": ["a中b", ""],
    "wrapped": [],
    "cursor": [0, 4],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 5,
    "cells": [
      {"row":0,"col":1,"contents":"中","wide":true,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":2,"contents":"","wide":false,"continuation":true,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":3,"contents":"b","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "width-ambiguous-is-one",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"ceb1e291a062"}],
  "expect": {
    "lines": ["α①b", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 6
  }
}
```

```vt-vector
{
  "id": "width-emoji-zwj-not-clustered",
  "rows": 2,
  "cols": 8,
  "steps": [{"feed_hex":"f09f91a8e2808df09f91a978"}],
  "expect": {
    "lines": ["👨‍👩x", ""],
    "wrapped": [],
    "cursor": [0, 5],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 12,
    "cells": [
      {"row":0,"col":0,"contents":"👨‍","wide":true,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":2,"contents":"👩","wide":true,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "width-combining",
  "rows": 3,
  "cols": 6,
  "steps": [{"feed_hex":"65cc81e4b8adcc810d0acc81611b5b333b3348cc81"}],
  "expect": {
    "lines": ["é中́", "a", "  ́"],
    "wrapped": [],
    "cursor": [2, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 21,
    "cells": [
      {"row":0,"col":0,"contents":"é","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":1,"contents":"中́","wide":true,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":2,"col":2,"contents":"","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "width-vs16-widens",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"e29da4efb88f78"}],
  "expect": {
    "lines": ["❤️x", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 7,
    "cells": [
      {"row":0,"col":0,"contents":"❤️","wide":true,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":1,"contents":"","wide":false,"continuation":true,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":2,"contents":"x","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "width-vs16-at-last-column",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"616263e29da4efb88f78"}],
  "expect": {
    "lines": ["abc", "❤️x", ""],
    "wrapped": [],
    "cursor": [1, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 10,
    "cells": [
      {"row":1,"col":0,"contents":"❤️","wide":true,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":1,"col":1,"contents":"","wide":false,"continuation":true,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "width-vs15-keeps-width",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"e29da4efb88e78"}],
  "expect": {
    "lines": ["❤︎x", ""],
    "wrapped": [],
    "cursor": [0, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 7,
    "cells": [
      {"row":0,"col":0,"contents":"❤︎","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "width-overwrite-continuation",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"e4b8ad621b5b313b324878"}],
  "expect": {
    "lines": [" xb", ""],
    "wrapped": [],
    "cursor": [0, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 11,
    "cells": [
      {"row":0,"col":0,"contents":"","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":1,"contents":"x","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "width-overwrite-wide-with-narrow",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"e4b8ad621b5b313b314878"}],
  "expect": {
    "lines": ["x b", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 11,
    "cells": [
      {"row":0,"col":0,"contents":"x","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":1,"contents":" ","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "width-overwrite-narrow-with-wide",
  "rows": 2,
  "cols": 6,
  "steps": [{"feed_hex":"6162e4b8ad1b5b313b3248e69687"}],
  "expect": {
    "lines": ["a文", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 14,
    "cells": [
      {"row":0,"col":1,"contents":"文","wide":true,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":2,"contents":"","wide":false,"continuation":true,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":3,"contents":"","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false},
      {"row":0,"col":4,"contents":"","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "wrap-pending-then-cr",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"61626364"}, {"feed_hex":"0d"}, {"resize":[2,6]}],
  "observations": [4, 5],
  "expect": {
    "lines": ["abcd", ""],
    "wrapped": [],
    "cursor": [0, 0],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 6,
    "cells": [
      {"row":0,"col":3,"contents":"d","wide":false,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "wrap-sets-flag",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"616263646566"}],
  "expect": {
    "lines": ["abcd", "ef", ""],
    "wrapped": [0],
    "cursor": [1, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 6
  }
}
```

```vt-vector
{
  "id": "wrap-pending-then-bs-lf",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"6162636408581b5b313b3148616263640a79"}],
  "expect": {
    "lines": ["abcd", "", "y"],
    "wrapped": [],
    "cursor": [2, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 18
  }
}
```

```vt-vector
{
  "id": "wrap-wide-at-last-column",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"616263e4b8ad"}, {"feed_hex":"0d0a61626364e4b8ad"}],
  "expect": {
    "lines": ["中", "abcd", "中"],
    "wrapped": [1],
    "cursor": [2, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 15
  }
}
```

```vt-vector
{
  "id": "wrap-cleared-by-erase",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"6162636465661b5b313b34481b5b4b"}],
  "expect": {
    "lines": ["abc", "ef", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 15
  }
}
```

```vt-vector
{
  "id": "wrap-kept-by-mid-row-erase",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"6162636465661b5b313b32481b5b4b"}],
  "expect": {
    "lines": ["a", "ef", ""],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 15
  }
}
```

```vt-vector
{
  "id": "wrap-cleared-by-ich-dch",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"61626364656667681b5b313b31481b5b30401b5b323b31481b5b3050"}],
  "expect": {
    "lines": [" abc", "fgh", ""],
    "wrapped": [],
    "cursor": [1, 0],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 28
  }
}
```

```vt-vector
{
  "id": "wrap-moves-with-scroll",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"6162636465660d0a67"}],
  "expect": {
    "lines": ["ef", "g"],
    "wrapped": [],
    "cursor": [1, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 9
  }
}
```

```vt-vector
{
  "id": "wrap-one-row",
  "rows": 1,
  "cols": 3,
  "steps": [{"feed_hex":"61626364"}],
  "expect": {
    "lines": ["d"],
    "wrapped": [],
    "cursor": [0, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 4
  }
}
```

```vt-vector
{
  "id": "resize-floor-two-columns",
  "rows": 2,
  "cols": 1,
  "steps": [{"feed_hex":"e4b8adcc8161"}],
  "expect": {
    "lines": ["中́", "a"],
    "wrapped": [0],
    "cursor": [1, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 6,
    "cells": [
      {"row":0,"col":0,"contents":"中́","wide":true,"continuation":false,"fg":"default","bg":"default","faint":false}
    ]
  }
}
```

```vt-vector
{
  "id": "resize-same-size",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"616263646566"}, {"resize":[2,4]}],
  "expect": {
    "lines": ["abcd", "ef"],
    "wrapped": [0],
    "cursor": [1, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 7
  }
}
```

```vt-vector
{
  "id": "resize-shrink-rows",
  "rows": 4,
  "cols": 4,
  "steps": [{"feed_hex":"610d0a620d0a630d0a64"}, {"resize":[2,4]}],
  "expect": {
    "lines": ["c", "d"],
    "wrapped": [],
    "cursor": [1, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 11
  }
}
```

```vt-vector
{
  "id": "resize-shrink-rows-cursor-top",
  "rows": 4,
  "cols": 4,
  "steps": [{"feed_hex":"610d0a620d0a630d0a641b5b313b3148"}, {"resize":[2,4]}],
  "expect": {
    "lines": ["a", "b"],
    "wrapped": [],
    "cursor": [0, 0],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 17
  }
}
```

```vt-vector
{
  "id": "resize-grow-rows-pulls-scrollback",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"610d0a620d0a630d0a64"}, {"resize":[4,4]}],
  "expect": {
    "lines": ["", "", "c", "d"],
    "wrapped": [],
    "cursor": [3, 1],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 11
  }
}
```

```vt-vector
{
  "id": "resize-grow-alternate",
  "rows": 2,
  "cols": 4,
  "steps": [{"feed_hex":"1b5b3f3130343968610d0a620d0a63"}, {"resize":[4,4]}],
  "expect": {
    "lines": ["b", "c", "", ""],
    "wrapped": [],
    "cursor": [1, 1],
    "alternate_screen": true,
    "bracketed_paste": false,
    "screen_seq": 16
  }
}
```

```vt-vector
{
  "id": "resize-cols",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"61626364650d0a1b5b333b31486162e4b8ad"}, {"resize":[3,3]}],
  "expect": {
    "lines": ["abc", "e", "ab"],
    "wrapped": [],
    "cursor": [2, 2],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 19
  }
}
```

```vt-vector
{
  "id": "resize-wider-clears-wrap",
  "rows": 3,
  "cols": 4,
  "steps": [{"feed_hex":"6162636465666768"}, {"resize":[3,6]}],
  "expect": {
    "lines": ["abcd", "efgh", ""],
    "wrapped": [],
    "cursor": [1, 4],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 9
  }
}
```

```vt-vector
{
  "id": "observe-granularity",
  "rows": 3,
  "cols": 6,
  "steps": [{"feed_hex":"61620d0a63641b5b313b3148e4b8ad"}, {"resize":[3,8]}, {"feed_hex":"78"}],
  "observations": [2, 3, 4, 6, 7, 15, 17],
  "expect": {
    "lines": ["中x", "cd", ""],
    "wrapped": [],
    "cursor": [0, 3],
    "alternate_screen": false,
    "bracketed_paste": false,
    "screen_seq": 17
  }
}
```

### 9.3 Detection conformance

Read one UTF-8 file `assets/conformance/screens/<backend>.json` per registered backend. Each file is a closed top-level object with `backend` equal to its filename stem, `screens` mapping nonblank screen IDs to native recordings, and `citations` mapping subjects to nonempty arrays of unique nonblank screen IDs from the same file. Reject wrong backend identities, duplicate object keys at any depth, duplicate screen IDs across files, unknown subjects, dangling references and cross-backend references. Validate every screen, including uncited screens. Preserve separately captured scenarios even when their cells match.

Derive admissible and required subjects from the declared behavior in §6.9 independently of the files. Require every subject that applies in the following table, and validate each cited screen against its subject's behavior and measurement obligations.

| Subject | Obligation |
|---|---|
| `detection` | Required for a backend with detection coverage. Cite native interaction evidence. |
| `composer` | Required for a backend with composer verification. Cite measured editor layouts with empty or nonempty editor evidence. A draft can qualify through composer-text extraction even when its raw observation is `unknown`. |
| `director_pty` | Required for a backend with Director PTY delivery. Cite the independent Director editor and measurement evidence below. |
| `submission/<operation>` | Required for each supported member operation. Cite that operation's framing, fit and submission evidence below. |
| `notification/member` | Required for Member inbox delivery. Cite the Member's native notification boundary on tmux and herdr. |
| `notification/director` | Required for Director inbox delivery. Cite the Director's native notification boundary on tmux and herdr. |
| `answer/<answer_rule_id>` | Required for each declared answer. Cite the matching request, choice and applicable stage gates. |
| `rule/<rule_id>` | Required for each permission continuation, optional for other declared rules. Cite matching rule evidence. |

#### Fixture shape

A fixture is a closed object with these fields. Optional fields accept their declared types when present.

| Field | Requirement |
|---|---|
| `native_version` | Required capture-version string in canonical SemVer (§6.9 Native version probe). Replay uses the named backend's behavior regardless of capture version. |
| `rows`, `cols` | Required positive 16-bit dimensions. |
| `screen_seq` | Required unsigned 64-bit capture sequence. |
| `alternate_screen`, `cursor_row`, `cursor_col` | Required. Accept a boolean and in-range coordinates (`0 ≤ cursor_row < rows`, `0 ≤ cursor_col ≤ cols`) or three explicit nulls for a cursor-free fixture. Column `cols` represents pending wrap. |
| `multiplexer` | Required as `herdr` for a cursor-free fixture and absent otherwise. |
| `painted_cols` | Optional positive 16-bit width at most `cols`. Use `cols` when absent. |
| `lines` | Required array of exactly `rows` strings in viewport order. Preserve trailing spaces. |
| `masked_rows` | Required array of `{"row":N,"reason":"reviewed_privacy"}` objects. Each row index is unique, zero-based, in bounds and has an empty line. Keep cited regions unmasked as defined below. |
| `cell_backgrounds` | Optional array of runs `{"row":N,"start_col":C,"end_col":E,"bg":COLOUR}`. Each run applies a non-default colour, either `{"kind":"indexed","index":I}` or `{"kind":"rgb","r":R,"g":G,"b":B}`, with integer components in 0–255. An absent array leaves default backgrounds. |
| `cell_styles` | Optional array of runs with required `row,start_col,end_col,faint,foreground` and optional `bold,inverse`. The three flags are booleans and omitted flags default to false. `foreground` is `COLOUR` or null for default. Each run supplies at least one non-default attribute. An absent array leaves default styles. |
| `composer_evidence` | Optional nonempty array of measurement records (below). |
| `notification_evidence` | Optional object with `role`, `multiplexer`, `kind` and `literal`. Notification subjects cite this independent evidence. |
| `expected_observation` | Required oracle object of §6.9 Fixture replay and expected observation. |

Preserve every row in a cited permission request, answer or continuation region, including blank rows between its bounds. For detection of a question without a managed answer, the evidence consists of its positive matchers, bounds and captured fields. Private explanatory prose between these anchors may be masked when it supplies none of that evidence. For editor citations, preserve the editable rows used for inspection or text extraction. A masked status row beyond the closing border contributes no evidence to the literal. Keep the original masks during replay.

Each style or background run covers one unmasked row and columns `start_col ≤ col < end_col`, with `0 ≤ start_col < end_col ≤ painted_cols`. Runs within each array are disjoint. Background and style runs can overlap across arrays. Keep painted padding, including styled blank cells after the last nonblank cell. Replaying a wide scalar sets its continuation to default attributes (§6.9 Screen model facts).

#### Replay oracle

Replay every fixture by the byte feeds in §6.9 Fixture replay and expected observation. Compare each applicable detector result to `expected_observation`, including the Director and member locator paths, composer text and answer focus. A pre-submit case drives the operation and source with the measured prefix and body chunks, preserving their boundary when checking line-count placeholders. Apply evidence on each source whose metadata requirements it satisfies. Check each answer's cited request and continuation stages against its declared rule, action and focus or screen gate. Report the first differing key as specified in §6.9 Fixture replay and expected observation.

Replay the Director editor independently of the capture version. Exercise registration separately with a supported native version and a current screen that fails editor verification. Confirm that delivery remains unbound. Remove one required answer subject while retaining all recordings and verify that validation identifies the missing subject.

#### Composer measurements

`composer_evidence` is an optional screen field: a nonempty array of explicit native measurement records. Each record requires `operation` (`prompt` or `exec`), `multiplexer` (`tmux` or `herdr`) and one `kind` from the table below. Provenance validation rejects unknown fields or values and duplicate `(operation,multiplexer,kind)` records on one screen. Use the captured screen and the record fields to validate the measurement.

| Kind | Additional required fields | Evidence |
|---|---|---|
| `framing` | `literal_framing` | The operation's selected measured framing |
| `plain_limit` | `plain_literal_limit`, including explicit `null` | The measured plain boundary, conservative tested cap or maximum plain success |
| `post_submit` | None | A verified empty composer after submission |
| `unsubmitted_literal` | `expected_literal` | A retained literal distinguishable from an empty composer |
| `geometry` | `text_columns`, `visible_text_rows`, `text_rows` | The composer's text columns `T`, native window `V₀` and text rows at the screen's size (§ Composer geometry and fit) |
| `geometry_hold` | `expected_eligibility`, `hold:geometry` or `composer_empty` | A screen too small for the shortest notification |

Provenance validation recomputes a `geometry` record's `T` and `V₀` from the effective geometry of the screen's selected `composer_text` rule and the screen's `rows` and `cols`, and requires equality. On a pre-submit screen, `text_rows` equals the extracted text rows; when the literal fits it lies in `R(expected_literal) − wrap_slack_rows ..= R(expected_literal)`, and when the region is scrolled and not clipped it equals `V₀`; a scrolled screen of a rule with `scroll_marker` shows the marker. A `geometry_hold` screen classifies with its `expected_eligibility`; for `composer_empty`, message selection yields `composer_too_small` for every message. A `geometry_hold` screen carries no `geometry` or `unsubmitted_literal` record. An unreadable partial screen shows a typed literal whose region the selected rule cannot extract; its `geometry` record also carries `rule_id`, the `composer_text` rule it is fitted against, and `typed_literal`, the typed literal, and the screen carries no `unsubmitted_literal` record. Provenance requires `R(typed_literal) > V₀`, `text_rows` equal to `V₀`, and a comparison of `typed_literal` against the screen that extracts no text. Every fixture that observation verifies empty selects exactly one `composer_text` rule.

A *typeable* cell is a captured size and state at which the empty composer verifies and the shortest single body fits, below `min_rows`×`min_columns` included. The prompt plan cites, on each multiplexer, fixtures at that multiplexer's sizes, idle and working; the exec plan types into the same composer and cites no matrix:

| Multiplexer | Sizes |
|---|---|
| tmux | 9×80, 9×120, 12×80, 12×120, `min_rows`×`min_columns`, 5×40 and 2×10 |
| herdr | 9×80, 9×120, 12×80, 12×120 and the smallest size a rendered client split reaches |

Classify a matrix cell using required rows `R(expected_literal)` separately from visible `text_rows`. Match each measurement to its prompt operation, multiplexer, dimensions and scenario. Each typeable cell cites an `empty` editor with `geometry` and the following pre-submit evidence with `geometry` and `unsubmitted_literal`.

| Scenario | Required evidence |
|---|---|
| `one` | One required row and one visible text row. |
| `v0` | A wrapped literal with exactly `V₀` required rows. Required when `V₀` exceeds one. |
| `partial` | More than `V₀` required rows or an unreadable partial screen as defined above. |

The OpenCode 2.3.2 recordings on tmux at 4×40 and 5×40 and on herdr at 3×39 and 4×39 show one extra editable row relative to the fit budget. For these measurements only, use `V₀ + 1` as the boundary for the `v0` and `partial` scenarios. Both show `V₀ + 1` text rows. At 5×40 the fit budget is two rows, the `v0` literal requires three and the `partial` literal requires four. Keep the original `V₀` for live delivery and for checking the recorded geometry.

Every other cell has one empty `hold` screen with `geometry_hold`. A missing citation fails with `composer geometry for <backend> requires measured fixtures on <multiplexer>`. Accept a herdr primary-screen fixture one column narrower than its axis size. Geometry fixtures use `<backend>-<version>-composer-geometry-<state>-<kind>-<mux>-<rows>x<cols>-<n>`, where `<state>` is `idle` or `working` and `<kind>` names the screen.

Validate each `post_submit` claim against unmasked empty-editor evidence before counting it for either role. A verified idle editor or native suggestion qualifies. When whole-editor admission holds on a historical capture, require a matching raw idle or suggestion rule over the unmasked input region. This evidence establishes the recorded post-submit state only. Live admission still requires the full checks in §6.9.

The unstyled Codex 0.167.0 post-submit recordings preserve the suggestion through their text and layout. Require the alternate screen, the exact line `› Ask Codex to do anything` with the cursor at column 2, a blank row on each side, a masked status row and a final `← for agents · ? for shortcuts` footer with the warning count and `f2 to view`. The suggestion, both blank rows and the footer must be unmasked.

A *pre-submit fixture* is a screen with an `unsubmitted_literal` record: the literal is typed and the submit key is not. `expected_literal` is the exact literal written before the screen was captured, including the operation prefix such as `! `, as a JSON string; fixture literals are synthetic measurement text. The object `{"repeat": "<unit>", "count": N, "prefix": "<text>"}` stands for a long literal: `prefix` followed by `unit` repeated `count` times. Provenance validation rejects an `unsubmitted_literal` record without `expected_literal`, an `expected_literal` on a `framing`, `plain_limit` or `post_submit` record, a malformed repeat object, and a pre-submit fixture whose composer region (the rows its `composer_text` rule bounds, § Composer-text extraction) overlaps a masked row. Every pre-submit fixture's extracted composer text matches its `expected_literal` under § Composer-text extraction.

Per operation plan, the operation's citation subject supplies a one-row, a wrapped and a maximum-length pre-submit fixture, the last at the plan's plain limit or at the 4000-scalar inline limit when the limit is null; a `bracketed_paste` plan also cites one paste fixture.

Each executable operation's cited fixtures cover `framing`, `plain_limit`, `post_submit` and `unsubmitted_literal` on both multiplexers. Framing and limit records must equal that operation's declared `literal_framing` and `plain_literal_limit`. The geometry matrix applies to the prompt plan. A fixture can carry several records when its capture establishes each claim.

The `director_pty` subject cites a one-row prompt pre-submit fixture, a wrapped prompt pre-submit fixture, and a prompt pre-submit fixture at its `plain_limit` on each multiplexer. For a null limit require a 4000-scalar literal in the limit fixture. Each cited prompt framing record agrees with the Director framing. A bracketed Director plan also cites bracketed prompt framing and post-submit evidence on each multiplexer.

#### Notification boundary evidence

Each notification citation names a screen whose `notification_evidence.role` is `member` or `director` as indicated by its subject. Set `multiplexer` to `tmux` or `herdr` and preserve the viewport geometry and unmasked editable rows. Use the deployed recipient plan's native framing and record exact literal text. The measurement boundary is 512 Unicode scalars or the recipient plan's lower native plain limit. Use ASCII measurement text when the native limit is measured in bytes.

For each role and multiplexer, cite one `kind: "single"` screen at the boundary and the complete result of measuring a single-form notification one scalar above it. A split result cites one `kind: "part"` screen per numbered literal. Replay each literal in the role's native editor and check that the complete visible text matches `literal` and fits the role's limits. Every part preserves the same envelope and its canonical final ` [i/n]`. Concatenating the payloads in index order yields a reconstructed single form exactly one scalar above the boundary. A hold result cites one `kind: "hold"` screen of the verified empty editor, with `literal` set to the attempted single form. Replay verifies that neither it nor a first part carrying one scalar fits. The submission and Director plan citations retain their independent measurement boundaries.

Every bundled executable composer plan declares measured `literal_framing` and `plain_literal_limit` (§ Executable native plans) and empty-composer observation. Its fixture citations establish framing, plain boundaries, post-submit verification and retained unsubmitted literals for each operation independently.
