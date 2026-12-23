# Lean proofs for pane admission and delivery safety

**Status**: Approved
**Progress**: 5/5 tasks complete
**Last Updated**: 2026-12-23

## Overview

Use Lean 4 to check CAFleet's placement arithmetic and the rules that authorize automatic writes. A crash can leave the database one step behind the terminal. Prove when retrying bookkeeping is safe and when another write would risk duplicating input.

## Success Criteria

- [x] The admission theorem covers every positive candidate count and every nonnegative height and slot size.
- [x] Across arbitrary finite delivery histories, a reservation pins the recipient's head and each message part has at most one attempt that could have written bytes.
- [x] Across arbitrary finite prompt and exec histories, a consumed operation key cannot start another write, including after reconciliation, cache retirement or owner loss.
- [x] Local and CI runs of `mise //:proof` check every proof and fail on compiler errors, missing required results or axiom dependencies outside the allowlist. Reviewers can trace each premise to a named contract and a Rust check.

---

## Specification

### What a proof covers

Model the rules in [SPEC.md](../../SPEC.md) using the Lean distribution pinned by the root `mise.toml`. Keep the executable, database schema and wire formats unchanged. The theorems cover the model. The correspondence with Rust, SQLite and PTY observations remains a review and test obligation.

For each protocol, define an initial state, an event type and a step relation. Prove the invariants by induction over reachable states, including every prefix of a finite trace. Count potentially effective attempts from the trace independently of the guards that authorize them. A short write followed by writing its remaining suffix is one attempt. A new attempt starts at the beginning. A confirmed zero-byte attempt adds nothing to the count.

Treat a successful database transaction as atomic. At an ambiguous commit, consider both the old and new durable state while withholding the acknowledgment. Allow a crash between any two steps, including between a write and its accounting. A crash discards volatile authority and preserves committed rows. Assume the runtime correctly checks owner identity, excludes competing writers and reports positive zero-byte evidence only while that exclusion holds. Express these conditions as explicit premises on the relevant transitions. Progress, human input and execution by the native agent are outside the guarantees.

### Column admission

In `proofs/Layout.lean`, model §6.5's arithmetic branch of `admits` in [layout.rs](../../src/multiplexer/layout.rs). Use natural numbers for live height `H`, post-insertion count `n > 0` and largest slot `s` including the candidate and pane chrome. Prove

```text
(n ≤ 8 ∧ H / n ≥ s) ↔ (n ≤ 8 ∧ n * s ≤ H)
```

The Rust mapping requires nonnegative values and representable counts. The multiplication occurs only in the specification. The first member of an empty overflow column bypasses this check in `choose_slot_with_minimum`. Keep that branch under its existing Rust test.

### Recipient queue and multipart accounting

In `proofs/Messaging.lean`, model §6.2 Messaging and §6.9 Message accounting for one arbitrary recipient. Start with an empty collection of messages. Insert fresh natural-number IDs with arbitrary creation times represented by order-preserving integer ranks. Select the reserved queued row first, otherwise the least queued `(created_at, message_id)`, or none. Model status and the optional reservation `(preview_total, preview_written, preview_reserved_at)` separately from the live owner, plan and pending accounting record.

| Event | Effect |
|---|---|
| Reserve | Commit a positive total and zero completed parts on the unreserved head before authorizing the first literal. |
| Write | Allow one active literal attempt per reservation. Pending accounting or a fence blocks literal writes. Require the original live plan and matching recipient, ID, total, progress, reservation timestamp and owner. Identify the part by ID and one-based index `preview_written + 1`. |
| Prove zero bytes | Restore ordinary ordering only after the release of a fresh reservation commits. Preserve earlier committed parts for a live continuation. A failed release fences further automatic delivery on that PTY. |
| Complete a literal | Keep the part unavailable for another write. Retryable contention after confirmed rollback permits storage-only retries. A matching commit increments progress once or clears the reservation and marks the final part `sent`. |
| Lose certainty or authority | Unsafe partial progress settles as `uncertain`. An ambiguous accounting outcome, mismatched owner or permanent failure fences delivery. Verified teardown or recovery retires any surviving reservation as `uncertain`, even at zero recorded progress. |

Prove uniqueness of the reservation, valid reserved progress `written < total`, head stability under insertion even after clock rollback, and the per-part bound above. Terminal rows stay out of selection. A committed `sent` row records literal delivery. The separate Enter and editor-clearance observations cannot establish native execution.

### Prompt and exec receipts

In `proofs/Input.lean`, model §6.9 Durable input receipts and settlement and Runner-owned deferred delivery. Follow one arbitrary `(run_id, operation_key)` from absence. Pin the allocated input ID, kind, digest, creation time and target. A conflicting identity fails unchanged. Track the durable state separately from the live payload, writer permit, observed byte progress and owner epoch.

