# Refactoring and correctness backlog for CAFleet

**Status**: In Progress
**Progress**: 18/18 tasks complete
**Last Updated**: 2026-12-02

## Overview

Repair missed delivery results and broken retry, deadline and input boundaries first. A separate tranche reduces redundant work in terminal reads, CLI rendering and window selection. The disposition register records every finding from the audit so that approving these packages has a precise implementation boundary.

## Success Criteria

- [x] Every numbered audit entry maps to a package or a deferred decision with a reason and a concrete condition for reopening it. The link correction found after the audit has its own entry.
- [x] Each scheduled runtime fix has a focused baseline failure and passing regression at its production boundary. Receipt replay, park ownership and settlement survive retry, shutdown and competing work.
- [x] Completion, file publication, descriptor reads, interrupted poll waits and permission replies satisfy the acceptance cases in their packages. The existing database and wire formats remain consumable.
- [x] Sequence reads build zero snapshots, text commands build zero JSON presentations, and selecting a slot evaluates each visited window once. Characterization cases produce identical public results.
- [x] The model, recovery, preview and verification walkthroughs lead a reader from the actual role entry point to a runnable command or an unambiguous handoff. The affected documentation builds and the full Rust test and lint tasks pass.

---

## Background

Ten independent `gpt-6.2-astra` high-effort reviews examined commit `3d3c935a42c1d87dbc5fa1e28f29ae7cef252f23`. They submitted 100 entries, including overlapping proposals. The Director also identified a broken backend-section link in the clean-docs role. The register below retains the original report order and gives source locations in that revision. All decisions and acceptance cases needed for this tranche are here because the research directory is local.

Baseline verification on that revision passed `mise //:test` (1,545 passed, 11 ignored) and `mise //:lint` (Clippy and rustfmt) with `MISE_AUTO_INSTALL=false` after tool setup interrupted the first attempts. The only experimentally reproduced defect in the audit was SQLite's treatment of a null preview identifier in the unpublished-result query. That experiment established the predicate failure, while end-to-end receipt publication still needs a regression. Other runtime defects below come from tracing production code. The baseline suite, static traces and estimated reductions in work establish no measured latency gains.

---

## Specification

### Scope, ownership and sequence

The implementation checkboxes cover only the entries marked **Schedule**. **Defer** records a candidate for a future decision. **Merge** points to the owning candidate, whose disposition applies. The work fits into independent reviews for contract guidance (G1–G3), runtime fixes (F1–F6), and three behavior-preserving changes (R1–R3). Each F package includes its own reproductions, change and passing assertions. G packages correct instructions or documentation. R packages preserve behavior for supported inputs, including compatibility with existing registries. Review each package on its own evidence.

Begin with the affected documentation in the prescribed order, starting with `SPEC.md`, applicable `docs/` pages, `README.md` when its entry point changes, affected skills under `assets/skills/`, then applicable project instructions. Apply an existing contract directly when it already states the required behavior. Complete the documentation work before production changes. F1–F3 take priority because they govern durable recovery. F3 lands before any further sweep restructuring. Keep changes sharing `src/runtime/service.rs` sequential. R packages may follow their own characterization independently of one another. Schema changes, new indexes, new commands and new host dependencies require a separate decision.

For a static runtime finding, reproduce the documented bad result on the baseline using an in-file test at the relevant entry point. Use barriers, injected I/O errors or a controlled clock for interleavings. If a case cannot reproduce the asserted failure, record the setup and observed result, leave its checkbox open, and re-evaluate that item before changing production behavior. Keep unrelated packages moving. A passing baseline characterization is the starting point for R packages. Verify work through normal callers and use counters, byte comparisons or ordered probes for structural claims.

### Guidance corrections

| Package | Change at the owning surface | Acceptance walkthrough |
| --- | --- | --- |
| G1. Model selection | In the broker skill's Director role and `reference/model-selection.md`, resolve the backend before choosing a model. Validate a catalog-derived OpenCode default in the provider table named by its prefix and against available tokens. A missing selected default takes the existing routing-failure path. Keep explicit provider tokens verbatim and retain the Go/Console selection procedure for OpenCode. Native cost mode uses the chosen native catalog, ordinary-role capability and existing freshness gate. Prefer a capable model whose input and output rates are both no higher than the others. For incomparable rates use a known workload token mix to compare the estimated total. Route unresolved ties or missing workload evidence through the existing operator choice. Preserve explicit pins and reviewer defaults. | Trace ordinary and reviewer OpenCode Go defaults with that token present and absent, plus a manual provider token. On a native host without OpenCode, trace ordinary cost selection, crossed prices, a pinned model and a stale catalog. Only OpenCode catalog selection needs a provider listing. |
| G2. Recovery and preview instructions | Give `assets/skills/cafleet/reference/cli.md` the full reconcile synopsis and link the Director's recovery branches to it. A waiting deferred head uses its own input ID and `not-submitted`. An uncertain blocker uses `blocked_by_input_id` and the evidence-supported disposition. Both supply Director ID, evidence reference and the selected database. Describe ready-receipt inclusion, manual polls and preview forms as specified in the register. In `SPEC.md`, §6.5 owns preview selection. Other sections own framing or backend-specific behavior. Link the skill's Director paragraph to its local ladder and the user pages to their pane-size guidance. Explain that a successful send returns the stored message ID. The recipient polls its pending inbox using its member ID. | Trace both recovery commands with different head and blocker IDs and a custom database. Check a deferred ready and ordinary ready receipt. Walk final-member deletion with an unread report, startup with an empty inbox and a consumed wake ID. For a verified composer follow first typing full → eligible compact → pointer → cue → minimal as fit permits, second typing beginning at pointer, no fit, and the documented unverified path. For example, a send to member 17 returns message 93. `cafleet message poll 17 --json` consumes every pending message for member 17. Identify row 93 in that result or retrieve its stored body with `cafleet message show 93 --json`. Compare both send formats with `src/cli/message.rs`. |
| G3. Workflow handoffs | Update `assets/skills/cafleet-design-doc/reference/coordination.md`, execute workflow, role prompts and role instructions together. Resolve step pointers with the verbatim full heading (e.g. `paragraph-Implementation > Step 2: Retry on timeout`). The Director assigns an evidence destination before verification. With writable BASE, authorize a hidden evidence file there and pass its absolute path to the Verifier and fresh Reviewer. When BASE is unavailable, allow the Verifier to send the criterion, command, result and observation in a sanitized broker message to the Director. The Director passes its message ID and content to the fresh Reviewer. Issue markers and ordinary status messages retain their existing purpose. Correct clean-docs' backend link and select the heading from the spawn prompt. | Replay a named step through assignment, failure and recheck. A failed criterion gets an issue marker and `escalating` at its step. Missing required evidence gets its own marker and `blocked`. Mixed cases report each affected pointer and keep the overall gate open. An unavailable explicitly optional check is recorded in evidence. Send `complete (doc)` only after required checks pass and applicable failures are resolved. Have a fresh reader recover successful evidence in both BASE modes. Follow clean-docs' required-reading link to the actual backend section. |

