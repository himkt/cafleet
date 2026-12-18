# Repository simplification

**Status**: Complete
**Progress**: 44/44 tasks complete
**Last Updated**: 2026-12-18

## Overview

Consolidate repeated instructions within each audience’s documentation and reuse validated data while it remains current. Start with misleading instructions and ineffective tests, then remove repeated parsing, copying and database reads in independently reviewable steps. Measure the cost of long histories and embedded screens before deciding on any change to storage or packaging.

## Background

At `35ee2fdd`, 40 investigation reports covered the working tree. Comparing the combined path lists as a multiset with `git ls-tree -r --name-only 35ee2fdd` accounted for all 378 tracked entries exactly once, including both symlinks and the logo. The review covered inline tests, configuration, lockfiles and structured assets. Ignored files, local installations and build outputs fall outside that inventory. The local reports and independent checks are in this design's `.audit/` directory. All work below can proceed from the tracked files alone.

| Evidence at the audit revision | Decision |
|---|---|
| 263 historical designs occupy 9,179,274 bytes. Designs 0000243, 0000255 and 0000264 explain fixture provenance, conformance and the current delivery protocol. | Keep history intact. Use the tracked contracts and consumers to resolve superseded instructions. |
| The profile sources occupy 5,125,246 bytes. Within each backend, comparing decoded screens by sorted keys gives 716 distinct values for 733 IDs. | Keep every ID, measurement and independent oracle. Equal content can record different geometry, reset or whitespace conditions. Share the work of reading it. |
| `SPEC.md` has 5,215 lines, including 1,507 lines of fenced terminal vectors. The Rust tree under `src/` has 129,060 lines including test code. | Reduce repeated decisions and execution costs. Retain executable inputs, distinct failure cases and reproducible examples. |
| All locked Rust packages and both sets of site dependency snapshots were reachable. | Keep the dependency graphs and platform variants. Multiple versions alone give no removal case. |

The audit established control flow, counts and an isolated SQLite result. Application latency, binary savings and native compatibility remain unmeasured.

## Success Criteria

- [x] Each duplicated procedure below has one detailed owner per audience. Each of the four documentation surfaces is smaller in aggregate, with working anchors, runnable examples and a recorded before/after comparison.
- [x] The §8 SQL, all 88 ordered §9.2 vectors, complete profile sources, historical designs and model data retain their original bytes. Every screen still goes through strict conformance.
- [x] Corrected negative cases reach the intended checks. Distinct corruption, concurrency, privacy, partial-write and recovery assertions survive fixture consolidation.
- [x] Traces show one fleet check before registration writes, one initial event load per permission transaction and one parent validation per distinct queued run in a sweep, excluding the independent target check.
- [x] Counters show zero intermediate Director relay snapshots, one frame for preview inspection and marker observation together, and zero suffix-buffer copies across short literal writes. Member observation sequences and emitted bytes match the baseline.
- [x] Rust and site gates pass. Both experiments produce reproducible comparisons and separate recommendations, with the shipped schema and profile loading unchanged.

---

## Specification

### Scope and review order

Each implementation heading is a review boundary. Steps 1–5 address reader errors and repeated documentation first. Steps 6–7 strengthen the tests that protect subsequent edits. Steps 8–10 simplify local ownership and decoding. Steps 11–13 touch transaction, terminal and write boundaries and require focused comparisons before proceeding. Steps 14–15 isolate build work and experimental decisions. A failed comparison blocks the affected change. Prioritize the corrections in Steps 1–4 and 6, repeated full-corpus work in Step 7 and the bounded reductions in Steps 11–13 over cosmetic changes.

Use the same revision pair, pinned tools, selected tasks, host and inputs for each comparison. Record changed paths, removed duplicate work, checks run and any observed differences in the step review. For prose, count UTF-8 bytes by surface (`SPEC.md`, site Markdown, bundled skill Markdown and contributor rules plus local skills) and inspect the changed passages. Preserve readable formatting. Record README and preset changes separately. Update affected surfaces in order from SPEC through site, README, bundled skills and project rules before changing code. Keep SPEC sufficient for independent reimplementation, the site usable by operators and the installed skills self-contained. Use `update-readme` for SPEC reconciliation and any affected README content.

### Contracts across steps

| Boundary | Required behavior |
|---|---|
| Command and wire | Preserve argv, parsing and validation order, exit status, stdout and stderr bytes, help, ordered JSON keys, omitted versus null fields, exact decoding and payload limits. Preserve private-field redaction and digest inputs. |
| Database and lifecycle | Share validated data only within the same unchanged snapshot. Retain independent checks after locks, waits, writes and exchanges. Keep version and identity checks, WAL safety, ownership, ordered transactions, compensation, cleanup, error precedence and deadlines. |
| Delivery | Automatic delivery targets the oldest queued row. A complete literal write becomes `sent` before Enter. Zero stays queued, partial or uncertain writes become `manual_only`, and a failed recording after possible I/O fences delivery. Poll consumes queued and manual-only rows newest first. Recover sent text by ID. |
| Authority | Preserve fresh editor, focus, plan, generation, token and per-stage checks. A continuous episode can acquire a new token. A suggestion grants no authority. Retain operator relay, manual handling of unsupported forms, uncertainty barriers and distinct explicit-input receipts. |
| Tests | Follow `.claude/rules/code-quality.md`. Keep tests with their owning entry point, shared support beside its type, named table cases, independent expected values, injected clocks and the service scenario harness. Use real resources for observable filesystem, lock, process, PTY and socket effects. |

