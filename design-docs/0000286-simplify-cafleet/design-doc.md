# Simplify CAFleet's public receipts and internal contracts

**Status**: Complete
**Progress**: 5/5 tasks complete
**Last Updated**: 2026-12-27

## Overview

The SPEC audit at `89b910b8` (v0.44.0) found output that repeats caller input, persisted values that can be derived, and redundant executable contracts. Remove those surfaces in v0.45.0 and shrink production source, total handwritten code, and living documentation independently.

## Success Criteria

- [x] The CLI emits the receipts below. Persisted message bodies remain retrievable by ID, and input delivery, acknowledgment, and native effects remain distinguishable.
- [x] Director registration records the existing window label, including an empty string. OpenCode Goal status, progress, completion, continuation, and eligibility still work.
- [x] Newly initialized v0.45.0 databases and protocol 2 runners pass conformance. Older databases fail the release guard before mutation. The runner rejects incompatible requests before dispatch. The client rejects incompatible replies without accepting acknowledgment or repeating the write, preserving the durable outcome or uncertainty after dispatch.
- [x] The net review records strictly negative production, total handwritten code, and living documentation deltas. Every retained safety obligation has passing evidence.

## Specification

### CLI success output

Use the existing writer, serialization, exit-status and diagnostic policies. The normal CLI emitter terminates the text receipts below with a newline. JSON objects contain exactly the listed fields.

| Command | Text | JSON |
| --- | --- | --- |
| `message send` | `Message sent.` with `[<message_id> \| from:<from_member_id> \| <status_timestamp>]` on the next line | `{"message":{…}}` with `message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp`. The state is `queued` in this transaction's receipt. |
| `message show` | Existing header and body preview, capped at 200 Unicode scalars with an ellipsis when truncated | Existing `{"message":{…}}` with the same metadata and full, exact `text` |
| `member prompt` | `Sent prompt to member <name> (<pane_id>).` or `Queued prompt for member <member_id> (<pane_id>).` | `member_id,pane_id,input_id,delivery` |
| `member exec` | `Dispatched native command to member <member_id> (<pane_id>). Inspect the pane for its result.` or `Queued native command for member <member_id> (<pane_id>).` | `member_id,pane_id,coding_agent,input_id,delivery` |
| `member press` | `Acknowledged keys for member <member_id> (<pane_id>).` | `member_id,pane_id` |
| `member list` | Existing count and table, including the empty result `0 members.` | Array of objects with `member_id,name,kind,placement`, in existing member ID order |
| `member capture` | Write exactly the cleaned capture bytes, without appending a newline | `member_id,pane_id,lines,content,captured_at` with the same cleaned capture |

For prompt and exec, retain `Delivery: status=<status> method=<method-or-> reason=<reason-or->`, `Input: <input_id>` when present, and the existing queued retry line with its database selector. JSON retains nullable `input_id` and the `delivery` object with `status,method,reason` and their current values. A send receipt confirms queue insertion. A press receipt confirms multiplexer acknowledgment. Use the durable delivery record and native pane to establish submission or execution effects. Project the receipts from IDs and outcome data, keeping caller literals solely on their dispatch and persistence paths. Keep the current request body validation, target checks, exit codes and started-write uncertainty diagnostics.

Remove the roster activity query and its Rust and Lean presentation types. Retain the active filter, kind, ordering and pending placements. Remove `--ansi` from capture syntax, help and renderer. Retain internal raw reads used by screen handling and capture windowing, including tmux colorized capture before blank-tail handling. Keep all existing `--database-url` positions, leaf/group/root precedence, same-level repeat errors and authorization matching. Use the existing parser.

### Director registration and Goal

In `src/cli/fleet.rs` and the Lean fleet and broker contracts, replace the ordinal-zero rename with a bounded, identity-checked read of the window's current label on the recorded server. Store the exact label returned, including an empty string, on the Director placement at ordinal zero. Keep the pre-transaction pane and ancestry checks and the in-transaction unbound check, pane context reread and binding. Require the read reply to identify the requested window and the reread to match the registered session, window and pane. A read or identity failure aborts registration. Keep binding inspection for an uncertain commit. Delete the Director rename command path and its naming-side-effect diagnostics. Preserve overflow window allocation and naming and member pane labels.

