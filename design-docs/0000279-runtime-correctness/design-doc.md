# Runtime correctness across input, lifecycle and CLI failures

**Status**: Approved
**Progress**: 12/12 tasks complete
**Last Updated**: 2026-12-26

## Overview

Keep what CAFleet reports consistent with the requests it accepted, the bytes it can prove it wrote and the processes it owns. Close gaps where a late return, a changed screen, a failed cleanup or a malformed response can lose work or authorize the wrong action.

## Background

At `7322ca01`, isolated checks with local databases and fake terminals demonstrated the following boundaries. The injected pauses establish an ordering, with no estimate of its frequency.

| Check | Observed outcome |
|---|---|
| Deferred reservation | Pausing 300 ms after commit under a 200 ms deadline failed the request. The same key then returned a queued receipt while the runner held zero queue entries. |
| Pending creation | The same timing after registration returned `DeadlineExceeded` before preparation. A second connection saw one active member. |
| Manual input | After `ESC [ 200 ~` and draft bytes without a closing marker, manual input was pending and the ordinary drain returned `Quiescent`. The check ended before submission. |
| Ready cancellation | Explicit reconciliation produced no immediate event. The shutdown query selected the same input as an unpublished `zero_bytes` result. The check ended before notification. |

The other failure paths below follow from source inspection. In particular, a storage test expects a reconciled deferred short write to replay as zero bytes without a cause. That expectation conflicts with first-result reporting. End-to-end notification loss, mixed typing, incorrect native answers and unintended process actions remain conditional risks.

## Success Criteria

- [x] Expired creation leaves no unlaunched active member after successful rollback. Each newly committed deferred reservation under a live owner reaches the FIFO exactly once, through timeout and same-key retry.
- [x] The CLI accepts a valid queued acknowledgment after dispatch advances. Cancellation and reconciliation produce the specified event and inbox counts, stages and causes through repeated recovery.
- [x] Generated input waits for manual paste completion and supported screen evidence. A Director relay reads no keys after it observes child exit.
- [x] Contended storage cannot postpone TERM or the child cutoff. Completion requires verified cleanup and durable terminal evidence for a started child. Ambiguous lock failures leave recovery retryable.
- [x] Creation output cannot retain the layout lock. Deletion, diagnostics and capture preserve committed outcomes under signal, stream and multiplexer failures.
- [x] Recovery commands select the original database. Invalid paths, identities and health frames confer no authority. Failed OpenCode activation reports the actual recovery outcome and spares newer goals.

---

## Specification

Keep the public commands, JSON shapes, database schema and version guard, control protocol, authorization checks and existing time and capacity limits. A schema change requires separate approval. Preserve operation keys and digests in storage and keep queued literals in memory only. Each fix includes the corresponding contract edits in `SPEC.md` and regression evidence at the affected §9 levels. Rust paths below are relative to `src/` unless qualified.

### Committed work across deadlines

`src/db.rs` checks the deadline again after the operation returns. Keep that behavior for callers. In the following operations, capture the typed transaction result immediately after successful commit inside the guarded closure, before the outer deadline check can discard it. Resolve that result on return, including a restoration error. Keep the original error and attach any cleanup failure. A deadline alone establishes neither commit nor rollback.

| Boundary | Required handoff |
|---|---|
| `lifecycle::register_pending_run` → `create_registered` | Transfer a committed `PendingRegistration` to an armed `PendingGuard` before propagating any error. Recheck the creation deadline before preparation. On expiry skip preparation and spawn, invoke the existing bounded rollback with the actual run and no pane, mark startup failed and deregister the pending member. Preserve allocated IDs and window ordinal history. Surface a rollback failure with the original timeout and run identity. |
| `InputCoordinator` deferred admission | On `InputReservation::Inserted` retain the literal and receipt at the FIFO tail before answering or reporting timeout. `Existing` returns the matching receipt without adding another entry. |
| `requeue_immediate_zero` | Under exclusive zero-byte proof, keep the pending payload and cache ownership until a committed return to `ready` or a new deferred reservation hands it to the FIFO front. Clear unused selection metadata on requeue. Retire the old permit once. |
| `receipt_received` reconciliation | Apply a committed settlement to the retained record and remove its queued entry before returning even a late error. An uncommitted cancellation leaves the entry intact. |

