# PTY-only message delivery

**Status**: Approved
**Progress**: 8/8 tasks complete
**Last Updated**: 2026-12-19

## Overview

Deliver broker messages through the recipient's PTY and require every Director to register from a supported `cafleet launch` session. Remove the consuming inbox command and its bookkeeping. Keep durable sends, lookup by message ID and read-only operator diagnostics.

## Success Criteria

- [x] `cafleet message --help` lists `send` and `show`. Self-sends use the same queue and preview path as other sends. `cafleet message show MESSAGE_ID --json` returns the exact stored body and current write state without modifying either. Text output keeps its existing envelope and truncation.
- [x] A verified launch can register a fleet on tmux or herdr. Direct registration and placement overrides fail before naming or registration. Unsupported or unprobeable native versions fail before a session is published or an interactive child is spawned.
- [x] New databases use the new schema identity and contain only the three PTY message states. Older databases remain intact. The roster reports send and receive activity without consumption fields.
- [x] Held or uncertain deliveries produce actionable diagnostics. Operator documentation offers a read-only way to find an unknown message ID. Installed skills teach PTY receipt and lookup by ID.

---

## Specification

### Message state and roster

Preserve `message send` arguments, validation, exact body, commit-before-output behavior and response envelope. Start every valid send as `queued`, including one whose sender and recipient are the same. The recipient's existing PTY loop handles its oldest queued row by `(created_at, message_id)`. A pending placement waits for its runner. Preserve the `body:` and `fetch:` formats and fit. The fetch notice carries `cafleet message show MESSAGE_ID --json`. The recipient supplies its `--database-url` when executing that command on a non-default database. Show retains database selection and missing-ID behavior. Its JSON includes the full body and status. Its text envelope uses the existing 200-scalar truncation.

| PTY payload write | Stored state and next action |
|---|---|
| Deferred or proven to have written zero bytes | Keep `queued` with its original timestamp and try again when eligible. |
| Complete body or fetch notice | Set `sent` with the write timestamp before arming Enter. |
| Short or uncertain | Set `uncertain` with the attempt timestamp, report the message ID and leave Enter disarmed. Exclude the row from future delivery attempts. |

Keep the shared pane lock, zero-wait transaction, owner and queued-head revalidation, paste cleanup, storage fence and editor ownership checks in SPEC's Recipient PTY delivery procedure. A held editor defers subsequent messages. Enter and editor release leave message state unchanged. `sent` records a complete PTY payload write. A crash between writing and committing can still leave the row queued, and a crash after commit can leave a sent draft unsubmitted.

Drop `completed` and replace `manual_only` with `uncertain` in the new schema and message status codec. Remove `last_consumed` from the roster query, record and JSON. The JSON field order becomes `member_id,name,kind,placement,last_sent,last_recv,idle`. Keep `last_sent` and `last_recv` as the latest respective message creation times, with self-sends counting for both. Compute `idle` from their greatest non-null value, preserving null when both are missing, existing timestamp validation, clamping and truncation. Index received activity on `(to_member_id, created_at)` in place of the recipient/status-timestamp index. Keep the queued-head index.

Advance `PRAGMA application_id` from `1128351298` to `1128351299` (`0x43414643`), updating the executable DDL and Rust guard together. Keep the existing release-version check and incompatibility error. Operators select a fresh database and run `cafleet setup`. The old file and its message states stay available for read-only investigation, with no migration, relabeling or reuse of its sessions.

### Director launch and registration

Run the existing bounded version probe on the resolved backend executable. Require the bundled `director_pty` capability for the launch frontend and exact reported version, using the catalog as the source of supported versions. A probe failure exits 1 with the backend and probe cause. A missing or incompatible capability exits 1 with the backend, reported version and guidance to select a frontend and version covered by the installed CAFleet release. Make this decision before publishing a session, preparing the relay or spawning the interactive child. Require a selected profile when constructing the Director. Keep ordinary member version handling and the concurrent native argv policy, argument parsing and forwarding intact.