Keep the label exact in storage and JSON. In text create, list and show placements, render a present label on one line. When it contains a Unicode control character, U+2028 or U+2029, render the whole label using the existing quoted-text formatter with explicit escapes for those characters (for example `"main\r\nnext"`). Render other labels verbatim, including empty labels. Use `(pending)` for an absent label only.

In `assets/extensions/opencode/cafleet.ts` and `lean/Spec/Extension.lean`, give each Goal tool the same strict object schema with required `director_id` and the existing optional database selector. Remove `note` from progress and `summary` from completion, including the field plumbing. Keep native permission and Director checks, per-session serialization, persisted state, progress idle reset, completion generation transition, and continuation behavior. Preserve Goal as a Director eligibility requirement and keep OpenCode PTY support.

### Storage and runner protocol

- Stamp fresh databases with v0.45.0 via the existing release guard. Remove `member_placements.created_at` and expose `placement.created_at` from the joined `members.registered_at`. Both creation paths currently stamp the member and placement from the same value. Source the value on every placement read, including direct artifact and test readers. Require SQLite text that decodes as UTF-8 and copy it verbatim under the existing placement read contract. Keep the active and pending placement shapes, including a present empty window label.
- Remove `member_runtime_events.notification_state`. Keep the SQL invariant that exactly one of `message_id` and `archive_reason` is populated, with its existing foreign key, uniqueness and archived-reason constraints. Derive `inbox` from a message ID and `archived` from an archive reason. Invalid associations fail validation. Preserve public `notification_state` and event shape, typed association checks, atomic event/message persistence, and idempotent replay. Update the direct SQL in `.claude/skills/cafleet-screen-refresh/record.py` to derive the same value in its chain projection and verify that its send helper still consumes `result["message"]["message_id"]`.
- Set the runner frame version to 2 in Rust and Lean. Decode the ordinary submission kind from the outer `submit_prompt` or `submit_exec` tag. Remove the inner `input_kind` field and use the decoded kind for dispatch, durable receipt identity and digest input. Strictly validate frame shape, correlation, identity, deadlines, payload and expected reply, with a single dialect.
- Remove `missing_evidence` from the inspection reply frame. Use the durable interaction classification and the validated evidence to derive it at the CLI boundary, preserving the public field and order. Questions still validate the evidence and produce an empty array. Keep evidence/output identity, coverage and token checks and the runner's completeness rules for capability and answer authority.
- Encode every receipt reply as exactly `{"status":…,"input_id":…}` inside the existing receipt envelope. Use `missing` with a null ID and `present`, `settled` or `retired` with a positive integer ID. Remove the `submission` field including null placeholders from Rust and Lean receipt codecs. Keep the run/owner/deadline checks, durable lookup, retained-cache identity check, and the retained checkpoint validation currently performed while building the discarded projection. Preserve the failure on an orphaned retained reservation, plus pinned row identity, settlement CAS, acknowledgment validation and retirement. Read durable delivery state through the existing input inspection path. Keep full ordinary submission replies and replay outcomes.

Stop existing fleets under their matching version before switching binaries and assets. Initialize a fresh v0.45.0 database and retain previous databases for inspection with their matching release. Ship the schema and frame change together under the existing version fences, using fresh setup as the upgrade path.

### Contract consolidation