**Ambiguous first reservation.** A failed insert may supply no input ID. If commit is uncertain, keep the original literal, intended FIFO position, deferred reason and immutable request identity in one pending slot within the unresolved-input limit. Hold later automatic input and coalesce same-key retries against this slot only after matching kind and digest. Reject conflicting reuse. Once the original transaction has ended, use a fresh read transaction to revalidate database, run and owner and look up `(run_id, operation_key)`. Clip the initial check to the remaining command budget. At expiry return the original failure with run, key and any known input ID and inspection command. Continue only read-side resolution on the 100 ms bookkeeping timer with at most one second per check, clipped to shutdown.

| Lookup outcome | Action |
|---|---|
| Matching deferred `ready` receipt with the expected kind, digest, defer reason and no selection | Bind its ID and hand the original literal to the reserved position exactly once. Release the barrier. Only a fresh eligible queue turn may write. |
| Confirmed absence in the fresh snapshot after transaction completion | Discard the pending payload and release the barrier. The request failed with zero bytes. A new client request needs its own valid budget. |
| Evidence still unavailable | Retain the slot and barrier, report the pending lookup and retry on the timer. Expiry never authorizes an insert. During shutdown resolve within the storage cutoff, settling any confirmed queue entry as stopped. On unresolved shutdown report incomplete cleanup and leave any durable receipt for fenced recovery. |
| Conflict or lost ownership | Fence input and surface the identity error. Transfer lost-owner work to recovery without replay. |

For transitions with an existing receipt, compare its exact source and destination under the same ownership checks. Complete a matching destination once. Retry an unchanged source only with valid authority and budget. Preserve unresolved attempts for reconciliation. Never recreate a literal from a retry.

In `input_client::validate_reply_against_durable`, validate queue acceptance as a snapshot. Require the same database, run, placement, owner, key, kind, digest and input ID, a valid deferred pair, `queued` with stage `zero_bytes`, and the original defer reason in both the reply and its queued delivery with null method. Accept a validated later `in_progress`, `accepted`, `uncertain` or `settled` row as well as `ready`. Compare against the original queued projection. Preserve the returned acknowledgment and leave current status to `input show`. Keep other reply checks and pane-lock reacquisition rules intact.

### First delivery result and current disposition

Use one decision in `src/broker/runtime/inputs.rs` and `events.rs` for live result construction, persistence after a writer delay, shutdown and both recovery branches. Validate the receipt first. Preserve an existing event and message byte for byte, deduplicate by run and input, and retain the existing inbox versus archive rules. The following table is ordered.

| Durable evidence | First result when missing |
|---|---|
| Recorded `stop_cause` on an immediate or deferred attempt, including after settlement | `uncertain` with original method, reason and cause. Use the actual retained or queued transition stage when known, otherwise `unknown`. |
| Other immediate input, or a deferred input still `ready` | None. |
| Deferred `settled/not_submitted`, null method and null delivery reason, with explicit reconciliation evidence | A cancelled ready entry stays silent for its lifetime. Require the expected ready state and writer exclusion at cancellation. |
| Deferred `settled/not_submitted`, null method and a recorded automatic cancellation reason | `not_submitted`, `zero_bytes`, original reason, null cause. This includes `runner_stopped` and fenced `runner_lost`. |
| Deferred accepted or settled submitted without a recorded stop | `submitted`, stage `submitted`, recorded selection. |
| Remaining attempted deferred input with no recorded stop | Preserve uncertainty for unresolved or abandoned attempts with null cause. For a reconciled `not_submitted` with a selected method, keep that disposition and selection. Use `unknown` without stage evidence. |

**Settlement after acceptance.** Preserve the existing disposition choices. Before changing a deferred `accepted` receipt to `not_submitted` or `abandoned_uncertain`, require its first submitted result to be durable. If pending, let the controller and writer advance in normal sequence while the runner defers the reconciliation reply within its original five-second deadline. Hold no SQL transaction across turns. Never allocate a competing sequence in the receipt handler. On expiry, rejection or a fenced writer, fail reconciliation with the input identity and leave the accepted row intact for retry or recovery.