### Decisions reserved for separate work

| Trigger for reopening | Required evidence and decision |
|---|---|
| Faster fleet deletion, recovery reads or doctor inventory | Placement-only checks can skip path or table failures. A joined inventory changes concurrent snapshots. Compare damaged rows, changing owners, live replacement, partial deletion and error order before selecting a weaker read or a new snapshot boundary. |
| A fault at shutdown or takeover | Reproduce expiry after registration commit, a late process-group survivor, unrelated lock acquisition errors or missing-path diagnostics. Specify compensation, survivor handling, failure classification and any gap counter separately. |
| Inconsistent observable result | Reproduce settlement before same-sequence event retry, stale-drain error precedence, a busy Director's reason and sampling cadence, or a late duplicate answer. Resolve the expected result before changing a contract, timing or retention. |
| Broader or narrower acceptance | Require explicit contract review for capture depth overflow, malformed server discovery, launch hints and help, corrupt doctor states, multi-rule selection, preview scalar ceilings, geometry keys or removal of accepted wire values. |
| Different operational obligations | Review teardown checkpoints, cumulative Git evidence, reviewer handoff, persistent verdict syntax, model selection, extension storage failures or PR artifact access with their consumers before changing them. |

### Experiments and decision rules

Use disposable data and independent control and candidate builds. Record revision, machine, tool and SQLite versions, flags, dataset generation, cache state, run order, raw samples and failures. Alternate variants after warm-up. Repeat each timing workload in at least five paired batches, report medians and ranges and use enough operations per batch to report p95 for repeated requests. Compare against repeated unchanged controls to estimate noise. Treat overlap with control variation as inconclusive. Treat any reproducible adverse shift beyond that variation as a material regression. A favorable result supports a separate proposal only.

**SQLite.** In a Python SQLite 3.54.0 in-memory trial using only the messages table and its indexes, 10,000 sent rows for one recipient took about 60,011 VM instructions for empty pending selection, 60,012 for maximum incoming creation time and 50,013 for latest completion. Candidate indexes gave 10, 16 and 12 respectively. The queued head already took about 10. These are isolated statement counts.

Repeat with bundled SQLite, the complete §8 schema, foreign keys and file-backed WAL. Compare baseline, individual candidates and their smallest useful combination. Test `(to_member_id, status_timestamp)` filtered by the exact pollable predicate and separately by completed status, plus unrestricted `(to_member_id, created_at)`. Retain the queued-head index. Compare 100 and 10,000 rows per recipient with sent-only histories and mixed histories at 1% and 50% pending. Split pending rows evenly between pollable states where possible, split remaining rows between sent and completed, and include skewed recipients and tied times. Restore the same seed before each consuming run. Include concurrent send, poll, status transition and list operations. Collect plans, VM steps, read and write latency, lock waits, busy outcomes, database and WAL sizes. Recommend only candidates that improve representative long-history reads beyond noise, preserve order and results, and show no material write, contention or small-history regression. Report added bytes and trade-offs for approval.

**Profile embedding.** Compare identical release builds with the full sources and a disposable build-time projection omitting only `screens` from runtime input. Retain strict source validation and full-source tests in both builds. Compare compiled profiles, selections, diagnostics and replay results, including malformed sources, missing fields, duplicate keys and profile-only rebuilds. Measure raw and compressed binary size, clean and incremental build time, first catalog access in fresh processes and peak memory. A recommendation requires exact parity, reliable regeneration, a repeatable reduction in distributed size or first-use cost and no material build or memory regression. Account for the new build logic. Keep the full embedding when the benefit is inconclusive.

---

## Implementation

### Step 1: Consolidate the standalone specification

- [x] In `SPEC.md` keep message validation and ordering in §6.2, command effects in §6.3, mode and launch facts in their §6.9 and §6.7 owners, and PTY accounting in §6.9. Replace redundant descriptions with section references. Retain stdin timing, deadlines and exact error strings. Correct capture targeting to allow the Director and reuse the list/show first lines including `window`. <!-- completed: 2026-12-18T21:48 -->
- [x] Give the event envelope, lifecycle keys, focused-choice algorithm and receipt projections one definition each. Keep kind-specific action literals and triggers. Verify omission of `delivery` on permission responses, retained method after uncertain reconciliation, and token changes on focus against `src/output/json.rs`, `src/runtime/control.rs` and `src/runtime/input.rs`. <!-- completed: 2026-12-18T21:48 -->
- [x] Align deletion with `src/cli/fleet.rs` and `src/runtime/recovery.rs`. Require terminal status plus completed cleanup for the settled shortcut. A refused live shutdown stops before close. In §6.7, require automatic approval-form coverage within documented layouts and retain manual handling beyond them. Compare numbered anchors, executable blocks and ordered wire examples against the baseline. <!-- completed: 2026-12-18T21:48 -->
- [x] Align §6.9 Queue housekeeping with `src/runtime/input.rs`. While input is unfenced, check blockers first in a separate transaction for a nonempty FIFO. An empty FIFO clears the wait without a read. Pending finalization skips the sweep. Otherwise sweep queued receipts and check the target when the FIFO has entries or an active deferred attempt has written zero bytes. Dispatch checks unresolved ordinary attempts. Deferred preflight retries finalization. <!-- completed: 2026-12-18T21:48 -->

