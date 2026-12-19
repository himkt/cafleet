# Submit automatic notifications one at a time

**Status**: In Progress
**Progress**: 5/5 tasks complete
**Last Updated**: 2026-12-19

## Overview

Use the same automatic notification policy in the bound Director relay and the ordinary member runner. Stage the oldest queued notification into active chat, even when the editor contains a human draft, and hold one slot on that PTY until the notification's submission or abandonment can be accounted for. A matching header at the start of the editor permits Enter after one quiet second. Other nonempty chat text requires ten unchanged minutes and a pending CAFleet write.

## Background

[Design 268](../0000268-message-submit-after-resize/design-doc.md) requires exact visible text and tracks a separate resize recovery phase. A narrower terminal can temporarily show the notification header with an incomplete or altered body. Waiting for the exact display ties submission to the native repaint sequence even when the editor still identifies the notification.

A temporary replay of design 268 used Claude and OpenCode fixture-based frames and a synthetic Codex frame, for both roles shrinking from 120 columns to 115, 105, 90 and 75. After an SGR reset before repaint, 22 of 24 cases showed the header with an incomplete body and two remained exact. With a one-second quiet interval and the existing edit guards, exact comparison submitted in 2 of 24 cases. Matching the ID and sender prefix submitted in all 24. On truncated or altered same-ID tails, prefix matching submitted in all 24 and exact matching in none. With a different ID, a common CAFleet prefix submitted in all 24 and an ID-bound prefix in none.

A duplicate size applied after repaint, followed by no child output, blocked all 24 cases with either comparison. Skipping the duplicate allowed all 24 to submit. In eight synthetic Codex cases with a two-second empty repaint before the draft returned, the existing release logic submitted in none. Retaining the slot through the blank submitted in all eight and also retained the slot when the blank was permanent. These replays exercise isolated hypotheses. Live backends and the combined policy still require validation.

## Success Criteria

- [x] Both roles stage one FIFO notification per eligible PTY, including into a verified human draft. A later notification stays queued until the slot releases.
- [x] With a committed pending write, both roles send the profile's submit key once at or after one quiet second for the matching leading header, or at or after ten unchanged minutes for other verified nonempty chat. Keyboard or pointer activity restarts timing. An empty, unreadable or blocked editor sends no automatic Enter.
- [x] The same submission and release rules govern ordinary redraws, split resize repaints and transient blanks. A duplicate size report with no intervening change preserves current screen evidence.
- [x] The existing profile input methods, dialog and mode guards, explicit input priority, write boundaries and broker accounting apply to both paths. A possibly written Enter never produces a second automatic Enter for that notification.

---

## Specification

Both roles follow the same placement, matching, release and explicit input rules.

### Admission and placement

Use the existing shared schedule. Check the inbox on the first delivery turn and every 250 ms thereafter. Inspect an occupied slot on its first occupied turn and every 50 ms thereafter. From each due turn, schedule the next deadline from the current monotonic time. Inspect once on a coincident turn and handle the occupied slot first. Only a due inbox turn with a free slot can read the broker head. Transport forwarding, activity tracking and invalidation continue between inspections.

Require a live binding or run owner, healthy observation and a current, unambiguous profile-verified chat editor. Both verified empty and verified nonempty editors qualify subject to the profile's admission guards. On a Codex screen with a native queue hint that vetoes admission, a free slot writes neither a literal nor Enter, even when the editor above the hint is readable and nonempty. With a slot awaiting Enter, the same hint permits comparison of that independently verified editor. Only the occupied slot can send Enter there, at its ordinary threshold, and no literal is written.

Apply profile guards for modes, menus, permission requests, questions and candidate interactions to admission and Enter. Before admitting a literal or starting either Enter timer, require profile evidence of an empty editor, a complete whitespace-only draft or the first non-whitespace character read from a verified logical start. A `/` or `!` at that position requires validated profile evidence that the prefix is literal chat in that context, even after a command menu is dismissed. Hold when the editor start is unknown or clipping hides the first non-whitespace character. A visible leading space can establish a header mismatch while the command guard still holds.

A possibly written explicit prompt or exec literal blocks preview admission until fresh profile-verified empty chat is observed after that literal's write boundary, or the PTY ends. Edits, observation event acknowledgement and receipt reconciliation cannot clear this protection by themselves. Keep the independent unresolved-explicit-attempt guard. A member gives an earlier explicit operation priority, including one waiting for an empty composer. Later explicit prompt and exec requests wait for slot release. Native human input and request-bound permission answers retain their existing paths.