| Candidate | Surviving contract |
| --- | --- |
| `Multiplexer.processDecision` and its sample/decision types | Use the host-call and bounded subprocess contract as the single model. At the exact deadline, refuse a new launch and expire an in-flight operation, including when exit and both EOF observations coincide with the deadline. Keep process-group cleanup, reaping and started-write uncertainty. |
| `Multiplexer.dispatchKeys` and entry-only evidence | Use `Cli.Control.pressMember`, retaining parsing, Director refusal, target verification, placement reread, lock binding, bounded dispatch and acknowledgment. |
| `Cli.prepareInvocation` | Use `prepareDispatch` with the current dispatch cases and validation order. |
| `Multiplexer.renameAndConfirm` | Read the label and recheck the context during registration. Keep new-window naming within member placement. |
| `Runtime.Recovering.origin` and `State.originalRecoveryStatus` | Model `recovery_origin_status` on the durable Lean `Events.Run`. Both locked and database-only takeovers persist the existing origin or the pre-takeover status in the owner CAS. Reload it from the durable run on fresh `Runtime.initial`. Recovery planning uses the recorded terminal event when present, then the durable terminal origin or current terminal status, as in Rust. |
| Lean `Broker.MemberRecord.status` | Drop the projected field. Keep active selection and stored status validation where status determines behavior. |
| Lean Director freshness and CSI duplication | Share the age predicate between `DirectorStatus.fresh` and doctor. Accept ages from zero through five seconds inclusive and propagate timestamp parse errors. Use `Formatting.stripCsi` from the multiplexer contract. Preserve malformed CSI bytes, carriage-return cleanup at its current projection boundary, and live PTY parsing. |
| Lean storage database path wrappers | Call `Config.databasePath` and `Config.sqliteFilename` directly. Preserve filename interpretation, path and schema error behavior, canonical identity and lock binding. |

Remove obsolete SPEC links, declaration registrations and references to deleted behavior wherever they ship. Point each topic to its surviving contract. Keep substantive checks of FIFO and interaction priority, at-most-once writes and uncertain outcomes, authorization and bound responses, replay, identity fencing and recovery.

### Net review

Record the implementation base before the first implementation edit. Use design 283's net-review method against the final formatted tree. Reconcile absolute additions, deletions and net lines with `git diff --no-renames --numstat BASE FINAL`. Classify each line by its role on its respective side of a hunk. Count production logic and schema, test-only code and tools, Lean contracts, and Lean checks in disjoint buckets. Total handwritten code sums those buckets. Classify executable scripts and snippets by role. Report living documentation (including SPEC and shipped skill prose) as an independent subtotal and fixtures and data separately. Exclude design records, audit artifacts and generated output. Charge both sides of moves and give equivalent rewrapping or minification zero savings. Record the baseline entry point, final behavior and retained check for each reachable removal. Require actual reachable surface reduction, all three negative deltas and passing safety evidence.

## Implementation

### Step 1: Slim CLI outputs

- [x] Update Rust and Lean dispatch, presenters, grammar and existing output checks. Use the existing send/show scenario to check text and JSON send receipts and exact body retrieval with multiline Unicode. Check prompt and exec outcomes, press acknowledgment, roster shape, cleaned capture and writer failure behavior through normal entry points. <!-- completed: 2026-12-27T21:58 -->

### Step 2: Preserve Director labels and Goal behavior

- [x] Replace the rename path and update registration observations and assertions for tmux and herdr. Exercise empty and nonempty labels, including an inherited CR/LF label that round-trips through JSON and renders within one roster row. Check malformed or wrong-window replies, changed pane context, uncertain commit and overflow naming. Tighten Goal tool schemas and retain authorization, persistence and continuation checks. <!-- completed: 2026-12-27T21:58 -->

### Step 3: Update storage and protocol

- [x] Land the release, schema, data projections, recorder SQL and frame changes together. Verify fresh setup, prior-version rejection without mutation, pending and active timestamp parity, inbox/archive integrity, permission binding, and query, settlement and retirement with retained and durable inputs. Check incompatible requests before dispatch and inject an incompatible reply after dispatch. Verify client refusal, durable outcome or uncertainty, and a single write attempt. Exercise both takeover paths and retry from a durable `recovering` run across a fresh `Runtime.initial`, using an `exited` origin with no terminal event. Verify the retry preserves `exited` without publishing a loss. Replay the updated codecs and recorded observations. <!-- completed: 2026-12-27T21:58 -->