### Step 2: Shorten the operator journey

- [x] In `docs/docs/concepts/`, keep launch and polling with Director, mode and coverage differences with coding agents, and event consumption, request preservation and symptom-to-action recovery with members. Replace field inventories and repeated thresholds with owner links. Move framing beside prompt/exec. Keep the worked receipt example in `mixed-backend-team.md` and resolve pending polls before deletion. <!-- completed: 2026-12-18T21:48 -->
- [x] In `docs/docs/contributing.md`, separate release probes by operation. A persistent edit detected before verified prompt/exec submission withholds Enter and yields `uncertain` with `literal_mismatch` at the partial stage. A key racing the final check can join submission. Editing a staged message cancels automatic Enter. Correct the extension description to cover goal tools. Preserve both multiplexer probes. Align `docs/docs/concepts/coding-agents.md` with §6.7 and limit automatic Claude dialog dismissals to verified Director auto mode. Check Quickstart, pane-size links, verified auto versus relay, clipped forms, uncertain receipts, resize and recovery in rendered HTML and Markdown. Retain copyable setup and README pitch. <!-- completed: 2026-12-18T21:48 -->

### Step 3: Reduce installed agent reading

- [x] In `assets/skills/cafleet/`, keep tag actions in Receive, wire examples and delivery reporting in `cli.md`, and verification and recovery in `director.md`. Use `event show` for durable association and closure, `permission inspect` for visibility and token, and `input show` for receipts. Keep two stall timers distinct. Distinguish singleton flags from repeatable setup selections, a manual Director from missing geometry, and degraded observation from an optional writer diagnostic. <!-- completed: 2026-12-18T21:48 -->
- [x] Consolidate stall lookups, provider validation and operator-mediated OpenCode repair. Keep compact prompts and describe the assignment as a native argv element. Scope ordinary members to runtime bindings, applicable notes and role requirements, keeping full selection data for Directors. Shorten both OpenCode preset bodies to the installed procedure plus mode-specific handling. Check unchanged frontmatter, distinct shell policies and both custom-database delivery tags without a checkout. <!-- completed: 2026-12-18T21:48 -->

### Step 4: Unify authoring and workflow guidance

- [x] Use the ordered Template in `.claude/rules/documentation-maintenance.md` once. Link the contributor procedure for dated evidence in candidate designs, §6.7 verdicts and goal mechanisms, `director_pty` frontend/version and installed eligibility caveats. Recheck roles when profile or evidence changes and retain catalog freshness and refresh ownership. In `code-quality.md`, distinguish normative profile conformance from incidental asset snapshots. <!-- completed: 2026-12-18T21:48 -->
- [x] In `assets/skills/cafleet-design-doc/`, factor common spawn values into Dispatch and reviewer outcomes into Coordination. Distinguish findings from marker-free approval. Move execute-only Git detail to its Director. Compare rendered prompts for every role and Drafter mode, missing BASE and explicit databases, allowing only the intended reading-scope change from Step 3. Verify role-first startup, clarification, review and finalize cues. <!-- completed: 2026-12-18T21:48 -->
- [x] In `.claude/skills/`, link shared bootstrap and reconciliation rules from `skill-author` and `update-readme`. Factor common `clean-docs` prompt lines and role reporting. Use literal positive pathspecs per scanner before exclusions and skip empty slices. Compare disjoint hit sets with the whole sweep, including rechecks. Preserve discovery, individual acceptance and teardown. <!-- completed: 2026-12-18T21:48 -->

### Step 5: Simplify site rendering

- [x] Replace the copied home layout and Markdown renderer in `docs/theme/index.tsx` with the original theme's `HomeHero` wrapped to supply the existing iframe. Keep upstream exports. Remove ineffective link configuration in `docs/rspress.config.ts` after proving a broken local link fails a disposable production build. <!-- completed: 2026-12-18T21:48 -->
- [x] Compare the home Markdown and `llms-full.txt` section, HTML actions, video attributes, footer, piped table cells and layouts on each side of 1000 px. Check repository and installed relative links separately from the site build. <!-- completed: 2026-12-18T21:48 -->

### Step 6: Repair weak regression tests

