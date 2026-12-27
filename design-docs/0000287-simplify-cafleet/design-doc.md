# Simplify CAFleet delivery, placement, and diagnostics

**Status**: Complete
**Progress**: 7/7 tasks complete
**Last Updated**: 2026-12-28

## Overview

Simplify CAFleet from source baseline `e8fbe965` (v0.45.0). Use message IDs for scheduling, fetch durable facts before acting, and use the same two-column placement policy on tmux and herdr. Ship the changes as v0.46.0 with a fresh database and control protocol 3.

## Success Criteria

- [x] A reserved message wins over all other queued messages. Without a reservation, the smallest queued ID wins even when the timestamps are reversed.
- [x] A short fetch reference is the only automatic PTY notification. Exact message reads and full event verification distinguish bound events from ordinary lookalike text before the Director acts.
- [x] Both multiplexers balance overflow across two columns, refill safe slots after deletion, and preserve surviving pane and runner identities.
- [x] Member creation produces a runnable, database-correct ready command and preserves the supplied UTF-8 body byte for byte.
- [x] The fresh schema stores event facts and one copy of the evidence digest within each interaction row. The recorder captures actual permission arguments, protocol validation preserves request authority, and doctor emits the same flat checks on every output surface.
- [x] Lean independently proves the updated contracts, the Rust and native validations pass, and release assets describe the v0.46.0 behavior.

---

## Specification

### Queue and PTY references

For each recipient, select its reserved queued row when present. Otherwise select the queued row with the smallest `message_id`. Change the queued partial index to `(to_member_id, message_id) WHERE status_state = 'queued'`. Keep historical indexes and timestamp fields for history, receipts, accounting and recovery. Preserve the one-reservation invariant and compare-and-set ownership for reserve, release, settle and retirement.

For every queued message, including an event bound to a message, generate exactly `[cafleet #ID from #SENDER] resume your work if something was running | fetch`. Remove inline bodies, compact event references, body folding, and the planning wrapper that carries both a message and an optional inline reference. Pass the one generated literal through existing native framing, byte/scalar limits, geometry and composer insertion checks. If it cannot fit, leave the head queued and retry on fresh admissible state. Preserve explicit-input priority, clean-editor and fresh-screen checks, partial writes, accounting, and Enter authorization and disarming. Match the exact generated reference or its recognized paste representation at submission.

At selection and again in the pre-reservation transaction, resolve the unique event link and verify its event facts, exact canonical payload bytes and the stored run database identity against the open database. Require the verified association, including its absence for an ordinary message, to match the selected one. If verification fails or the association changes, hold the head and issue zero PTY bytes. Keep the existing reservation and write fences after successful admission.

### Read, verify, and derive

1. The receiver takes the original database from its bound fleet context and runs `cafleet message show MESSAGE_ID --json`. For a non-default database, append `--database-url` and the canonical URL as a separate argument. Verify requested ID, header sender and receiving member against the returned record before using the exact `message.text`. Key handled notifications by original database and message ID. A failed lookup or mismatch authorizes no action and leaves the notification available for recovery from the same database.
2. Return `message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text,event_id` in that order inside `message` for `message show --json`. Resolve nullable `event_id` via the unique durable `member_runtime_events.message_id` link in the same read snapshot. The `message send --json` receipt retains the first six fields in that order. Ordinary sends always have a null association on lookup, regardless of their text. Interpret an ordinary body as data under the receiver's authority rules. Route a bound notification through `cafleet event show EVENT_ID --json` on the same database.
3. Both bound-message and event reads use the broker verifier to check the link, original database identity, member-to-Director envelope, event/run/fleet/interaction identities, kind-specific facts and evidence. Compare the original message text byte for byte with the canonical serialized event payload using the same encoding as event creation. The receiver checks that the two responses name the same event and message and verifies the applicable current run, interaction or receipt before use. A malformed, mismatched, closed or stale item follows the existing recovery or no-action path. Retain the full fact payload in both durable records.

Remove `director_action`, including instruction text and command arguments, from event production, storage, projections and consumers. The shipped Director procedure derives commands from verified fields and the original database. Each command uses literal arguments and appends the non-default database option when needed.

| Verified facts | Director procedure |
|---|---|
| `interaction_opened` with `permission_request` or `question` | Run `cafleet permission inspect INTERACTION_ID --event-id EVENT_ID --from-member-id DIRECTOR_ID --json`. Inspect the current request and obtain the applicable decision before using the existing request-bound response procedure. |
| `input_delivery_stalled` with `input_id` | Run `cafleet member capture MEMBER_ID --json`. Resolve a held composer through the existing evidence-based key handling or native operator path. |
| `input_delivery_stalled` with `blocked_by_input_id` | Run `cafleet input show BLOCKER_ID --json`. Inspect native evidence and reconcile the blocker with the existing guarded command. |
| Other events | Apply the existing lifecycle or delivery reporting and recovery for the verified kind. |

