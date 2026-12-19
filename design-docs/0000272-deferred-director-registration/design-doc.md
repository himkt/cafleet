# Register Directors from a Running PTY Relay

**Status**: In Progress
**Progress**: 6/6 tasks complete
**Last Updated**: 2026-12-19

## Overview

In [issue #743](https://github.com/himkt/cafleet/issues/743), `cafleet launch -- claude --resume` skips creating a Director session row because the argument allowlist expects bare `claude`. `fleet create` interprets the missing row as a database mismatch even when both commands select the same file. Make `launch` a generic PTY relay and let `fleet create --coding-agent AGENT` verify and register the running session in place.

## Success Criteria

- [x] A live Claude Code session can create a fleet and receive a preview from both `cafleet launch -- claude` and `cafleet launch -- claude --resume`. The resumed conversation keeps its PTY child, receives a complete preview and submits it exactly once.
- [x] An unregistered launch forwards every argument after the command and preserves the child's exit status. It opens no fleet database, queries no multiplexer and runs no native version probe, including when an explicit launch database is missing or the command has a familiar backend name.
- [x] Registration verifies a live caller and child, pane ownership, database identity, requested backend, interactive frontend and supported version. A failed check reports the condition and leaves the conversation running with no new fleet, Director or session row.
- [x] Only a committed binding and current verified chat permit automatic text or Enter. Noninteractive runs and shared-server callers without verified ownership cannot register. Concurrent requests across databases can produce at most one active binding per relay, and deleting the fleet releases that relay for another registration.
- [x] The CLI contract, user guide and bundled skills describe the same launch and registration behavior. Regression coverage includes the current supported Codex and OpenCode Director frontends.

---

## Specification

### Launch and registration channel

Keep the existing `launch [--database-url URL] -- COMMAND [ARG...]` and `fleet create --name NAME --coding-agent AGENT [--json]` interfaces and their native argument and output contracts. Remove `director_candidate` and the pre-spawn Director attachment. Every launch uses the same terminal relay. Preserve executable resolution, nested-launch checks, terminal setup and restoration, input and output forwarding, resize handling and child exit behavior. Retain the launch's raw database selector, working directory and environment for use by registration.

Give each relay a registration-only Unix socket at `/tmp/cafleet-director-<effective-uid>/<relay-pid>.sock`. Use the system temporary directory at this fixed path on Linux and macOS so the client can derive the endpoint even if the agent filters its environment. Validate the per-user directory as a directory owned by the effective UID with mode `0700` and reject symlinks. Validate socket ownership and type before connecting or replacing a stale entry. A relay may replace its PID's leftover socket only after determining there is no live peer. Normal exit removes its own socket. Socket creation failure reports that registration is unavailable and leaves the terminal relay usable.

Route `fleet create` ahead of generic CLI database opening. The CLI requires a complete ancestry walk and exactly one live ancestor running `cafleet launch` with the same CAFleet executable identity. Check for an unowned shared-server ancestor before issuing a multiplexer command. Derive the socket from the verified ancestor PID, check the peer UID and PID against the verified relay and recheck the relay generation. The relay obtains the caller UID and PID from the socket, verifies the caller's CAFleet executable and its ancestry, and checks that the chain passes through the actual direct PTY child PID and start identity it captured on spawn. Use kernel peer credentials on both Linux and macOS and reject missing or unverifiable credentials. A session-local tool worker below that child is eligible for further checks. A detached shared server cannot establish that relationship.

Use one request and one reply per connection. Prefix each UTF-8 JSON payload with a four-byte unsigned big-endian byte length from 1 through 65,536.

| Frame | Fields |
|---|---|
| Request | `version: 1`, `name: string`, `coding_agent: string`, `database_identity` in the runtime identity shape, `deadline_monotonic_ns: u64` |
| Success | `version: 1`, `status: "created"`, `fleet_id`, `created_at`, `director` in the existing create-output shape |
| Refusal | `version: 1`, `status: "refused"`, `error: string`, `diagnostics: string[]` |

The CLI supplies the fleet name from the request and applies the existing text and JSON formats. Reject malformed or oversized requests before naming. Encode and size-check success before commit, so oversized placement metadata causes a definite rollback. Preserve the error category and recovery advice in refusals and truncate variable diagnostics at character boundaries to fit. Reuse private-socket validation and bounded I/O where applicable.

Replace unbounded discovery and the separate five-second naming budget with one five-second registration deadline. The CLI starts it after argument parsing, before ancestry discovery and database opening. Send its absolute deadline as nanoseconds on the same host's `CLOCK_MONOTONIC` clock. Bound the initial socket read to five seconds from accept, then reject an expired request or one claiming more than five seconds remaining. Use the transmitted deadline for the rest of the operation. Charge ancestry reads, socket I/O, pane lookup and naming, the frontend snapshot, and SQLite open, busy waits and transaction work to the same deadline. Cap the version probe at three seconds or the remaining time, whichever is shorter.

Check expiry before each blocking operation and again immediately before `COMMIT` after the final validations. If the deadline has passed, refuse the request and roll back any open transaction. An applied rename still gets the naming-attempt diagnostic. A timeout or disconnect after sending a complete request without receiving a definitive reply leaves the caller uncertain. Inspect `fleet list` in the selected database before retrying. Reconcile any commit already in progress under the recovery rules below. A repeated registration reports the active fleet and Director IDs.

### Registration evidence

1. Verify ownership of the launch's pane using the relay's inherited multiplexer environment and live process ancestry. Resolve its server and full pane context using the existing tmux and herdr verification. Check that the pane process is also an ancestor of the registering caller and that the host and caller can establish a common PID namespace. Fail with the specific missing or mismatched pane evidence.
2. Each process selects its explicit database URL or its own normal default and resolves relative paths against its own working directory. The CLI opens its selected existing database and sends the canonical path, device, inode and instance ID it reads. The relay opens only its own selected existing database, compares all four fields, and uses that connection for registration. The peer's canonical path is comparison data. Match the identity of the open file and the current selected path again before commit and when activating delivery. An identity refusal names both canonical selections and the mismatch. This catches identical relative URL strings resolved from different directories and replacement of a selected database while registration is pending.
3. Require the direct PTY child to be the requested native frontend. Read its executable from the kernel and match its file identity against the installed native executable resolved for the requested backend in the launch environment. Absolute paths and symlinks qualify by the same identity check, as does a shim that `exec`s the native binary in the original child generation. A launcher that remains the direct child while the agent runs below it fails. Pin the probe to the verified executable and recheck its identity across the probe and before commit. Use the existing `--version` probe and select the exact version from the bundled `director_pty` capability. Check the repository's supported packaged entry points against this rule.
4. Require positive interactive evidence before registering. Define a registration-only classifier in the coding-agent detector, selected by the exact frontend and version of the bundled `director_pty` capability. Keep its fixture-backed busy frame rules separate from `director_pty.rule_ids`, which select composer rules for delivery. The relay provides a current snapshot after parsing pending PTY output, together with parser health. Service registration control even when parser health is degraded, and give the worker an explicit parser-health refusal in that case. Accept an interactive composer frame or a frontend-specific busy frame from the same verified child. The tool invoking `fleet create` can leave the frontend busy, and that frame supplies registration evidence only. A picker, generic output or an unknown frame fails verification with guidance to enter the supported interactive frontend and retry. For Codex and OpenCode, also prove session-local tool execution through the direct child. Keep `--no-daemon` and `mini --standalone` as native launch examples. Select a frontend from observed evidence without parsing native options. Pin idle and busy evidence to exact-version live fixtures, include confusable unsupported frames, and refuse ambiguous evidence.

### Commit, activation and recovery

The relay admits one registration request at a time and one active binding across all databases. Run the blocking probe, multiplexer and SQLite work in a bounded registration worker while the main loop relays the same PTY. Keep PTY writes on the relay loop. Hold the registration slot while a request is in flight, a binding is active or the worker's outcome cannot be reconciled.

After verification, reuse `broker::register_fleet` and the existing window naming and placement checks. In its transaction, insert one `director_sessions` record with both live process generations, CAFleet executable and database identity, backend and verified pane tuple, bound to the new fleet ID. Keep the existing schema and its ability to read historical nullable child pairs. Commit the session, fleet, root Director and placement together. Recheck process generations, executable identities, database identity and pane ownership before naming. Add a fallible pre-commit hook to `broker::register_fleet` after the Director and placement inserts and success-response encoding, immediately before `COMMIT`, and repeat those checks there. A refusal rolls back all rows. A rename already applied remains subject to the existing naming-attempt diagnostics. Keep the child and conversation running after a refusal.

Transfer the verified session, exact capability and database connection to the relay after commit. The relay switches the connection to zero SQLite busy wait and reads back the committed fleet, Director and placement before installing delivery. Use the database as the source of truth even if the requester disconnected. If SQLite reports an uncertain commit, reconcile by the relay generation and intended session in the same database before accepting another request or enabling any input. A confirmed rollback frees the slot, a confirmed binding activates delivery under the same checks, and an unreadable result holds the slot while the relay retries readback. On child exit or relay shutdown, cancel pending work at its next checkpoint and complete bounded cleanup. A commit that won the race with shutdown remains durable. Remove its session row alongside normal exit cleanup and preserve the fleet and messages.

Reuse the existing recipient delivery path. Revalidate the committed session and placement under the delivery transaction, including before staging text and before automatic Enter, and require a fresh verified chat editor. Hold input when storage is unavailable, the terminal parser is degraded, a binding is uncertain, or the verified child identity changes. Cancel staged input on confirmed binding loss. On fleet deletion, verify that the session is unbound, clear delivery state and remove its detached row before accepting another registration. Use generation-matched cleanup so a stale request cannot remove another relay's session.

---

## Implementation

### Step 1: Update the contracts

- [x] Update `SPEC.md` first, including launch, registration discovery, database selection, refusal diagnostics and the `director_sessions` lifecycle. Align the Director user and contributor guides and the bundled CLI and Director skills, including the Claude resume flow and recovery in the live session. <!-- completed: 2026-12-19T17:49 -->

### Step 2: Add the registration channel to the generic relay

- [x] Replace launch classification and pre-spawn attachment with a registration-only endpoint, live peer and ancestry checks, and bounded request handling. Route `fleet create` through that channel before database dispatch while preserving its CLI output and exit behavior. <!-- completed: 2026-12-19T18:04 -->

### Step 3: Verify the running session

- [x] Verify the pane, database, actual executable and generation, supported version and interactive frontend in the registration worker. Add fixture-backed evidence for the busy tool-call path and exercise the verified launchers on Linux and macOS. <!-- completed: 2026-12-19T18:04 -->

### Step 4: Bind and activate after commit

- [x] Publish the complete session in the fleet transaction, activate the existing delivery path from committed state, and reconcile failures, interrupted replies, deletion, concurrent requests and child exit according to the lifecycle above. Keep `doctor` and fleet teardown compatible with the stored session records. <!-- completed: 2026-12-19T18:04 -->

### Step 5: Verify the entry points and safety gates

- [x] Add regressions for literal argv, relay-only launch with absent database and mux, endpoint discovery with a filtered environment, request and reply size boundaries, verification refusals including degraded parsing, identical relative URLs in different directories, and database replacement. Inject child loss and deadline expiry after naming and before commit, then check rollback and the naming diagnostic. Verify that time spent in discovery reduces the budget available to naming and commit. Cover concurrent registration, release after deletion and zero automatic writes before commit or without fresh verified chat. Run `mise //:test`, `mise //:lint` and `mise //docs:build`. <!-- completed: 2026-12-19T18:04 -->
- [x] In tmux and herdr, exercise plain and resumed Claude, session-local Codex and standalone OpenCode Mini. Register Claude during a busy tool call and verify that preview text and Enter stay held until fresh verified chat. Send a unique short message that fits the complete preview format to the resumed session, verify the preview body in the same conversation, and observe exactly one automatic submission of that message. Verify that noninteractive and unowned shared-server calls create no fleet. <!-- completed: 2026-12-19T18:06 -->
