# Runtime reliability and simplification

**Status**: In Progress
**Progress**: 16/16 tasks complete
**Last Updated**: 2026-12-02

## Overview

Keep deferred input, fleet registration, member launch and explicit OpenCode goal commands recoverable when display, subprocess, storage or host operations fail. Remove unnecessary work from screen sequence reads and two broker inventory paths. The deferred proposals below retain their evidence and entry gates for separate implementation decisions.

## Success Criteria

- [x] During sustained pending output, a deferred attempt stops at its original five-second deadline, releases its pane lock and reaches the correct receipt outcome for zero bytes, a possible partial write or a submit byte. The last zero-byte terminal transaction can recover with an empty FIFO. Each terminal result is published once under its existing identity.
- [x] The three post-insert fleet naming calls share one five-second budget. Injected timeouts leave no partial registration, release the SQLite writer after rollback and retain the potentially renamed window diagnostic.
- [x] Failed member launches retain the correct durable cleanup state for no launch, confirmed close, failed close and unknown pane identity. Compensation attempts at most one close of a known pane and persists bounded diagnostics without launch arguments.
- [x] A rejected explicit OpenCode goal set or resume pauses the goal in a new generation and reports the original failure. A later resume queues a current continuation. A transient first-touch restoration error can be retried. Both behaviors are covered through the shipping extension with fault-injected host I/O.
- [x] Both database recovery commands parse to the intended argv for omitted, explicit default, space-containing and apostrophe-containing database URLs.
- [x] Each of the three scalar screen-sequence sites avoids a full snapshot. Doctor Director inventory uses one ordered query, and placement occupancy uses one query without a secondary map. Existing selection, output order and corruption handling pass regression checks.

---

## Background

