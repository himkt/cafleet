# Reduce duplication in CAFleet

**Status**: In Progress
**Progress**: 15/15 tasks complete
**Last Updated**: 2026-12-19

## Overview

Remove redundant work, strengthen tests that pass for the wrong reason and give each contract one owner. Preserve public behavior, failure order, diagnostics and committed effects.

## Success Criteria

- [x] Production code, tests and living documentation each shrink against audit baseline `4726853d63fc095be113b24e1290a73f30f44e5a`.
- [x] Every removed check has a surviving guard or stronger behavioral assertion. All safety and conformance cases still run.
- [x] The validation and workflow checks in Step 5 pass.

---

## Specification

Count additions minus deletions after formatting, including new and deleted files. Classify each changed line on its own side of mixed hunks. Code covers `src/**/*.rs`, `build.rs` and `assets/extensions/`. Separate test-only lines, including helpers and instrumentation, from production. Living documentation covers README, site prose, `SPEC.md`, rules and repository and bundled skills. Exclude designs, audits and generated output. Count both sides of moves. Rewrapping, minification and moving content to uncounted assets earn no savings.

Rust paths below are relative to `src/`. Keep dependencies, CI, schema, executable §8 SQL, §9.2 vectors and profile bytes fixed. Profile projection changed diagnostic positions and duplicate-key failure timing. Defer PTY scheduling, recovery ownership and extension persistence changes because they need separate timing and concurrency evidence.

---

## Implementation

### Step 1: Give each contract one owner

- [x] In `SPEC.md` §6.3 point repeated database, blank-body and inactive-root diagnostics to Error Messages. Preserve guard order and blank inline exit 2 versus file/stdin exit 1. Link Output shapes to prompt, exec and press for ordered fields, queued text, receipt lines, `dispatched` and canonical keys. Define OpenCode installation once in §6.9 mode order, preserving fixed skill discovery, preset base, per-mode doctor checks and selected-mode launch. <!-- completed: 2026-12-19T13:52 -->
- [x] Align §§5.6 and 6.4 with one envelope per send/show, read-only show, PTY write state, 200-scalar text truncation and full JSON. In §6.3 Error Messages clarify that only the broken pipe is silent. Point §7.4 to §6.4 for preserved command results and independent stderr diagnostics, including `Error: doctor found errors`. Other write failures exit 1. Preserve numbering and a standalone specification. <!-- completed: 2026-12-19T13:52 -->
- [x] Link Members recovery to Director automatic submission for release timing. Keep one Quickstart upgrade reminder plus Codex restart instructions. Consolidate README landing and Quickstart links on the site host, retaining `#install` and the whole-draft warning. <!-- completed: 2026-12-19T13:52 -->

### Step 2: Shorten agent procedures

- [x] Delegate Create, `clean-docs` and `skill-author` teardown, including role instructions, to CAFleet Director Shutdown. Retain approvals, reports, ownership limits, failure inspection, retry and absence verification. Consolidate clean-docs reading and review rules. Exempt binaries and captured screens from prose judgment while keeping full eligible reads, residue sweeps, P4 acceptance and both review gates. <!-- completed: 2026-12-19T13:54 -->
- [x] Scope member overlay reads by backend heading, retaining requirements, bindings, eligibility and applicable notes. In Execute without writable BASE, pass authorized evidence IDs and expected sender. Fetch each via `cafleet message show ID --json` on the original database. Block on identity mismatch or missing criterion, command, result or observation. Keep the file handoff. <!-- completed: 2026-12-19T13:54 -->
- [x] In Execute pass the approved test commit and paths to the Programmer. Review worktree, staged scope and step changes including inline tests. Keep separate test and implementation commits. Recover cumulative history on resume, incomplete context or uncertain ancestry. Retain fresh independent full-branch review. <!-- completed: 2026-12-19T13:54 -->

### Step 3: Remove redundant runtime work

