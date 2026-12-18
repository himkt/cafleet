# Optional PTY for the Director

**Status**: Complete
**Progress**: 7/7 tasks complete
**Last Updated**: 2026-12-18

## Overview

`cafleet launch -- <agent>` opens a native interactive coding-agent session in a CAFleet-owned PTY, so one writer can order user input and automatic previews against the same terminal state, even after the last member exits. Bound Directors and verified members submit stable marked input independently of inbox consumption. The user can register a fleet on demand with `cafleet fleet create`. A Director launched directly uses `cafleet message poll`, and both launch paths use tmux or herdr for placement and member operations.

## Success Criteria

- [x] Each supported native client starts under tmux and herdr before fleet creation, registers a fleet from its interactive shell and receives a preview. On both multiplexers, Codex receives the recorded report after the last member exits and the Director clears a draft. A Director self-send stays poll-only.
- [x] Concurrent creates, registration rollback, database replacement, PID reuse and two Directors using the same backend cannot bind a wrapper to the wrong fleet or database. Successful fleet deletion lets the same wrapper create a fresh fleet.
- [x] Recorded PTY writes show human input taking priority at each write boundary. In both roles, one second of stable marked input permits Enter even after a poll or a delay beyond 120 seconds. An unmarked draft, dialog, split paste, known partial payload or ambiguous editor receives zero keys. A retained marker after Enter cannot trigger a second accepted key.
- [x] Confirmed full previews complete once. Shorter and uncertain previews remain pollable. A manual marker can trigger Enter without changing any message or explicit input receipt.
- [x] After normal Director exit, members remain active and the Director inbox remains accessible through manual poll. The relay preserves the native exit status. Session tests verify that detaching a wrapper preserves pending messages.

## Specification

### Launch and registration

Use `cafleet launch [--database-url URL] -- <agent> [<native-args>...]` with the existing database selector. Require an interactive outer terminal and a verified concrete tmux or herdr pane before taking terminal ownership. Use the launch directory and the operator's native configuration and permission policy. Resolve the backend executable directly, parse the initial grammar below, and construct native argv without a shell.

| Agent | Native argv and accepted arguments after the agent name |
| --- | --- |
| Claude Code | `claude` followed by optional `--model MODEL` and an optional resume selector (`--continue` or `--resume SESSION_ID`). |
| Codex | `codex --no-daemon` followed by optional `--model MODEL`, or `codex --no-daemon resume (--last \| SESSION_ID)` followed by optional `--model MODEL`. Use `--no-daemon` on both paths so native tool calls stay in the session-local ancestry (SPEC §6.7). |
| OpenCode | `opencode mini --standalone` followed by optional `--model PROVIDER/MODEL` and an optional resume selector (`--continue` or `--session SESSION_ID`). Use the native default agent and installed CAFleet goal plugin. |

Each named option appears at most once. `--model`, `--resume` and `--session` take one nonempty token that does not start with a hyphen. The other listed options take zero values. Accept long, separate-token forms only. For Codex resume, require `resume` first, then either `--last` or one nonempty session ID that does not start with a hyphen, then the optional model pair. Accept Claude and OpenCode listed options in either order. A positional prompt, unknown option, conflicting resume selectors or mode-changing argument exits 2 before terminal takeover. Test bare, model-only and resume launches for each backend, and rejection of Claude `--print`, Codex `exec` and `--remote`, and OpenCode `--prompt` and `--server`.

For a non-default database, use the same URL at setup, launch, registration and poll. For example, in a tmux or herdr shell, initialize with `cafleet setup --database-url sqlite:////tmp/director-example.db`, then launch with `cafleet launch --database-url sqlite:////tmp/director-example.db -- codex`. When a fleet is needed, ask the native agent to run `cafleet fleet create --name example --coding-agent codex --database-url sqlite:////tmp/director-example.db` through its regular command tool. Use the returned Director member ID for manual polling from that tool or another shell. If the returned ID is 42, run `cafleet message poll 42 --json --database-url sqlite:////tmp/director-example.db`.