- [x] In `src/runtime/{artifacts,recovery}.rs`, mutate the nested `LaunchDescriptor.identity` in the six cases currently adding unknown root keys. Require successful typed decoding, then the specific identity mismatch or missing run. Retain separate unknown-field, epoch, historical-owner and secret checks. Isolate each liveness witness with the other two absent. Use `Evidence::Alive` for the PID case and `Evidence::Terminated` for the lock and matching-health cases. Require successful recovery with `LiveOrUnreachable`, unchanged rows and no takeover or cleanup in every case. <!-- completed: 2026-12-18T21:52 -->
- [x] In `src/broker/messaging.rs`, tie timestamps and fail the lower ID after a higher-ID update, proving full rollback. In broker runtime tests replace empty error matches with missing-row and stale-token checks. Require the duplicate-answer rejection in `src/runtime/input.rs` to have the expected reason, zero bytes and unchanged offers. <!-- completed: 2026-12-18T21:52 -->
- [x] In `src/coding_agent/catalog.rs`, start from a valid synthetic composer and remove only the empty observation to reach the intended refusal. Use the complete `expected_literal` directly for geometry fit. Exercise an exact-width exec fixture where adding a second prefix would wrap. In `src/output/json.rs` iterate every applicable delivery case and assert literal dispatch expectations and key order. Keep decoder coverage independent of producible statuses. <!-- completed: 2026-12-18T21:52 -->

### Step 7: Share fixture work

- [x] Borrow the strict cached profile tree in catalog, detector and observation tests. Clone only mutation targets. Use `replay_fixture_value` or `replay_as_captured` for parsed screens. Keep original-byte parsing, duplicate-key failures, independent expected observations, cursor and alternate-screen overrides, masks, style layers, wrap and painted-width checks. Compare full replay results and count deep clones on read-only paths. <!-- completed: 2026-12-18T22:00 -->
- [x] Use initialized in-memory connections for isolated schema and broker tests. Exercise `register_fleet` directly, replace test-only registration adapters and construct the intended placement before registration. Retain real reopen, WAL, competing connection and lock cases. Move deadline-only checks to `src/db.rs`, share held-reader support there, and use one typed run per doctor formatting test. Seed healthy homes with the installer, then mutate the tested path. Preserve independent installation path and byte assertions. <!-- completed: 2026-12-18T22:00 -->
- [x] Consolidate bounded child execution in `src/cli/mod.rs`, keeping caller timeouts and cleanup. Reuse catalog definitions in service scenarios and diagnostic constructors beside their types. Remove the unused `BufferedTail` hook and its trait forwarding after confirming no producer in the harness. Verify injected faults, real shutdown draining, queued results and post-exit loss accounting. <!-- completed: 2026-12-18T22:00 -->
- [x] In `src/runtime/observation.rs`, remove the test recorder’s unused pattern compiler, empty pattern and sensitive-rule lists and their branches from `NativeCapturePolicy` and `NativeCapturePort::project`. Keep mask validation and the fallible detector call. Replace text and field buffers with checked byte counts. Count one LF per unwrapped row only for the grid source limit. With a fixed clock, compare rectangular masks covering either half of a wide cell, grid and title withholding on layout mismatch, detector errors, wrapped rows at and over the byte limit, scratch and projected capacity, deadlines and serialized limits. <!-- completed: 2026-12-18T22:00 -->

### Step 8: Simplify CLI and installation paths

- [x] In `src/cli/member.rs`, scan prompt literals and slots once before allocation and render the allocated ID without reparsing replacements. Test adjacent IDs, escaped braces, Unicode, literal braces in URLs and syntax-before-citation errors. Preserve one prompt argument and launch preflight order. Move the prepared spawn specification into the descriptor in `src/runtime/lifecycle.rs`. <!-- completed: 2026-12-18T22:09 -->
- [x] In `src/cli/setup.rs`, keep doctor status and row types local, resolve configuration once per backend and retain independent executable discovery. Share owned preset and extension file replacement in `src/assets.rs`. Check invalid overrides, the fixed OpenCode skill root, symlinks, blocked parents, record-write failure, partial output and ordered parallel probe results. <!-- completed: 2026-12-18T22:09 -->
- [x] In `src/cli/member.rs` and `src/multiplexer/`, share capture validation and suffix slicing, retaining backend-specific reads. Move raw content and compute read-time metadata and digest only for JSON. Verify visual blanks, CR redraws, ANSI, Unicode, over-returned rows, trailing LF and output failures on both adapters. <!-- completed: 2026-12-18T22:09 -->

### Step 9: Remove duplicate serialization

- [x] Serialize `PermissionInspection` and `DeliveryProjection` in declaration order. Share an explicit ordered permission response projection between `src/runtime/control.rs` and `src/output/json.rs`. Add CLI wrappers only at output. Exercise real lazy emission through shared test capture, including structured rejection before error and silence for malformed replies. <!-- completed: 2026-12-18T22:09 -->
- [x] Route valid control frames from one recursively unique JSON value and deserialize by reference. Keep the routing probe on strict-parse failure for exact diagnostics and retain canonical shape comparisons. Check nonobjects, duplicate kinds in both orders, nested duplicates, versions, nullable keys, private canaries and the 65,536-byte boundary. <!-- completed: 2026-12-18T22:09 -->
- [x] In `src/digest.rs`, sort disposable values recursively and encode once, preserving ordinary field order elsewhere. Fill a single lowercase hex buffer. In broker runtime events, validate identity fields and hash once at metadata creation. Recompute at each independent trust boundary. Compare canonical bytes and digests for nested arrays, Unicode, controls and leading zeros, plus tampering failures. <!-- completed: 2026-12-18T22:09 -->

### Step 10: Clarify adapter and extension ownership