In `settle_input_in_transaction` revalidate the pinned source and confirm the matching committed `input_delivery_result` in the settlement transaction before that CAS. Require the run and input IDs, submitted status and stage, unchanged method and reason and null cause. The same evidence lets `published_delivery` validate the original submitted event after either disposition, requiring a settled deferred receipt with that selection, reconciliation evidence and no stop cause. Keep the event and message unchanged. Settlement as submitted already preserves the result and needs no wait.

Use the stored fields directly before projecting display reasons such as `method_unrecorded`. Reject inconsistent combinations. Preserve the operator's disposition and evidence in `input show` independently of the first result in `event show`. Validate stored events against their original published fields without rewriting historical results. A disposition alone supplies no zero-byte proof. Enqueue committed results before `runner_exited`. A duplicate transition may consume its existing archive slot but creates no second notification.

### Human input and screen evidence

- In `runtime/transport.rs`, require `!manual_input_pending()` before installing a quiescent proof for ordinary input. Preserve the reply-prefix blocker, the existing standalone Escape redraw rule and bounded manual forwarding. An open human paste stays pending across reads and prefix expiry. Recheck at proof consumption in the shared observation validation used by `InputGuard::begin_write`, including fallback Escape and profile literals. Preserve permission pointer checks, preview priority, deadlines, generation invalidation and mandatory cleanup of a generated paste already opened. Re-evaluate editor and interaction eligibility after the human closing marker.
- In `runtime/director.rs`, switch `Relay::serve` to output-only transport as soon as either exit check succeeds. Drain remaining child output and flush the display through EOF or the existing 250 ms cutoff. Skip outer input reads, queued key writes, preview advancement and resize forwarding. Preserve the native exit status and terminal restoration.
- In `coding_agent/opencode.rs`, require `screen.painted_cols >= 36` for both compact Shell permission and compact rejection continuation matching. Keep all structural, focus and episode checks. A narrower repaint supplies no compact answer authority. Regular layouts retain their own rules.
- In `coding_agent/geometry.rs`, consume every leading ASCII space as a cell on each hard line before applying word wrapping to the remaining text. Count all-space lines and indentation crossing a row boundary. Preserve first-row margins, carried separators at soft wraps, scalar widths, collapse and slack. A literal exceeding the available rows follows the existing size hold.

### Shutdown and recovery evidence

Use one absolute shutdown clock in `runtime/service.rs` and `lifecycle.rs` for natural exit, requested shutdown, loop failure and unwind.

1. At the first trigger pin the clock, close admission and revoke programmatic writes in memory. Retain the actual native status and outstanding input evidence. Set the writer cutoff and signal verified survivors with TERM before degraded-status writes, receipt settlement or result queries. Move early work from `observe_exit` into this common sequence.
2. Keep PTY draining and exit polling runnable through the 2 s child boundary. At that boundary signal verified survivors with KILL, reap and close the master. End display flushing by 3 s. Separate detecting exit from publishing it. In particular, `LiveShutdown::send_exit` must wait for stopped-input bookkeeping. Perform potentially blocking bookkeeping after child and display work or in bounded, nonblocking turns that yield to both cutoffs. Clip every connection wait, reap loop, transaction and writer retry to the next applicable boundary.
3. Finish the input fence, record any degraded status, publish missing results, then hand the observed exit to the controller once. Stop event storage by 4 s. On failure preserve outstanding work for recovery, record unsaved gaps and report incomplete cleanup. Always restore the terminal and release ownership. Preserve the native code or signal independently of the cleanup result.
4. Keep `writer.rs` rejection events at the original sequence. A successful replacement of `runner_exited` can leave a nonterminal run even with an empty mailbox. In the owner-validated cleanup transaction require the matching durable exit event, native cause and `exited` row with matching end and code fields for a started child before marking complete. On mismatch retain the rejection and diagnostic, return incomplete and leave recovery eligible. Never synthesize an exit from a rejection. A failed transaction or expired budget cannot acknowledge completion.

In `artifacts.rs` and `recovery.rs`, give recovery a typed lock outcome. A held lock defers as `live_or_unreachable`. A verified acquired lock takes normal fenced takeover with descendant checks. Only confirmed absence of the recorded directory or lock, or a verified device/inode mismatch, permits the §6.9 database-only branch. Establish that fact at the checked path operation after database and recorded path validation. Propagate deadline, database, permission, unsafe-file and other I/O errors with cleanup pending. Preserve the dead non-creator owner, unavailable health, placement and identity requirements. Recheck path evidence and the pinned snapshot before the takeover CAS. On change defer and retry from a fresh snapshot. Leave mismatched artifacts untouched.