Reuse the Unix PTY, raw-terminal guard, child process identity, resize propagation and bounded relay from the ordinary runner. The wrapper owns the PTY master, relays terminal input and replies, and forwards native output byte-for-byte while parsing it locally. Native dialogs, trust, approvals, goals and session history remain under the native client. The wrapper exposes neither an ordinary member run nor an input control socket.

Store launch discovery in the selected SQLite database. Pin the wrapper executable device and inode at launch as `executable_identity`. Add `director_sessions` with `session_id` (random 128-bit primary key), `runner_pid` and `runner_started_at` (the existing process-generation identity, unique as a pair), nullable `native_pid` and `native_started_at` (both present or both absent), `coding_agent`, `mux_backend`, `mux_server`, `mux_session`, `mux_window_id`, `mux_pane_id`, and nullable unique `fleet_id` referencing `fleets`. Use the existing process and placement field types. Store `database_identity` as the existing runtime identity JSON containing the canonical path, device, inode and instance ID, captured when opening the selected file and checked against the live file thereafter. Publish the unbound row before native spawn and record the native generation immediately after spawn. A missing native generation means the launch is starting. A dead runner or replaced process generation is ineligible even when its row persists.

Walk process ancestry for every `fleet create`, including explicit placement. Read kernel argument vectors with original token boundaries (NUL-delimited process argv on Linux and the equivalent kernel argv on macOS), and use the running executable's kernel identity instead of looking up its name on PATH. A candidate is an ancestor with CAFleet's executable identity or with `cafleet` as its executable or argv program basename. Parse its args with CAFleet's own global-option grammar to identify `launch`. A matching `launch` from a different binary, an unparseable candidate, or any unreadable ancestry that prevents proving the route fails before naming or writing. A complete walk with exactly one verified wrapper takes the wrapped route. Multiple wrappers fail before naming or writing. A complete walk with no wrapper takes the existing ordinary route, including the shared-server refusal when no explicit pane is supplied and the existing explicit pane/server route for bare Codex. Test discovery with a database URL containing spaces and refusal with a second CAFleet binary on PATH.

On the wrapped route, require any matching Codex app-server ancestor to be at or below the recorded native child on the verified chain to the wrapper. This identifies a session-local process even when the argv matches the shared-server signature. A match outside that chain fails with the shared-server diagnostic. Resolve the registry row by the wrapper's verified process generation, require the recorded native generation on the same chain, and compare the selected database's identity to the launch's stored identity before any window naming or binding. A copied file with the same instance ID fails this comparison. Wait up to one second for initial publication of the native generation. A missing row, bad identity, mismatched backend or mismatched explicit placement fails on this route and names the launch/database or placement to check. The CLI uses its existing database and process-table access under the installed host policy, including the existing Codex `cafleet` rule. Discovery requires neither new socket permissions nor inherited environment tokens.

Use the existing fleet-create transaction to insert the fleet, root member and placement and set `director_sessions.fleet_id` by compare-and-set from NULL. Revalidate the process generations, concrete pane context, backend and pinned database before commit. An already bound launch reports the existing fleet and Director IDs before changing window naming. A concurrent loser sees that same binding. A rollback leaves the launch unbound and retains the current diagnostic for an external rename that may have landed. If commit returns an ambiguous outcome, reread the binding by launch ID in the pinned database before any retry. With unreadable state, report the uncertainty and direct the operator to check `fleet list` with the selected database. The wrapper only starts delivery for a committed binding whose fleet root and placement match the launch. Recheck this tuple during delivery. A wrapper can create a new fleet after its own fleet is deleted. Restarting a native session in a new wrapper creates a new launch identity and supports a fresh fleet.

### Preview staging

A bound Director checks its inbox every 250 ms. Ordinary members retain their own sweep cadence, FIFO priority and run ownership. Each selects the oldest pending, unnotified message by `(created_at, message_id)`, excluding self-sends. Only the recipient's runner writes to its child PTY. Polling consumes inbox rows. It cannot remove text already in a native editor.