- [x] Move validated herdr envelope results and borrow pane and split arrays. Validate moves before taking the result so failures retain the complete object. Pass the closed window with the bounded adapter through `src/cli/fleet.rs` for one restoration attempt. Narrow `src/pane_lock.rs` deletion revalidation to the borrowed snapshot and connection. Check sorted guards, replaced inodes, missing panes, both layout directions, close failure and post-commit restoration. <!-- completed: 2026-12-18T22:09 -->
- [x] In `assets/extensions/opencode/cafleet.ts`, share goal-tool authorization and serialized execution. Track sessions awaiting progress with a set. Remove a settled queue tail only when still current and return original failures. Retain first-touch, generation and inbox state. Extend the installed Node harness in `src/assets.rs` to capture tools and events. Test refusal before storage, overlapping failed and blocked calls, failed progress, interrupt and both pause limits. <!-- completed: 2026-12-18T22:09 -->

### Step 11: Reuse validated database reads

- [x] Change `trace_statements` in `src/db.rs` test support to accept `FnOnce(&mut Connection) -> T`. Adapt shared-reference callers with closures. Trace the production transactions in `register_pending_run`, `inspect_permission_with_host`, `prepare_response` and `queue_housekeeping`. Count transaction delimiters separately from the statements under test. <!-- completed: 2026-12-18T22:16 -->
- [x] In `src/db.rs` and `src/db/wal_preflight.rs`, share classification after the readability probe on pinned snapshots. Read application ID once and run the emptiness query only for zero. Retain the existing failure order on foreign and malformed files, keeping a read wherever its omission would hide a failure. Preserve WAL fallback codes, exact empty-file rules and live autocommit checks. Trace four statements for a current pinned classification including the probe. Exercise foreign, malformed, WAL-only, missing-SHM and concurrent initialization cases. <!-- completed: 2026-12-18T22:16 -->
- [x] Return the validated Director ID from `register_member_rows` and reuse it in `register_pending_run`. Keep the post-insert ownership check. In missing-path recovery pass the checked takeover record through the callback within the same transaction. Verify inactive Director, rollback, ordinal, epoch, placement and deadline failures. <!-- completed: 2026-12-18T22:16 -->
- [x] In `src/runtime/{input_client,input}.rs`, separate loading from association checks and bind the initial event view to its requested ID. Preserve missing-interaction-first inspection and expected-run-first response, association before epoch, fresh lock and health checks and historical validation after a closing answer. Trace both paths and test copied databases and sender changes. <!-- completed: 2026-12-18T22:16 -->
- [x] In `src/broker/runtime/inputs.rs`, reuse the validated owner run only for matching receipts before the write. For foreign receipts, validate the stored parent before checking the projection and then ownership. Test that error order. After a successful compare-and-set, keep `update_input` calling `get_input` to reload the receipt and parent. Verify rollback of both changes when an update trigger corrupts the parent. <!-- completed: 2026-12-18T22:16 -->
- [x] In `queue_housekeeping`, iterate borrowed FIFO entries with a prepared query. Validate each distinct parent once per sweep and check the target independently. Finish validation and commit before acting on the first changed state. Trace the Step 1 gates with empty and populated queues, including a target-only sweep for an active zero-byte attempt, a pending finalization with a separate blocker check, the unresolved-input query at dispatch and the retry in `deferred_preflight`. Test missing, corrupt and foreign rows, contention and independent blocker timing. <!-- completed: 2026-12-18T22:16 -->

### Step 12: Reduce terminal and observation work

- [x] In `src/runtime/transport.rs`, offer lazy intermediate snapshots to observers. Only the Director relay skips construction. Forward both deadline checks and preserve every parser step, sequence, failure and remainder. In `preview.rs`, share one frame and inspection with marker observation for both roles. Check `SNAPSHOT_COUNT`, ANSI-heavy drains, transient forms, resize, edits, manual Enter, paste toggles and final readiness. <!-- completed: 2026-12-18T22:23 -->
- [x] Reuse logical lines across interaction and idle selection in `src/coding_agent/detector.rs` for a single frame. Reuse full lines for empty clipping. Preserve separate rule priorities and visible-interaction checks. Let the observation controller use the detector's selected profile for plans and geometry. Count one line build on panel-free Claude idle inspection and test clipped panels, wide cursors, missing profiles, focus changes and unplanned questions. <!-- completed: 2026-12-18T22:23 -->
- [x] Move transitions through `src/runtime/writer.rs` once. Save sequence before sending and recover the original boxed value on full or disconnected channels. Advance pending and sequence state only on success under the mailbox lock. Check refusal at capacity, evidence rejection, retry ordering, fencing and shutdown. Merge diagnostic retries in order with checked counts before eviction. <!-- completed: 2026-12-18T22:23 -->

### Step 13: Simplify staged writes and shutdown

