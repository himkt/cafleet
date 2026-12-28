# Simplify CAFleet

**Status**: In Progress
**Progress**: 11/12 tasks complete
**Last Updated**: 2026-12-28

## Overview

Make `SPEC.md` a guide to observable CAFleet behavior. Share scheduling for queued terminal work and remove redundant implementation, proofs, tests and recording infrastructure while preserving user workflows.

## Background

The review used checkout `5669fa2cf5afb5c7a646ff10124a3991024fa5c5`. Declaration links account for 55,550 of the guide's 80,633 bytes, and 468 of the 547 links would survive deleting the testing chapter alone. Several Lean theorems restate properties of fixed traces. Rust has duplicate tests and a private native recording driver alongside the release-binary recorder. The ordinary input queue adds a second delivery lifecycle, with its own reservations, stall timers, result publication and shutdown recovery.

## Success Criteria

- [x] A reader can start a fleet, follow a message, answer an observed request and recover interrupted input using `SPEC.md` and its operation references. The test strategy chapter and its inbound links are gone.
- [x] A common scheduler selects when message and deferred input work advances. `member press`, immediate and deferred `member prompt` and `member exec`, inspection, permission responses and recovery retain their public behavior on all supported environments and modes.
- [x] Replay checks all 804 screen records and preserves their expected observations. Geometry and notification coverage follows the recorded evidence and retains its independent requirements.
- [x] Production Rust, test and recording support, Lean and `SPEC.md` each shrink in net physical lines against the reviewed baseline.

---

## Specification

### Read the specification by task

Open `SPEC.md` with host requirements, actors and a task map. Lead each operation with its caller, prerequisite, observable result and recovery action. Keep the schema as a lookup reference. Point readers to the maintained CLI contract for syntax and output shapes and to Lean for the decisions and invariants that define conformance. Give shared guarantees one home and link to them from the operations that depend on them.

Link representative Lean contracts where they explain a guarantee. Use ordinary repository links to the defining modules, with declaration names in prose where useful. Delete the parallel guide registry, its command-entry map, exhaustive link parser and ceiling, the generated declaration index and its `mise //:proof index` mode. Preserve independently stated theorem types, axiom checks and module graph validation. Point contributors to the owning modules and `[spec_entry]` declarations for supporting results. Update the documentation maintenance rule to allow headings to follow the task map.

#### Example messaging entry

> `cafleet message send` stores the full body and returns a message ID. When the reference fits in a verified empty editor, the recipient's runner can stage it. Fetch the exact body with `cafleet message show MESSAGE_ID --json` on the original database. For a runtime event, verify the linked record separately with `cafleet event show EVENT_ID --json` before acting on it.
>
> `sent` records acceptance of the notification write by the terminal and the corresponding database update. A reply gives separate evidence that the recipient acted. If SQLite is busy after the write, CAFleet retries accounting for that same write. If delivery is uncertain, inspect the receipt and pane before arranging a resend.

Link the messaging contract to `Cli.messageCommand`, `Runner.applyAccounting` and `Runner.message_attempt_bound`. Describe the detector's geometry, cursor, style, wrapping, extraction, rule selection and available answers with the detector. Put test selection in `CLAUDE.md` and the code quality rule, and command, host, release and screen evidence in the contributing guide.

### Shared scheduling for member input

Schedule the two existing queue heads in `InputTurns::turn` in `src/runtime/service.rs`. Message bodies and their delivery reservations are durable SQLite rows. Deferred prompt and exec literals live in the owning runner's memory, and SQLite stores the receipt, digest and state. A single FIFO would change priority. Storing both payloads in SQLite would persist command text and change crash recovery. Storing both in memory would lose the inbox on restart. Keep the two owners and share the scheduling decision in the existing member loop.

Use one ordered turn decision with independently due work. Replace `preview_due`, `message_pane` and duplicate busy wrappers.

| Phase | Work and eligibility |
|---|---|
| Housekeeping and selection | Run queue housekeeping and update chat eligibility first. Evaluate `marker.due` before testing occupancy because it can release saved clearance. A cleared marker immediately unblocks eligible explicit work. A due inbox sweep or a due draft release can authorize a fresh stage when the admission gates pass. Snapshot accounting eligibility before pane I/O. |
| Message pane work | Service a due occupied draft or an eligible fresh stage. After draining, recheck termination, child exit, resize, ownership, activity and current screen. Keep separate Enter and fresh-stage gates, and reevaluate explicit input before any new stage. With A reserved, B waiting unreserved and explicit C waiting, the order is A, C, B. |
| Message accounting | Retry a write's accounting when the inbox sweep was due and accounting was already pending at selection. The next eligible sweep handles a new failure from this turn. Busy drafts, deferred or active explicit input and unavailable fresh-stage geometry leave accounting eligible. Keep termination and owner validation and the existing retry and fence rules. |
| Explicit input | Run due deferred work when no client is pending or deferred finalization is active. Then advance any pending client. A message-only fence allows eligible explicit progress after verified manual clearance. |