### Runtime fixes and their reproduction gates

**F1. Replay unpublished receipt results.** `src/broker/runtime/inputs.rs::unpublished_delivery_results` subtracts the input IDs of existing result events. A valid preview result contributes JSON null, so SQL `NOT IN` suppresses unrelated candidates in the same run. Use a correlated `NOT EXISTS` matching run, result kind and extracted receipt ID to the candidate's non-null ID. Retain eligibility, delivery projection and ascending input order. Exercise real rows for a preview, one published and one eligible unpublished ordinary receipt in the same run. The latter alone is returned. Invoke the replay paths in recovery and service, then repeat after successful publication and assert exactly one event/inbox result for that receipt. Include an unrelated run to establish isolation.

**F2. Honor the SQLite completion boundary.** `src/db.rs` already cuts inherited deadlines and busy waits at the innermost completion frame. Derive the active frame slice once for those operations and for cancellation lookup, hook installation on entry, and restoration on exit. A completion inside an expired cancellable parent suspends the parent's progress hook. A nested cancellable operation inside completion still honors its own budget and shared shortening. After unwinding, restore the effective outer handler, busy settings and connection ownership. Use SQL long enough to invoke the progress handler. Assert an irreversible operation's completion write commits durably, the outer operation still reports expiry under its contract, an expired inner cancellation interrupts its statement, and pop/unwind restores outer cancellation and the original timeout. Put new database-specific tests in `src/db.rs`.

**F3. Settle the precise preview reservation.** The durable park identity comprises message ID, recorded typing count and exact stored UTC deadline. Keep the local monotonic cutoff for pacing. For each Director cleanup, compare the durable identity in the write that mutates the row. On a matching pending, unnotified reservation, apply the first- or second-typing outcome. When a poll consumed the matching reservation, clear only `preview_parked_until` and record the consumed diagnostic. Preserve the completed status, notification stamp and typing count. A superseded reservation ends the old local wait without mutating the row or reporting uncertainty. Apply the existing recipient and run-ownership checks and preserve durable state on storage failure.

1. Exercise two Director sweeps on one head. Delay A's expiry cleanup until B has parked its second typing. Re-read the row after A resumes and verify B's count and deadline. Separately, let A see a complete pointer before its local cutoff, pause it before pane-lock acquisition, expire its park, and let B park an identical visible pointer. On resumption A must re-observe under the pane lock and re-read the pending unnotified head, placement and durable reservation there. Immediately before writing Enter, require a matching count and stored deadline, an unexpired wall-clock deadline and local cutoff, a complete literal, and a live attempt under the existing ownership and stop checks. Keep the pane lock through submit. On a superseded reservation A writes zero keys and leaves B's park intact. B alone may submit once within its window. For the consumed branch, call the real recipient poll while parked. After cleanup, re-read the database and assert completed status, a cleared park, no notification stamp, zero submits and the consumed diagnostic without an uncertain outcome.
2. Synchronize the production sweep thread between passes after persistence, then call real `stop_and_join`. Finalize only the worker's existing park under the published shutdown deadline before releasing its connection. The first typing clears for retry, the second stamps when storage is available, neither sends a new key, and a blocked write leaves recoverable state. A component test with an extra synthetic tick cannot exercise this exit path.
3. In the member sweep, keep a second expired park until the owned stamp transaction commits. Force a stamp failure, inspect the old park, retry successfully and check the `runner_stopped` diagnostic, notification stamp, head advance and unchanged typing count. Retain the first expired typing's uncertainty publication and retry ordering. Across these cases the existing two-typing budget, polling state and late-submission interval still apply.

**F4. Publish complete namespace manifests and bound descriptor reads.** Both changes belong to `src/runtime/artifacts.rs` and require independent reproductions. For namespace first use, stage private (0600) complete bytes in a unique file in the same private directory, sync the file, then publish exclusively with a same-directory hard link. A concurrent winner is validated against the exact database identity under the existing private-file checks. Propagate other I/O errors and remove the owned temporary name on success and recoverable failure. Test two creators stopped at a publication barrier, failure before the publish step, a winning conflicting manifest preserved byte-for-byte and valid existing manifests. The final path may be absent or complete at every observation.