Replace the mux-specific profile capability with `director_pty`. Each entry names the exact verified native versions, frontend, composer locator, supported turn states, minimum geometry, framing, literal limit, submit bytes and confirmation rules backed by direct PTY fixtures. Probe the resolved executable's version once under a bounded deadline before spawn. Select the matching version and frontend. Ordinary members use their verified composer profile. Use the owned terminal parser for geometry, cursor, paste mode and styles. Preserve the measured Director framing (bracketed paste for Codex, plain for Claude and OpenCode). Require mode 2004 throughout an automatic bracketed write and before submit on a profile that requires it. Unvalidated Director configurations use manual poll. Ordinary member fallback without a verified composer keeps its existing protocol and runs no marker monitor.

For both verified paths, require a freshly verified empty editor and select the first fitting form from SPEC §6.5. Under the pane input lock, **commit** the `preview_typings` reservation against the live recipient, placement and pending head before the first byte. An uncertain commit permits no write. Resolve it by reading the pinned database. Release a proven zero-byte reservation for a later sweep. Limit payload writing to five seconds from reservation.

**Write boundary.** For each payload chunk and each submit attempt, take the pane lock nonblockingly, perform the bounded drain (SPEC §6.9) and recheck the editor and interaction gates below. Begin a short SQLite immediate transaction with zero busy wait. Verify the live binding or run owner, selected database identity, placement and shutdown state. For payload bytes also require the same reservation and pending head. Inside the fence, consume the single-use drain proof, checking keyboard and pointer generations, output, resize and fresh nonblocking readiness of both input sources. New activity or invalid proof cancels the write. Otherwise make one nonblocking write. End the transaction and release the lock before waiting or processing new activity. A failed commit after a write cannot undo PTY bytes. Preserve the actual byte result. Input arriving after the final check can still race the syscall.

A poll before the first byte prevents typing. After a complete payload, the monitor below owns the submit key. If authorization changes mid-payload, human input arrives, or a positive short write occurs, stop the payload. On interruption after any accepted bytes, block automatic submission for this editor until release. Close only a known open bracketed frame using bounded cleanup before forwarding queued input, even after poll. Failed framing recovery stops the relay with an explicit terminal error and restores the outer terminal.

### Automatic submission of marked input

Run one monitor in the existing event loop of each bound Director and ordinary member with a verified composer. Use the input coordinator's PTY writer for all preview submit keys. The monitor runs even when the inbox is empty, the sender has exited or a poll has consumed the message. It sends only the profile's Enter sequence. It never inserts text, clears a draft, sends Escape or answers a dialog.

**Reserved prefix.** Match the exact, case-sensitive ASCII prefix `[cafleet #` at offset zero of the active chat editor's logical text. Strip only profile-defined prompt decorations and join soft wraps. Preserve user whitespace and hard newlines. Require a proven start and fully visible editor, without clipping, scroll ambiguity or collapsed text. Ignore transcript, tool output, suggestions and other controls.

| Active editor | Result after the quiet interval |
| --- | --- |
| `[cafleet #42 from #9] …` or `[cafleet #42]` | Submit, including after poll. |
| `[cafleet #example` | Submit even when typed or pasted manually. The suffix is opaque. |
| `> [cafleet #42]`, leading whitespace before the marker or different case | Leave the draft alone. |

The entire marked draft can be sent, including user edits. To quote a preview, put ordinary text or a quote marker before it. Explain the reservation in the launch and member guides. A matching prefix grants no authority to consume a message, act on a purported event or bypass host permissions.

**One draft at a time.** From the first positive payload byte, block all later automatic text insertion into that PTY. Keep the intended literal and write progress in the editor state until release, independently of the inbox record. A poll drops the accounting association and preserves this rendering check. An empty frame persisting from before the write proves nothing. Wait for the draft to render. While an automatic literal is still rendering, suppress Enter on a known strict prefix of that literal, even if visible for a second. A deliberate human edit ends this rendering check and the reserved-prefix rule applies to the edited text. Keep interrupted payloads and explicit operation text under manual control.