- [x] Give `ComposerPlan` a literal encoder that reserves the exact buffer and accounts for submit bytes even on previews. Keep prefix outside paste markers and preserve refusal order. Build fetch text only after body selection fails. Retain a ready selection across the database-only admission check. Refresh eligibility, fit and framing on later zero-byte turns. Test mode switches, boundary sizes, fallback and blocked delivery. <!-- completed: 2026-12-18T22:30 -->
- [x] In `InputGuard`, retain one immutable literal buffer and advance a checked offset. Bind each fresh permit and result to the actual suffix and offered length. This removes up to `N(N−1)/2` copied bytes for N one-byte writes. Verify byte identity, interruption, would-block, UTF-8 splits, paste cleanup, terminal short submit and answer writes, uncertain outcomes and reconciliation. <!-- completed: 2026-12-18T22:30 -->
- [x] Keep receipt identity on composer attempts and use interaction identity for answers. Preserve private plans, duplicate exclusion and revalidation at every stage. In `src/runtime/service.rs`, share stopped-result lookup and publication. Native exit records status and stops on fence failure. Orderly cleanup attempts publication and aggregates errors. Drive both with actual receipts, asserting exactly-once results before exit and original deadlines. <!-- completed: 2026-12-18T22:30 -->

### Step 14: Narrow build work

- [x] In `build.rs`, watch the roots passed to table generation and SPEC. Verify visible additions and removals, nested dot exclusions, exact SQL regeneration and profile-only recompilation via `include_str!` in a disposable tree. Keep the Markdown fence parser and installation manifests. <!-- completed: 2026-12-18T22:04 -->
- [x] Express the CI matrix as task × runner. Compare expanded jobs, cache keys, Linux formatting and test flags. Reuse archive names for packaging and upload in the release workflow. Dry-run target names and tar contents and simulate a failed second upload with publication blocked. Preserve permissions, draft and publication gates. <!-- completed: 2026-12-18T22:04 -->

### Step 15: Evaluate experiments and verify the complete change

- [x] Run the SQLite and profile comparisons independently under the controls above, using isolated test-only instrumentation for the bundled engine and `mise //:build` for release comparisons. Report results, limitations and a recommendation for each. Exclude prototype code, indexes and generated projections from the change. <!-- completed: 2026-12-18T22:33 -->
- [x] Recheck all success criteria and removed references in living files. Run `mise //:test`, `mise //:lint` and `mise //docs:build` after the focused checks. Use `mise //docs:install` for a fresh site environment. Compare installed-tree walkthroughs in an isolated home, preserving the active fleet's runtime and assets. Record remaining decisions separately from the reviewed simplifications. <!-- completed: 2026-12-18T22:33 -->

## Verification record

### Steps 1–5

Compared with `35ee2fdd`, using UTF-8 bytes summed over the same tracked paths.

| Surface | Before | After | Saved |
|---|---:|---:|---:|
| SPEC | 514,389 | 508,459 | 5,930 |
| Site Markdown | 93,814 | 86,859 | 6,955 |
| Bundled skill Markdown | 151,740 | 147,954 | 3,786 |
| Development rules and local skills | 71,273 | 64,298 | 6,975 |
| README | 2,923 | 2,923 | 0 |
| OpenCode presets | 4,305 | 2,044 | 2,261 |

Compared the SQL, ordered vectors, numbered headings, model catalogs and preset frontmatter directly. Checked message recovery, permission handling and setup against the CLI and focused tests. Walked the installed instructions across loaders, database choices and role prompts. Split reviewer scans returned the same 218 distinct matches as a single scan.

With the pinned site tools, a disposable broken page link failed the production build. Compared identical content before and after delegating layout to Rspress. Headless Chrome reported matching hero, video and footer rectangles at widths 390, 999, 1000, 1001 and 1440 px. Checked rendered Markdown, literal table pipes, route targets and fragments.

### Steps 6–7

The exact-width exec fixture first failed by predicting two rows for a one-row literal. The corrected fit check passed the catalog, JSON and reply selections (235 tests). Nested identity mutations decoded before the expected refusal. The isolated PID, lock and health cases kept the original owner. Artifact and recovery selections passed 65 tests, and rollback and rejection selections passed 93.

The profile accessor had 21 call sites, including 18 read-only uses that cloned the entire tree. Its borrowed return eliminates those clones. The replay selection passed 379 tests. Seven new recorder cases passed against both implementations with a fixed clock. All 13 capture tests passed on both runs. The real PTY and fault checks included shutdown drainage and queued results. A separate controller injection checked loss after exit. Focused selections passed for service and diagnostics (106), doctor and database fixtures (101) and broker registration (116). These selections overlap. Private socket cases required a host run after sandbox denials.

### Steps 8–10

Checked spawn syntax before registration and used a literal replacement URL containing braces. The prompt and capture selection passed 25 tests, including raw rows, redraws, ANSI, exact JSON, write failures and argv boundaries. Simulated adapters and real pane locks covered missing and moved panes, failed closes, inodes and single restoration after commit (177 passed). Doctor passed 42 cases including reverse-order socket replies, with one child entry ignored. Six installation tests covered symlinks and partial failures.

The control selection passed 156 tests, including strict request routing, exact response bytes and private-field rejection. Thread-local counters recorded one hash on creation, zero for invalid identity and two on readback of the independent evidence copies. Both tampered copies were rejected. The installed OpenCode harness passed 24 Node cases, including blocked and rejected operations, interruption and pause boundaries. A local host stub exercised the tools. The combined `mise //:lint` passed after updating the doctor test to check fixed-size pairs.