For launch, retain the metadata precheck and read at most `DESCRIPTOR_LIMIT + 1` bytes from the opened handle, checking actual count before parsing. Share the bounded read with recovery, preserving caller-specific deadline, seek, private-file and identity checks. Inject a growing reader after an initially legal size and assert the startup error `launch descriptor exceeds private size limit`. Verify the exact limit and one above, along with damaged/replaced recovery files. Keep the descriptor format and existing namespace paths.

**F5. Bound each poll wait by the subprocess collector's absolute deadline.** `src/runtime/system.rs:339` uses a relative timeout sampled before draining the streams and repeats that timeout on interruption. Sample the remaining budget immediately before polling, after the drain. On `EINTR`, return to the outer deadline check. Force repeated poll interruptions with an advancing clock and assert each timeout is clipped to the remaining budget and no further poll starts after expiry. Verify the existing streamed-output, exited-child and inherited-pipe cases. This package covers poll retries. The in-collection `try_wait` loop at line 311 and post-collection child reaping keep their existing retry semantics.

**F6. Validate the permission-specific reply.** At the control boundary in `src/runtime/control.rs`, enforce the §6.3 combinations before returning a decoded reply to the CLI. Accepted requires `submitted`. Held and rejected require `zero_bytes`. Uncertain allows `partial`, `submitted` or `unknown`. Require a present, nonblank reason for each nonaccepted result. Preserve the existing nullable accepted reason, positive bound IDs, request key/identity checks, ordered public fields and receipt-free response. Round-trip every legal combination. Feed the normal CLI control-reply path queued, accepted/zero_bytes, uncertain/zero_bytes and reasonless nonaccepted replies. They produce a control error before any response stdout. An ordinary queued prompt/exec remains valid. The episode-lifetime proposal has a separate disposition below.

### Behavior-preserving tranche

| Package | Change | Acceptance |
| --- | --- | --- |
| R1. Terminal sequence | Expose the transport's existing scalar screen sequence. Replace snapshot-for-sequence reads at drain proof creation/validation and service health reporting. Keep snapshot creation at callers that consume screen content. | With fragmented input and a resize, compare the accessor with a real snapshot. Confirm stale proofs still fail, health reports the same counter and sequence-only paths perform zero screen clones. |
| R2. CLI presentation | Make `src/cli/mod.rs::emit` accept lazy JSON and text producers. At every `emit` call move array, envelope and projection construction into the selected closure, including eager locals in message poll, fleet list, and member create/show/list. Keep broker mutations, database reads, diagnostics queries and observation probes outside the closures in their current order. Member show reads diagnostics before probing a member with a runtime. | Count calls to the actual JSON message projection through the production poll handler and observe the broker transaction. A text poll over long multibyte bodies performs one consuming transaction, zero JSON message builds and the same 200-code-point truncation. In an equivalent fresh inbox, JSON performs one poll, builds a projection per row and preserves full bodies and key order. A second poll is empty in each case. Exercise member show with a diagnostics read failure and confirm the same error precedes the probe in both modes. |
| R3. Single-pass slot selection | Evaluate the Director's right column first, then each visited overflow window left before right. Test the existing empty-column and slot-height rules in the layout owner. Return the winning occupancy/side immediately. Check ordinal zero first and strictly increasing ordinals as consumed. Use recorded last ordinal + 1 on exhaustion. | Record probe order and visit counts for first fit, last fit, a gap in ordinals and exhaustion. An unreadable window before the winner still errors and one after an earlier winner is never probed. Compare placement and new-window name to the baseline. |

### Disposition register

Each reference below is the audit report stem and its ordinal. Source line numbers identify the baseline implementation or instruction. For a behavior-preserving cleanup marked for the next edit, the benefit is local and no measured bottleneck makes a standalone change urgent. Reopen it when a proposed change touches the named implementation or fixture for the same behavior, or a profile shows material cost there. Use the row's compatibility checks to decide whether to include the cleanup in that work. Deferred behavior changes require the concrete reproducer, contract decision or measurement identified in their row.

#### Delivery, recovery and writer (`delivery`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `src/runtime/service.rs:1389` exits before another park tick | Schedule F3, production thread shutdown. |
| 2 | `src/runtime/input.rs:2130` clears an exhausted member park before stamping | Schedule F3, atomic member settlement. |
| 3 | `src/runtime/service.rs:2107` clears an older reservation by message ID | Schedule F3, conditional release. |
| 4 | `src/runtime/writer.rs:243` clones the observed transition for channel admission | Defer until writer work is profiled or changed. Move the boxed transition back from both send-refusal variants and verify mutex-protected count, sequence and priority on pressure and replacement. |
| 5 | `src/runtime/preview.rs:134` repeatedly folds and counts compact candidates | Defer until preview CPU warrants caching. Cache folded byte boundaries and stored-scalar counts, keep CRLF indivisible and retain descending exhaustive fit for nonmonotonic wrapping. G2 owns the contract wording. |
| 6 | `src/runtime/recovery.rs:449` rereads a validated snapshot in the same write transaction | Defer until recovery query work is measured. Return the validated row in the missing-path branch and retain independent lock, epoch and owner checks across waits. |
| 7 | `src/runtime/service.rs:2492` returns a broad attempt type from post-submit verification | Defer until F3 is established and this path next changes. Narrow to delivered/uncertain and preserve live backoff versus parked stamp-failure diagnostics. |
| 8 | `src/runtime/service.rs:1816,2997` use different representations of the same delay sequence | Defer until a schedule changes. Compare exact first delay, cap, independent cadence and interaction-release reset on both sweeps. |
| 9 | `src/runtime/input.rs:202,210` duplicate per-key stall timers | Defer until timer behavior changes. Share start/due tracking while retaining separate blocker/preview subjects, suspension, FIFO promotion and one event per wait. |
| 10 | `src/runtime/service.rs:1241,5641` repeat transport tick and observation polling in a scenario | Defer until scenario setup is revised. Compare ordered ticks and keep real EOF/child/signal handling and thread shutdown coverage. |
| 11 | `src/runtime/lifecycle.rs:2460` tests database deadlines and exports slow SQL via the runtime facade | Defer the existing test move until the next fixture reorganization. F2 adds its own cases in the owner. Preserve discovery of moved timeout, nested and unwind cases. |