### Pane lifecycle and command output

| Boundary | Contract |
|---|---|
| Creation in `cli/member.rs` | Scope the layout guard and termination deferral through matching `started` and descriptor cleanup, or completed compensation. Release the lock before restoring signals, then read the response snapshot and emit output outside the span. A later output error leaves the started member registered. |
| Deletion in `pane_lock.rs` | Begin deferral before the first pane lock acquisition, retain it through revalidation, layout work and registry finalization, and release guards before restoring signals on all paths. Retain sorted distinct locks. On a changed snapshot release obsolete locks and wait up to 50 ms within the same five-second budget before reloading. Preserve the separate layout wait and pending-member rules. |
| Fleet deletion in `cli/fleet.rs` | For a revalidated set containing concrete non-Director members, resolve and check the recorded multiplexer executable before the first shutdown or recovery. Pin that host for closes. A missing executable leaves runners, panes and rows untouched. Preserve registry-only cleanup when no pane needs closing and existing partial-success reporting after a real close. |
| Compensation in `multiplexer/mod.rs` | Distinguish close failure from successful close followed by failed or expired restoration. Restore the recorded window only after close succeeds. Carry restoration diagnostics to stderr alongside the original failure without repeating a close or claiming an open pane. |
| Capture | After the existing positive `i64` check, widen the fetch depth to `u64` before adding 1,000. Pass its decimal magnitude to both backends with the existing tmux minus sign. Bound slicing by available content. Flush text and JSON explicitly through `cli::output_result`, preserving exact bytes, successful broken-pipe handling and other output errors. |

Keep the native version probe at its §6.3 validation step. Capture its warning text there in a slot owned by the outer command. Return the guarded operation's result to that caller on success and on every later failure, including prompt validation and compensation. After releasing both guards, write the warning once with fallible stderr output before printing the result or propagating the error for display. Preserve warning text, ordering relative to the command result and the primary exit status. Update §6.3 to distinguish warning creation from output.

Route recovery hints through the same shell-word encoding as `cli::setup::recovery_hint`. Pass the invocation's original explicit database selector to unreadable-window deletion guidance, queued prompt/exec output and post-reply lock errors. Append ` --database-url SHELL_WORD` to the suggested command after its arguments. Preserve implicit-default output and structured keys. Test spaces and single quotes with overlapping IDs in two databases.

In `runtime/diagnostics.rs`, sanitize once under the §6.9 512-byte rule, merge and bound the diagnostic before echo. Preserve the 32-entry aggregation, dropped counts and terminal suppression of preview diagnostics. Move echo outside mailbox and diagnostic locks. Use one bounded, nonblocking handoff to a fallible stderr writer with no blocking join on the shutdown path. Cap queued echoes at 32, retain the stored record on saturation or write failure, and avoid recursive logging. Preserve the existing prefix and ordering of delivered lines. In CLI error and cleanup paths, including `main.rs` and fleet deletion, use fallible writes outside critical sections and retain the primary status if stderr fails.

Route the final `runtime/service.rs` shutdown diagnostic loop through the same nonblocking handoff, including failures of the final cleanup transaction after the diagnostic buffer has drained. Retain those failures in the incomplete outcome and shutdown reply. The runner thread must never acquire the echo worker's stderr lock, wait for queue capacity or repeat the failed storage transaction to log its own failure. The echo worker owns no run lock, PTY or database handle. Release ownership and exit within the original budget even with a full stderr pipe.

### Configuration, records and control replies