Release the editor after a verified post-submit transition that clears it (SPEC §6.9 submission proof), or after an observed nonempty draft is followed by two verified empty observations at least 50 ms apart without an intervening unknown or draft. Require fresh output for the transition. A dialog hiding the editor supplies no release evidence. If nothing ever renders, report the hold. The operator can type and clear an unmarked draft to establish the transition. Start each binding disarmed until a verified empty editor is seen. Fleet deletion, owner loss and shutdown revoke authority and discard timers.

**Observation and arbitration.**

1. Inspect on editor or input changes and at least once per second. Start a one-second quiet interval on the first eligible observation using the injected monotonic clock. Require the same logical text, editor, cursor and geometry on a fresh observation at or after that interval. Reset the timer on edits, keyboard or pointer activity, resize, observation gaps or loss of eligibility. Unrelated transcript repaints can continue.
2. Require a supported chat state, stable geometry, healthy observation, no candidate or open interaction and a quiescent transport. Give manual input priority. Track bracketed paste through the entire closing delimiter, including split delimiters and pauses. Hold during payload writes, framing cleanup, active explicit input, permission answers, submit verification or a stopped member FIFO. Keep prompt, exec and permission writes under their own receipt protocol and exclude their drafts from the monitor through release. A FIFO head waiting for an empty editor yields to submission of a marked draft already present.
3. Repeat all checks at the write boundary. A busy lock or unavailable storage defers the check. Enter requires a live recipient, with no dependency on message row, sender, exact payload match or expiry. Wait for eligibility without a late-submission timeout.
4. Allow at most two submit write calls per draft. Retry only after the writer proves zero bytes accepted and a fresh one-second quiet interval passes. Any accepted byte, unknown outcome or exhausted budget suppresses further automatic Enter until editor release. A retained newline, edits, dialogs, resizes, redraws and poll do not replenish the budget.
5. Apply the same suppression to manual submit keys, even before a staged draft renders. Extend the transport classifier to recognize the profile's submit sequence across actual manual reads, excluding terminal replies and bytes inside a paste. Hold while a sequence is incomplete. A manual submit outside a tracked draft follows ordinary relay behavior.

### Message accounting

Keep one in-memory record of the original binding, message ID, typing count, form and literal. Preserve it through delayed rendering and holds, even beyond 120 seconds. Only a live, unedited, exact match immediately before an automatic Enter can establish attribution. Allow the full two seconds after a complete key for the profile's post-submit proof, clipped by shutdown. Manual intervention during verification vetoes confirmation. Apply these outcomes to the original message only.

| Outcome | Settlement |
| --- | --- |
| Confirmed full preview | Set `notified_at` and complete the message atomically. |
| Confirmed shorter preview | Set only `notified_at`. The recipient polls for the body. |
| Poll already consumed the message | Preserve status, completion timestamp and notification stamp. Release accounting only. |
| Interrupted payload with possible effect, lost attribution, manual clear, exhausted key attempts or missing proof | Set only `notified_at` to end automatic typing. Leave the message pending for poll. |
| Marked text without a record | Leave every message and receipt untouched. |

Check the owner, recipient, message ID, typing count, pending status and null stamp in the settlement transaction. A concurrent poll wins over a late stamp. Retry unavailable settlement without replaying input. Hold the next sweep until settlement and editor release. A surviving verified runner discovering a counted preview without a live attempt after recovery treats it as possibly written and stamps it for poll. Lost Directors remain poll-only.

For an uncertain member preview publish the existing `input_delivery_result` once after its pending stamp commits, deduplicated by run and message. Use the observed stage and SPEC §6.9 stop cause. Poll-consumed and unassociated drafts emit no delivery event. Keep preview recovery under `runner_lost`, member stall reporting and explicit input receipts unchanged. Director outcomes use diagnostics only. Report holds and exhausted key budgets with a bounded reason and attempt count, without editor text.

Remove `preview_parked_until`, preview parking, competing submit paths and the second typing of an uncertain verified preview. Preserve deadlines for other input operations. Deduplicate full previews and poll results by message ID. Recover pending bodies with `cafleet message poll <recipient-id> --json` using the selected database.

### Detach and removal

On successful `fleet delete`, clear its binding in the same transaction as the fleet state change. Continue the native UI so the user can create again. Existing fleet deletion owns member teardown and retains the Director pane. A failed deletion leaves the binding governed by the last committed fleet state.