### Step 11

Compared traces from the new tests before and after changing production code. Counts exclude transaction delimiters. Pinned current initialization fell from six statements to four including the readability probe. WAL preflight uses the same classification after its own probe. The WAL comparison checked classification and source bytes, including absent shared memory. Independent autocommit checks remain.

Each pre-write registration check and each missing-path takeover lookup fell from two reads to one. For inspection and response, event loads across preparation, lock, health and exchange went from `[2,1,1,1]` to `[1,1,1,1]`. The owned update went from three parent loads to two including the post-write validation. Three queued receipts took six run loads before and four or five after for one or two parents, including three separate target reads. Tests checked the independent blocker, target-only sweep and retry, later-row corruption, foreign parents and trigger rollback. The focused identity, permission and queue selections passed 31, 57 and 49 tests respectively.

### Step 12

The Director relay built 226 and 229 intermediate snapshots in the ANSI tick and bounded drain. Both now build zero, with identical output and final sequence 1,184 after resize. Admission and staged draft each fell from two frames to one for the Director and from three to two for a member including the independent poll. The transient form still produced five snapshots at sequences 17, 18, 21, 22 and 32. The transport and delivery selection passed 124 tests.

Claude idle inspection built four line sets per frame on each fixture. The new counts were one without a panel, two for aligned columns and one for inconsistent separators. Accepted transitions preserved all 64 timestamp allocations and an interior diagnostic repeat preserved both timestamps. The writer and diagnostics selection passed all 32 tests in three runs. The counters measure work and allocation identity, with no latency claim.

### Step 13

For a five-byte UTF-8 literal the test PTY observed offers at offsets 0, 1, 1, 2, 2, 3 and 4, including interrupted and would-block retries. Six of seven offers previously used copied suffixes. All now address the original allocation. The 169 input tests passed before and after the change. Framing checks included the submit budget, paste mode changes before the first write and blocked previews. The shutdown selection passed 25 tests, including two live exits that emitted one result before the exit event and preserved status 0 or 143. Injected failures retained the separate native and orderly policies and deadlines.

### Step 14

Ran 15 offline checks against each variant. Disposable builds used the same cached dependencies and release optimization level 0 for behavior checks. Additions and removals updated every generated table, nested hidden entries stayed out and the 11,649 SQL bytes matched §8. A profile-only edit rebuilt the binary without running the candidate build script. Expanded jobs, caches and Linux flags matched. Real tar with stub executables produced six archives with matching names, paths and modes. A simulated second upload exiting 42 blocked publication under the dependency model. No hosted jobs, cross-compilation or live releases were run.

### Step 15 — SQLite comparison

**Retain the current schema.** The empty poll and the sent-only member list benefited from partial indexes. Each adds write traffic. Revisit the choice with a representative send-to-poll ratio and sustained writer load.

Used `35ee2fdd` on an M1 Max with 32 GiB, Darwin 27.2.0, mise 2026.12.10, Rust 1.100.1, rusqlite 0.43.0 and bundled SQLite 3.54.1. Two independent `mise //:test --locked --offline` builds used the same test profile and a disposable broker harness. Initialized the complete §8 schema, foreign keys and file-backed WAL with 4 KiB pages, synchronous 2 and a 1,000-page checkpoint threshold. Used the histories above plus a recipient with a tenth as many rows and an independent queued transition. Creation times tie every eight messages, pending status times every four. Each consuming request starts from a checkpointed copy. Warmed schema and queued-head reads before timing, with filesystem caches shared.

P indexes pollable status times, D completed status times and R all incoming creation times as defined above. A and B are unchanged controls, Z uses the candidate build without added indexes. Warmed in order A P D R Z PD PR DR B PDR, reversed on odd rounds and rotated the forward order three places left before each subsequent even round. Six measured rounds included 48 reads per case, 24 committed requests per write operation and 24 concurrent races per case. The local `.work/sqltrial.md` records the commands. Per-request samples are under `.work/sqltrial/raw/` and batch medians, ranges and p95 values in `.work/sqltrial/statistics.csv`.

| 10,000 rows | Control A | P | D | PD | PDR |
|---|---:|---:|---:|---:|---:|
| Empty poll, ms | 1.837 | 0.070 | 1.860 | 0.067 | 0.066 |
| 1% pending poll, ms | 4.520 | 2.747 | 4.436 | 3.468 | 2.874 |
| Sent-only list, ms | 2.302 | 2.292 | 0.828 | 0.878 | 0.086 |
| 50% pending send, ms | 0.490 | 0.648 | 0.478 | 0.603 | 1.188 |
| Added database bytes at 50% | 0 | 237,568 | 122,880 | 360,448 | 835,584 |
| Poll WAL bytes at 50% | 1,392,592 | 1,610,952 | 1,726,312 | 1,738,672 | 1,738,672 |