`member press` keeps its lock-serialized path for authorized manual intervention. Permission responses retain their request-bound path.

Keep the message sweep, draft and accounting clocks, the deferred 100 ms retry with early wake on gate changes or completion, the one-second housekeeping cadence and the separate three-minute stall timers. Select a reserved message first, then the lowest eligible message ID. Keep FIFO order for deferred input. Preserve queue capacity, deadlines, exact staged-text and empty-editor checks, resize and shutdown behavior and target and owner revalidation at every write. Keep the computed `Delivery.allow_stage` decision for both roles. Remove the always-true member argument from `InputTurnIo::advance_message` and the member forwarding path, plus the unused `_run` parameter from `InputTurns::turn`.

Preserve `queued`, `submitted`, `held` and `uncertain` replies, event and diagnostic semantics, unresolved receipt lookup and reconciliation. Every new CLI invocation generates its own operation key. Internal retries use the original run, key and digest and resolve retained outcomes before any new write. A `held` result certifies zero bytes and no queue admission. A lost reply or possible write requires receipt lookup and evidence-based reconciliation. Recover a stopped runner's deferred receipts from durable evidence while leaving lost command literals transient. Resume durable inbox delivery through existing reservation recovery.

### Release and validation boundary

Use normal release versioning. This design preserves the current wire and database contracts, including protocol version 3. For a breaking release, finish old fleets and inspect or reconcile outstanding operations with the matching release before switching. Initialize the release's fresh versioned database and leave the old file untouched for lookup. Explicitly selected databases require the matching release marker.

Use general Lean obligations for reachable-history properties, including message and input attempt bounds, settled continuation, blocked unbound writes and one permission answer per episode. Treat representative traces as executable examples where they cover a distinct model transition. Runtime checks observe bytes, process behavior and durable rows independently of Lean. Preserve a busy-reader accounting test that checks rollback and retry with no extra write and checks both recipient roles. Keep screen replay across all retained captures and validate independent expected observations, including exact `expected_literal` for unsubmitted input. Keep representative runtime checks for persistent draft timeout and verified empty-editor success.

### Measure the reduction

Count newline-delimited physical lines, including blank and comment lines and any final unterminated line, in tracked files at the reviewed revision and candidate. Count `.rs` in `src/` and `crates/`. Assign lines in `#[cfg(test)]` items, including fields and statements, to tests and support. A test-only parent owns its full span, including nested modules, exactly once. Follow out-of-line test-only modules to their source files. Assign lines shared with production constructs on the same line to production. Count all remaining Rust lines as production. Report recorder `.py` lines under `.claude/skills/cafleet-screen-refresh/` separately and add them to the test/support total to account for work moved to the recorder. Compare all tracked `.lean` files under `lean/` and the root `SPEC.md` separately. Record counts and the classification procedure for both revisions, plus the number of guide links naming Lean declarations.

---

## Measurements

The comparison uses the tracked files at `5669fa2c` and the implementation working tree. Rust counts use syntax spans from `syn` with source locations enabled. Count each outermost test-only item, field, argument, expression or statement from its attributes through its last line once. All test modules were inline. Check that the spans are disjoint and cover every `#[cfg(test)]` attribute. Count the remaining Rust lines as production. The recorder is included once in the combined support row. Guide links count Markdown links with a backticked Lean declaration as their label.

| Measure | Baseline | Candidate | Change |
|---|---:|---:|---:|
| Production Rust | 41,935 | 41,874 | −61 |
| Test-only Rust | 42,583 | 36,994 | −5,589 |
| Python recorder | 1,568 | 1,735 | +167 |
| Tests and recording support combined | 44,151 | 38,729 | −5,422 |
| Lean | 57,861 | 56,217 | −1,644 |
| Guide lines | 1,348 | 327 | −1,021 |
| Guide declaration links | 547 | 0 | −547 |

## Implementation

### Step 1: Replace the guide and retire the testing chapter

