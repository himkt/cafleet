# Resume automatic message submission after terminal resize

**Status**: Complete
**Progress**: 5/5 tasks complete
**Last Updated**: 2026-12-19

## Overview

Give every automatic preview recipient the same delivery cadence and let it submit its staged CAFleet message once the complete, unchanged draft is visible and quiet again after a terminal resize. Keep the editor occupied through intermediate redraws so the next message or waiting explicit input cannot overwrite the draft.

## Background

In a simulated CAFleet 0.39.0 PTY harness, a wrapped draft staged at 120 columns became a visible non-prefix when the model shrank to 105, 90 or 75 columns and received only an SGR reset (`ESC [ 0 m`) before repaint. The screen model truncates columns and clears wrap flags on a width change. An SGR reset advances the child-output sequence without repainting the text, so the clipped screen passes the freshness check and `Marker::observe` permanently disarms Enter. Replays of Claude and OpenCode fixtures and a synthetic Codex frame exposed the shared marker failure for both composer sources. In the integrated synthetic Codex Director run, full repaint and restoration left the first row `sent` and the second `queued` after 60 virtual seconds. A coalesced repaint submitted once after a fresh second. A separate probe showed that an intermediate verified empty frame can release the marker early. These are simulated observations of CAFleet's screen and delivery logic.

## Success Criteria

- [x] Both delivery loops make the inbox due on the first live delivery turn and then every 250 ms, and make occupied-draft inspection due on the first turn with an occupied marker and then every 50 ms. A coincident turn inspects once. Ordinary timer skips preserve quiet evidence while activity and invalidation remain live.
- [x] For each bundled coding agent, both composer sources recover the same wrapped draft after a split resize repaint. Enter waits for one fresh quiet second of exact text in the latest geometry, then writes the profile's submit key once. A delayed or coalesced repaint and a second resize follow the same rule.
- [x] During resize recovery, empty frames keep the next message queued until verified emptiness is stable for one second. Reappearance of the draft before release keeps its ownership. An unseen draft remains occupied until valid manual-submit evidence or a fresh PTY permits release.
- [x] An edit, manual submit, confirmed replacement, ownership loss, storage fence or possibly written Enter cannot regain automatic authority through resize. One proven zero-byte retry remains available under the existing rules. Both delivery loops preserve broker rows and FIFO order.

---

## Specification

### Automatic preview schedule

Use one scheduler in both delivery loops, with independent monotonic deadlines for inbox admission and occupied-draft inspection. The inbox is due on the first live delivery turn and again 250 ms after each due inbox turn. Draft inspection is due on the first turn that starts with an occupied marker and again 50 ms after each due draft turn while it remains occupied. Release clears the draft deadline. Advance a due deadline from the current turn, including when eligibility blocks the work, so a late turn runs each due task at most once.

On a coincident turn, use one guarded inspection, handle the occupied marker first, and allow inbox admission only if it is due and the editor is free and eligible under the existing arbitration. A draft-only turn can submit or release. The next broker message waits for a due inbox turn. On a timer skip, preserve accumulated quiet evidence. Keep PTY input and output forwarding, resize and activity tracking, and ownership invalidation active independently of these deadlines. Detected eligibility losses and observation gaps still reset quiet evidence. The one-second quiet interval measures elapsed time from the first eligible observation, with submission or recovery release evaluated at a due inspection.

An eligible free editor can make up to four indexed inbox head reads per second per recipient, up from one per second in the member runner. Occupied-draft checks without inbox admission perform no head lookup. Keep the write-side head recheck and ownership and storage checks at their existing boundaries.

### Resize recovery

Use the shared `Marker` and `Delivery` path for the bound Director relay and the ordinary member runner. The existing composer profile continues to identify eligible chat and reconstruct visible text. Track recovery on the staged marker using `Transport::resize_generation()`, separately from automatic Enter authority and evidence that permits editor release.

1. On a new resize generation, enter recovery and discard any pending exact or empty quiet interval. Use that generation's screen sequence as the lower bound for fresh child output, in addition to the existing stage, submit and manual-input boundaries. If several resizes arrive between inspections, use the latest one. Apply real authority cancellations even when the same turn also observes a resize.
2. In recovery, a fresh, fully visible verified chat draft that exactly equals the expected literal can start a new quiet interval. An incomplete prefix, non-prefix, clipped or scrolled editor, ambiguous layout, dialog or missing chat proof keeps the marker occupied and clears the interval. In particular, the clipped screen after SGR-only output can persist indefinitely. Elapsed time and output sequence alone cannot confirm that repaint finished or that the draft was replaced.
3. End recovery when the exact draft completes a fresh quiet second or the editor qualifies for release. Count from the first eligible observation of that candidate, with stable text, cursor position, rows, columns and screen mode. Rechecking the same fresh frame may complete the interval. Another resize, candidate or cursor change, input activity, or an eligibility or observation gap restarts it. An eligible exact draft can request Enter only if the staged marker still has authority and its attempt budget permits it.