#### Terminal, subprocesses and runtime artifacts (`pty`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `src/runtime/transport.rs:441,705` and service health clone a screen for the sequence | Schedule R1. |
| 2 | `src/runtime/input_client.rs:902,1010` repeat locked association revalidation | Merge with crosscut 1, including the surrounding health checks. |
| 3 | `src/runtime/control.rs:537` unwraps CLI envelopes to reconstruct ordered wire payloads | Merge with cli 4, including independent wire-shape verification. |
| 4 | `src/digest.rs:13` recursively builds canonical JSON strings | Defer until profiled. Compare private-copy sort plus serialization against byte vectors for nested arrays, escaping, Unicode and input ordering before changing durable digests. |
| 5 | `src/runtime/input_client.rs:755` and `src/pane_lock.rs:16` duplicate printable-text validation | Defer to the next boundary edit. Preserve C0/DEL, whitespace, the evidence-only 2,048-byte cap and exact usage errors. |
| 6 | `src/runtime/diagnostics.rs:72` separates drained entries and lost count | Defer until buffer changes. Group them in an owned batch, verify restoration with newer records, duplicate merging, eviction order and checked loss arithmetic. |
| 7 | `src/time.rs:449` tests deadline arithmetic against scheduler timing | Defer to the next time-test change. Assert exact boundaries using one instant and retain real lock-contention tests. |
| 8 | `src/runtime/artifacts.rs:247` exposes an incomplete namespace manifest | Schedule F4, exclusive publication. |
| 9 | `src/runtime/system.rs:339` reuses a relative timeout across interrupted polls | Schedule F5. |
| 10 | `src/runtime/artifacts.rs:365` bounds descriptor metadata and then reads to EOF | Schedule F4, actual byte limit. |
| 11 | `src/runtime/process.rs:189,726` differ on Linux ESRCH during ancestry reads | Defer until a focused Linux disappearance trace establishes the ancestry result. Check ESRCH/ENOENT versus EACCES and downstream identity decisions before adopting a shared classifier. |
| 12 | `src/time.rs:30` permits moving a signal-mask guard between threads | Defer while production drops the guard on the originating thread. Reopen if a caller moves it across threads or a signature begins permitting cross-thread storage. Confirm thread-local use, enforce non-Send and verify nesting, inheritance and unwind. |
| 13 | `src/runtime/transport.rs:239,772` handle simultaneous parser and observer failures differently | Defer until a two-failure fixture confirms error classification for both paths. Preserve primary parse cause, secondary diagnostic and the permanent observation fence. |

#### Broker and SQLite (`broker`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `src/broker/runtime/inputs.rs:206` excludes eligible receipts after a null preview result | Schedule F1. |
| 2 | `src/db.rs:499,559` retains outer progress cancellation during mandatory completion | Schedule F2. |
| 3 | `src/broker/members.rs:161,301`, `src/broker/fleets.rs:184` and `src/broker/runtime/events.rs:1097` accept bare connections for multi-table changes | Defer until a registry write path changes. Require transactions from callers, preserve acquisition/commit placement and inject a final-write rollback. |
| 4 | `src/broker/runtime/inputs.rs:123,364` represent immediate/deferred admission with independent options | Defer to the next admission change. Use queued/immediate variants, retaining row validation, replay semantics and corruption diagnostics. |
| 5 | `src/broker/runtime/events.rs:318,850` admit impossible result/stall field combinations | Defer until editing event construction. Separate variants only with byte-identical payload/inbox tests for nulls, key order, archived stalls and reconciliation. |
| 6 | `src/broker/runtime/mod.rs:350` reads the latest run separately for each live member | Defer until a query count on representative doctor runs justifies a joined read. Validate the latest row before terminal filtering and compare ordering, corruption and concurrent visibility. |
| 7 | `src/broker/mod.rs:81` decodes concrete placement as three independent options | Defer until changing placement consumers. Require all-or-none coordinates at read time, explicitly test earlier corruption rejection and pending/concrete CLI projections. |
| 8 | `src/db/wal_preflight.rs:170` repeats the schema-version probe | Defer until touching WAL preflight. Verify one probe per transaction and unchanged SHM, prior-version and invalid-database handling. |
| 9 | `src/broker/messaging.rs:283` accepts any rival-poll error in a contention test | Defer to the next poll-test edit. Require the typed database-busy outcome plus the existing rollback and disjoint-consumption assertions. |
| 10 | `src/broker/messaging.rs:98` orders pending recipient previews without a matching partial index | Defer the schema decision until query plans and sweep, send and poll costs are measured on sparse/full queues with deep history. A favorable result needs a separate exact DDL and compatibility decision. |