`cafleet fleet create --name NAME --coding-agent AGENT [--json]` requires a verified live, unbound wrapper in the selected database and a caller descended from its published native process generation. Use only the recorded pane and server. Remove `--pane` and `--mux-server` from this command. With complete ancestry and no wrapper, exit 1 with `cafleet fleet create requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it.` Keep the specific preflight failures for incomplete ancestry, wrong database, identity or backend mismatch, an unpublished or dead child, an existing binding and a changed or unverifiable pane. These checks precede window naming.

Within the registration transaction, recheck the live unbound session before naming. Verify the name and pane context after naming, then recheck the live unbound generation in `Registration::bind` immediately before the compare-and-set. A pane or generation change during naming rolls back uncommitted rows. Keep the binding and naming-attempt diagnostics so the operator can check the binding and inspect a window whose name may have changed. Keep multiplexer pane discovery and verification for launch and doctor, with guidance to start the wrapper from the intended pane.

### Diagnostics and operator investigation

Keep doctor's read-only Director delivery and geometry checks, sample freshness threshold, held reason, message ID and last uncertain write. An absent binding or dead generation reports a warning with the reason and points to starting a supported Director and registering a new fleet after inspecting or tearing down the affected one. A liveness probe error reports its cause. A missing or stale sample tells the operator to check whether the wrapper is responsive and rerun doctor. A fresh unavailable sample reports its reason and directs the operator to resolve it, including checking database availability for a storage failure. Fresh ready and held samples retain their current meaning. Unsupported versions are diagnosed at launch.

For a retained draft, compare the entire rendered body or fetch notice against the stored message and check the native transcript for prior submission. Submit manually only when the draft is intact and still needs submission. Clear short, altered or unverifiable text. For an unseen draft, apply SPEC's marker release rule. Manual submission of a verified intact draft followed by fresh, verified empty output can release the marker. Use a fresh PTY if the draft cannot be verified and the marker remains occupied. Check prior submission before asking the sender to send a new message.

After a possible write that storage could not record, the fence holds for the lifetime of that PTY. The row can still be `queued`. For persistent `storage_unavailable` after storage recovers, record the diagnostic ID, inspect the editor and transcript, and check the stored state by ID before replacing the affected session. A replacement member has a new recipient ID, and a new Director launch registers a new fleet. Resolve the affected message explicitly after checking for prior submission.

Add **Missing replies** under **Inspection and recovery** in `docs/docs/concepts/members.md`. Put `cafleet doctor`, `cafleet message show MESSAGE_ID --json` and the following exceptional discovery example together. Use the original database and recipient ID, including `--database-url` on CAFleet commands when the file is non-default. The SQLite command takes the filesystem path, and the bounded query exposes metadata for that recipient only. The operator can then look up an identified body by ID with the CAFleet release matching that database.

```sh
sqlite3 -readonly '/tmp/director-example.db' 'SELECT message_id, from_member_id, status_state, status_timestamp FROM messages WHERE to_member_id = 42 ORDER BY created_at DESC, message_id DESC LIMIT 20;'
```

Link the Director page to the subsection. Use its published URL in installed skills. Keep SQL in operator documentation and use known-ID lookup and normal PTY delivery in routine agent instructions.

---

## Implementation

### Step 1: Update the contracts and guides

- [x] Update SPEC first, including its executable DDL, then the site, README, bundled and project-local skills, and project rules, per [Documentation Maintenance](../../.claude/rules/documentation-maintenance.md). Use and reconcile the local `update-readme` skill. Start code changes once these surfaces agree. <!-- completed: 2026-12-19T00:07 -->
- [x] Add the operator troubleshooting subsection and check its Director-page and installed-skill links. Audit live references to polling, direct registration, obsolete states and any bundled transcript fixtures that show them. Preserve historical design records. <!-- completed: 2026-12-19T00:07 -->

### Step 2: Apply the message and Director startup contracts

- [x] Remove the poll CLI, output, transaction, preset allowances and tests specific to poll. Replace the doctor hint and its tests in the same change as removing its command builder. Cover absent or dead bindings, stale samples and fresh ready, held and unavailable states in text and JSON. Update test readers to use message IDs, queued-head inspection or observed PTY writes. <!-- completed: 2026-12-19T00:19 -->
- [x] Apply the PTY states, roster and index changes, and schema identity guard. Verify self-delivery, roster activity and refusal of an old identity with the current release marker. Use a long Unicode message to check exact read-only JSON and the existing text truncation. <!-- completed: 2026-12-19T00:19 -->
- [x] Gate startup on a supported capability before session creation. Apply the executable DDL and its dependent code together, including removal of the unverified-version sample branch, reason and corresponding doctor fixture. Exercise success and pre-spawn failures while preserving native argv policy and tests. Run the Rust tests before proceeding to registration changes. <!-- completed: 2026-12-19T00:19 -->