### Step 4: Remove duplicate contracts and stale prose

- [x] Consolidate the audited entries and update proof registration, SPEC, CLI help, docs and embedded skill prose. Reuse tests that cover the surviving effects and transfer unique assertions from redundant cases. Preserve every required recorded-screen replay and independent conformance obligation. <!-- completed: 2026-12-27T21:58 -->

### Step 5: Verify the release boundary and reductions

- [x] Run `mise //:test`, `mise //:lint`, `mise //:typecheck`, `mise //:proof`, and `mise //docs:build`. Use the documented live conformance procedure for the affected backend and multiplexer paths, including paired delivery, Director registration, OpenCode Goal and the recorder. Reconcile the net-review subtotals and verify each success criterion. <!-- completed: 2026-12-27T22:04 -->

## Verification record

`mise //:test` passed 603 CLI and runtime tests, 18 terminal tests and 3 doctests (16 ignored), including the client check for a durable question after live classification disappears. `mise //:lint` passed the terminal boundary, Clippy and formatting checks. `mise //:typecheck` passed for the workspace and standalone terminal library. `mise //docs:build` rendered the site. A clean `mise //:proof` passed the Lean build, guide, review scenarios and all four mutation checks. After the final SPEC wording correction, `Verify.lean` passed again against the updated guide with cached build artifacts.

The implementation base is `89b910b8`. Use `git diff --no-renames --numstat 89b910b8` against the formatted tree. Count each side of a hunk in its original file context, including inline Rust tests, the embedded extension test script and the screen recorder as tests. Count release configuration with production and the lockfile as data. Exclude this design and local audit files.

| Scope | Added | Removed | Net |
| --- | ---: | ---: | ---: |
| Production | 238 | 412 | −174 |
| Tests and tools | 625 | 441 | +184 |
| Lean contracts | 204 | 372 | −168 |
| Lean checks | 165 | 67 | +98 |
| **Handwritten code** | **1,232** | **1,292** | **−60** |
| SPEC and site | 29 | 35 | −6 |
| Shipped skills | 15 | 17 | −2 |
| **Living documentation** | **44** | **52** | **−8** |
| Data | 1 | 1 | 0 |
| **Total** | **1,277** | **1,345** | **−68** |

The baseline offered caller echoes on successful send, prompt, exec and press, a constant press status, roster activity, raw capture, Director window renaming and required Goal mutation arguments. Each path is gone. No new option or operation was added. Derived timestamps, event associations and inspection checklists retain their public values. Internal codecs, moves, line wrapping and unreachable Lean entries earn no feature credit.

| Entry and condition | Surviving behavior and evidence |
| --- | --- |
| Successful message send | The send/show scenario recovers exact Unicode by ID after the metadata-only receipt. |
| Submitted or queued prompt and exec | The CLI dispatch scenario checks receipt fields, IDs and actual child lines. Incompatible replies preserve the durable result after one dispatch. |
| Acknowledged key sequence | The press scenario verifies target identity and the actual key sent to the multiplexer. |
| Active roster and capture | The roster runs independently of messages, including pending placements. The capture scenario checks exact bytes and output failures. |
| Director registration | Both backend fixtures exercise bounded reads, inherited labels, changed identity, rollback and binding. |
| OpenCode progress and completion | Installed extension checks cover schemas, authorization and state transitions. Native sessions exercise continuation through completion. |

The v0.45.0 release build passed isolated setup and left the v0.44.0 database unchanged and readable with its original binary. The recorder verified both event destinations. Native Claude Code, Codex and OpenCode sessions used a loopback model on tmux and herdr. Each pairing exercised registration, prompt, exec, press, capture and bidirectional inline and fetch delivery. Codex permission handling and OpenCode Goal ran on both multiplexers. tmux rejected a CR/LF fixture at name assignment, so controlled registration replies and stored labels cover that case.