#### CLI and output (`cli`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `src/cli/member.rs:328,341,358` rescans each growing window prefix | Schedule R3. |
| 2 | `src/cli/mod.rs:330` eagerly builds the JSON representation in text mode | Schedule R2. |
| 3 | `src/cli/member.rs:518,593` validates and renders the spawn template in separate parses | Defer until spawn processing changes. Parse literal/active tokens once while preserving first error, escaped braces, custom-database placeholder and registration timing. |
| 4 | `src/output/json.rs:135` and `src/runtime/control.rs:313` duplicate permission payload fields | Defer until F6 establishes semantic validation. Produce ordered inner inspection/response fields once, compare exact decoding, nulls, field order and CLI envelopes. Owns pty 3. |
| 5 | `src/cli/member.rs:217,253` preprocesses exec bodies into mutable parsed arguments | Defer until changing exec. Resolve once after database/Director guards, start its deadline after input read and retain separate press parse/deadline order. |
| 6 | `src/cli/member.rs:525` and `src/runtime/lifecycle.rs:288` repeat the next-run path preflight | Defer to the next path allocation change. Share the read, preserving early error order and authoritative check in the registration transaction across fleets. |
| 7 | `src/error.rs:35,82` reclassifies errors when appending compensation failures | Defer to the next error change. Compare nested usage/application exits, diagnostic order and loss of storage retry classification on compensation failure. |
| 8 | `src/cli/member.rs:1663,1707` duplicates monotonic time conversion in subprocess tests | Defer to the next harness edit. Reuse clock and expiration capture while retaining fixture-specific setup separate from production's five-second admission cap. |
| 9 | `src/cli/setup.rs:681` prints explicit database URLs unquoted in two doctor commands | Defer this binary output change until parsing a printed recovery command with spaces or an apostrophe yields a different URL or argument count. On reproduction, update the hint contract, preserve explicit-default versus omitted URL, and verify both command argument vectors. |
| 10 | `src/cli/fleet.rs:635,664,687` rereads full lock snapshots for later placement comparisons | Defer until query savings and existing failure visibility are characterized. Retain full initial lock set, per-target ownership and all corruption checks through partial deletion/retry. |

#### Backend profiles, adapters and extension (`backends`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `src/coding_agent/catalog.rs:1255,2919` resolves plans and scans a fixture once per answer | Defer until profile-validation costs are measured. Batch fixture matches first, compare full maps including incomplete requests and require identical allow/deny/choice ordering before compiling reusable plans. |
| 2 | `src/coding_agent/catalog.rs:2901` serializes parsed native fixtures for replay | Defer to the next fixture-performance package, together with tests 1. Feed values to replay and byte rendering while preserving mode, mutations, missing cursor and genuine byte-boundary tests. |
| 3 | `src/coding_agent/detector.rs:2057,2103` repeats composer rule matching for text and geometry | Defer until paired reads prove material. Share per-snapshot member selection, preserving ambiguity, rule order, gutter/faint arrows and the Director's separate locator. |
| 4 | `src/coding_agent/catalog.rs:273,2080` mirrors multiplexer names and checks herdr submit bytes | Defer until profile or adapter changes. Let the adapter own capability, preserving wire names, diagnostics, duplicate policy and arbitrary validated tmux submit bytes. |
| 5 | `src/multiplexer/herdr.rs:44,185,654` clones owned result, pane and split JSON | Defer to the next adapter package. Move validated data and compare capture rectangle, extra-field acceptance and malformed/missing-field diagnostics. |
| 6 | `assets/extensions/opencode/cafleet.ts:193,211,233` repeats goal-tool execution setup | Defer until plugin tests exercise authorization before queueing, same-session order and independent sessions. Keep distinct tool schemas and mutations. |
| 7 | `src/coding_agent/mod.rs:163,335` overwrites the built launch program | Defer until changing launch construction. Pass the final executable once and verify token boundaries, spaces, preset/mode and model/effort error order. |
| 8 | `src/multiplexer/herdr.rs:97,706,810` sorts missing or nonnumeric y as an option | Defer pending adapter-level evidence. Reopen when a fake herdr response with missing or nonnumeric pane/down-split y leads to a resize computed from that invalid layout. Require contextual failure before issuing that resize and compare equal-coordinate ordering on valid layouts. |
| 9 | `assets/extensions/opencode/cafleet.ts:142` marks a session restored before awaited work succeeds | Defer until a fake store reproduces a missing active-goal instruction after a transient read or instruction-put error. On reproduction, verify retry idempotently replaces the same key, with active, paused and absent goals. |