### Step 3: Require wrapped registration

- [x] Require wrapped registration, remove both placement flags and update shared pane diagnostics. Exercise valid binding and verify that preflight refusals leave rows and window names intact. Exercise pane and generation changes during naming and verify row rollback and the naming-attempt diagnostic. Run the Rust tests after these changes. <!-- completed: 2026-12-19T00:30 -->

### Step 4: Verify the integrated workflow

- [x] Run `mise //:test`, `mise //:lint` and `mise //docs:build`. Verify help and the recipient-scoped read-only query. Drive zero-byte retry, short or uncertain writes, editor release, and storage recovery after a fenced write through the PTY harness. Confirm the fenced PTY attempts no further message writes after storage recovers. <!-- completed: 2026-12-19T00:37 -->
- [x] Isolate candidate setup, the binary, database and installed assets from the active fleet. Probe wrapped registration, held delivery, self-send and non-default-database fetch on tmux and herdr. If bundled fixture evidence changes, refresh native captures and recheck both roles for each affected backend under [Coding-agent overlay](../../.claude/rules/documentation-maintenance.md#coding-agent-overlay). Include exact-version Director probes on both multiplexers and live extension goal checks where applicable. Record dated evidence here and reconcile the verdicts in SPEC and the installed overlay before release. <!-- completed: 2026-12-19T00:39 -->

## Verification and role evaluation (2026-12-19)

The release build used a private binary, setup directories, installed assets and non-default SQLite file per run. Native clients used existing sign-in. OpenCode used its native data directory and the candidate plugin in a separate configuration directory. No installation targeted the working fleet. The candidate rejected the previous application ID with the current release marker without changing the file. The documented SQLite query returned only the latest 20 metadata rows for the selected recipient, including tied timestamps.

| Backend and role | Eligible | Evidence |
|---|---|---|
| Codex 0.177.3 Director | Yes | Native goal controls. The no-daemon frontend bound on tmux 3.8 and herdr 0.9.5. Refreshed the 12×80 and 12×120 idle and one-line herdr screens. |
| Codex 0.177.3 Member | Yes | Default `approve-for-me` on both multiplexers. Member 2 sent message 1, ran the local echo probe and returned to the editor. |
| OpenCode 2.4.5 Director | Yes | Standalone mini with `opencode-go/gpt-6-luna` on both multiplexers. The goal extension completed the live objective. Refreshed the 39×120 tmux post-turn preview. |
| OpenCode 2.4.5 Member | Yes | Default `cafleet-ask` on herdr. The runner detected separate visible requests for `/bin/echo probe-ok`. Request-bound denial interrupted the first turn. Approval on a fresh request produced `probe-ok`. |

Each Director probe refused direct registration and bound fleet 1 to Director 1 inside the wrapper. The tmux pane was 39×120 and the herdr pane layout measured 45×124. Self-send 1 stayed queued behind a draft and became sent after clearing. Message 2 carried 4,837 Unicode scalars. The editor displayed the ID-based fetch notice. Repeated JSON reads with the explicit URL preserved the complete body and state. Text output truncated after 200 scalars. The roster reported both directions of activity.

The PTY harness verified zero-byte retry, short writes, marker release and no further writes on a fenced PTY after storage recovery. Catalog replay, Rust tests, lint and documentation build passed. The backend verdicts and coverage limits in SPEC and the installed overlay remain applicable.

The OpenCode extension trial on tmux kept the original fleet available and supplied the Director ID and database URL to the goal tools. After setting and pausing a goal, `/compact` and a restart with `--continue` preserved the paused state and objective. Resuming reached `complete`, and clearing returned `null`. An earlier trial that deleted the fleet before the status call returned a missing-member diagnostic.