The Runtime, Storage and Interface audits reviewed merge commit `dd9a7fe0`. Their draft messages were 96, 104 and 100, and their final reports were 137, 132 and 136, respectively. On the unchanged audit baseline, Linux `mise //:test` passed 1,579 tests with zero failures and 11 ignored. `mise //:lint` passed Clippy and rustfmt. These results agree with the [0000255 verification record](../0000255-redundancy-reduction/design-doc.md#verification-record). The focused deadline regression ran separately with 1,590 filtered tests and failed its final assertion.

[0000254](../0000254-refactoring-backlog/design-doc.md) owns its shipped guidance, reliability and refactoring packages and its unscheduled audit register. This design reopens its backends 9 and CLI 9 entries with new evidence, uses the R1 technique at three newly located sites, and extends adjacent paths to broker 6 and R3. [0000255](../0000255-redundancy-reduction/design-doc.md) owns the shipped schema, fixture, documentation and delivery-selector consolidation and its deferred alternatives. Each structural saving here is counted against `dd9a7fe0`.

| Evidence | Finding | Disposition |
|---|---|---|
| Runtime scenario with fake clock and production input loop | A deferred attempt stayed `in_progress` at zero bytes after seven simulated seconds and 14 genuinely pending drains. | [Deferred input](#deferred-input) |
| Runtime source trace | The last head's pending terminal transaction depends on a successful drain or another FIFO entry. | [Deferred input](#deferred-input) |
| Installed CAFleet 0.37.1, fake herdr and an isolated WAL database | Delayed rename held the write transaction. A second connection read zero committed fleet rows and failed `BEGIN IMMEDIATE` until the gate opened. | [Fleet registration](#fleet-registration) |
| Storage source trace | Adapter cleanup certainty is present in stderr, and compensation can persist `failed/complete/[]` despite an unconfirmed pane. | [Launch cleanup evidence](#launch-cleanup-evidence) |
| Shipping OpenCode extension with fake host I/O | An initial enqueue rejection left an active goal with one counted continuation and an empty queue. First-touch read and instruction-put faults each left the instruction absent after retry. | [OpenCode goal recovery](#opencode-goal-recovery) |
| POSIX tokenization of both source formats | A space in a database URL split the argument. An apostrophe produced an unmatched quote. | [Recovery command rendering](#recovery-command-rendering) |
| Source-level operation counts | Three full snapshots serve scalar reads. Director inventory uses an initial query plus three lookups per eligible active-root fleet. Occupancy queries the same membership twice. | [Screen and broker reads](#screen-and-broker-reads) |
| Conditional traces, measured writer baseline and existing alternatives | PTY admission contention, herdr placement drift, writer polling, schema extraction markers, profile projection and constructor reuse have separate entry gates. | [Deferred proposals](#deferred-proposals) |

---

## Specification

Use the existing CLI, receipt, event and SQLite shapes, including the version-specific database contract. Keep literal input in runner memory. Update the owning SPEC contracts before changing observable behavior and keep the corresponding site and installed skill instructions consistent.

### Deferred input

In `src/runtime/service.rs`, drive due deferred bookkeeping before output drainage. In `src/runtime/input.rs`, keep bookkeeping separate from advancing the composer. Schedule retries on the existing 100 ms cadence and service due phase boundaries even when drainage stays pending or returns a retryable error. Cap each drain at the earliest applicable phase boundary and the original attempt deadline. A fresh quiescent view, current target and ownership checks, and the existing write-stage gates authorize each literal chunk and the submit key. The existing dedicated paste-close guard authorizes framing cleanup as specified below. Preserve termination and resize handling.

| Phase or condition | Required outcome |
|---|---|
| Head waiting for an eligible composer or for an interaction to clear | Preserve the current SPEC rules for when a waiting head starts or resets its five-second attempt budget. |
| Active, zero bytes, newly blocked by an interaction or composer before expiry | Freeze the attempt and release its pane lock as soon as the observation establishes the blocker. The coordinator holds the literal and the FIFO front position in a suspended, non-writing requeue until it confirms the receipt is `ready`. If it confirms the requeue before expiry, restore the same head and reset its attempt budget. Start a new attempt only after eligibility returns. |
| Active, zero bytes, original deadline reached | If requeue still awaits confirmation, expiry wins. Discard the literal and retain a metadata-only terminal finalization at the FIFO front. After resolving an ambiguous requeue, settle from the matching `in_progress` or `ready` state. For any zero-byte expiry, release the pane lock and settle `not_submitted`, clearing the selected method and recording the last obstacle. Record `storage_unavailable` when requeue remains blocked by storage, and use the existing target-removal outcome if identity validation established it. |
| Active, a partial write may have occurred | Stop further literal or submit writes at the applicable phase boundary. Resolve any mandatory paste close and record `uncertain` with stage `partial` and the cause below. Release the lock and keep automatic input blocked until reconciliation. |
| Active, submit stage | Preserve actually offered bytes. A positive short submit key records `uncertain/write_failed`. A complete key on a run without composer verification moves immediately to `accepted` bookkeeping. On a verified-composer run, preserve the submitted stage pending verification, then record `accepted` on confirmation or `uncertain/submit_unconfirmed` at verification expiry. |
| Bookkeeping fails after a possible write | Preserve the durable blocker and use the existing fenced recovery path for the result when storage or ownership prevents the uncertainty transaction. |
| Zero-byte terminal transaction fails transiently | Keep a metadata-only pending finalization ahead of later work. Retry on the 100 ms timer with the existing one-second bookkeeping budget, including with an empty queue, ongoing display output or repeated drain errors. Transfer responsibility to fenced recovery on ownership loss. |

Use the following existing phase clocks and outcome rules from SPEC §6.9, Measured submission plans and settle intervals and Stop cause. Repeated pending or retryable drain failures leave the phase clock running.

| Boundary | Deferred action |
|---|---|
| Literal chunk cutoff at attempt deadline minus 250 ms | Stop literal chunks with `deadline_expired`. Apply `short_write` for a prefix inside a UTF-8 scalar or paste marker. A prefix inside the opening marker needs no close. |
| Paste close reserve ending at the original attempt deadline | If the complete open marker was written and the close remains outstanding, enter the existing dedicated guarded close path independently of ordinary drainage. Offer only the required close marker under the existing guard, with current ownership, target, receipt and exclusive write authority. Retry a zero-byte pending close within the reserve. If that guard cannot authorize safe completion by the deadline or the close fails or writes short, finalize `uncertain/write_failed`. A successful close preserves the original stop cause and any `short_write` prefix override. |
| Pre-submit margin and text comparison | Reserve 2 s plus the 250 ms write margin before submitting on verified-composer runs. When that margin is exhausted, stop `partial/deadline_expired`. If the earlier one-second text comparison window ends without a match, use the last comparison class under the existing rule, or `composer_unreadable` if no fresh comparison was available. |
| Post-submit verification after a complete key | On a verified-composer run, stop verification at the earlier of two seconds after the key or the attempt deadline. Pending drainage or retryable drain errors supply no verification. If the window ends without an existing confirmation signal, record `uncertain/submit_unconfirmed` with stage `submitted`. |
| Permanent transport or ownership failure | Follow existing teardown and fencing. Preserve the checkpointed stage and use the existing failed-write or runner-stop outcome as applicable. |

Run due expiry before further selection or writes. While a requeue, expiry or reconciliation remains unresolved, fence later automatic input and previews even when the pane lock is available to other callers. Retry the last head's terminal transaction independently of publication. After commit, use the existing receipt identity and publication replay. Keep immediate attempt and permission-reply semantics on their existing paths.

For begin, zero-byte requeue and zero-byte terminal settlement, retain the exact pending transition, including the prior receipt, intended changed fields and the same run owner and input identity. A deadline error can arrive after a successful COMMIT. Preserve a known committed result when the storage call provides one. Otherwise, before repeating a guarded write, read the receipt under a fresh bounded budget and validate the same owner and input ID, kind, operation key and digest. Confirm a matching post-state and the intended selection or settlement fields, then apply only the pending in-memory handoff or event publication. If the receipt still matches the pre-state, retry only the transition still due. A begin confirmed after expiry enters zero-byte settlement without authorizing a write. An unavailable read retains the pending transition and fences later automatic work. Ownership loss transfers responsibility to recovery. A conflicting receipt under the same owner fails loudly and fences the runner.

The failing baseline is reproducible in the service scenario harness. Start the runner on a draft screen, queue a prompt under one operation key, switch to idle and turn the runner until the receipt first reads `in_progress` with zero bytes. Advance `TestClock` by 500 ms per turn and inject nine harmless redraw chunks before each of 14 turns. Verify each drain reports terminal output still arriving. The baseline ends `(InProgress, 0)`, where the target is `(Settled, 0)`. The audit used `.prompts/runtime-dd9a7fe0-deferred-deadline.patch`. Extend the scenario to cover the deadline boundary, repeated drain errors, interaction requeue, partial and submitted stages, lock release, a following head, failed last-head terminal commit and recovery, and one result event per run/input identity. Assert exact child bytes, retained receipt stage and stop cause, and event payloads through the existing scenario seam. Cover the literal cutoff, successful and unsafe or expired close, verified-submit expiry, and unverified complete submit. Hold a second SQLite writer across requeue expiry, verify another caller can acquire the released pane lock, and confirm the following head stays blocked until settlement. Inject commit success followed by a deadline error separately at begin, requeue and settlement. Verify one FIFO handoff or result publication as applicable, and exercise conflicting durable state.

### Fleet registration

In `src/cli/fleet.rs::create_with`, retain caller and pane discovery before `broker::create_fleet_with`. After inserting the fleet and immediately before invoking rename, create one absolute monotonic deadline five seconds ahead. Reuse the bounded multiplexer for rename, actual name confirmation and pane-context confirmation. Each call receives the same deadline via the existing deadline runner. An exhausted budget prevents subsequent subprocess launches. Check both confirmations before publishing the Director placement and committing the atomic registration.

Keep `src/broker/fleets.rs::create_fleet_with` as the transaction owner. On timeout or verification failure, roll back and preserve the primary error and the attempted fleet ID, backend, server, window, pane and requested name in the existing potential-rename diagnostic. The attempt bounds external command waiting. Kernel process cleanup and SQLite rollback can contribute additional latency. Amend SPEC §6.5's shared subprocess timeout and fleet creation naming contracts, plus the command's recovery guidance where it describes the wait.

Reproduce the contention with a temporary registry initialized from the HEAD schema in WAL mode. Block a fake herdr rename after the fleet insert and use a second connection to read committed rows and attempt an immediate write transaction. In the audit the read succeeded, no new fleet row was visible, and the write was busy until release. Exercise each of the three post-insert operations as the stall point, a late stall after partial budget consumption, successful name and context confirmation, and the delayed pre-insert context control. Verify writer availability and absence of partial rows after timeout rollback.

### Launch cleanup evidence

Carry adapter cleanup certainty through `NativeLaunchHost::split_runner` to the launch failure branch in `src/runtime/lifecycle.rs` as typed information alongside the existing primary error. Reuse the multiplexer `PaneCleanup` outcomes. At the command boundary distinguish a deadline or start failure before the pane-creating process was issued from a failure after an ambiguous effect. Keep the existing `SpawnedPane` success path and lifecycle compensation for any later failure.

| Adapter result | Launch compensation |
|---|---|
| Pane-creating command never started | Record no pane cleanup diagnostic. Derive the cleanup state from any other compensation. |
| Adapter confirmed that it closed the pane | Record no pane cleanup failure. Treat the adapter close as the one attempt. |
| Adapter attempted to close a known pane and could not confirm cleanup | Add a bounded diagnostic with a fixed failure description and the sanitized known pane ID. Mark cleanup incomplete. |
| A pane-creating command was issued and the pane identity is unknown | Add a bounded unknown-pane diagnostic without a fabricated ID. Mark cleanup incomplete. |

Pass the diagnostic to existing failure persistence so a retained row in `member_runs` reports `status=failed`, the derived `cleanup_state` and `cleanup_diagnostics_json`. Use existing rollback ownership and state checks. Persist only cleanup certainty and bounded pane identity for these adapter outcomes. Use the existing diagnostic text sanitizer to replace control characters and cap each added entry at 512 UTF-8 bytes. Keep the primary launch cause and current cleanup context in stderr. Apply the existing recovery contract for failure to persist the row. Update SPEC §6.3 member launch failure and §6.9 cleanup semantics.

During implementation, run and record the baseline using a real adapter behind scripted command transport and the lifecycle launch harness. Trigger a malformed tmux split reply after command issuance and a herdr pane run failure whose adapter close fails. The audit traced these paths in source. It predicts uncertainty in stderr and a retained HEAD row with `status=failed`, `cleanup_state=complete` and `cleanup_diagnostics_json=[]` when the other cleanup succeeds. Compare the observed output and row before changing the implementation. Add a confirmed herdr close and expired or failed command start as controls. Inspect the failed run, stderr and the command log, and verify that the persisted cleanup field omits the fixture's launch-argument sentinel.

### OpenCode goal recovery

In `assets/extensions/opencode/cafleet.ts`, handle explicit set and resume within the existing per-session serialization. Keep the normal continuation counter, storage and instruction update on success. When the initial host enqueue rejects, pause the attempted goal in a newly issued generation, update the keyed instruction through the existing lifecycle, and surface the original enqueue failure. Preserve the continuation accounting that existed at failure. Resume clears the attempt counters according to the present command contract. If pausing itself fails, report that secondary failure through the existing diagnostic channel and propagate the original cause. Subsequent inspection reflects the latest durable state actually written. An explicit set or resume remains the way to recover. Avoid an automatic resend because queue acceptance can precede loss of its acknowledgment.

Restore a session's active goal instruction before adding the session to the first-touch set. If either the goal read or keyed instruction write fails, the next touch tries again. Keep absent and paused handling and the independent event failure handler. Update SPEC §6.7 OpenCode goal behavior for these command and restore outcomes.

Use pinned Node and load the shipping TypeScript by file URL from an isolated setup output. Supply a fake `Plugin.define` import through `node:module` and substitute storage, instruction entries, synthetic queue, context hook and event subscription. In the audit, failing `synthetic` before adding an item produced an active goal with one charged continuation and zero items. Accepting the item and then losing the reply produced stale text that the context hook filtered with generation metadata and admitted when the host stub omitted it. An injected success after stale delivery produced another current continuation. These observations concern the imported extension under the stub. The native host's metadata retention and success emission after a filtered-only turn need separate evidence for any broader deduplication guarantee. The audit harness is `.prompts/interface-dd9a7fe0-goal.mjs`.

Exercise set and resume rejection, successful explicit recovery, a stale item carrying its former generation, and a failing pause write that preserves the primary cause. In a fresh plugin instance inject the first read and first instruction put failures separately. Verify retry restores the active instruction under one key, and exercise absent and paused sessions. Keep the development check on the existing Node toolchain and the installed extension independent of the test host.

### Recovery command rendering

Move the POSIX shell-word formatter from `src/cli/message.rs` to the common CLI module. Reuse its safe character set and apostrophe encoding for message hints and both recovery suggestions in `src/cli/setup.rs`. Enclose each complete suggestion in backticks in the rendered prose so the shell's own apostrophes remain inside the command. Update the exact doctor hint in SPEC §6.3 and its bundled CLI reference in `assets/skills/cafleet/reference/cli.md` to match the new delimiters and explicit-option rule.

| Doctor database option | Expected show argv | Expected delete argv |
|---|---|---|
| Omitted | `["cafleet", "member", "show", ID, "--json"]` | `["cafleet", "member", "delete", ID]` |
| Explicit, including the default URL | `["cafleet", "member", "show", ID, "--json", "--database-url", URL]` | `["cafleet", "member", "delete", ID, "--database-url", URL]` |

Here `ID` is the member ID rendered as a string and `URL` is the entire option value as one string. Assert both parsed argv vectors for omitted, explicit default, space and apostrophe cases. Retain the message hint checks. To reproduce the original failure, substitute `sqlite:////tmp/team A/fleet.db` and `sqlite:////tmp/O'Brien/fleet.db` into both HEAD command formats and tokenize as POSIX shell input.

### Screen and broker reads

| Path | Change and verification |
|---|---|
| `src/runtime/input.rs:1152,3786,5517` | Replace each `snapshot().screen_seq` with `Transport::screen_seq()`. Use the existing snapshot counter to verify one fewer full clone per normal tick, advance and successful inspection at those call sites. Assert sequence parity through successful and failed drains and resize. |
| `src/cli/setup.rs::director_panes` and `src/broker/fleets.rs` | Use one query ordered by fleet ID for undeleted fleets with nullable Director and placement joins. Join on recorded Director ID and matching fleet ID. Decode the required Director ID and typed member status before filtering. Skip missing or inactive Director members, raise the existing error for missing placement on active Directors, and decode the placement with the same typed errors. Test concrete pane presence before parsing the coding-agent profile, then apply current multiplexer coverage and composer minimum checks. Assert empty and mixed cases, ordering, cross-fleet exclusion, invalid stored values, missing placement and one statement for this phase. |
| `src/broker/members.rs` and `src/cli/member.rs` placement selection | Carry the raw coding-agent string on the existing occupancy row and remove the second identical membership SELECT and pane-keyed map. Retain decoding at the visited-window point and preserve first-fit, probe order and error visibility. Assert mixed backends and malformed values or unreadable windows before and after the first fit, with one occupancy SELECT. |

The query counts apply to the named inventory phases. They exclude native pane capture and unrelated database work. The audit counted operations and measured no wall-clock savings.

### Deferred proposals

| Proposal and evidence | Entry gate |
|---|---|
| **PTY and SQLite admission handoff.** The static path from `src/runtime/service.rs:916` through `src/runtime/input.rs:2370` to `src/db.rs:355` can sleep for the write lock on the PTY thread. The fleet rename trace demonstrates one way a writer can hold the lock. | Hold a real second WAL writer across normal queued reservation and prove manual keystrokes and child output pass before release. Define an admission deadline, bounded backpressure and an ownership protocol that attaches every committed payload to FIFO exactly once or definitively settles it, even after client timeout. Inject a successful commit after the client deadline but before the deadline wrapper can return its value, then retry the same key. Require one receipt and at most one byte stream, with unchanged digest conflict and run fencing. |
| **Anchor and window containment.** A static trace of herdr reparenting and split (`src/multiplexer/herdr.rs:354,511,585`) shows an anchor displaced by manual move or partial layout failure can lead to a newly published pane under the wrong window. Tmux also trusts the recorded anchor at `src/multiplexer/tmux.rs:217`. | Establish concrete anchor context before mutation, actual new pane context immediately after split and before optional layout, and actual context again before publication. Exercise a moved anchor in B with recorded window A still readable and a concurrent move after the first check. Reject preflight mismatch without mutation and compensate a raced known-new pane at most once using its observed actual window. A narrower pre-split guard may ship independently once tested, with its protection limited to preexisting drift. Existing displaced-pane repair and atomicity against external moves require separate decisions. |
| **Event writer notification.** The Director sampled 457–462 voluntary context switches per second per writer in a five-second sample across three active audit sessions. `src/runtime/writer.rs:348` loops over an empty mailbox and sleeps for 2 ms. | Probe a writer-only wait that wakes on events, externally recorded diagnostics and stop or shortened deadline, and wakes by the next retry or eligible diagnostic flush. Exercise producer arrival between arm and wait, diagnostic notification without acquiring an already held mailbox lock, fake-clock jumps, in-flight abort, 64+64 capacities, FIFO/backoff, terminal fencing and shutdown. Collect an idle-only before/after context-switch sample. Measure CPU and delivery latency separately from the polling count. |
| **Executable SQL extraction markers.** The Storage report proposed exact markers around the SQL fence to replace the Markdown-aware locator in `build.rs:42`. An exact schema heading inside a Markdown HTML comment produced a duplicate-heading error in the Director's local reproduction. Fenced and indented examples retained the bytes. Design 0000255 owns the current Markdown contract. | Approve a source contract change. Reserve a unique exact marker pair directly outside the fenced block, retain copyable normative SQL, reject duplicate markers including in examples and malformed boundaries, compare extracted DDL and schema bytes, and verify incremental regeneration. A comment-handling correction can be assessed separately under the current locator contract. |
| **Native profile release projection.** Design 0000255 estimates about 4.24 MB of removable embedded source payload, with zero source JSON lines saved. The Director measured 4,363,757 source bytes and about 91 KB in minified JSON after dropping `screens`, before format and required-field adjustments. The production schema ignores that field when decoding. | Identify the runtime fields from the production reader, retain source capture provenance and decide the release packaging contract. Compare expanded field values and runtime behavior, then measure the actual executable size and load cost. |
| **Unstarted composer constructor.** Runtime found the same initializer at `src/runtime/input.rs:2213,2433`. The active deferred construction carries a held pane and queued payload. Design 0000255 owns the deferred simplification. | Scope reuse to the two unstarted paths and check ownership, reservation, zero-byte reselection and lock timing. Recount against the resulting code and report actual savings before scheduling it. |

---

## Implementation

> Task format: `- [x] Done task <!-- completed: 2026-02-13T14:30 -->`
> When completing a task, check the box and record the timestamp in the same edit.

### Step 1: Specify and reproduce deferred input failures

- [x] Update SPEC and affected guidance for active deadline, receipt outcomes, storage retry and event identity. <!-- completed: 2026-12-02T13:19 -->
- [x] Add focused service scenarios for pending or failed drains through each phase deadline, contention during requeue, late commit confirmation and empty-FIFO settlement retry. Record the failing HEAD baseline for the proven deadline defect. <!-- completed: 2026-12-02T13:44 -->
- [x] Move deferred bookkeeping ahead of drainage, cap advancement by the retained deadline and verify release, FIFO fencing and publication. <!-- completed: 2026-12-02T13:48 -->

### Step 2: Bound post-insert fleet naming

- [x] Update the naming contract and test each post-insert stall, pre-insert control, verification success and rollback with a second writer. <!-- completed: 2026-12-02T13:22 -->
- [x] Apply the shared monotonic deadline to the three calls and verify the attempted-rename diagnostic and atomic registration. <!-- completed: 2026-12-02T13:25 -->

### Step 3: Preserve launch cleanup certainty

- [x] Add the adapter-to-lifecycle baseline and controls for the four pane outcomes. Exercise the existing failed-run retention path. <!-- completed: 2026-12-02T13:27 -->
- [x] Update the failure and cleanup contracts, carry typed evidence through launch compensation and verify the durable diagnostics, close count and primary error. <!-- completed: 2026-12-02T13:33 -->

### Step 4: Recover explicit OpenCode goal commands

- [x] Specify the explicit failure outcome and add the installed-format shipping-extension fault harness with the pinned Node development toolchain. <!-- completed: 2026-12-02T13:31 -->
- [x] Pause on rejected explicit set or resume, retain the primary error and verify recovery, stale metadata filtering and failed compensation. <!-- completed: 2026-12-02T13:35 -->

### Step 5: Retry OpenCode first-touch restoration

- [x] Specify and implement completion of the first-touch marker after successful restoration. Use the fault harness to verify separate read and instruction-put retries and the inactive cases. <!-- completed: 2026-12-02T13:35 -->

### Step 6: Quote database recovery URLs

- [x] Update the exact doctor hint in SPEC §6.3 and the bundled CLI reference, reuse the CLI shell-word formatter and verify both generated argv vectors across the specified URL cases. <!-- completed: 2026-12-02T13:39 -->

### Step 7: Remove scalar-only screen snapshots

- [x] Replace the three reviewed calls and verify scalar parity and snapshot counts. <!-- completed: 2026-12-02T13:50 -->

### Step 8: Reduce placement reads

- [x] Replace the doctor Director inventory phase with the ordered join, verify unchanged result and error behavior, and assert one statement for that phase independently of the member-run query and native pane capture. <!-- completed: 2026-12-02T13:48 -->
- [x] Carry the raw backend string in occupancy rows and verify selection behavior with one occupancy query. <!-- completed: 2026-12-02T13:48 -->

### Step 9: Verify the integrated change

- [x] Run the full Rust test and lint tasks, the documentation build for changed contracts and the installed-format extension test. Record commands and results. <!-- completed: 2026-12-02T13:54 -->
- [x] Compare runtime results, database and CLI compatibility, and measured structural operation counts against the audit baseline. Record any native normal-path smoke results separately from fake-host and adapter evidence. <!-- completed: 2026-12-02T13:54 -->

### Verification record


- The pre-fix adapter regression in `f22496cb` reproduced the predicted discrepancy. A tmux split with a blank reply reported `tmux split-window returned an empty pane ID` with the unknown-pane diagnostic. A herdr pane run reported the injected `primary run failure` and its failed close reported `private-close-detail`. Both retained runs had `status=failed`, `cleanup_state=complete` and `cleanup_diagnostics_json=[]`. The not-started and confirmed-close controls also recorded complete cleanup, as expected.

- `mise //:test` passed 1,608 Rust tests with zero failures and 11 ignored after the review fixes. An initial full run failed the unchanged Director sweep test `a_busy_director_pane_lock_ends_the_tick_without_capture_or_backoff`. The test passed in isolation and on subsequent full runs.
- `mise //:lint` passed Clippy and rustfmt. `mise //docs:build` passed. `mise //:test installed_opencode_extension_recovers` installed the embedded plugin in isolation and passed all ten fault-injected host cases under the pinned Node toolchain.
- The verifier ran all 147 service tests and 165 input tests before review. The final suite passed 16 deferred deadline and contention scenarios, including exact receipt validation between independent WAL writers and a pending PTY write across the literal cutoff. The measured scalar paths went from one snapshot each to zero. The inventory fixture went from 19 Director statements to one, and placement selection went from two occupancy statements to one. Sequence, placement order and corruption checks passed.
- The compiled CLI passed eight fleet naming cases and four member launch cleanup cases with isolated WAL registries and scripted multiplexer adapters. The shared-budget probe took about five seconds in total even after a 2.5-second rename. Each rollback cleared the write lock, and durable pane cleanup diagnostics omitted the launch arguments. Both doctor commands round-tripped to the expected argv in four database URL cases.
- Scripted herdr tab creation with an empty or whitespace-only root pane ID now leaves a failed, incomplete run and performs no pane-targeted command. The multiplexer fault cases used scripted adapters. The OpenCode lifecycle checks used fake host services around the shipped plugin. Native OpenCode delivery metadata and filtered-turn ordering remain deferred as specified above.