#### Broker skill and model selection (`broker-skill`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `assets/skills/cafleet/reference/model-selection.md:63` validates Go role defaults against Console | Schedule G1, prefix-aware default validation. |
| 2 | `assets/skills/cafleet/roles/director.md:29` sends native cost selection to the OpenCode provider procedure | Schedule G1, backend-local price comparison. |
| 3 | `assets/skills/cafleet/roles/director.md:63` attributes the prompt-size limit to multiplexer argv | Defer until a spawn-guide walkthrough attributes a native argument-size failure to the pane command. Trace the pane's descriptor path versus the native backend's single prompt argument and retain compact prompt guidance. |
| 4 | `assets/skills/cafleet/roles/director.md:229,235` gives incomplete reconciliation commands | Schedule G2, full run-specific arguments at the command owner. |
| 5 | `assets/skills/cafleet/reference/cli.md:351` includes ready receipts too broadly | Schedule G2, document the `unresolved_input_ids` predicate from `src/broker/runtime/inputs.rs:636` including the ready-with-defer condition and Director-action distinction. |
| 6 | `assets/skills/cafleet/roles/director.md:274` refers to deletion leaving no active member | Schedule G2, poll after the last active ordinary member exits and separately before fleet deletion. |
| 7 | `assets/skills/cafleet/reference/cli.md:27,434` calls repeated setup selectors invalid | Defer until a setup walkthrough rejects a parser-accepted repeated selector. Verify repeated distinct/duplicate selectors preserve registry order and single-use flags retain their parse errors. |
| 8 | `assets/skills/cafleet/roles/member.md:21` treats any empty poll as a consumed preview | Schedule G2, reread only when a known preview ID's body is needed. Cover empty startup/completion and duplicate wakes. |
| 9 | `assets/skills/cafleet/roles/director.md:51,116,254` has conflicting BASE-dependent prompt routes | Defer until a BASE-unset walkthrough from the spawn protocol calls for an unavailable prompt file. Put file/positional choice in the scratch procedure and trace BASE set/unset with default/custom database. |
| 10 | `.claude/skills/cafleet-model-list-refresh/SKILL.md:36,59,191` repeats pricing source URLs | Defer until catalog refresh. Use source rows for provenance and keep deployed links self-contained. Verify URLs against allowed sources independently of prices and dates. |
| 11 | `assets/skills/cafleet/reference/cli.md:239,252,436` carries an empty error table and stale counts | Defer to a reference cleanup. Point to actual errors, describe the membership rule and check rendered rows, exit class and both preset permissions. |

#### Design workflows and project instructions (`design-skill`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `assets/skills/cafleet-design-doc/reference/coordination.md:49` and the execute roles abbreviate the required heading | Schedule G3, verbatim step pointers. |
| 2 | `assets/skills/cafleet-design-doc/execute/roles/verifier.md:40` can signal completion with a required evidence gap | Schedule G3, explicit result routing. |
| 3 | `assets/skills/cafleet-design-doc/execute/execute.md:32,44,48` requires evidence but provides no success handoff | Schedule G3, authorized destination and fresh-reviewer access. |
| 4 | `assets/skills/cafleet-design-doc/create/create.md:15,27` and `assets/skills/cafleet-design-doc/create/roles/drafter.md:47` select resume differently | Defer until a reviewer-only or user-marked fixture yields conflicting initial actions under the current startup instructions. Have the Director pass one fresh/resume/review mode and trace clean, missing, reviewer-marked and user-marked files before any edit. |
| 5 | `assets/skills/cafleet-design-doc/reference/coordination.md:79` uses committed history to inspect pending commits | Defer until a dry run with pending edits shows that the prescribed review omits a candidate hunk. Trace staged, unstaged, untracked and mixed test/implementation hunks against the intended candidate. |
| 6 | `assets/skills/cafleet-design-doc/execute/execute.md:40` omits the FIXME inspection/release handshake in `assets/skills/cafleet-design-doc/execute/roles/programmer.md:30` | Defer until a two-role FIXME walkthrough reaches a missing Director release or assigns a marker beyond its owner. Walk a source marker, a test-region marker and an unrelated marker through bounded ownership and acknowledgment. |
| 7 | `assets/skills/cafleet-design-doc/create/create.md:49`, `.claude/skills/clean-docs/SKILL.md:161` and `.claude/skills/skill-author/SKILL.md:68` prescribe conflicting teardown sequences | Defer until a teardown walkthrough demonstrates conflicting next commands or identifies evidence that must precede deletion. Identify workflow-specific evidence gates, then trace final poll, idle/busy cleanup and failed deletion under the Director shutdown owner. |
| 8 | `.claude/skills/clean-docs/SKILL.md:289` scans the repository with exclusions alone | Defer until a disjoint-slice fixture reports an out-of-slice match under the documented command. Combine assigned positive pathspecs and shared exclusions, then compare two disjoint slices against whole-tree eligible results. |
| 9 | `.claude/skills/clean-docs/SKILL.md:493` can approve rows still under revision | Defer until a mixed-row artifact reaches approval with outstanding required wording or P4 acceptance. Resolve when a rewrite becomes final. Test rejected, reviewer-final rewrite, pending revision and outstanding P4 decision in a mixed artifact. |
| 10 | `.claude/rules/code-quality.md:15` allows defaults based solely on external origin | Defer until a review fixture shows that the external-input exception accepts a missing required field under its actual contract. Review absent optional, absent required and malformed supplied inputs under their actual contracts. |
| 11 | `assets/skills/cafleet-design-doc/create/roles/reviewer.md:21` and `assets/skills/cafleet-design-doc/execute/roles/reviewer.md:22` duplicate the coordination taxonomy | Defer until the next taxonomy edit. Keep the tag registry at the owner and verify both phases' issue placement, approval and execute-only blocker. |
| 12 | `.claude/skills/clean-docs/SKILL.md:103,115,139` and `.claude/skills/clean-docs/roles.md:45,80` repeat duties and workflow gates | Defer until clean-docs row and scope decisions land. Trace each role's first action, owned writes, denial staging and exit signal from its entry point. |
| 13 | `CLAUDE.md:15,27`, `.claude/skills/update-readme/SKILL.md:19` and `.claude/rules/documentation-maintenance.md:161` duplicate project rules | Defer to entry-point cleanup. Route to each owning task/test/numbering/overlay rule and verify its exceptions and ordering remain discoverable. |
| 14 | `.claude/skills/skill-author/SKILL.md:16` repeats broker startup, prompt, poll and dispatch procedures | Defer until the next author-guide revision. Keep one worked assignment and reconstruct ready, escaping, missing BASE and revision through its links. |
| Supplement | `.claude/skills/clean-docs/roles.md:19` links to literal `#<name>` | Schedule G3. Link to the backend reference, then select the heading matching `CODING AGENT`. This link was found during the Director's check of 227 relative links. |