On child exit, outer EOF, hangup or handled termination, fence preview writes first, settle only outcomes already proved within the existing shutdown budget, then drain output, reap owned process generations and restore terminal settings. Propagate the native exit code or signal-derived status on native exit. Best-effort removal of the launch row leaves fleet and inbox records intact. Forced wrapper death closes the owned PTY and makes the stored generation stale. It may leave terminal settings requiring the outer shell's `stty sane`. Operator recovery uses the existing fleet IDs, `message poll --json`, and explicit member and fleet operations. A fresh wrapper receives automatic previews only for a fleet it creates.

### Diagnostics and compatibility

Publish the latest sample with a conditional, best-effort update to the active session row at most once per second, using the existing bounded diagnostic write path. Store `observed_at` in UTC, nullable `rows` and `columns` as a pair, nullable `min_rows` and `min_columns` as a pair copied from the profile selected at launch, `delivery_state` (`ready`, `held` or `unavailable`), a closed-enum `reason`, `submit_attempts` (integer 0–2) and nullable `message_id`. Retain the latest uncertainty or abandonment as a single separate record with timestamp, reason and message ID until the binding clears. Store no body or terminal dump. Publication failure leaves the terminal relay live.

For each active fleet, `doctor` reads that row without mux capture and checks process generation and freshness. `fleet.<id>.director.delivery` reports `ok` for a live `ready` sample, `info` for manual poll mode or a normal composer hold, and `warn` for a live session with unavailable delivery or a missing or stale sample. Treat a sample older than five seconds or dated in the future as stale. A missing binding or dead generation reports manual poll mode even if a prior sample remains. `fleet.<id>.director.geometry` reports `ok` or `warn` against the published minima only when fresh dimensions and minima are available. A live bound launch without those data reports geometry as `info` unavailable. Test a launch with no profile match and replacement of the installed backend after launch. The live launch reports against its original sampled profile while a new launch selects against the new executable. Preserve the existing text and JSON doctor row format.

Allocate a distinct CAFleet SQLite `application_id` for this schema and keep the existing package version check. Apply the compatibility check before any CLI fleet mutation or runner preview write. Initialize an empty database with the new binary and keep a previous-format database with its compatible binary. Validate rejection in both directions even when both binaries have the same package version.

Remove the member-owned Director sweep, its mux capture and input path, and its diagnostic reporting through ordinary members. Keep multiplexer placement, layout and ordinary member operations. Update live documentation and skills to describe wrapped delivery and manual poll.

## Implementation

### Step 1: Launch the native Director

- [x] Add the CLI and interactive launch policy, and build the foreground PTY relay with resize, input priority, output and shutdown parity. <!-- completed: 2026-12-18T10:03 -->

### Step 2: Bind a fleet

- [x] Add the launch registry, compatibility identity, ancestry verification and atomic create/delete integration. Test incompatible schemas in both directions, concurrent creation, ambiguous commit, explicit placement, copied databases, same-path replacement, stale generations and restart. <!-- completed: 2026-12-18T10:03 -->

### Step 3: Stage and settle previews

- [x] Adapt profile selection, `handle_preview`, `record_uncertain` and the broker’s `PreviewStamp` conditions for recipient-owned staging and settlement. In the runner harness cover poll before writing, mid-payload and after staging, attribution loss, storage contention, crash recovery, paste cleanup, mode loss and shutdown. <!-- completed: 2026-12-18T10:03 -->

### Step 4: Share marker submission across both roles

- [x] Implement the monitor in the input coordinator and event loop. Replace preview parking and remove competing preview submit paths. Use TestClock and recorded child bytes for prefix boundaries, manual quotes, edits, delayed renders, queued and uncertain explicit input, handoff, dialogs, split pastes, final-check races, partial keys, zero-byte retries and a retained newline. Assert row states alongside key counts. <!-- completed: 2026-12-18T10:03 -->
- [x] In each role, delay rendering past 120 seconds. Poll after staging, queue another message, render a strict prefix for two seconds, then reveal the whole draft. Assert no mixed payloads, one Enter, unchanged poll timestamps and the second payload only after release. Repeat without poll for full and short forms. Split a manual Enter across reads where supported and contrast it with a pasted newline. <!-- completed: 2026-12-18T10:03 -->