Select the recipient's oldest queued row. Reuse the existing body folding, body-then-fetch selection, plain limits, bracketed-paste requirements and submit key. Treat native placeholders and suggestions as the profile currently does. For a nonempty editor, use the native caret as the insertion point. Require the profile to map that caret unambiguously to a boundary in the verified draft for fit and separator selection. Send the notification with an ASCII space on each side that borders existing text on the same logical line. At the start of a nonempty single-line draft this yields `notification + space + draft`. At the end it yields `draft + space + notification`. In the middle it inserts a space before and after the notification. An empty editor receives the existing literal as-is. The insertion uses one existing literal write with the selected framing. It sends no caret movement, deletion, Escape or submit key.

Apply framing, payload and collapse limits to the inserted bytes and check the projected combined editor text against its live visible geometry. Choose the body if both checks pass, otherwise try the fetch form. With an ambiguous caret, unknown fit or neither form fitting, keep the head queued with zero written bytes. Profile coverage for insertion into a nonempty editor requires validation. The active editor can scroll or repaint differently from the projection after a write, and the evaluation below uses the resulting screen.

### Slot lifecycle and Enter

Maintain one in-memory slot per PTY, pinned to the original binding or run and message. Store the message and sender IDs, selected framing, write boundary, attempt count and submission or clearance evidence.

| Slot | Transition |
|---|---|
| Free | A complete, committed notification literal starts Awaiting Enter. A possible literal write without a complete commit starts Awaiting clearance, disarmed. A proven zero-byte write leaves the slot free. |
| Awaiting Enter | Only the committed pending write authorizes automatic Enter. A complete or possibly written automatic Enter, a recognized manual submit, binding or run loss, storage fencing or exhaustion of the Enter attempt budget moves the slot to Awaiting clearance. |
| Awaiting clearance | Hold the slot disarmed until the submit and stable empty evidence below releases it, or the PTY ends. |

On each due inspection, require a verified active chat editor with a known cursor and child output newer than the payload or applicable input boundary. Apply the chat guards above, give priority to pending human input and require any necessary paste mode to remain enabled. Read from verified logical offset zero, using the profile's prompt boundary and verified soft-wrap joins to read the leading cells. Match `[cafleet #MESSAGE_ID from #SENDER_ID]` exactly, with literal brackets, one space between fields and unpadded decimal IDs. A complete matching header qualifies even if the wrapped tail is clipped or differs. A verified mismatch or the verified end of a shorter nonempty draft establishes a different start without reconstructing the tail. Hold when the logical start is unknown or when clipping leaves a partial match indeterminate.

| Verified active chat with an eligible pending write | Enter threshold |
|---|---|
| Text starts with the exact pending ID and sender header, at offset zero | 1 second |
| Nonempty text with a known, different start, including a matching header later in the draft or a different header at offset zero | 10 minutes |
| Empty editor or an indeterminate start or header classification | No Enter |

Measure elapsed monotonic time from the first eligible observation. Require the same candidate classification, verified visible editor text, visible extent and wrap or clipping boundaries, cursor, dimensions and screen mode. Compare only the verified visible portions of the editor. Keyboard or pointer activity, a change in that evidence, an observation gap or a loss of eligibility starts a new interval. A due check can complete the interval with the same frame. A due check at 999 ms or 599,999 ms is early. A skipped inspection alone preserves the interval. Changes outside the verified display or between observations may be invisible. The final write proof still checks for newly ready input and output.

Keep the pending-resize write veto in both loops. Defer a write while the resize signal is pending, then compare the reported rows and columns to the effective size, including the initial PTY size. An identical report preserves the screen sequence, resize generation and elapsed quiet time, even when it interrupts the final write check. Once those signals clear, the next due inspection can use the elapsed interval and obtain a new write proof without further child output. A genuine size change invalidates the interval and requires current child output for the same candidate rules.

Edits and replacements restart timing. A resulting nonempty replacement can qualify for the ten-minute path while the complete CAFleet write is still pending. A proven zero-byte Enter permits one retry after a new full interval for the current candidate. Pre-write deferrals consume no attempt. Both timer paths send the same profile key via the same guarded write.