- [x] In `broker/runtime/events.rs` retain `validate_transition` before persistence and after reconstruction. Remove downstream stage checks and the second `waiting_since` parse. Keep forged-payload rejection and receipt checks. Fold key acknowledgment into `multiplexer/mod.rs`’s `send_keys`, retaining whitespace success, exact errors and uncertainty after a possible write. <!-- completed: 2026-12-19T13:58 -->
- [x] In `runtime/input_client.rs` share locked target and association validation around health checks. Preserve binding, transaction, deadline and operation-specific errors. After exchange, both operations verify the typed reply identity, locked target and original run/event/interaction/Director association. `inspect` requires the original interaction to remain open. `respond` permits that same interaction to have closed. In `runtime/recovery.rs` share the host-injected held-lock path. Keep standalone acquisition in test support, contention coverage, original clock and all placement, binding and epoch rechecks. <!-- completed: 2026-12-19T13:58 -->
- [x] In `runtime/input.rs` borrow queued and pending literals and reuse the validated backend. Recheck live framing and fit before the first byte. In `coding_agent/detector.rs`’s `extract`, require exactly one match per matcher across selected logical lines or within joined region text. Reject zero or a second match and preserve named spans and focus. <!-- completed: 2026-12-19T13:58 -->
- [x] Trial only a predicate change in `broker/runtime/inputs.rs`’s `unpublished_delivery_results`. Compare the correlated lookup with one null-filtered set of published input IDs for the run, including archived events. Keep typed reads and transactional duplicate suppression. Retain only if simpler and the query plan avoids repeated scans. Require identical input-ID order, results, stop causes and errors across missing, null, duplicate, archived, cross-run and malformed cases. Otherwise keep the original. <!-- completed: 2026-12-19T13:58 -->

The trial kept the correlated query. A run-scoped list produced the same ordered IDs on valid histories. With a matching event for every input and a malformed JSON row last, SQLite 3.54.1 short-circuited the correlated lookup and returned no candidates. The list scanned the corrupt tail and failed.

### Step 4: Keep tests that distinguish outcomes

- [x] Send between active peers under an inactive Director and assert the root error and zero inserts. Reuse an event sequence with a valid closure and reason, asserting the `event_seq` conflict and unchanged durable state. Replace empty substring checks in herdr and tmux with specific causes, retaining argv checks. <!-- completed: 2026-12-19T13:55 -->
- [x] Drop the unread `MESSAGE_PROJECTIONS` counter and constant-only doctor test. Keep wire checks and the 30 s and +1 ns cases. Share `DeliveryProjection` construction across text and JSON, invalid press arguments across database cases, and `Host` exec builders and open-ID waits across input tests. Preserve distinct settlement waits. <!-- completed: 2026-12-19T13:55 -->
- [x] Decode control baselines once per fixture, retaining raw duplicate keys, every mutation and case diagnostics. Batch catalog answer plans per screen, retaining nullable per-rule focus and first-difference diagnostics. In fleet naming tests sleep only on success to show budget shrinkage. Keep every injected stall, bounded call, rollback, writer release and unbound check. <!-- completed: 2026-12-19T13:55 -->

### Step 5: Verify the final diff

- [x] Run `mise //:test`, `mise //:lint` and `mise //docs:build`. Verify §9.3 replay includes every cited and uncited screen. Baseline pane-lock reacquisition failed once at `cli/fleet.rs:1517`. If repeated, preserve the assertion, investigate and rerun both the default suite and `mise //:test -- -- --test-threads=4`. Require both to pass. <!-- completed: 2026-12-19T14:00 -->
- [x] Check touched contracts against CLI paths and assertions, including stdout, stderr and exit status on broken pipes. Check skill links in their deployment roots and trace normal and failed shutdown and both evidence paths. Reconcile line counts with `git diff --no-renames --numstat 4726853d HEAD`. Report each negative subtotal and combined code delta. <!-- completed: 2026-12-19T14:03 -->

## Verification results

Against `4726853d`, production changed by −102 lines, tests by −99 (−201 combined) and living documentation by −149. The sole removed test asserted the doctor threshold constant. Its behavioral checks cover 30 seconds and one nanosecond beyond.

Both test runs passed 1,569 tests with 13 ignored. The pane-lock failure recurred on the baseline. The test now requires reacquisition within the existing bounded post-release wait. Lint, release and site builds passed. The schema, 88 vectors and all 733 screen fixtures stayed byte-identical.

The stdout contract covers errors reported by the writer. In the release probe, a read-only descriptor produced no error at that boundary. A broken pipe preserved the command result and a reported socket write failure exited 1.