- [x] Rewrite `SPEC.md` by operation. Remove §9, `[guide_entry]`, `Spec.Guide.definingPath`, the guide verifier and its path mutation, `lean/GuideIndex.lean` and the index mode in `mise.toml`. Keep `[spec_entry]` and the mutations for surviving obligations. <!-- completed: 2026-12-28T11:15 -->
- [x] Retarget old links in repository rules, skills and docs. In `docs/docs/concepts/coding-agents.md`, describe generated identity and database lines followed by the literal prompt body. Before removing the guide checker, resolve every retained guide link, check inbound anchors against the rewritten headings, and compare the CLI parser's command inventory to the guide's operation map and CLI reference. <!-- completed: 2026-12-28T11:06 -->

### Step 2: Consolidate member scheduling

- [x] Simplify `InputTurns::turn` and its member-facing helpers in `src/runtime/service.rs` and `src/runtime/input.rs`. Keep effect execution and accounting with their respective owners. Use the existing scheduler cases in `service.rs` near lines 5200, 5251 and 5870 in the reviewed checkout to cover priority, draft clearance and accounting through observable PTY bytes and durable outcomes. In Lean use `InputService.State.unresolved` for `Housekeeping.dispatchBlocked` and share notification ownership and fresh-stage eligibility between `Runner` and `Planning`. Keep independent effect confirmation. <!-- completed: 2026-12-28T11:15 -->

### Step 3: Simplify the submission client path

- [x] Replace `SubmissionPreparation` and the borrowed entry with one lock-owning path. Keep the historical lookup and deadline before locking, then recheck receipt and identity under the lock. Release the lock for one exchange. Reacquire within the existing bookkeeping bound after the reply. A validated `accepted` or `queued` reply can succeed with the lock still busy. Other replies require reacquisition. Preserve target and durable-reply checks and the contention case in `input_client.rs:1959–1975`, through the normal entry point with a single exchange. <!-- completed: 2026-12-28T11:06 -->

### Step 4: Reduce proofs and runtime tests

| Remove | Evidence to keep |
|---|---|
| `Runner.NotificationTrace`, fixed-case proofs in `Runner.InterruptedPaste`, `Runner.VerifiedSubmit` and `Runner.Crash`, and `Messaging.pending_crash_retirement` | General accounting, clearance and recovery contracts. Retain a single replay only where it covers a distinct transition and assertions on bytes, stage or receipts. |
| `Reachable.projected_prefix`, `projected_input_attempt_bound`, `projected_input_settled_continuation`, `Runner/Message/Reserve.lean`, `advanceNotification_issued_advance`, `advanceNotification_lineageIssue`, `advanceNotification_issued`, `serviceInbox_advance` | General reachable-history, attempt-bound and authority theorems. |
| Duplicate exec-limit, edited-reason, citation and screen checks | CLI exec-limit coverage and backend limits, both edited-reason layouts and rule assertions in the detector, and independent citation and replay checks. |

- [x] Apply the cuts and remove their imports, labels, verifier entries and exclusive helpers or fixtures. Retarget mutations that cover surviving obligations. Consolidate identical review projections still in use. <!-- completed: 2026-12-28T11:16 -->

### Step 5: Consolidate live screen recording

The retained screen suite replays recorded layouts and transitions. The release recorder did not reproduce the private driver's seeded Claude nudge changes, tool batches and panel probes, Codex trust setup or each intermediate OpenCode focus and reason edit. Existing captures still have replay coverage. These driver-specific procedures have no new live results.