- `config::home_dir` requires a nonempty absolute UTF-8 path using the existing environment validation errors. Validate it before derived paths or setup writes, including setup with a custom database. Preserve explicit database selection for operations independent of HOME.
- In `broker/fleets.rs` and `broker/mod.rs`, decode required committed Director IDs and placement multiplexer and coding-agent names through typed fallible readers. Distinguish the transient null Director during registration from invalid committed data. Return a field-specific stored-value error before using invalid identities.
- In herdr discovery, only an unmatched socket selects `default`. A matched session requires a nonblank string name. Require nonblank workspace, tab and pane IDs from `pane current`, and compare the returned pane ID with the requested one before binding or recording a Director. Preserve genuine pane absence.
- In `runtime/control.rs`, check the §6.9 health result keys `identity,runner,child,output_seq,observation,message_delivery` before deserializing, including required presence of nullable fields. Apply the declared nested shapes and current identity, child and delivery checks. Report malformed shapes, types and enums as `invalid runner health response` without interpolating wire values. Preserve distinct identity failures. A failed probe supplies no input authority and keeps the existing `member show` failed-probe presentation.
- In `assets.rs`, require the canonical executable path to round-trip exactly through UTF-8 and the single-line `cafleet.executable` format before replacement. Reject embedded CR/LF, lossy encoding or whitespace changed by either reader. Preserve the existing record on validation failure. Write the path plus LF and require doctor and the OpenCode plugin to resolve the identical executable. Keep the established authorization order and valid installation format.

### OpenCode goal activation

In `assets/extensions/opencode/cafleet.ts`, handle set and resume within the existing per-session serialization. Cover the active storage write with incremented continuation count, instruction installation and first synthetic enqueue with the same error handler. Keep generation allocation monotonic and remember inbox IDs only after acknowledgment.

On failure reread storage and attempt a new-generation pause only for the same active generation. Preserve its objective and written counters. Leave absent, superseded or inactive records alone. Keep the original failure primary, report recovery failures separately and report persisted status after the attempt, including an active goal if pause failed or unknown status if the read failed. An instruction failure can follow a successful pause write. Respect that paused generation on the next event. Preserve first-touch retries, event-handler recovery and native authorization. The per-server chain provides no cross-server atomic compare-and-swap guarantee.

Preserve the §6.7 context rule for continuation messages after the last assistant turn. While inactive, filter all such continuations. After resume, resolve generation from the remembered inbox ID first and then `cafleetGoalGeneration` metadata. Filter a known mismatched generation and retain the current one. A lost acknowledgment leaves no ID mapping. If metadata is also absent, the generation is unknown and the active goal keeps the message. This compatibility rule cannot distinguish that item from a current continuation.

---

## Verification on 2026-12-26

The independent runtime check passed 55 targeted cases. The combined workspace run passed 601 CLI and runtime tests, 17 terminal tests and 3 doctests. The evidence producers also ran the ignored command drivers. `mise //:typecheck`, `mise //:lint` and `mise //docs:build` passed.

| Boundary | Observed result |
|---|---|
| Registration, input and events | A second SQLite connection confirmed rollback after an expired creation. Queue tests preserved admission order across uncertain commit and retry. Writer and recovery tests preserved the first result and inbox identity. |
| PTY and shutdown | The live relay left pending keys unread after process exit. A held SQLite writer did not defer the process-group cutoff. Rejected exit writes and changed locks left recovery incomplete. Rust and Lean matched 89 ordered terminal vectors and 792 unique screen IDs. |
| Commands and agents | Blocked output released the layout lock, including after startup. Invalid HOME produced an error before database creation. Installed OpenCode plugin scenarios covered failed activation, recovery and supersession. A supported Codex Director failed live editor verification and the fleet list remained empty. Registration succeeded after recognition. |
| Native release | Clean Darwin arm64 builds with and without the conformance inputs produced identical binaries. Both setup runs matched the independently initialized 29-object catalog and 29 installed files after normalizing invocation paths. The compiler dependency lists and binaries excluded the recording and vector inputs. Cargo ran offline in the host sandbox. |

## Implementation

Extend existing fixtures for each distinct failure. Pair each behavioral change with its specification edit and a failing regression first. Use controlled boundaries and clocks for ordering, reserving real time for OS guarantees.

### Step 1: Retain committed work

- [x] Exercise a deadline crossing just after commit and a pre-commit failure in the lifecycle fixture. Guard registration and assert from a second connection that rollback ended the run and member without preparation or spawn. Cover a rollback failure. <!-- completed: 2026-12-26T17:54 -->
- [x] Implement the input handoffs and queued reply validation. Force a missing reservation ID, then test confirmed absence, delayed visibility of a commit and unavailable storage through expiry. Verify barrier release or retention, no post-expiry insert and exact child bytes. Exercise both requeue branches, late cancellation, same-key retry, changed digest and dispatch between reply and reread. Compare FIFO order and receipt IDs. <!-- completed: 2026-12-26T18:14 -->

