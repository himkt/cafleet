# Simplify CAFleet runtime and coordination

**Status**: Complete
**Progress**: 5/5 tasks complete
**Last Updated**: 2026-12-27

## Overview

Make backend capabilities a launch requirement, reserve automatic notifications for empty editors, and verify runtime actions against durable broker records. Remove redundant runtime state and consolidate verification while keeping input accounting, native recovery, and ordinary model selection intact.

## Success Criteria

- [x] Every supported backend supplies detection, a measured composer minimum, and native prompt and exec plans at build time. Launch retains its current sizing behavior. Small or unreadable editors hold automated input, and unknown or clipped interactions can be answered natively.
- [x] Both roles insert notifications only into fresh, verified empty chat. Human edits permanently revoke automatic Enter for the staged part. Verified manual submit followed by fresh verified empty chat resumes FIFO at the next accounted boundary.
- [x] A runtime notification carries a bounded identity reference. Only a verified `event show --json` record supplies an action, including when an ordinary message imitates the notification format. Ordinary multipart round-trips unchanged.
- [x] A fresh versioned database stores the effective policy and full runtime event without redundant mode source or constant decision outcome. Detector replay, evidence metadata, and capture digests match the existing contract.
- [x] Existing model pins, role defaults, and provider listing semantics pass through the normal spawn workflow. Cost selection and capability-ranked replacement run only through the optional shipped skill.
- [x] One shared Lean busy reconciliation check preserves each distinct database, PTY, timing, and authority assertion. The existing live evidence covers both roles and branches, and the model check passes a positive submitted-intermediate replay.
- [x] The shipped behavior set shrinks through the specified removals. Production source and combined handwritten source each have a strictly negative net line delta. The final review reconciles the subtotals and verifies all retained guarantees.

## Specification

### Reduction boundary

Remove the unavailable-plan Escape program, run-level unknown coverage and its startup event, staging into occupied editors, and timed auto-submit of other text. Compact event references narrow the PTY payload while keeping durable lookup and verification. Dropping redundant fields and consolidating checks reduce state and code. Treat the entire optional skill as relocated functionality, including its entry point and prose. Keep the existing CLI commands and the safety guarantees below.

### Runtime capabilities and versioned data

Make [backend dispatch](../../src/coding_agent/dispatch.rs) total at build time for detection, the measured composer minimum in rows and columns, and both `Prompt` and `Exec` plans. Keep [initial member sizing](../../src/cli/member.rs) from attached stdin or 24 rows by 80 columns for a nonterminal caller, and keep the existing PTY attach and resize paths. Apply minimum dimensions at the live delivery gate. A small editor holds delivery and can recover after pane growth and fresh verified chat. Preserve Director-native version eligibility and Member backend behavior when the native version probe has no result.

Use the native plans for literal framing, prefix, and submit bytes. Remove the unavailable-plan Escape program, its receipt method and reason, and recovery branches that interpret its stage offsets. Keep request validation, plan-specific no-fit or hold results, native answer plans, receipt identity, and proven-zero/partial/unknown byte handling. A live conflict, clipped form, unknown interaction, unknown answer, or unreadable surface continues to hold automation. Never issue a guessed answer.

Use the existing [versioned database boundary](../../src/db.rs) with a fresh database. Commit the [package version](../../Cargo.toml), [DDL](../../spec/schema.sql), historical event validation, receipt codecs, and all incompatible readers and writers together. The default URL resolves to the new release's file, and an explicit prior-version file fails the existing release guard. Remove run-level coverage, the startup `coverage_unknown` event and its cause, and the corresponding selectors and output fields. Keep live unknown classifications and health gating. Remove `member_runs.mode_source`, its dependent constraint, and redundant launch representations. Preserve omitted mode as `requested_mode IS NULL` and explicit selection of the default as a populated `requested_mode`, even when `resolved_mode` and argv are equal. Keep existing launch-policy validation. Remove `decision_outcome` from durable event JSON and the unavailable-plan value from the `delivery_method` constraint and codecs.

Build runtime evidence from the [typed detector observation](../../src/coding_agent/detector.rs) and its existing identity values `backend`, `native_version`, `rule_id`, and `screen_seq`. Preserve the canonical metadata representation and `evidence_digest`. Remove the production `raw_evidence` JSON duplication for operation, choices, rows, and excerpt. Use typed match evidence or a replay-only projection where a fixture asserts those values. Keep matching precedence, semantic fingerprints, answer plans, screen fixture coverage and replay inputs. Preserve `member capture --json` and the `content_sha256` of the selected capture bytes.