In ordinary observation, a verified nonempty non-prefix is a confirmed replacement and permanently cancels Enter. During resize recovery, a nonmatching screen alone is ambiguous. Editor-affecting input and a recognized manual submit still cancel Enter immediately, regardless of what the next frame shows. Buttonless pointer motion restarts quiet time. Binding or ownership loss and storage fencing preserve their cancellation rules. Recovery carries existing cancellation and attempt state forward. In particular, a possible Enter write exhausts automatic authority, and a proven zero-byte attempt permits at most one retry after a fresh quiet second. Manual input always follows the native path.

### Editor release and delivery order

Fresh verified empty output can release a marker only after a visible draft, a manual submit from verified chat, or an automatic Enter that may have written bytes. An exact eligible draft can establish visibility during recovery. Keep an unseen draft occupied across ambiguous and empty frames without qualifying submit evidence. A fresh PTY starts with a free marker.

Record the evidence for a complete manual submit against the verified chat screen sequence at the input forwarding boundary. When the sequence matches, retain that evidence and the boundary across subsequent resizes or unverified frames. A verified Enter forwarded before resize can therefore release an unseen draft after stable, verified empty output newer than both boundaries. An Enter forwarded after resize needs chat verification in the new generation. With only pre-resize proof, the unseen draft stays occupied. Both orderings cancel automatic Enter, and both manual and automatic release still require output newer than the submit boundary.

During recovery, require an otherwise releasable empty composer to stay verified and stable for a full quiet second under the same resets as an exact draft. A return to the literal before release starts a new exact interval. Once the exact draft completes its quiet second, normal release rules resume. If a verified empty frame persists through the deadline, release on the next eligible check and allow waiting writers to proceed. A repaint that looks empty for that long is indistinguishable from a clear under this policy. If the old literal returns after release, it has no marker and a writer may already have typed into the composer.

Keep later broker messages and explicit input waiting while the marker is occupied. On release, resume the existing arbitration, including priority for earlier explicit input and the broker's oldest queued row. Keep the pane lock, current drain proof, pending-resize veto, profile framing and paste checks, binding and storage revalidation, and original write deadlines. An eligibility failure can clear accumulated quiet evidence while preserving occupancy. Check eligibility before accepting a candidate or completing a transition, including when required paste mode is off or the current turn is halted. A candidate gives no authority to bypass the final write proof.

`sent` continues to record the complete committed literal write. Enter and marker release leave the message row and its timestamp as recorded. Preserve the PTY-only state and recovery contracts in [design 266](../0000266-pty-only-messaging/design-doc.md) and [SPEC §6.9](../../SPEC.md#recipient-pty-delivery).

---

## Implementation

### Step 1: Specify the shared contract

- [x] Update [SPEC §6.9 Recipient PTY delivery](../../SPEC.md#recipient-pty-delivery) and Marker submission first. Put the common timing there and update the runner sweep and Director sample sections to reference it. Synchronize the site's message recovery guidance and the installed skill's operator procedure where they describe when held delivery resumes, using [Documentation Maintenance](../../.claude/rules/documentation-maintenance.md). <!-- completed: 2026-12-19T10:29 -->

### Step 2: Implement recovery in shared delivery

- [x] Update `src/runtime/marker.rs` to track resize recovery and exact or empty quiet evidence while preserving cancellation and the Enter attempt count. Use `src/runtime/transport.rs` input forwarding and screen sequence facts to retain verified manual-submit evidence independently of the current frame. <!-- completed: 2026-12-19T10:39 -->
- [x] Implement the shared scheduler and eligibility resets in `src/runtime/preview.rs`. Use the scheduler from `src/runtime/director.rs` and `src/runtime/service.rs` for automatic delivery and remove the separate preview timers. Keep live invalidation, Director binding and sample work, explicit input arbitration, and the existing write checks. <!-- completed: 2026-12-19T10:39 -->

### Step 3: Verify the replay and delivery paths

- [x] Test the scheduler with a virtual clock. Cover first due turns, the 49/50 ms and 249/250 ms boundaries, idle-to-occupied transitions and late turns without catch-up. In both loops, assert one inspection on coincident turns, inbox read counts when a marker releases on or between inbox turns, quiet evidence across timer skips and invalidation between due inspections. Run deterministic PTY replays across `CodingAgent::all()` for `ComposerSource::Director` and `ComposerSource::Member`. Use wrapped Claude and OpenCode fixtures and a synthetic Codex frame. Cover the split SGR and repaint sequence, coalesced repaint, delayed repaint with unchanged clipped text, restoration, repeated resize, and exact and empty stability at 999 and 1,000 milliseconds. <!-- completed: 2026-12-19T10:42 -->
- [x] Exercise both delivery loops with virtual time and assert PTY bytes and broker rows, including the original timestamp. Queue a prompt and a second broker row in the member test. With a transient empty frame, verify that neither writer advances before the original Enter and release, then the prompt precedes the row. With empty display through the deadline and a due writer, allow release and verify that a later return of the old literal never rearms its Enter. Check both manual Enter and resize orderings on an unseen draft, including an unverified frame after pre-resize Enter. Cover uncertain payload, edits, prior confirmed replacement, binding loss, storage fence, zero-byte retry, possibly written Enter and stale write proof. Run `mise //:test`, `mise //:lint` and `mise //docs:build`. <!-- completed: 2026-12-19T10:44 -->