### Step 2: Publish first outcomes consistently

- [x] Centralize result selection and replace the short-write test expectation. Delay persistence across reconciliation, then check live, shutdown and repeated retained-path and missing-path recovery for silent ready cancellation, automatic cancellation and stopped attempts. Race both conflicting dispositions against an accepted deferred submission with a delayed writer. Verify expiry leaves acceptance intact and successful settlement preserves a readable submitted event. Compare event and inbox rows, archive state, stages, causes and independent receipt evidence. <!-- completed: 2026-12-26T18:14 -->

### Step 3: Protect manual input and native decisions

- [x] Gate drain and write authority on manual input and add output-only Director draining. Extend transport and runner scenarios with split paste markers, expired prefixes, stale proofs, fallback and profile writes, and a complete paste followed by a draft. Assert forwarded bytes and zero premature generated bytes. Exercise a Director child exit with a surviving PTY holder and pending keys. <!-- completed: 2026-12-26T18:14 -->
- [x] Enforce both compact width gates and correct word fit. Test painted widths 35 and 36 independently of padded columns, and indented initial and later lines exactly at and one row over the limit. Replay all §9.2 vectors and §9.3 recorded screens, measurements and citations. <!-- completed: 2026-12-26T18:14 -->

### Step 4: Bound shutdown and verify recovery

- [x] Separate shutdown gating, signaling, bookkeeping and publication. Hold a SQLite writer across the child cutoff, exercise normal exit and failure, and verify real process-group signals, PTY drain, terminal restoration, deadlines and result-before-exit ordering when storage succeeds. <!-- completed: 2026-12-26T18:14 -->
- [x] Require durable exit evidence and distinguish missing artifacts from lock errors. Inject exit rejection and lock acquisition failures. Check cleanup acknowledgment and committed rows for held, absent, replaced and inaccessible locks, changed ownership and database errors. Verify a later recovery completes exactly once with the required evidence. <!-- completed: 2026-12-26T18:14 -->

### Step 5: Preserve command outcomes and identity

- [x] Correct creation and deletion spans, preflight and compensation. Use real lock contention, signals and blocked stdout plus stand-in multiplexers to check release order, bounded retries, missing executable, no-close deletion and restoration diagnostics. Fail the version probe with blocked stderr on both successful creation and later validation failure. Verify lock and signal release before unblocking stderr, then warning order and exit status. <!-- completed: 2026-12-26T18:25 -->
- [x] Isolate stderr and correct capture and database hints. Fail the final cleanup transaction with stderr full and the echo worker blocked. Verify incomplete outcome, bounded exit and run-lock release. Test closed streams, health responsiveness, failing final flush without a newline, maximal capture argv and shell round trips. Compare text, JSON, exit status and durable effects. <!-- completed: 2026-12-26T18:14 -->
- [x] Validate HOME, stored identities, herdr replies, health frames and executable records. Check malformed and valid neighbors, including explicit nulls, non-UTF-8 paths and trailing spaces. Assert unchanged targets, bounded errors and absence of unauthorized side effects. <!-- completed: 2026-12-26T18:14 -->

### Step 6: Recover goal activation and verify the release

- [x] Apply generation-bound recovery to OpenCode activation. Extend the installed-plugin harness in `src/assets.rs` for set and resume failures before and after storage, instruction failure, lost enqueue acknowledgment, supersession and failed pause. Check persisted state and the next event. After a lost acknowledgment, test both an older generation in metadata and absent metadata with no ID mapping. Verify both are filtered while paused and only the unidentified item survives resume. <!-- completed: 2026-12-26T18:14 -->
- [x] Reconcile `SPEC.md` §§6–9 and affected operator guidance in `docs/docs/concepts/`, especially `members.md`, `storage.md` and `coding-agents.md`. Run `mise //:test`, `mise //:typecheck`, `mise //:lint` and `mise //docs:build`. Record applicable §9 command, runtime, OS and release evidence. Run `mise //:build` with and without screen fixtures in isolated trees, verify recordings are absent from release dependencies and binaries, and confirm that a supported Director version stays unbound after failed live editor verification. <!-- completed: 2026-12-26T19:38 -->