- [x] Replace the prepared permission check in the existing Rust startup fixture before removing the collector. Add a minimal `cfg(test)` sink at `service.rs:1084–1088` that receives only the computed permission segment before prepared acknowledgment. Compare it with the positional slice of the synthetic child's actual argv and with an independently expected token list for the declared mode. Give the synthetic child distinct prompt, model and unrelated flag values and assert the sink contains exactly the permission tokens. <!-- completed: 2026-12-28T11:06 -->
- [x] For live evidence, use the existing isolated native shim on tmux and herdr to read the release binary's actual child argv at `record.py:528`. Verify the positional permission slice against the resolved mode and independently expected tokens. Use a distinctive valid startup prompt and the recorder's supported native model and flags. Keep the journal, provider records, command arguments, snapshots, traces and raw errors in a private working directory throughout the run. Publish an allowlisted report containing versions, backend, mode, permission tokens and comparison status or a fixed failing checkpoint. Scan the report for the prompt, model and unrelated argument markers before export, including on failure. Retarget recorder guidance and the permission evidence requirement in the contributing guide to cover the controlled preparation check and the separate live comparison. <!-- completed: 2026-12-28T11:14 -->
- [x] Remove the full `cfg(test)` `native_capture` module, its exclusive service hooks, `ClockKind` and exclusive file hash helper. Move `private_write` to its surviving test owner. Keep independent resize and privacy checks and document any driver-only observations outside the release gates. <!-- completed: 2026-12-28T11:06 -->
- [x] Derive geometry membership from `{backend}-{native_version}-composer-geometry-{state}-{case}-{multiplexer}-{rows}x{cols}-{ordinal}`. Match backend and dotted recorded version to fixture metadata, accept `idle` and `working`, and accept `empty`, `one`, `v0`, `partial`, `scrolled`, `hold` and `event5` as case names. Require `tmux` or `herdr`, positive decimal dimensions and ordinal, and matching screen geometry and evidence. Derive notification membership and role from typed `notification_evidence`, validating every present value and its role, multiplexer and frame evidence. Reject malformed IDs that claim the geometry family. Compare the two derived sets to the original 278 `submission/prompt` matrix IDs and 24 role citations before deleting exactly those references. Feed the union of derived matrix IDs and explicit nonmatrix prompt citations to `validate_provenance`. Keep independent geometry and notification boundary checks, other semantic citations and all 804 observations. <!-- completed: 2026-12-28T11:06 -->

### Step 6: Verify the isolated release candidate

The PR verification used disposable loopback providers and isolated local builds. Release acceptance remains open. The live ordering probes cleared a typed draft or an interaction with one explicit input and one waiting message. Only the controlled runner test exercised a previously reserved notification, explicit input and a fresh follower in that order. The live submission matrix, including persistent edits at 0.3 seconds, pointer interventions and races with Enter, still needs separate evidence on each backend and multiplexer. The account and packaging gates also remain open.

The local checks passed on macOS with Rust 1.100.1 and Lean 4.37.1. The final Rust run used four test threads and passed 619 tests including doctests. The question response test verifies that inspection during a synchronized repaint exposes no token or choices and the original token still authorizes the same request after repaint. A changed request generation or association invalidates that token.

The isolated CAFleet 0.45.0 builds passed the ordering checks in all 12 cases, the 24 notification byte and lookup trials and all 30 permission argument comparisons. Fresh setup matched the packaged assets. Refusal of an incompatible release left the database and both sidecars byte-identical.

The baseline and the initial candidate both stopped during OpenCode Bash denial and Claude auto-unavailable approval. OpenCode 2.5.1 repaints the selected choice and rejection form inside synchronized output. Claude Code 2.1.350 removes the marker from No before painting it beside Yes. The runner now withholds permission actions during synchronized output and recognizes the exact marker erasure in the otherwise unchanged Claude form. The next key still requires a fresh match against the bound request and expected stage.

Before the final inspection change, the full recorder passed all 62 cases in a single run on tmux 3.8 and herdr 0.9.5. Each OpenCode denial sent one selection and both confirmations and left the disposable target absent. Each Claude approval sent one selection and one confirmation and produced the expected file. Codex 0.178.0 also passed its permission checks.

- [x] Run `mise //:proof`, `mise //:test`, `mise //:lint`, `mise //:typecheck` and `mise //docs:build`. Check all 804 screens, unchanged wire and database contracts, and removal of obsolete references. Report net reductions. <!-- completed: 2026-12-28T11:18 -->
- [x] Use the controlled runner clock to verify that a due draft releases and permits an eligible follower before the next regular sweep when explicit work is absent. Exercise the explicit-priority case separately. Use the existing busy-reader hook around `service.rs:5355–5371` to force accounting rollback after a write and prove a later retry records the original attempt without extra bytes. Verify that a new accounting failure waits for the next eligible sweep. <!-- completed: 2026-12-28T11:06 -->
- [ ] Build the integrated release candidate with `mise //:build` in an isolated checkout. Use it for the [release acceptance](../../docs/docs/contributing.md#release-acceptance) matrix. Pin versions and require live ordering after busy draft clearance, deferred delivery after interaction closure, exact notification writes and body lookup, and native child permission argv and report privacy. Record durable rows and terminal bytes separately. The controlled cases establish the internal sweep and accounting boundaries. Every required live and controlled case must pass. Report driver-only scenarios outside the acceptance requirements as optional coverage gaps.
