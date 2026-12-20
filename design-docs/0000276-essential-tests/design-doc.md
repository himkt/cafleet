# Reduce the Rust suite to essential behavior checks

**Status**: In Progress
**Progress**: 7/10 tasks complete
**Last Updated**: 2026-12-20

## Overview

Reduce CAFleet’s inline Rust tests and fixtures from 85,728 lines to **at most 28,000**. A declaration-by-declaration plan projects 27,664 lines remaining, a net reduction of 58,064 (67.7%). Delete low-value tests and entire fixture families, keeping the shortest independent checks for material failures.

## Background

At `4dd7f7b93709740dfd773c00a97d3e8b769161a6`, test and shared support modules occupy 64.5% of the tracked Rust source under `src/` and `crates/`. Inline unit tests also drive real processes, databases, PTYs and the installed extension. Their location alone says little about their value.

| Tree | Files | Physical lines | `tests` | `test_support` | `native_capture` | Other | `#[test]` |
|---|---:|---:|---:|---:|---:|---:|---:|
| `src/` | 61 | 129,201 | 72,986 | 10,656 | 5,971 | 39,588 | 1,465 |
| `crates/` | 6 | 3,747 | 2,086 | 0 | 0 | 1,661 | 42 |
| Total | 67 | 132,948 | 75,072 | 10,656 | 5,971 | 41,249 | 1,507 |

The macOS harness listed 1,461 root tests and 42 library tests, including ignored entries, plus three doctests separately. Four declarations in `src/runtime/process.rs` are Linux-only. The 13 static `#[ignore...]` annotations include deliberately invoked subprocesses and private capture tools. Listing tests establishes neither execution time nor a case count inside loops.

Of the declarations, 14 belong to `native_capture`. Keep that module separate and intact, with 1,051 lines of nested test modules and 4,920 other lines including private tools. The remaining 1,493 declarations account for 51,853 lines, counting each `#[test]` through its function’s closing brace at the same indentation. The other 23,219 lines inside `tests` include local fixtures, module structure and embedded scripts. Add 10,656 shared lines to obtain the reduction baseline.

### Baseline failures

On macOS at the baseline commit, three default `mise //:test` runs each stopped after the root binary with 1,447 passed, one failure and 13 ignored. The first failed at `src/cli/fleet.rs:1585` (incomplete recovery). Both subsequent runs failed at `src/cli/runtime.rs:399` (pane lock unavailable), including a run after the parallel audit finished. Both tests passed when selected together. The full `mise //:test -- -- --test-threads=4` run passed 1,448 root tests, 42 library tests and three doctests with 13 ignored. The cause remains open. Check lock ownership and release before assuming transient contention. Compare the bounded reacquisition in `src/pane_lock.rs:230` with the immediate try at `src/cli/runtime.rs:397`.

## Success Criteria