### Member creation

Keep exactly one inline `PROMPT` or `--file PATH` (`--file -` reads stdin), with the existing nonblank UTF-8 and native argv constraints. Preserve the accepted body literally, including whitespace, newlines and braces. Once the actual member ID is allocated, prepend the six fixed lines below in order, using one ASCII space after each label's colon, LF between lines and two LFs between the ready command and the body. Use `default` for the versioned default database and the canonical CAFleet URL otherwise. Reject a non-default URL containing CR or LF before creating a member, so both database and ready instructions occupy one line each. In the command, enclose the URL in shell single quotes and emit each embedded apostrophe as `'\''` so the broker receives one literal argument. Generate all identity values from the actual registration and selected database.

```text
FLEET ID: 1
DIRECTOR MEMBER ID: 2
YOUR MEMBER ID: 3
CODING AGENT: codex
DATABASE URL: sqlite:////tmp/fleet's workspace/cafleet.db
READY COMMAND: cafleet message send --from-member-id 3 --to-member-id 2 "ready" --database-url 'sqlite:////tmp/fleet'\''s workspace/cafleet.db'

Draft the change. Preserve the example {"state":"ready"}.
```

For example, migrate an existing `cafleet member create … --file prompt.txt` invocation by leaving just `Draft the change. Preserve the example {"state":"ready"}.` in the file. Move identity and the ready command out of the old body and write its doubled literal braces as ordinary braces. The new CLI produces the example header for that registration, then appends the file exactly, including any final newline. The default database form omits the `--database-url` option from the ready command. Update startup consumers to read their assigned role before running the generated ready command and use the generated database identity for later broker commands.

### Shared placement policy

Use stable window ordinals and pane IDs from the registry. Under the fleet layout lock, read tmux `list-panes -t WINDOW` with the `pane_id,pane_left,pane_top,pane_width,pane_height,window_height` format fields, or herdr `pane layout --pane ANCHOR` with `layout.area`, `layout.panes[].pane_id`, `layout.panes[].rect` and `layout.splits`. Group panes by horizontal position and width and order them by vertical position. Require supported full-height stack geometry after chrome, accounting for the recognized herdr residual split of a sole survivor. Remove stored and public `column_side`. Keep pane, window, session, backend and run identity pins.

During planning, verify every registered pane and the Director anchor. If all managed anchors verify and the window also contains unrelated panes, skip the shared window and continue the overflow scan without splitting or resizing it. For a selected window, revalidate the exact managed pane set and supported geometry before splitting. An unreadable layout, missing or changed managed pane, unsupported geometry in a managed window, or failed target revalidation stops creation with the affected window and a recovery hint. Preserve ownership checks and rollback for a safely identified new pane. Report ambiguous native failures and leave survivor ownership intact.

- Scan the Director tab first and then occupied overflow windows in ascending ordinal. The Director owns the left side of its tab. Open a right column beside the sole Director when admissible and otherwise append only to its existing right stack. Preserve the Director placement and current admission for its member column.
- In each overflow window, try the shorter eligible stack, breaking ties left. Append below its live bottom pane and equalize locally. A new overflow window starts with one full-width pane, which becomes the left pane on the second placement. Open the right with a rightward split of that singleton. The first pane of each overflow column may occupy a short terminal as before. A lone multi-pane stack is eligible for vertical refill only. Skip its empty side on both backends. When no existing window admits a member, create the next ordinal with one pane.
- For a resulting stack of `n` panes, require `n <= 8` and `floor(window_height / n) >= 14 + chrome` where chrome is 1 for tmux and 2 for herdr. Apply the overflow first-pane exception above. Check the supported composer registry against the 14-row assumption in validation, and retain live composer and permission capability checks for dimensions, including width. Remove the per-stack maximum of residents' and incoming backends' row minima.
- Keep member deletion and fleet teardown able to retire a manually closed pane under existing ownership and missing-pane rules. After close, equalize only when the remaining layout is verified and fully managed. If herdr reports the recognized residual right split around a sole managed survivor, restore it to full width using the existing resize path and verify the full-width anchor before reuse. Skip resize on foreign or unsupported layouts, report the affected window, and let placement resume once cleanup restores a valid layout. Eliminate herdr re-parenting and temporary-tab pane moves. Accept external resizing or rearrangement when a fresh layout contains the same managed panes in supported geometry with the Director still anchored.

At a window height of 50 rows, each column admits three panes on either multiplexer. The same eligibility rules apply when the left column is the sole survivor.

| Operation | Left or sole stack | Right stack | Placement result |
|---|---|---|---|
| Add A, B, C and D | A, C | B, D | B opens the right. C takes the left tie and D takes the shorter right stack. |
| Delete C and add E | A, E | B, D | E refills the shorter left stack. |
| Delete A and E, then add F | B, D, F | Empty | F fills the third slot of the surviving stack. The empty side would require moves. |
| Add G | B, D, F | Empty | The stack is full, so G goes in a later window. |
| Delete D and F, then add H | B | H | H opens a right split beside B, which keeps its durable placement. |

Closing the last pane frees the registry occupancy, and next-window allocation keeps increasing the ordinal.

### Evidence, protocol, and doctor

- Remove `member_interactions.evidence_digest`. Keep the digest within `evidence_json` and validate it against canonical evidence on write and authoritative read. Project the validated value as `interaction.evidence_digest` in the existing public JSON shape. Preserve event evidence and recorder integrity checks.
- Remove `member_runs.permission_argv_json` and the associated row/model projections and comparisons. Keep requested and resolved modes. At preparation, use the same exact permission-argument segment for the native child argv and recorder evidence, and verify that it agrees with the selected backend policy and resolved mode. Record only that permission segment and existing approved provenance. Keep private prompts and unrelated arguments outside the recorder artifact.
- Under control protocol 3, make the request envelope identity the sole wire source for `run_id`, `owner_epoch` and `director_member_id`. Permission inspect carries `interaction_id` and `event_id`. Permission respond adds `request_token` and exactly one existing answer variant. Keep the public CLI's `--from-member-id`, `--expected-run-id`, `--expected-owner-epoch` and request token checks. Check the caller-supplied values against the resolved original database, live run and owner before building the frame. At the receiver use the verified envelope identity plus interaction and event IDs for authority and the current request token for answer binding. Keep strict exact fields, frame limits, deadlines, nonce, socket and peer checks, request freshness, single answer semantics and existing reply validation. Refuse version 2 before dispatch.
- Gather doctor checks once in current order and emit the existing top-level JSON array of `{name,status,detail}` or flat `status name: escaped detail` lines for every stdout, including a terminal. Preserve check names, status values, diagnostics, escaping and error exit behavior. Remove section and color rendering and its grouped presentation model.

### Release boundary and proofs

Release v0.46.0 with a fresh versioned database. Quiesce old fleets using v0.45.0 and preserve the old database and its artifacts as history. Initialize a fresh database via setup and create fresh fleets. The existing running-version gate refuses v0.45.0 databases before mutation, including with an explicit URL. Keep older rows and frames with the old release. Reinstall embedded skills, presets and extension with setup and launch sessions using the matching executable.

Validate the implementation in an isolated checkout with the repository's minor bump applied before building the candidate. Use the v0.46.0 binary and isolated homes, databases and mux sessions to verify fresh setup, old-database refusal and preservation of old history. Coordinate landing the implementation with the minor Bump workflow PR so the existing release workflow publishes the combined v0.46.0 tree. Keep release publication and version changes in the established workflow.

Replace timestamp ranks and history coverage used only for queue ordering with direct recipient, reservation and ID facts. Keep an independent relational least-ID/unique-reservation selection contract and prove the executable storage selection equivalent in both directions. Preserve timestamp integrity and reservation ownership/accounting across inserts, retries, releases and retirement. Simplify the corresponding runner projection and proof plumbing, preserving independent statements for isolation, matching, write/Enter boundaries, crash and restart recovery and settlement. Update exact CLI, wire, placement and event contracts, then consolidate checks only where the surviving assertions cover the same observable behavior or theorem obligation. Keep the checked module graph, theorem-type and axiom verification, and relevant mutation witnesses.

In Lean, use `Runner.State` directly in planning replay and collapse `Runner.Planning.State`, `replayFrom` and `TraceFrom` into the surviving `replay` and `Trace`. Remove the unused `checkStrict`. Keep `Planning.confirm` intact, including the reservation and literal-effect comparisons used by `Checked.runWithTrace` for independent validation. Keep standalone planning trace soundness against the runner trace and the admission, frozen-plan and write authorization checks. Update `Verify.lean` and the proof index for the surviving declarations.

Update `.claude/skills/cafleet-screen-refresh/record.py`, its skill and the release gates in `docs/docs/contributing.md`. Use literal member prompts and disposable candidate fleets. In both roles' boundary trials, assert the fetch-only PTY bytes and retrieve the exact body through the isolated database. For bound events, verify the message/event association and payload and derive permission inspection using verified IDs and the isolated URL. Keep raw captures private and review sanitized recorded screens before inclusion.

---

## Implementation

### Step 1: Queue and delivery

- [x] Update the broker head and index, replace the preview planner with single-literal admission, and verify reserved-first selection, reverse timestamps, held geometry, partial writes, accounting, Enter, and fetch-only bytes for ordinary and bound notifications. <!-- completed: 2026-12-27T23:34 -->

### Step 2: Event facts and Director verification

- [x] Remove durable actions, add verified message association output and exercise exact field order, lookalike JSON, overlapping database IDs, copied database identity, changed associations before reserve, canonical byte mismatches and successful event verification. <!-- completed: 2026-12-27T23:34 -->

### Step 3: Literal member startup

- [x] Generate the header and ready command after allocation, remove template substitution, and verify source constraints, verbatim body bytes, the default database, newline rejection and quoted non-default paths with the actual broker parser. <!-- completed: 2026-12-27T23:34 -->

### Step 4: Native placement

- [x] Plan from live geometry on both multiplexers, drop the side field and herdr moves, and validate alternating placement, refill after deletion, herdr residual split recovery, row limits, missing-pane teardown and resumed creation after cleanup. Check overflow placement with a verified shared tab and no mutation of that tab. Check that missing or changed managed panes and failed target revalidation stop creation and that a failed spawn follows ownership and cleanup rules. <!-- completed: 2026-12-27T23:34 -->

### Step 5: Storage, recorder, protocol, and doctor

- [x] Drop the duplicate fields, capture real spawn arguments, update permission frames and guards, and flatten doctor. Exercise tampered evidence, actual spawn evidence, version and duplicate-field rejection, owner and token mismatches, both answer variants, and text parity across redirected and terminal output. <!-- completed: 2026-12-27T23:38 -->

### Step 6: Specification and independent checks

- [x] Update `SPEC.md`, Lean models, reviews and conformance cases. Simplify queue proofs and remove the planning wrappers and `checkStrict` while retaining `Planning.confirm` and standalone trace soundness. Replay every recorded screen and retain representative Rust tests for distinct runtime boundaries. Run `mise //:proof`, `mise //:test`, `mise //:typecheck` and `mise //:lint`. <!-- completed: 2026-12-28T00:20 -->