### Release and recovery

Hold the slot through blank or unreadable frames before a submit, even when the blank persists. The display alone cannot distinguish a clear from a repaint. After a complete or possibly written automatic Enter, or a complete manual submit forwarded against verified active chat for this slot, require a fresh, verified empty composer newer than that submit boundary before release. Require it to remain eligible and empty for one quiet second, with the same activity, geometry and observation resets. A return to nonempty chat before expiry keeps the slot occupied without rearming Enter. Preserve evidence of a manual submit verified at forwarding across later redraws. A manual submit lacking chat proof still cancels automatic Enter and requires a subsequent verified submit to satisfy ordinary release.

A human can deliberately clear or replace the editor with native editing. Clearing alone leaves the slot occupied. A verified native submit and subsequent fresh, stable empty chat can release it. If the native frontend supplies no usable evidence, including a permanent blank that does not repaint after a manual Enter, a fresh PTY starts with a free slot. Release resumes the existing writer arbitration.

After notification A has released, treat any reappearing A text as ordinary editor text. A stays `sent` in these examples. B is the next queued notification and `B` below denotes its selected literal, written once with the selected framing. Assume stable eligible chat after the stated repaint, a successful Enter write and the same-line caret position shown.

| When A reappears | CAFleet bytes and result |
|---|---|
| Before B is staged, with the caret at the end of A | Write `space + B` and commit B from `queued` to `sent`. The editor contains `A + space + B`. Send one Enter for B after ten unchanged minutes. If the caret is at the start instead, write `B + space` and send one Enter after one quiet second when B's header leads. |
| After B is staged into empty chat and before its Enter, with A replacing B on screen | B is already `sent` from its single literal write. The repaint writes zero CAFleet literal bytes. Restart timing and send one Enter for B after ten unchanged minutes, submitting A alone. If A reappears alongside B, use the leading-header rule on the resulting text. |

Neither ordering writes a new A literal or changes either row on Enter. If A reappears while B is awaiting clearance, CAFleet writes zero bytes and B remains disarmed. Submission can duplicate A, combine it with B or leave B absent from the submitted text.

### Write and broker contracts

For each literal or Enter attempt, reuse the nonblocking pane lock, bounded drain and current observation, single-use readiness proof, original deadlines, pending-resize and shutdown vetoes, and short immediate SQLite transaction. Revalidate the binding or run, placement, storage and explicit-input blockers at the existing boundaries. For a literal, recheck the queued head in the write transaction. Give priority to late human input and observed mode or interaction changes. Keep native shell and command modes outside automatic delivery. Preserve partial paste cleanup and stop behavior for uncertain framing.