Times are medians of batch medians. On sent-only histories, pollable selection, incoming maximum and latest completion changed from 60,012, 60,014 and 50,014 VM steps to 11, 17 and 13 with the respective indexes. The queued head stayed at 11. Empty poll medians ranged from 1.725–2.014 ms across controls versus 0.066–0.072 with P. Median batch p95 fell from 4.446 to 0.116 ms. At 100 rows the median ranges were 0.081–0.090 and 0.063–0.071 ms, with 4,096–20,480 extra database bytes across candidates. At 50% pending the full poll ranges overlap. P raised each independent queued transition from 12,392 to 28,872 WAL bytes. Send medians with PR and PDR at 50% exceeded the full control range of 0.388–0.640 ms.

All 8,640 measured races preserved the allowed outcomes, row contents and ordering with zero terminal busy errors. The busy handler waited on 6,227 sends, 6,227 polls and 4,238 status changes. It slept for 100 µs per retry up to five seconds, so measured waits include scheduling. Long 50% control A send waits had median 9.902 ms and median batch p95 47.532 ms. Overlapping ranges on this shared host leave tail costs uncertain. These synthetic workloads exclude CLI startup and sustained checkpoint cycles.

### Step 15 — Profile embedding comparison

**Keep full embedding.** The projection saved 186,021 compressed bytes and reduced median first access by about 39%. It changed public diagnostics. Removing a Codex rule’s `priority` reported line 78 column 7 from the full source and line 1 column 2163 from compact JSON. A repeated `native_version` inside an ignored screen passed the full release build and catalog load. The prototype failed at build time. Both full-source guards rejected duplicates. Any follow-up needs a decision on failure timing, source positions and maintenance of the extra parser.

On the same revision and host, A and C used independent full builds. B used a disposable strict build parser to empty only the `screens` object for runtime and kept full original test inputs. Each catalog selection passed 212 tests. Reports comparing compiled profiles, selections, 733 replays and 36 invalid-source diagnostics were byte-identical. Those checks used the original text or parsed values. Separate malformed release probes exposed the differences above.

Used offline `mise //:build` with four Cargo jobs. Excluded warm-ups, including empty-target Cargo times of 323 s (A) and 426 s (B). B overlapped compilation and its wall time and peak were unavailable for that warm-up. Measured five serial batches in ACB, BCA, CAB, BAC and ACB order. Cleaned the package while retaining dependencies, then rebuilt after changing only the Codex Director native version. The edited and restored inputs selected the expected profiles. Fresh-process tests timed the first bundled catalog load in matched instrumented releases, with 40 processes per variant per batch. The table gives medians and ranges across batches. Peak memory uses macOS wait4. Compressed sizes use gzip level 9 with zero timestamp and exclude archive metadata.

| Metric | A full | B projected | C full repeat |
|---|---:|---:|---:|
| Raw bytes | 14,896,992 | 9,827,856 | 14,896,992 |
| gzip bytes | 4,016,360 | 3,830,339 | 4,016,360 |
| Clean package s | 22.25 [19.34–37.96] | 21.90 [20.26–28.81] | 22.73 [19.79–31.80] |
| Incremental s | 28.28 [20.03–34.90] | 25.79 [19.71–38.59] | 24.16 [21.51–56.03] |
| Clean peak MiB | 908 [898–950] | 865 [864–867] | 903 [899–916] |
| Incremental peak MiB | 907 [900–911] | 867 [856–868] | 899 [897–930] |
| Catalog ms | 10.90 [10.85–10.97] | 6.62 [6.56–6.71] | 10.94 [10.81–11.10] |
| Catalog p95 ms | 11.70 [11.22–12.45] | 6.99 [6.71–7.25] | 11.29 [11.03–11.69] |
| First-use peak MiB | 13.25 [13.19–13.33] | 8.28 [8.27–8.28] | 13.32 [13.24–13.34] |
| First-use peak p95 MiB | 13.41 [13.38–13.47] | 8.63 [8.58–8.67] | 13.41 [13.39–13.48] |

Build time ranges overlapped the variation between unchanged controls. Local commands and limitations are in `.work/profiletrial.md`, with samples under `.work/profiletrial/` in `builds.jsonl`, `first.jsonl`, `selection.jsonl` and `duplicate.jsonl`.

### Integration

The one-time probes for SQL statements, frame counts and buffer addresses are available at `a36ea513`. Consolidation removed 60 tests and 2,339 net lines. The existing progress case also checks goal completion through the status tool. Relative to `35ee2fdd`, Rust implementation code shrank by 131 lines and tests and fixtures by 285. `mise //:test` with four threads passed 1,540 tests (baseline 1,533) with 11 ignored in both runs. `mise //:lint`, `mise //:build`, `mise //docs:build` and `git diff --check main` passed. Checked removed symbols across living files and compared all protected data.

Compared release executables from the original archive and this branch. Exit codes, stdout and stderr matched across 30 help pages, the version command and four invalid argument cases. Ran setup twice per binary with default paths and again with isolated overrides. All eight runs succeeded. Output matched after normalizing home paths. Verified each revision’s 28 installed payloads against Git, the absolute executable records, database integrity, fixed OpenCode skill location and installed role links. The active installation stayed in place. Native adapter cases used simulated command runners. Verification covered local subprocesses, sockets and PTYs without live external providers.

The site recheck distinguished the queue head’s delivery timer from the independent wait on an uncertain receipt. All six `stall_watchdog` tests passed. The site totals above include that correction.