### Step 7: Upgrade and release inputs

- [x] Update shipped assets, living CLI and operator documentation and the live recorder. Run `mise //docs:build` and build the isolated v0.46.0 candidate with `mise //:build` after applying the minor bump there. Verify packaged assets with fresh setup, run the live recorder on both native multiplexers, and verify explicit v0.45.0 database refusal leaves its history untouched. Keep the active fleet on its installed release throughout validation. <!-- completed: 2026-12-27T23:41 -->

## Verification record

On 2026-12-27 the isolated v0.46.0 build installed the packaged assets in fresh homes. Setup, lookup and send refused the explicit v0.45.0 database. The file and logical dump hashes, sidecar inventory, integrity check and historical readback all matched the original.

The live placement probe ran the example above on tmux 3.8 and herdr 0.9.5. Both preserved every surviving pane and runner identity, restored the singleton, reopened the second column and skipped a shared window without changing its geometry. The notification recorder verified both roles on both multiplexers with Claude Code 2.1.350, Codex 0.178.0 and OpenCode 2.5.1. All 24 boundary receipts in the final run matched the fetch literal and exact body retrieval at 512 and 513 scalars.

The permission trials verified bound messages and event inspection. Claude Code and Codex completed allow and deny on both multiplexers. Claude Code also completed the question trials. OpenCode completed allow. Its deny path stopped after a partial answer when the request changed more than once between stages. The same denial returned an uncertain result on v0.45.0 on both multiplexers. Keep the single-transition guard and treat native OpenCode denial as an unresolved release acceptance item.

On 2026-12-28 the follow-up checks confirmed that preparation rejects a mismatched permission segment before acknowledging the launch, permission inspection and response reject a copied database, and tmux verifies the created pane before naming it. The isolated release build passed all six notification cases. A separate disposable trace build recorded successful notification writes at the PTY boundary, excluding terminal protocol replies. All 24 comparisons matched the expected framing, literal and Enter on both roles. The Rust suite passed 627 tests with 16 ignored. Type checking, lint and the documentation build passed. The final `mise //:proof` run built every module, checked theorem types, axiom dependencies and guide links, passed the review cases and rejected all five deliberate mutations.