### Step 5: Switch delivery and documentation

- [x] Remove the mux-based Director sweep and its profile and diagnostic contracts, publish wrapper status through doctor, and update SPEC, README, user docs, contribution probes and bundled skills to match. <!-- completed: 2026-12-18T10:03 -->

### Step 6: Verify native behavior

- [x] Run the repository tests, lint, formatting, release build and documentation build. Install the release in isolation and verify registration and delivery for each supported client under tmux and herdr. Use Codex to exercise resume, last-member removal, self-sends, shorter previews, polling after staging in both roles, dialog dismissal and normal exit. Record client versions, terminal sizes and message IDs. <!-- completed: 2026-12-18T10:24 -->

## Verification record

On 2026-12-18 the implementation passed the Rust test suite with four test threads, Clippy, formatting, the release build and the documentation build. The relay test starts native Unix programs in real PTYs and checks output and exit status. The delivery tests use recorded writes, controlled rendering, a monotonic test clock and isolated SQLite files. They cover delayed rendering after poll, strict prefixes, retained drafts, self-sends, blocked writes, storage contention and member teardown. Independent reviews covered the PTY and editor, member delivery, session discovery and diagnostics.

The current schema rejects the previous application ID at the same package version. The previous source requires that exact previous ID, which excludes the new schema. A previous binary was not executed.

### Isolated client probes on 2026-12-18

The release binary and its assets ran under a temporary home with dedicated SQLite files, a private tmux 3.8 socket and a separate herdr 0.9.5 session. The clients used a loopback server returning fixed model responses. All registrations below used the native client's interactive shell command. The checks exercised real terminal rendering, PTY input, process ancestry and SQLite settlement. Model-selected tools and production account policies remain outside this probe.

| Director | tmux | herdr |
|---|---|---|
| Codex 0.177.3 | Resumed with `resume --last`. At 129×46, event #36 completed. After deleting the last member and clearing the draft at 260×46, report #38 and exit event #39 completed. | At 115×43, event #37 completed. After deleting the last member and clearing the draft at 234×45, report #40 and exit event #41 completed. |
| Claude Code 2.1.337 | At 129×45, two consecutive reports #26 and #27 completed. | At 115×43, reports #28 and #29 completed. |
| OpenCode Mini 2.4.5 | At 129×45, report #15 completed. | At 114×43, report #17 completed. |

Each listed report had one typing and a notification stamp. The Claude checks reproduced an inverse-video block cursor counted as trailing draft text. The Codex checks reproduced JSON line breaks after punctuation counted as hard newlines. Both cases have regression tests and passed on a fresh installation of the corrected build.

On both multiplexers, Codex accepted marked input after poll in the member (#6, #7) and Director (#10, #11) roles, preserving the poll's completion and null notification stamp. The 4,001-character messages #12 and #13 displayed pointers and remained pollable. Self-send #3 had zero typings. After normal Director exit, the members remained active and #18 and #19 arrived through manual poll. A single tmux launch created fleet 10 after fleet 9 was deleted.

The Codex model picker held #44 on tmux and #45 on herdr with zero typings. Dismissing it with Escape exposed a wait for the rest of a possible terminal sequence. After the fix, a standalone Escape followed by a child redraw and expiry of the terminal reply window allowed both reports to complete once. Longer partial paste and submit sequences continued to hold.

The initial temporary home made the default member socket path exceed the macOS limit. The probes used an explicit database URL with a shorter parent directory for member creation. The final suite passed 1,559 tests with 11 ignored. The isolated fleets and terminal servers were shut down.

### Scope of verification

Step 6 uses isolated native clients for registration and delivery across all client and multiplexer combinations. Extended scenarios use Codex and automated PTY tests. The probes did not exercise model-selected commands under production account policies, a bare Director with live members, or the full resume, hangup and forced termination matrix for every client.