### Safe notification staging

Apply the same rules through [preview delivery](../../src/runtime/preview.rs) and the [submission controller](../../src/runtime/marker.rs) for Member and Director. Use the existing ownership, pane lock, input drain, and current observation proof before reserving and before writing. Plan and start a part only in verified empty chat. Continue accounting and clearance observations for an occupied slot while explicit input is waiting. A frozen multipart continuation keeps priority over waiting explicit input. When the final part clears or the row is retired and the slot clears, give eligible waiting explicit input priority over the next FIFO message.

1. **Stage and account.** Bind the slot to the recipient, message, sender, part, owner, and write boundary. Account for a completed literal exactly once at its original completion time before auto-Enter. The final completed literal marks the message `sent`. Proven zero bytes on part one releases its reservation and keeps the row's FIFO position and timestamp. Proven zero bytes on a later part retains its frozen index. Continue only the proven literal suffix while existing partial-write evidence remains valid, with bracketed-paste closing safeguards. If continuation becomes unsafe, allow only a proven protocol closer and settle the interrupted literal as uncertain using the original attempt time. Successful settlement retires the reservation and skips the remainder of that message after native clearance. Failed settlement stays fenced after clearance.
2. **Submit the unchanged part.** Require a committed, armed slot, the staged leading identity, and fresh verified chat whose logical text or supported paste-token projection confirms the staged literal. Suggestions qualify only when the backend still verifies chat and Enter submits the editor. Hold while a suggestion can consume Enter or while a repaint is incomplete. Re-evaluate wrapping after resize using current geometry and complete new output. A verified content conflict disarms even if a later repaint restores the header. Remove the other-text timer. One retry is permitted after proven zero bytes under the same eligibility rules. Partial or uncertain Enter records its write boundary and exhausts automatic attempts.
3. **Disarm at input classification.** Use [transport input classification](../../src/runtime/transport.rs). Queued editor-affecting keys, paste, pointer actions that can affect the editor, and a queued native submit disarm immediately, even during accounting. Replies, pointer motion alone, and resize invalidate only the relevant freshness proof. Disarm survives accounting, resize, and restoration of the original header. Track a manual submit boundary only when an entire native submit key outside paste has reached the PTY under the occupied slot's current chat proof. Split and blocked keys have no boundary until fully forwarded. Paste newlines and dialog keys confer no submit proof.
4. **Recover natively.** Review and submit the editor natively. To discard the staged text, clear it and manually submit an instruction to retrieve the original with `cafleet message show MESSAGE_ID --json` on the same database. If the ID was cleared, clipped, or interrupted, manually submit a request to identify the missing message through [Missing replies](../../docs/docs/concepts/members.md#missing-replies). Ask the sender for the ID from the send result, or have the operator use the documented read-only recipient lookup on the original database. Retrieve the full body only after positively identifying the message and checking its sender and recipient. Release only after a verified manual submit or an automatic Enter that may have written bytes, followed by complete, fresh verified empty chat strictly after the write boundary. A clear alone or a resize-only sequence advance leaves the slot occupied. Retain qualified clearance while accounting is pending. After settlement and clearance, resume the next frozen index for a fully accounted part or the next FIFO row after retirement, subject to the explicit-input priority.

Document **Recover natively** for both roles, including recovery when the native pane shows an edited draft or no usable header. Keep `message_delivery` for `fenced` and `accounting_pending` and preserve existing interrupted-write diagnostics. Use the occupied slot's armed status and existing submission and clearance evidence to decide when recovery completes.

In the clear-only check for each role, clear the draft until the ID is unavailable and verify the slot stays occupied. Submit the identification request natively, verify the ID through the original sender or recipient lookup, and check that a fresh empty repaint after the submit permits the next accounted boundary.

### Runtime event references

Keep the full serialized event in both `member_runtime_events.payload_json` and `messages.text`, bound atomically by the existing unique `message_id`. Keep [broker verification](../../src/broker/runtime/events.rs) of exact message bytes, sender, recipient, and reconstructed event. `message show --json` returns the full original message and `event show --json` still returns `event,notification_state,message_id,archive_reason,run,interaction`.

Use the persisted inbox association to project only the PTY literal. In the existing `body:` envelope, emit one whitespace-free JSON object with ordered keys `event_id`, `run_id`, `member_id`, `fleet_id`, `director_member_id`, and `kind`. Encode identifiers as positive decimal integers and kind as the event enum wire value. Keep the event sequence, action and evidence in the durable payload. Hold the FIFO head when this complete reference cannot fit and recheck on pane growth. Ordinary messages, including reference lookalikes, keep the regular fitting and multipart path.

Read the association by the selected head's message ID in the same database and queue snapshot. Reuse broker verification for the associated inbox event. A successful lookup with no association selects ordinary fitting. A read error or invalid association holds the head before reservation or writing. In Lean, supply the selected head's association result as evidence on the existing `Runner.Turn` input, separate from `inserts` and the full queue row. Bind the evidence to the selected database and message, and use the same checked projection in `Runner.planNotification` and `Runner.Planning` before fitting. Hold on missing, failed, or mismatched evidence. Retain tentative fit work only while its validated input still matches. Require agreement on the exact single literal or hold for a bound event and on ordinary fitting for an identical unbound body.

In [Lean Agent receive and verification](../../spec/lean/Spec/Agent.lean), distinguish a compact PTY receipt from exact full recovery via `message show --json`. Either form can propose `event show EVENT_ID --json` on the selected database. Verify the original envelope's message ID and sender, the recipient Director, database, fleet, and bound run and event. Compare a compact receipt with the canonical projection of the verified event and an exact full receipt with the canonical full event. In both cases, inspection argv comes solely from the verified durable action and remains subject to current interaction or input validation and action-specific approval.

Reuse the pending receipt stage and original receive key across transient lookup failures, even after receive deduplication marks the key processed. Retry verification or recover the exact body under that same key. A definitive ordinary lookalike remains ordinary data. Invalid bindings and historical or archived events confer no action and retire the pending proposal. A successful live binding authorizes action at most once. Inherited authority must recheck the original receipt form and association against a fresh durable reply before continuing.

### Optional model policy

Ship `cafleet-model-policy` as an optional skill. Keep [core model routing](../../assets/skills/cafleet/director.md#model-selection) for backend inference, explicit token mapping and pins, role defaults and effort, OpenCode exact-token verification and listing, and operator routing for invalid or ambiguous requests. The existing exact phrase `cost efficiency mode` in the originating user request is the sole selector for initial cost ranking. Apply it only to eligible ordinary members without a model pin, preserving freshness, context, capability, rate/tier selection, and tie rules.

Invoke ranked replacement separately on capability evidence. The cost phrase enables cost selection alone, and replacement-only invocation uses normal initial-spawn routing. Preserve the evidence threshold, handoff, backend pin, capability and affordability checks, catalog/listing requirements, two-replacement cap, same-task model deduplication, and delete-before-create ordering. Require an operator choice before replacing a member with an explicit model or effort pin and when candidates, evidence, or the attempt cap block selection. Read rates and ranking from the existing [backend catalogs](../../assets/skills/cafleet/coding-agents.md). Check pinned effort, a reviewer, and an unpinned ordinary member in normal and opt-in flows.

### Verification


Keep the existing paired SQL and PTY evidence for both roles and branches in the [Lean delivery suite](../../spec/lean/check/DeliveryEvidence.lean). In the [evidence checker](../../spec/lean/Spec/Evidence/Delivery.lean), share the retry assertions across the live tape and checked runner trace. Give the shared check the pending part and ordered retry turns with due status, account identities and outcomes, and observed writes. Check that a due turn retries the same account at zero wait, a non-due turn makes no accounting request, and settlement commits exactly once without another automatic write. Use `Queue.complete` for the row and timestamp comparison. Keep file-backed rollback, independent reader and writer chronology, original reservation/attempt/completion timestamps, and exact child bytes on the live tape. Keep owner and database authority, request/reply and journal binding, and frozen plan identity on the checked runner path. Each source supplies its own observed facts to the shared check. Retire duplicate busy assertions and keep the existing evidence formats and probes.

Adapt the existing [Lean multipart scenario](../../spec/lean/Spec/Runner/Multipart.lean) to exercise the shared check through `checkRuntimeTrace`. Run a positive case in the authority check with a completed literal awaiting accounting across busy retries, matching pre-submit chat, a forwarded native submit, a newer verified empty repaint, settlement, and a write of the original frozen next part into verified empty chat. Supply the expected requests, accepted bytes and resulting row from the scenario so the comparison can fail on disagreement. Preserve distinct rejection checks, including missing runner observations and mismatched bindings, at their surviving entry points. Keep the live untouched-final and submitted-intermediate cases and the external obligations in `DeliveryComparison.requiresExternal`, including contended default macOS DB and prior-release guard, doctor, setup and new-release acceptance.

Replay every required terminal vector and recorded screen. Exercise both roles live under the [contributor procedure](../../docs/docs/contributing.md#extend-a-coding-agent-backend), including Director delivery on each supported multiplexer, and update the [screen refresh workflow](../../.claude/skills/cafleet-screen-refresh/SKILL.md) and [documentation maintenance rules](../../.claude/rules/documentation-maintenance.md) for empty-only staging and the optional policy. Verify edit disarm during accounting, restored header, suggestions, zero-byte retry, interrupted literal settlement, split and blocked submit, paste newline, incomplete resize repaint, clear-only hold, and native recovery. Check that the frozen continuation precedes waiting explicit input and that eligible explicit input precedes the next row after final clearance or retirement. Verify maximum-width event IDs, narrow-pane hold, full stored JSON, lookalikes, association mismatches, transient retry, inherited authority, and ordinary multipart boundaries. Compare detector replay and capture digest to existing fixtures. Preserve catalog freshness metadata during the skill move and update the model refresh ownership links.

### Net review

Take the implementation base commit before the first change and measure the final formatted diff against it using the [design 270 accounting method](../0000270-reduce-duplication/design-doc.md) at `78c093e9a94a0ec67aa159af82e15af7d2b07042`. Reconcile additions and deletions with `git diff --no-renames --numstat` between those commits. Classify lines on their own side of mixed hunks, including new and deleted files and both sides of moves.

Report additions, deletions, and net delta in four disjoint source buckets. Production source includes runtime and build logic, executable extensions, and SQL schema. Test-only source includes helpers and instrumentation. Lean contracts and Lean checks each have their own subtotal. The combined source delta sums all four. Classify executable logic by its role wherever it lands. Report fixture and data content, living documentation, and shipped skill prose separately. Exclude designs, audits and generated output. Give rewrapped and minified equivalents zero savings. Charge all lines on both sides of the optional skill move in their respective buckets.

Compare reachable behavior before and after against the same base and final commits. For each claimed removal, name the baseline entry point and conditions that reached it, show its absence in the final version, and identify the surviving safety check. Count each independently reachable behavior once. Dormant paths earn source savings alone. Record moved capabilities with zero feature credit and subtract every newly independently selectable behavior from the reachable removals. Completion requires strictly more reachable removals than additions, a negative production delta, and a negative combined source delta. Any failed safety check blocks completion regardless of the reductions.

## Implementation

### Step 1: Require capabilities and simplify versioned runtime data

- [x] Require total backend capabilities and land the package version, schema and codecs, policy identity and event changes, and Escape fallback removal together. Verify sizing, live holds, fresh setup, prior-file rejection, omitted versus explicit default mode, and typed capture and replay parity. <!-- completed: 2026-12-27T00:38 -->

### Step 2: Unify empty-editor notification safety and checks

- [x] Update shared preview and submission state, both role adapters, and Lean transitions. Consolidate the busy checks and verify accounting, partial writes, edit disarm, resize and native recovery in existing evidence. <!-- completed: 2026-12-27T00:41 -->

### Step 3: Bind compact runtime references

- [x] Project bound runtime events at preview fitting, preserve storage and broker verification, and update Director receive and Lean planning and authority. Verify a bound single literal or narrow-pane hold, ordinary multipart for a byte-identical unbound body, and a hold on association failure with zero child bytes. <!-- completed: 2026-12-27T00:41 -->

### Step 4: Ship optional model policy

- [x] Move cost selection and ranked replacement into the optional skill through existing skill loading and installation. Verify normal token routing, pins, defaults and listings. <!-- completed: 2026-12-27T00:38 -->

### Step 5: Verify released surfaces and net reductions

- [x] Refresh required fixtures and proof declarations, and align `spec/SPEC.md`, public docs, CLI contracts, and shipped skills. Run `mise //:test`, `mise //:lint`, `mise //:typecheck`, `mise //:proof`, and `mise //docs:build`. Exercise live paired delivery and the release boundary using the documented conformance procedures. Record the net review and require all three reductions before completion. <!-- completed: 2026-12-27T01:12 -->

## Implementation results

### Measured reductions

The formatted tree against `78c093e9` has **two fewer reachable behaviors**. Both were available to ordinary users.

- `ComposerInspection::insertion` previously split an admitted nonempty draft at its caret and added the notification if the combined text fit. Both roles now require fresh verified empty chat for each part. Occupied-editor checks observe no reservation or child bytes.
- `SubmissionController::observe` previously authorized Enter for `Candidate::OtherText` after 600 seconds of stable editable text and cursor position. An edit now disarms the part permanently. The restored-header check keeps Enter disarmed and the native recovery check requires submission followed by a fresh empty editor.

There are no new independently selectable behaviors. The compact reference changes the representation of an existing notification. Manual recovery uses the existing native editor and message lookup. Cost ranking and replacement retain their capabilities in the optional skill. The missing-plan program and unknown run coverage were unreachable on the supported backends and earn zero feature credit.

| Formatted source | Added | Deleted | Net |
|---|---:|---:|---:|
| Production Rust and SQL | 538 | 639 | −101 |
| Test-only Rust and instrumentation | 638 | 598 | +40 |
| Lean contracts | 683 | 969 | −286 |
| Lean checks | 485 | 401 | +84 |
| **Combined source** | **2,344** | **2,607** | **−263** |
| Fixtures and data | 0 | 0 | 0 |
| Living documentation and repository skills | 34 | 35 | −1 |
| Shipped skill prose | 46 | 49 | −3 |
| Version metadata and lock entry | 3 | 3 | 0 |
| **Total excluding design and verification artifacts** | **2,427** | **2,694** | **−267** |

Reconcile with `git diff --no-renames --numstat 78c093e9 HEAD`, including the new skill and excluding this design. Count each side of zero-context hunks in its own source tree, including test-only items inside production modules. The source reduction takes no credit for prose, rewrapping, minification or moving functions to an uncounted location.

### Checks

- The Rust workspace passed 621 tests including doctests. The normal suite leaves 24 opt-in checks to their dedicated workflows. Lint, formatting, type checking, release build and documentation build passed.
- `mise //:proof` passed all 309 build jobs, 126 CLI cases, 62 local delivery comparisons and four mutation checks. Rust and Lean replay IDs matched for 89 terminal vectors and 792 recorded screens. The checked intermediate multipart trace and both roles’ file-backed busy retries passed.
- The 0.43.0 candidate rejected a populated 0.42.1 database during listing, diagnosis and setup. Its original digest and sentinel survived. Fresh setup installed the optional skill. Omitted and explicit default modes resolved identically and retained distinct requested values.
- On 2026-12-27 JST, both roles passed on tmux 3.8 (Director 129×46, Member 130×46) and herdr 0.9.5 (zoomed panes, 231–232×43) with isolated homes and loopback model responses. Each fresh database used IDs 1 and 2 for the occupied Director and Member. Boundary messages used IDs 3–6 on Codex 0.177.3 and 3–10 on Claude Code 2.1.337 and OpenCode 2.4.5. The recorded parts reassembled exactly and capture digests matched. On both multiplexers, Codex held the successor through clear alone in each role and resumed after the manual identification request and fresh clearance.
- Separate active Director runs on those same minimum versions used message ID 1 during streaming. Each original stream completed and the subsequent notification arrived. Member PTY traces show input bytes. For the Director the live checks observed native screens, stream completion and provider receipts. The automated Rust tests checked the exact child bytes independently, since inserting a recorder would change the direct child identity.
- Native allow and deny on Codex 0.178.0 and Claude Code 2.1.350 verified compact receipts and full durable records on both multiplexers. Replaying the original final-part stall at 129 columns confirmed the measured wrap fix. A 36-column pane held the bound head without reservation until growth. The default macOS path passed the concurrent status and writer contention check.
- Review regressions covered a foreign database instance, an edit restored before accounting settled, and the difference between a native queue hint during admission and during occupied-slot checks. A settled input or blocker retires the event proposal even while the run continues. Moving the database preserves historical reads.
- Model routing was checked against the unchanged catalog dated 2026-12-13. Codex reviewers keep their reviewer default. An unpinned ordinary member uses its role default unless the cost phrase selects the cheapest eligible model. An effort pin survives both routes and requires an operator choice before replacement. An explicit provider token passes through verbatim. A bare OpenCode ID requires a listed catalog match, with Go preferred for the same ID.