#### Specification, documentation, packaging and CI (`docs-build`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `SPEC.md:2150,2945`, broker CLI reference and member/backend concept pages skip eligible compact forms | Schedule G2, one preview selection rule per audience. Delivery 5 is an independent runtime optimization. |
| 2 | `docs/docs/mixed-backend-team.md:62` treats send confirmation as delivery evidence | Schedule G2, persisted message ID versus asynchronously observed preview. |
| 3 | `docs/docs/contributing.md:10` assigns retired work to the extensions tree | Defer until the contributor map is next edited. Describe installed backend extensions and check actual OpenCode configuration/record responsibility against §6.3 and §6.7. |
| 4 | `src/assets.rs:134,168` repeats replacement of preset/extension files | Defer until setup changes. Compare symlink replacement with referent intact, existing directory removal, failure context and success reporting order. |
| 5 | `.github/workflows/ci.yml:16` enumerates the full task/platform product | Defer until editing CI. Expand both representations and compare task, runner, check name, conditions, cache keys, Linux format step and full native macOS tests. Owns tests 5. |
| 6 | `README.md:33` copies the release target list | Defer to the next release-doc edit. Keep the archive naming pattern, selection and extraction command, and check each generated archive separately from Homebrew bottles. |
| 7 | `build.rs:22,50` describes a broader exclusion than the dot-prefix walker implements | Defer until the next build-walker edit. State and inline the actual filter, then compare sorted keys and embedded bytes. |
| 8 | `build.rs:13,63` can package skill paths whose direct child has no installable manifest | Defer the packaging policy until a disposable valid/orphan/missing-manifest build fixture reproduces setup/doctor disagreement. Adopt explicit ownership for every emitted file before releasing the change. |
| 9 | `src/assets.rs:204` checks any execute bit while the plugin uses effective-user X_OK | Defer until an isolated non-root check establishes intended caller identity. Compare regular/non-file/missing and inapplicable execute-class cases and retain read-only diagnosis. |

#### Runtime permission and input boundaries (`crosscut`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `src/runtime/input_client.rs:847,992` reconstructs the same event twice within one transaction | Defer until F6 lands and permission query work is measured. Share event views within a transaction, revalidate around health/exchange under the original lock and deadline, retain current-open inspect versus historical respond after exchange. Owns pty 2. |
| 2 | `src/runtime/input.rs:241,1612,2205` hashes receipt-free requests | Defer until changing admission types. Carry receipt identity only in durable variants, preserve preview diagnostic keys, ordinary idempotency, zero answer/preview receipts and per-write validation. |
| 3 | `src/runtime/input.rs:4049` owns durable zero-byte reselection SQL and receipt-cache publication | Defer until the next receipt storage edit. Put compare/update/reread in the caller's broker transaction and install in cache only after commit. Compare changed row, injected timestamp and receipt-free preview. |
| 4 | `src/runtime/input.rs:1993,2034` enriches several results with the same checkpoint | Defer until editing result projection. Compare historical/live/query outputs for queued, zero, in-progress and settled rows, retaining stage/sequence differences and receipt-free shapes. |
| 5 | `src/runtime/control.rs:854` permits invalid permission outcome pairs and missing nonaccepted reasons | Schedule F6. |
| 6 | `src/runtime/input.rs:1505,4907` retains answered IDs after their episode | Defer the stale-response contract until a service-level reproduction isolates confirmed closure or supersession. Require structured duplicate refusal after the first byte within the episode, zero bytes for a stale request, and a fresh answer for the new episode. Distinguish redraw, token refresh and intermediate plan stage from closure before specifying the stale diagnostic. |

#### Rust fixtures, harnesses and CI (`tests`)

| ID | Evidence and candidate | Disposition |
| --- | --- | --- |
| 1 | `src/coding_agent/catalog.rs:4490` and tracker/scenario tests reparse cached screens | Merge with backends 2, including byte-renderer and cursor/mode tests. |
| 2 | `src/runtime/service.rs:522,546` and observation fixtures duplicate runner defaults | Defer until changing a dependency field. Centralize ordinary defaults, verify each capture's explicit disabled sweep, injected clock and failure override in test and ordinary builds. |
| 3 | `src/runtime/service.rs:7310,7425,7446,7522` repeats settled scenario setup | Defer to the next harness change. Reuse the constructor only for settled cases and retain per-test paint ownership, timing and park state. |
| 4 | `src/runtime/diagnostics.rs:124` and broker runtime tests duplicate entry/time fixtures | Defer until either fixture changes. Place shared construction with the record owner and compare independent storage, eviction, repeats and loss counts. |
| 5 | `.github/workflows/ci.yml:15` enumerates the matrix identified in docs-build 5 | Merge with docs-build 5. |
| 6 | `src/coding_agent/mod.rs:592,1090` and `src/runtime/system.rs:782` repeat executable-stub retries | Defer until changing subprocess fixtures. Keep transient error predicates by type, a fresh deadline per attempt and existing exhaustion behavior. |
| 7 | `src/runtime/system.rs:815` charges fixture retries to the one-second performance bound | Defer the acceptance-policy change until a controlled transient-then-success case and slow-success control show what the threshold measures on both CI hosts. Track separately from tests 6. |