1. Require confirmed `in_progress`, a live owner and an unexpired attempt before either delivery path can write. For immediate delivery, install the writer only when the reservation call returns a newly inserted `in_progress` receipt. A lost acknowledgment leaves no writer permit. A matching existing receipt, including an `in_progress` receipt found after that loss, returns its recorded result with no write authority.
2. Admit a deferred request into the live FIFO after committing its `ready` receipt. Scope exact source and destination recovery to retained deferred transitions under current ownership.

   | Transition | Source → destination | Effect of confirming the destination |
   |---|---|---|
   | Begin | `ready` → `in_progress` | Complete the retained handoff once. Authorize writing only while the attempt is unexpired and unsuspended and the live write guards hold. |
   | Restore | `in_progress` → `ready` | Return the retained payload to the FIFO head for later selection. |
   | Zero-byte settlement | `ready` or `in_progress` → `settled/not_submitted` | Consume the key and publish the result once. |

   After a lost acknowledgment, retry the still-due transition against its exact source or finish it once on an exact destination match. An unavailable read holds automatic input and a conflicting row fences it. At expiry, use the confirmed source or destination of an unresolved begin or restoration for zero-byte settlement. Restore or settle on zero-byte evidence only while writer exclusion proves zero cumulative bytes. After possible progress, preserve the unresolved record on bookkeeping failure or record `accepted` or `uncertain`.
3. For live reconciliation, hold the pane lock and synchronize with the original reachable runner to exclude active writers. Commit settlement conditionally on the pinned identity, placement, ownership and expected state. Loss of the runner removes write authority and preserves uncertainty about possible writes. After exclusive takeover, recovery may settle a lost deferred `ready` row as `not_submitted` without writing.
4. Settlement consumes the key and retains its disposition through delayed requests, repeated reconciliation and cache eviction. Deliberate resubmission uses a fresh key.

Prove at most one potentially effective attempt per key. Prove separately that every continuation of a settled prefix preserves the disposition and permits neither new write authority nor a write for that key, even after zero-byte settlement. Exhibit a lost immediate insert acknowledgment followed by a receipt reread with zero writes. For a retained deferred begin whose acknowledgment was lost, exhibit a matching reread that completes the handoff before expiry and a matching reread at expiry that leads to zero-byte settlement. Exhibit a successful zero-byte retry and an interrupted write with two continuations. A live runner supports reconciliation under the guards above. Losing that runner leaves the possible write unresolved.

### Verification and correspondence

Run `lean -DwarningAsError=true` separately on each `proofs/*.lean` file in the root `proof` task. Use independent files with bundled imports. Fail on missing required files, compiler errors or warnings.

Compile the proof modules to temporary artifacts and run a Lean verifier that imports them. List the required theorem names in the verifier, covering every result and reachable example required above. Require each listed name to resolve to a theorem and use `Lean.collectAxioms` to check its transitive dependencies. Raise an error naming the theorem and any dependency outside `propext`, `Classical.choice` and `Quot.sound`. A project axiom or `sorryAx` fails this check even when compilation produces no warnings. Keep `#print axioms` for human review of the public results.

Verify that the task fails on a temporary compiler error, a required theorem backed by a temporary project axiom and a required theorem using `sorry` with `warn.sorry` disabled. Restore the proofs after each check and confirm the task succeeds.

For each model change, compare the transition guards and observables with the owning Rust code. Reuse existing evidence first. Add a Rust check only for a distinct uncovered failure under §9.

| Model boundary | Implementation and evidence |
|---|---|
| Slot size, cap and exception | `src/multiplexer/layout.rs` tests for the largest slot with chrome and the short overflow window |
| Queue selection and release | `src/broker/messaging.rs` checks the selected ID after clock rollback, release and timestamp ties |
| Pending accounting and retirement | `src/runtime/preview/accounting.rs`, the retry and rollback tests in `src/runtime/service.rs` and the exclusive takeover test in `src/runtime/recovery.rs` check durable progress and bytes written |
| Input authority | Compare `reserve_pending` in `src/runtime/input.rs` with `advance_zero_transition` and `finalize_zero_bytes` for insert acknowledgment, deferred handoff and settlement. The runtime tests check suffix writes and the queue blocked by uncertainty through reconciliation. The tests in `src/broker/runtime/inputs.rs` exercise zero-byte requeue and settlement. |

---

## Implementation

### Step 1: Prove the local admission rule

- [x] Add the admission equivalence and check the arithmetic domain and overflow exception against the layout tests. <!-- completed: 2026-12-23T23:16 -->

### Step 2: Prove protocol safety

- [x] Implement the recipient model and prove ordering, progress and per-part safety. Exhibit a committed intermediate part followed by contention on the final part and retirement after a crash. <!-- completed: 2026-12-23T23:27 -->
- [x] Implement the input model, prove the key and settlement properties and check the reachable examples. <!-- completed: 2026-12-23T23:27 -->
- [x] Review each model against the Rust evidence above and run the corresponding `mise //:test` filters. Resolve any discrepancy against the specification before claiming coverage. <!-- completed: 2026-12-23T23:27 -->

### Step 3: Make proofs reproducible

- [x] Document `mise //:proof` and the scope of verification in `docs/docs/contributing.md` and `.claude/rules/commands.md`. Add the axiom verifier and the task in `mise.toml`, then run the task in the check matrix in `.github/workflows/ci.yml`. Verify the successful run and all three failure cases, inspect axiom reports and run `mise //docs:build`. <!-- completed: 2026-12-23T23:28 -->