Keep the [PTY-only messaging contract](../0000266-pty-only-messaging/design-doc.md) and [message accounting](../../SPEC.md#message-accounting). Proven zero-byte literal writes leave the row `queued`. A complete committed literal marks it `sent` with its write timestamp before Enter. Short or uncertain literals mark it `uncertain`, report the ID and leave it out of subsequent automatic delivery. If bookkeeping fails after a possible literal write, fence automatic messaging on that PTY and report the affected ID. Enter and slot release leave broker state and timestamps as recorded. Only a new admission can write a notification literal. A crash before commit can allow duplicate delivery. A crash after commit can leave a sent notification unsubmitted. `message show` supplies the exact body and `message poll` retains its existing recovery semantics.

Keep the Director sample cadence and fields. Publish the occupied message ID through `waiting_for_clear` while its slot blocks admission, subject to higher-priority failure reasons. An eligible nonempty chat editor with a free slot can report `ready`. Report `composer_too_small` when the head's body and fetch candidates both fail fit checks. Keep human text used for draft comparison only in memory for the active interval. Discard the comparison when its interval resets or ends. Samples, diagnostics and stored evidence carry outcomes and message metadata without real editor text.

### User-visible risks

An automatic Enter submits the whole native editor. With the caret at the start of a human draft, staging can put the matching header first and submit both texts after one quiet second. At other ordinary insertion points, the human text normally remains first and the combined input can submit after ten unchanged minutes. A committed write can remain pending through a blank indefinitely. If a person clears the notification and later types unrelated text, the slow path can submit that text alone after ten unchanged minutes. Drafts can contain unfinished instructions or private data that the native application may send to its configured provider. A clipped or changed notification tail can also reach the model. The broker preserves the original message and its write status separately from what the native application receives. Unread input or redraws can race the final PTY write.

---

## Implementation

### Step 1: Specify the notification contract

- [x] Update Recipient PTY delivery, Push notifications, the member sweep, Director samples and affected composer guidance in `SPEC.md`. Keep the public message states and sample schema. Synchronize held-delivery and recovery guidance in the site and installed skills with the draft insertion and submission risks. <!-- completed: 2026-12-19T11:33 -->

### Step 2: Share admission, timing and release

- [x] Update `src/runtime/preview.rs` and the profile detector and geometry interfaces for active-chat inspection, nonempty caret mapping and combined fit. Preserve explicit input's comparison and fit rules. In `src/runtime/input.rs`, separate preview admission from the empty-editor check used for explicit delivery. Track explicit literal protection independently of observation events and receipt settlement, and preserve existing arbitration. <!-- completed: 2026-12-19T11:44 -->
- [x] Replace exact-text and resize-recovery state in `src/runtime/marker.rs` with slot state and monotonic candidate timing. Keep `src/runtime/director.rs` and the member `InputTurns` on the shared delivery path. In `src/runtime/transport.rs`, keep freshness and verified manual submit evidence and make redundant size reports a no-op. Preserve the current write guard and accounting sequence for both roles. <!-- completed: 2026-12-19T11:44 -->

### Step 3: Verify submission and release

- [x] Run deterministic PTY replays for both roles and every bundled profile. Cover caret placement and separators, body-to-fetch fit, unknown caret, clipped tails and unknown starts, mismatched headers, activity and both timer boundaries. Cover split resizes, repeated same-size signals at the final write check without further child output, transient and permanent blanks, manual and automatic release, both reappearance orderings, and clearing the notification before typing an unrelated private-text stand-in. Exercise partial and uncertain writes, zero-byte retry, binding loss, storage fencing and dialog, mode and paste guards. Check command-like text before admission and as a replacement during the ten-minute interval, the same Codex queue-hint screen with a free and an occupied slot, and reconciliation while a possibly written explicit literal stays visible through to a verified empty repaint. Assert staged bytes, Enter counts, FIFO arbitration, broker timestamps and absence of draft text from samples and diagnostics. Run `mise //:test`, `mise //:lint` and `mise //docs:build`. <!-- completed: 2026-12-19T11:53 -->
  For the command guard regression, clip a nonempty draft so only its leading whitespace is verified. Assert zero literal bytes with a free slot and zero Enter with a pending write held past ten minutes. From the held frame, repaint to reveal a slash or bang command and assert continued hold. In a separate replay, reveal ordinary chat and assert one Enter only after ten unchanged minutes measured from that repaint.
- [x] Replay representative cases on the native frontends and versions covered by the applicable profile and role. Use isolated sessions and synthetic drafts. Record caret placement, framing, insert and submit outcomes, blank release, dialog and mode exclusion and whether submissions combined both inputs. Verify that samples, diagnostics and recorded evidence contain no real draft text. Document coverage limits wherever the profile cannot establish reliable admission or observation. <!-- completed: 2026-12-19T11:51 -->

## Verification notes

The native checks used tmux 3.8, temporary homes and databases, synthetic drafts and a loopback provider. Both roles on Claude Code 2.1.337, Codex 0.177.3 and OpenCode 2.4.5 submitted a leading notification together with the draft. Middle insertion kept both sides of the draft and waited through the short interval. Manual Enter submitted the combined text and allowed the next notification to proceed. Visible native menus held delivery.

On Codex, a session title wrapping below the model and path initially prevented detection of a visible editor. The measured continuation uses the title foreground, a two-column indent and a native footer row beneath it. With this evidence, both roles submitted a long notification including its final marker after shrinking from 120 to 90 columns, then staged the next notification. The tests also cover a footer with the wrong color or a missing title.

The live checks exercise representative layouts. Unrecognized footers, ambiguous wrap boundaries and hidden starts can still hold delivery. OpenCode Mini uses identical gutters and can hide the start of a full text window. Keep the projected draft below that limit and wait for start evidence when an observed window is full. The native checks use synthetic provider requests to observe submitted content. Deterministic PTY replays measure elapsed time, exact key counts and framing, including the ten-minute threshold.