---

## Implementation

> Task format: `- [x] Done task <!-- completed: 2026-02-13T14:30 -->`
> When completing a task, check the box and record the timestamp in the same edit.

### Step 1: Correct the operator and agent guidance

- [x] Start with the G2 preview cross-references in `SPEC.md`, then correct the affected `docs/` preview and send pages. Check whether the README entry point needs an update and complete any affected README edit before editing skills. <!-- completed: 2026-12-02T02:05 -->
- [x] Apply G1–G3 to the affected `assets/skills/` references, role prompts and workflow instructions. Update the project-local clean-docs backend link after the bundled skills. <!-- completed: 2026-12-02T02:05 -->
- [x] Run the G1 model-selection cases, G2 reconciliation, poll, preview and send walkthroughs, and G3 named-step, mixed-results and evidence-retrieval walkthroughs in both BASE modes. Check command arguments against the parser, membership against storage and modified skill/rule links against their headings. Build the site with `mise //docs:build`. <!-- completed: 2026-12-02T02:05 -->

### Step 2: Restore unpublished result replay

- [x] Establish the F1 mixed-run/receipt regression at the broker boundary and exercise both service and recovery publication. Record the omitted row on the baseline. <!-- completed: 2026-12-02T02:05 -->
- [x] Replace the null-sensitive subtraction in the shared query. Verify isolation, exact event/inbox association and idempotency on replay. <!-- completed: 2026-12-02T02:05 -->

### Step 3: Isolate SQLite completion budgets

- [x] Reproduce F2 with a cancellable outer scope, durable completion write and nested cancellation. Cover restoration after ordinary return and unwind. <!-- completed: 2026-12-02T02:23 -->
- [x] Apply the effective frame slice and hook lifecycle in `src/db.rs`. Run the database deadline and lifecycle cases and inspect the committed row independently of the outer return status. <!-- completed: 2026-12-02T02:23 -->

### Step 4: Make park release and shutdown recoverable

- [x] Reproduce both stale-owner interleavings with two Director sweeps. Verify conditional settlement, the locked pre-submit identity/deadline check, sole submit by the winner and matching consumed-park cleanup after a real poll. <!-- completed: 2026-12-02T03:19 -->
- [x] Reproduce the between-passes stop through the real sweep thread. Finalize the owned park under its shutdown bound and verify both typing counts and a storage failure. <!-- completed: 2026-12-02T03:19 -->
- [x] Reproduce the member stamp failure and retry. Use the owned stamp as the single mutation for an expired second park and verify head advancement, cause, byte/typing counts and the first-typing case. <!-- completed: 2026-12-02T03:19 -->

### Step 5: Protect runtime files on first use and startup

- [x] Reproduce F4 partial visibility with synchronized creators. Publish the synced private manifest exclusively, validate a competing winner and inspect final and temporary paths after success and injected failure. <!-- completed: 2026-12-02T03:19 -->
- [x] Reproduce the growing descriptor at startup, share the bounded reader and check the actual byte count before parsing. Exercise exact/over-limit and pinned recovery reads. <!-- completed: 2026-12-02T03:19 -->

### Step 6: Bound interrupted subprocess poll waits

- [x] Establish F5 with controlled poll interruptions and an advancing clock. Sample the remaining poll budget after draining and run streaming, child-exit and inherited-pipe cases. <!-- completed: 2026-12-02T03:25 -->

### Step 7: Reject invalid permission replies at decode

- [x] Establish F6 with malformed replies through control and CLI, then validate the permission result domain. Compare every legal pair, ordered fields, nullable accepted reason, error timing and ordinary queued submission. <!-- completed: 2026-12-02T03:25 -->

### Step 8: Remove redundant work from three hot paths

- [x] Characterize R1, replace sequence-only snapshots in the transport and health paths, and verify proof validity and zero snapshot construction in those paths. <!-- completed: 2026-12-02T03:46 -->
- [x] Characterize R2 through message poll and member show, move every presentation builder inside its selected closure and verify actual projection counts, output bytes, single poll consumption and error/probe order. <!-- completed: 2026-12-02T03:46 -->
- [x] Characterize R3, make window selection single-pass, and compare ordered geometry probes, decision counts, occupancy and resulting layout for all specified boundaries. <!-- completed: 2026-12-02T03:46 -->

### Step 9: Verify the complete tranche

- [x] Run `mise //:test` and `mise //:lint` on the completed change and record commands, failing-baseline/passing-fix evidence, final suite results, ignored-test changes and the G-package walkthrough results for review. Reconcile every scheduled register row to its passing package and every merged row to its owner. <!-- completed: 2026-12-02T03:54 -->

The independent review added F3 coverage for shutdown during SQLite read and write waits, shutdown after a committed park reaches its write deadline, and shutdown with a retained pending reservation after a refused stamp. It also covers cleanup retries, real polls during pane capture and after a failed late stamp, and the sole uncertainty diagnostic for a pending late stamp failure. The R1 health check counts snapshots inside the runner for each request. All nine checks failed with their previous behavior restored. The full suite passed with 1,580 tests, 0 failures and 11 previously ignored tests. Clippy, rustfmt and the documentation build passed.