- [ ] The formatted suite uses at most 28,000 lines by the accounting below, saving at least 57,728. Account for every baseline declaration, replacement, fixture and accepted loss.
- [ ] Every remaining group detects a distinct material failure or satisfies [SPEC §9](../../SPEC.md#9-testing-strategy). Preserve production behavior, dependency declarations, normative inputs, capture tooling and release requirements.
- [ ] Investigate both baseline failures and demonstrate their original assertions in the replacements. Pass both local test modes and the other Step 3 checks. Identify platform-only evidence awaiting CI.
- [ ] Contributor guidance applies the same selection rule and distinguishes exhaustive replay from representative runtime scenarios.

---

## Specification

### Selection and accounting

Start with the appendix, then verify each proposed cut against the current code. For each group name the defect, its observable consequence and the shortest independent check at the required level. Preserve separate §9.1 command, function, runtime, OS and release evidence. For example, replay from stored history can bypass the socket and cannot prove server deduplication.

Transfer unique assertions first. Record the destination test name or the low-risk behavior intentionally relinquished. Delete equivalent rows and entire helper-only or implementation-mirroring suites, then remove their unused fixtures, hooks and imports. Keep [inline placement](../../.claude/rules/code-quality.md#test-placement) and use named rows only where a different boundary, failure path or outcome matters. Recheck every destination after the final cuts.

### Measure the reduction

Run these commands separately from the repository root at baseline and after each batch.

```sh
git ls-files -z -- 'src/*.rs' | xargs -0 wc -l
git ls-files -z -- 'crates/*.rs' | xargs -0 wc -l
mise //:test -- -- --list
```

Count physical lines including blanks from each top-level `#[cfg(test)]` immediately preceding an inline module through its matching brace, inclusive. Classify once by outer module name as in the table. Use Rust block boundaries (`src/assets.rs` embeds JavaScript with unindented braces). Reconcile the four disjoint line columns with `wc -l`. Other includes isolated test hooks. Count standalone `#[test]` and `#[ignore` prefix lines across all files separately, and reconcile harness differences by target and entry point.

Measure `tests` plus `test_support` after formatting. Charge any test logic moved elsewhere to the same budget. Explain every change in Other and reconcile total source lines. Credit only net removal after replacements, including local glue. Preserve readable formatting and report actual case families removed alongside harness counts. Combining functions into large generated matrices, disabling tests and shifting helpers between modules do not reduce the obligations.

### Budget by area

Paths start at `src/` except for the library. Start and Kept lines are measured. Keep, Rebuild and Retire count original declarations, not resulting tests. Final sums kept spans, estimated replacement bodies including attributes, local glue and shared support. Charge each shared helper at its definition. Cut is Start minus Final.

| Area | Start | Keep | Rebuild | Retire | Kept lines | Rebuilt lines | Local | Shared | Final | Cut |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `runtime/{service,transport,writer}.rs` | 11603 | 21 | 44 | 116 | 561 | 1162 | 755 | 2650 | 5128 | 6475 |
| Other runtime and lifecycle files | 10731 | 42 | 30 | 159 | 910 | 914 | 1063 | 807 | 3694 | 7037 |
| `runtime/input.rs` | 9165 | 9 | 52 | 101 | 141 | 1650 | 780 | 95 | 2666 | 6499 |
| Other `coding_agent/` files | 8519 | 8 | 22 | 71 | 184 | 546 | 140 | 2220 | 3090 | 5429 |
| `coding_agent/detector.rs` | 8025 | 22 | 25 | 109 | 468 | 728 | 700 | 329 | 2225 | 5800 |
| `runtime/{control,input_client,press,preview}.rs` and `preview/` | 7615 | 11 | 23 | 69 | 377 | 933 | 645 | 353 | 2308 | 5307 |
| `cli/{fleet,member,runtime}.rs` | 5828 | 7 | 29 | 46 | 212 | 1044 | 445 | 0 | 1701 | 4127 |
| Other CLI, `output/`, `assets.rs` | 5760 | 7 | 31 | 67 | 168 | 815 | 450 | 135 | 1568 | 4192 |
| Other broker, DB and root utilities except assets | 4833 | 5 | 34 | 87 | 86 | 713 | 163 | 435 | 1397 | 3436 |
| `multiplexer/` and `pane_lock.rs` | 4400 | 7 | 35 | 44 | 129 | 864 | 196 | 128 | 1317 | 3083 |
| `broker/runtime/` | 4228 | 7 | 20 | 43 | 174 | 584 | 143 | 342 | 1243 | 2985 |
| `runtime/observation.rs` | 2935 | 2 | 16 | 30 | 23 | 457 | 200 | 13 | 693 | 2242 |
| `crates/cafleet-terminal/src/` | 2086 | 6 | 10 | 26 | 135 | 263 | 236 | 0 | 634 | 1452 |
| Total | 85728 | 154 | 371 | 968 | 3568 | 10673 | 5916 | 7507 | 27664 | 58064 |

The combined estimate leaves 336 lines of headroom. An independent estimate puts shared support at 6,410–9,606 lines. With the other forecasts fixed, that yields 26,567–29,763 lines. At the high end, remove another 1,763 lines to fit. Measure fixtures early, simplify their callers and reallocate between areas. The area estimates guide implementation. The combined ceiling governs acceptance.

Continue deleting redundant checks below the ceiling. If readability or required evidence cannot fit, stop and revise this design with measured overruns, the affected failures and alternatives before proceeding. Keep the criterion open until resolved.

### Shared fixtures and conformance

- **Runner.** Replace the input-specific host, scripted `Scenario`, watchdog driver and observation timelines with direct bounded calls on `runtime/service.rs`’s `scenario::Runner`, `NativeChild`, `TestClock` and synchronized writer. Quiesce pending manual input via `progress_with_manual` before inspection or answer admission as the service does. `Runner::submit` alone skips this step. Test pending output beyond the 16,384-byte tick. Use explicit pause and release for pressure tests so a writer wait cannot deadlock the fixture.
- **Live consumers.** Keep service launch, journal, barrier and exact `service_child_path` re-execution. Trace `test_path!`, private driver and export, resize and service child routing before pruning. Preserve capture configuration, refusal, health, manual I/O, resize, cleanup, `fixture_clock`, digest, atomic writes and writer waits. Remove synthetic plans and painters only after all consumers use recorded or explicit staged frames.
- **Detector and backends.** In `coding_agent/detector.rs:2416–2599` preserve independent subjects, observations, citation, mask, measurement, decision scope, answer bytes, gates and missing-answer mutation. Replay every §9.3 screen, including identical captures and uncited entries (792 total, 105 uncited at baseline). Share strict parsing and index evidence by operation, multiplexer and kind. Transfer `coding_agent/terminal.rs:7764,7805` into this pass for one-row, wrapped, maximum and paste evidence, including Director limits per multiplexer and 4,000 scalars for a null limit. Keep notification reconstruction, post-submit masks, and separate required versus visible geometry.
- **Targeted mutations.** Delete version lists, palette and coordinate sweeps, most fabricated validator failures and synthetic form builders. Retain ambiguous or quoted controls, moved focus, typed continuation, rewrap, pending wrap, clipped drafts, unsafe nudges and raw lower-draft selection. Use shipped geometry at height and width boundaries and live `compare_operation` for scrolling, discontinuity and shell mode. Retain literal launch argv, policy source and invalid choice, probe reaping, exact Director versions, prefix-inclusive byte and scalar limits. Lose per-theme, per-capture and malformed-field localization.
- **Library and transport.** Keep the complete fresh-model §9.2 driver at `runtime/transport.rs:5453` (88 vectors). Replace library stream builders with resolved bytes, kind and pending state per grammar, malformed near misses, limits and split paste. Preserve standalone `Session` partial progress, deadlines, resize, post-reap output, EOF and descendant cleanup. Use real PTYs for geometry, setup rollback and termios restoration. Keep real signal status at `runtime/process.rs:1298`. Drop repeated payload positions, independent style and convenience checks.
- **Transport authority.** Replace `Recorder` and per-drain SQL setups with fake endpoints and a health-aware observer. Check exact mixed forwarding, split X10, manual versus pointer generation, backpressure, Interrupted and EOF, single-use proof, failed resize, prefetch resumption, display once and permanent parser fences. Require no write proof during a pending commit and a fresh proof after persistence. Retain service 5382 for responsive health, manual echo and resize under real SQLite pressure. Lose callback counts and fault-site permutations.

### Delivery, authority and lifecycle

Use the baseline attribute numbers in the appendix for the following transfers.

- **Preview and delivery.** At `runtime/preview.rs:1721` keep the occupied-slot distinction for both roles. In service 5861 and Director 1463 assert off-cycle release, FIFO and the original poll deadline using writes. Keep manual priority, dialog Enter veto, resize hold, zero-byte retry, failed paste cleanup, and binding loss. At service 6138 verify multipart reconstruction and priority over backdated work, both SQL head queries, positive progress while queued, counter reset and intact original body. Drop inspection counts, duplicated scheduler traces and exact two-part timing.
- **Observation.** Replace `Run` at observation 10432 with direct sequenced Claude tab → review → idle frames. Check one opening, stable identity through changed review rule and one matching closure. Keep transient parser candidates, orphan continuation, 99/100 and 249/250 ms edges, supersession, privacy and generation exhaustion. Retain `FailPersist` or equivalent at 9471 for delayed exit persistence, original signal and timestamp, event order and true loss. At 9983 force channel saturation and prove both original transitions survive retry with original evidence. Drop polling loops and notice/decline permutations.
- **Input.** Replace both native dialog queue journeys with input 8721 and 8911. During an open interaction assert private ready receipts, key reuse versus digest conflict and zero bytes. Cancel the middle entry, then require one delivery and result per survivor in order. Keep inherited SQL expiry, exclusive reservation, suffix retry, fallback order, late echo, mismatch before Enter, paste cleanup, deferred deadlines, watchdog blockers, uncertain FIFO stop, reconciliation and actual slot reuse. Drop fabricated cache saturation and per-callback traces.
- **Answers.** Check stale identity, entropy failure, manual or pointer activity, incompatible frames, ownership loss and observation gaps revoke authority. Require zero bytes before authorization, exact gated and ungated writes and no second answer after progress. Distinguish untouched retries from partial uncertainty. Use input 13813 for resized compact denial with original opening, fresh token, correct focus and empty reason. Lose older wide success journeys and per-field token isolation.

#### Submission proof

Keep full §9.3 extraction and comparison for every `unsubmitted_literal` at `coding_agent/terminal.rs:3064`. Rebuild input 6810 with a single verification window and a positive control.

1. Disable automatic confirmation. Stage the actual example literal with its operation prefix once. Verify exact child bytes through one submit key.
2. Drain fresh child output and advance the coordinator within the original two seconds for the same literal, trailing newline, partial match and unrelated draft. Check each observed relation or occupancy, pending state and unchanged bytes. Then feed a bare clear, a draft and a matching bare clear 50 ms after the first clear, with geometry unchanged. Drain and inspect each frame before expiry. Require the attempt to remain pending after the second clear because the draft resets the timer.
3. Advance `TestClock` to the original cutoff. Require an `uncertain` reply at stage `submitted`, stored state `uncertain` with cause `submit_unconfirmed` and no second submit.
4. With the same setup, supply an eligible empty editor. Bare clear must remain pending at 49 ms and confirm at 50 ms with consistent fresh evidence before expiry.

#### Clients and process ownership

- **Control and replay.** Replace peer engines and recursive field generators with socket pairs, independent bytes and targeted malformed identities, duplicate keys, privacy and status checks. Keep coalesced first-byte timing, truncation, inclusive limits, stalled fragments, extra replies and inherited expiry. At service 5022 send the same key twice directly over the socket and require the original ID and one child record after a barrier. At input_client 3300 lose the reply and replay offline. Retain false-success, placement and lock races and one real permission exchange. Lose reconnect counts and per-field error precedence.
- **Press.** Rebuild `runtime/press.rs:405` with a probe distinguishing refusal before dispatch from one attempted send. Save the caller’s signal mask. During each multiplexer call, require exclusion on the actual pane lock and verify the calling thread blocks `SIGINT`, `SIGTERM` and `SIGHUP`. After success or dispatch failure, reacquire the lock and check that the original mask was restored.
- **Lifecycle.** Replace threaded publication, broad compensation matrices and scripted process maps with targeted checkpoint faults. Check private artifacts, replacement inode, launch ancestry, bad-editor registration refusal, one startup handshake, publication before spawn, failed creation rollback, owned shutdown/close, bounded deadlines and restored terminals. Keep PID reuse, Linux denial versus disappearance, Darwin login, signal inheritance, pre-reap scan, shutdown escalation, zombies and descendants. Lose exact drain timing and interleaving coverage.
- **Recovery and writer.** Retain independent missing-path and retained-path rollback, takeover vetoes, foreign epochs, changed evidence before unlink, retry without duplicate loss, archived closure and result replay at recovery 1080. Keep 64-slot pressure, rejection at the original sequence and continued commits at writer 949, transient backoff, permanent failure counting, flush retry versus drop and interruption of real lock and statement waits with bounded join and no late commit. Drop per-stage trigger and diagnostic-source permutations.

### Persistence and commands

- **Broker runtime.** Replace event dispatch tables and synthetic conversion with real open, close and delivery records. Check independent action and evidence bytes, paired corruption, commit refusal then reopen, duplicate precedence after settlement, distinct blockers and silent retry. Keep key scope, first cause, settlement races, unpublished selection across runs, exclusion of accepted immediate inputs and one inbox result per recovered receipt. Retain diagnostic upsert at `broker/runtime/mod.rs:1527`, overflow and pruning. Lose historical socket latency and corruption precedence.
- **Storage.** Reuse the broker runtime fixture for identity, live uniqueness, paired fields and history retention. Preserve foreign-file integrity, missing SHM, concurrent initialization, actual lock and statement deadlines and handler restoration. Use `PriorVersionWal` for an older reader with incompatible current identity across ordinary dispatch, setup and doctor, checking main and sidecar bytes. Remove SQL mirrors, query counts and the threaded message insertion harness. Preserve pending placement, stale reservations, reopen after failed multipart settlement, retirement at reservation time and untouched successor. Lose direct concurrent insert ordering.
- **Fleet.** At `cli/fleet.rs:2534,2851` combine exact dual-backend naming argv, old placement, noninitial ID, matching timestamps and binding with rename failure, whitespace mismatch, final Director-ID backfill failure, commit veto and retry. Require unchanged rows, unbound launch, ID reuse and writer release after rollback. Retire broker registration sweeps while keeping active transaction rollback errors. Use one local deletion host for ownership changes, bounded contention, partial close and remaining-only retry. Lose middle-insert and stall localization.
- **Baseline failures.** Before retiring fleet 1561 or simplifying runtime CLI 338, reproduce both paths under isolation and both suite modes. Inspect owner and lock lifetime, deadline and cleanup state. Transfer the exited run with incomplete cleanup into fleet 1608, requiring recovery then close without shutdown, preserved exit status, completed cleanup and deregistration. At CLI 338 retain live reconciliation, JSON, committed evidence and a barrier. At input_client 2266 acquire the real pane lock after settlement, prove repeated disposition preserves evidence and conflicting disposition fails without live calls. Record results and unresolved causes. Stop on unexplained recurrent failures and investigate before further cuts.
- **CLI.** Consolidate guarded and member children into `cli/mod.rs:548` using `run_args`, explicit URL, controlled environment, isolated streams and a timeout. Check each guarded verb’s refusal before effects, competing validation failures and one rendered mode catalog. Keep member launch descriptor, over-limit refusal, exact prompt and exec bytes, independent raw digest, durable discovery, deletion locks and irreversible failure. At message 83 compare exact send/show output and persisted full body. Lose exhaustive help and stdout disconnect timing.
- **Setup and output.** Use isolated HOME, partial installation, symlink safety and doctor child exits. Keep installed Node extension authorization, generation, restore retry and continuation bounds. Preserve actual service probes, stale geometry, private diagnostics, gap deadline and actionable recovery. Remove parallel renderers, retaining ordered JSON, exact text, ANSI and CR handling, deferred versus plain inputs, recorded causes and permission outcomes. Lose formatter and installer permutations.
- **Multiplexers.** Replace simulated ancestry and adapter generators with actual resolver calls and literal argv. Check nearest shared ancestor, malformed or moved targets, interruption, failed close and restore, and live bottom differing from registry order. Use `admits` at pane and row limits, empty overflow separately and CLI member 3473 for lazy first fit, gaps, unreadable windows and high-water naming. Remove slot counters. Keep sorted deduplication, inode fencing and revalidation. Rebuild `pane_lock.rs:533` with a bounded `test_path!` child holding pane and layout locks. Observe exclusion, kill and reap the child, then reacquire both. Lose captured process trees and layout sweeps.

---

## Implementation

### Step 1: Establish the baseline and freeze obligations

- [x] Repeat the inventory and both test modes. Resolve appendix anchors, investigate the baseline failures and record the required transfers before deletion. <!-- completed: 2026-12-20T16:42 -->
- [x] Extend Test placement in `.claude/rules/code-quality.md` with the distinct-failure criterion and removal of superseded cases and fixtures. Update `docs/docs/contributing.md` to distinguish full fixture comparison from representative runtime submission checks. <!-- completed: 2026-12-20T16:42 -->

### Step 2: Transfer assertions and remove whole families

Before each cut run affected tests via `mise //:test <filter>`, confirm the intended tests ran, then repeat after replacement. Track formatted lines and surviving checks per batch. Preserve cross-area consumers until their replacements pass.

- [x] Establish the two baseline replacements and shared runner, live child, capture, clock and pressure interfaces. Measure the shared fixture cost. <!-- completed: 2026-12-20T16:56 -->
- [x] Consolidate conformance and backend checks, then reduce standalone terminal and transport tests. Verify the full corpus, vectors, answer plans and transport authority. <!-- completed: 2026-12-20T16:56 -->
- [x] Rebuild observation, submission, permission, queue, preview, control and client checks. Verify direct resend and offline replay independently. <!-- completed: 2026-12-20T16:56 -->
- [x] Reduce lifecycle, recovery, writer, broker runtime and storage tests after securing CLI registration and WAL observations. Verify committed rows, event order, rollback and actual OS effects. <!-- completed: 2026-12-20T16:56 -->
- [x] Consolidate CLI children, setup, output, asset and multiplexer tests. Exercise command boundaries, real lock death, placement and cleanup. <!-- completed: 2026-12-20T16:56 -->

### Step 3: Verify the final suite

- [ ] Remove orphaned helpers and instrumentation. Check exact child launchers, platform gates and the diff for changes outside test-only code, contributor guidance and this design. <!-- completed: -->
- [ ] Run `mise //:test`, `mise //:test -- -- --test-threads=4`, `mise //:lint`, `mise //:typecheck` and `mise //docs:build` locally. Report host, failures, pending platform-specific cases and corresponding CI jobs. <!-- completed: -->
- [ ] Reconcile every declaration with its disposition. Record actual lines by area and category, combined savings, test listings, transfers, accepted losses and validation results in this design. Verify the ceiling. <!-- completed: -->

For an authorized PR targeting `main`, require the Linux and macOS matrix in `.github/workflows/ci.yml` before merge. Report those results separately from local completion. Preserve separate release checks for build isolation with and without recordings, live registration and native acceptance.

## Appendix: Baseline test disposition

Numbers are one-based `#[test]` lines at the baseline revision, relative to `src/` except paths starting with `crates/`. **Keep** preserves the test substantially. **Rebuild** marks an anchor for a shorter replacement. Several anchors may merge. Retire all other declarations in the measured `tests` modules after transferring required observations. A dash means no entries. Resolve each original function name and module path from the baseline, then check current semantics before editing. Reclassify changed or new behavior by the same failure criterion. The index excludes `native_capture`.

The following breakdown separates measured baseline spans from estimates after replacement. The rows partition the counted modules. Charge transferred checks to their destination.

| Source of change | Baseline lines | Planned lines | Net reduction |
|---|---:|---:|---:|
| Functions to keep | 3,568 | 3,568 | 0 |
| Functions to rebuild | 18,826 | 10,673 | 8,153 |
| Standalone functions to retire | 29,459 | 0 | 29,459 |
| Other lines in `tests` | 23,219 | 5,916 | 17,303 |
| Shared `test_support` | 10,656 | 7,507 | 3,149 |
| Total | 85,728 | 27,664 | 58,064 |

| File | Keep | Rebuild |
| --- | ---: | ---: |
| `assets.rs` | 395 | 333, 795 |
| `broker/fleets.rs` | — | 264, 500, 539, 610 |
| `broker/members.rs` | — | 582, 617, 871 |
| `broker/messaging.rs` | — | 379, 514, 642, 755 |
| `broker/runtime/events.rs` | 1819, 1882, 1944 | 1317, 1388, 1598, 1673, 1899, 2316, 2639, 2818, 2853, 2965, 3158, 3399 |
| `broker/runtime/inputs.rs` | 740, 803, 949 | 833, 1076, 1400, 1481 |
| `broker/runtime/mod.rs` | 1298 | 1242, 1376, 1527, 1624 |
| `cli/fleet.rs` | 2724 | 1116, 1298, 1472, 1608, 1716, 2001, 2078, 2165, 2534, 2602, 2680, 2851 |
| `cli/member.rs` | 2506, 3183, 3261, 3271, 3862 | 1557, 2058, 2072, 2110, 2414, 2533, 2737, 2957, 3157, 3300, 3473, 3785, 4036, 4119 |
| `cli/message.rs` | — | 83 |
| `cli/mod.rs` | 864, 1041, 1208 | 548, 617, 799, 998, 1236, 1496, 1769 |
| `cli/runtime.rs` | 451 | 338, 649, 766 |
| `cli/setup.rs` | — | 1019, 1250, 1464, 1505, 1729, 1881, 2159, 2480, 2654, 2773, 2981, 3056 |
| `coding_agent/detector.rs` | 2416, 2434, 2445, 2537, 2567, 2599, 2917, 2996, 3137, 3404, 3463, 4112, 4152, 4503, 4525, 4554, 4958, 5095, 5678, 5786, 7363, 7368 | 2772, 3204, 3297, 3515, 3598, 3699, 3905, 4132, 4290, 4726, 5040, 5117, 6058, 6419, 6573, 6612, 7826, 8126, 8207, 8267, 8542, 8971, 9087, 9476, 9556 |
| `coding_agent/geometry.rs` | — | 566, 944 |
| `coding_agent/mod.rs` | 1688, 1758, 1782, 1985 | 1308, 1377, 1456, 1524, 1622, 1842, 1896, 2020 |
| `coding_agent/terminal.rs` | 4453, 6913, 6947, 7641 | 4037, 4394, 4936, 5471, 6011, 6458, 6520, 6656, 6806, 6957, 6998, 7471 |
| `config.rs` | — | 110, 145 |
| `crates/cafleet-terminal/src/attached.rs` | — | 471, 514 |
| `crates/cafleet-terminal/src/input.rs` | — | 299, 487, 979 |
| `crates/cafleet-terminal/src/pty.rs` | 500, 564 | 522 |
| `crates/cafleet-terminal/src/screen.rs` | 307, 342, 355 | — |
| `crates/cafleet-terminal/src/session.rs` | 756 | 590, 715, 904, 972 |
| `db.rs` | 1207, 2052, 2469, 2613 | 941, 1184, 1302, 1365, 1430, 1555, 1590, 1718, 1854, 1992, 2177, 2234, 2311, 2348, 2735, 2892 |
| `digest.rs` | 53 | — |
| `error.rs` | — | 336 |
| `multiplexer/caller.rs` | 376 | 400, 438 |
| `multiplexer/herdr.rs` | 1052, 1506 | 764, 833, 1064, 1174, 1255, 1304, 1387, 1432, 1570, 1670, 1734, 1793 |
| `multiplexer/layout.rs` | — | 439, 496 |
| `multiplexer/mod.rs` | 1394 | 943, 1056, 1129, 1206, 1241, 1280, 1309, 1412 |
| `multiplexer/tmux.rs` | 976 | 376, 433, 522, 707, 799, 850, 895 |
| `output/json.rs` | 176 | 197, 307, 432, 537, 634 |
| `output/mod.rs` | 45 | — |
| `output/text.rs` | 667 | 370, 452, 499, 702 |
| `pane_lock.rs` | 445, 816 | 533, 567, 655, 768 |
| `runtime/artifacts.rs` | 1008, 1206, 1371, 1387, 1508 | 1181, 1347, 1446 |
| `runtime/control.rs` | 1616, 1647, 2415, 2451, 2650, 2676, 3325 | 2152, 2176, 2535, 3124, 3393, 3618, 3689, 4013, 4390 |
| `runtime/diagnostics.rs` | 139, 206 | — |
| `runtime/director_session.rs` | 535, 564, 632 | 686 |
| `runtime/director.rs` | 1191, 1217, 1247, 1670 | 602, 864, 1061, 1284, 1463, 1924 |
| `runtime/input_client.rs` | 3246 | 1676, 2266, 2559, 2950, 2987, 3060, 3300, 3533, 3702, 3759 |
| `runtime/input.rs` | 5755, 5793, 12277, 14680, 14703, 14710, 14736, 14762, 14784 | 6475, 6606, 6616, 6810, 7054, 7256, 7322, 7360, 7373, 7555, 7816, 7896, 8044, 8068, 8413, 8721, 8842, 8911, 8958, 9359, 9474, 9535, 9689, 9788, 9903, 10041, 10302, 10429, 10512, 10565, 11991, 12105, 12187, 12205, 12230, 12255, 12608, 12678, 12720, 12758, 12860, 12928, 13186, 13202, 13258, 13500, 13521, 13551, 13581, 13813, 14349, 14458 |
| `runtime/lifecycle.rs` | 2612 | 1023, 1833, 2041, 2160, 2571, 2833 |
| `runtime/marker.rs` | 680, 745, 791, 815 | 519, 592 |
| `runtime/observation.rs` | 8663, 9051 | 7728, 7784, 8139, 8227, 8329, 8467, 8578, 8807, 9194, 9471, 9853, 9983, 10109, 10176, 10196, 10432 |
| `runtime/press.rs` | — | 405 |
| `runtime/preview.rs` | 1536, 1600, 1721 | 1418, 1480, 1871 |
| `runtime/process.rs` | 1298, 1310, 1341, 1743, 1752, 2031, 2087, 2109, 2186, 2244, 2269, 2350, 2376 | 1630 |
| `runtime/recovery.rs` | 1080, 1243, 2206 | 719, 935, 1102, 1391, 1459, 1568, 1884, 2050 |
| `runtime/service.rs` | 4561, 4646, 4712, 4753, 4770, 5382, 6138, 6205, 6352, 6469, 7083, 7358, 7418 | 5022, 5118, 5298, 5351, 5416, 5470, 5577, 5698, 5861, 5946, 6020, 6295, 6389, 6426, 6847, 6989, 7173, 7372, 7512, 7739 |
| `runtime/system.rs` | 747, 771, 785, 796, 925, 1084, 1098 | 611, 1146, 1222 |
| `runtime/transport.rs` | 2657, 5453 | 1479, 1789, 2369, 2468, 2603, 2904, 3036, 3131, 3216, 3330, 3432, 3947, 4215, 4305, 4357, 4396, 4564, 4622, 4807, 4952, 5130 |
| `runtime/writer.rs` | 552, 949, 974, 1190, 1216, 1330 | 807, 850, 1026 |
| `time.rs` | — | 391, 435, 499, 594 |
