# Message Delivery Through Existing PTY Loops

**Status**: Complete
**Progress**: 3/3 tasks complete
**Last Updated**: 2026-12-18

## Overview

`cafleet message send` remains the normal way to message an agent. The recipient's existing PTY loop writes the message into a safe chat editor, then independently decides when it can press Enter. A complete literal write marks the message sent. Replies and acknowledgments are optional.

Routine agent delivery uses the PTY loop, with `show` to retrieve a body when a notice arrives.

## Success Criteria

- [x] Both PTY loops use one message delivery path. Ordinary messages arrive in recipient order without polling, and long messages arrive with a working command for retrieving the exact body.
- [x] A complete literal write marks the row sent before Enter. Zero-byte, partial-write, poll-race, editor-change and dialog scenarios follow the rules below in both loops.
- [x] The implementation has a negative net production line delta against `c426f60a` and removes message-specific submission accounting from both loops. Explicit input receipts and permission handling retain their behavior.

---

## Specification

### Broker contract

`send` returns the persisted ID after commit. Existing active-member and same-fleet checks apply. The broker retains the original body and exposes it through read-only `cafleet message show ID --json`. Use the same queue for Director-bound runtime notifications and preserve event verification by ID.

Use application ID `1128351298` in the embedded schema and database preflight. Follow SPEC §8 for release-specific compatibility and preserve incompatible files untouched.

One `status_state` replaces the combination of message status, notification time and typing reservation. Insert as `queued`, or `manual_only` for self-sends, with `status_timestamp = created_at`. A complete literal write moves `queued` to `sent` at write time. An incomplete or uncertain write moves it to `manual_only` at attempt time. Select the oldest queued row by `(created_at, message_id)`. Manual `poll` moves `queued` and `manual_only` rows to `completed` with one transaction timestamp and returns them newest first by prior `(status_timestamp, message_id)`. It serves operators, recipients without a supported PTY and recovery of unwritten or incomplete messages. Use `show` to recover a known sent message.

Roster `last_sent` and `last_recv` still take the latest outgoing and incoming `created_at`, including self-sends in both. `last_consumed` takes the latest incoming `completed` timestamp. Compute `idle` from the latest of those three values using the existing timestamp rules.

### Write the message

`runtime/service.rs` and `runtime/director.rs` keep their PTY loops and role-specific eligibility checks. Both call one shared message function after draining and inspecting the editor. The function selects the next action, applies the write boundary below and updates the queue and the existing in-memory `runtime::marker::Marker`. Stage only in a verified empty chat editor. Dialogs, stale or ambiguous observations, human input, unverified profiles and earlier protected explicit input defer staging.

Use the profile's framing, literal limit and visible fit check. Fold line breaks and escape controls in `BODY`. Select the first fitting form and interpret the kind immediately after the header's first ` | `:

```text
[cafleet #ID from #SENDER] resume your work if something was running | body: BODY
[cafleet #ID from #SENDER] resume your work if something was running | fetch: cafleet message show ID --json
```

Run the fetch command in the recipient's established database context as described in the CAFleet skill. Wait for usable geometry if the notice cannot fit. Multipart delivery would require ordering, per-part submit safety, interruption handling and assembly.

For either the literal or Enter, acquire the pane lock nonblockingly, then drain and inspect with healthy, settled observation before taking the immediate SQLite transaction. Inside the transaction, revalidate database identity, live ownership, placement and shutdown state. Literal writes also recheck the queued head. Consume the single-use transport readiness proof, rechecking input, child output and resize for late activity, then make one nonblocking write. Defer on contention or invalidated proof. A poll that wins the transaction prevents injection. Commit the literal's outcome before any wait or paste cleanup. A proven zero-byte result leaves the row queued. A complete result commits `sent` and arms Enter. A short or uncertain result commits `manual_only`, reports a diagnostic and leaves Enter disarmed. If storage fails after bytes may have crossed, fence messaging for the live PTY and report the error.

Apply the bounded framing cleanup from SPEC §6.9 before forwarding buffered human input. Finish only a known open paste frame. A split opener or an unfinishable closing delimiter stops the relay with a terminal error and restores the outer terminal. The committed `manual_only` disposition survives cleanup failure.

A crash between the literal write and commit can leave a queued row eligible for another injection, and a crash after commit but before Enter can leave a sent message unsubmitted.

### Submit and release the staged editor

Track editor occupancy separately from Enter authority. Bytes accepted or possibly accepted occupy the editor immediately. On that PTY, release requires a fresh verified empty editor after a visible draft, a manual submit from verified chat or a CAFleet Enter attempt that may have written a byte. An empty repaint alone cannot release an unseen draft. If it never renders, manual submit followed by verified empty output or a fresh verified PTY releases it. Cancellation and partial writes retain occupancy until release.

Enter requires fresh output after the literal write and one quiet second with the exact staged text in the same verified chat editor, with stable cursor and geometry. Reset the interval on dialog, stale output, resize or other activity. Cancel authority on editing, manual submit, confirmed replacement or binding loss. Active explicit writes, permission handling and unresolved uncertainty take precedence. A later prompt or exec queued for the occupied editor yields to its staged message's Enter. After a proven zero-byte Enter, allow one retry following fresh verification and another quiet second. Any other attempted Enter disarms authority and leaves the broker row `sent`.

---

## Implementation

### Step 1: Simplify message storage

- [x] Implement the queue and roster timestamps. Update the embedded schema and preflight to the new application ID. Verify fresh setup, rejection of the previous ID at the same release without file changes, and poll/write ordering. <!-- completed: 2026-12-18T20:18 -->

### Step 2: Share staging and submit guards

Remove the preview ladder, typing reservations, preview-specific post-Enter verification and settlement, message-only stall and result events, Director draft append, reserved-prefix authority and messaging's Escape fallback. Keep explicit prompt and exec receipts, verification and delivery events, and retain permission handling.

- [x] Wire the shared path into both loops and remove the superseded message-specific code. Verify ordinary delivery, full-body overflow selecting a working `show` notice in the recipient's database context, zero and partial writes, split opener and failed close, two queued messages with delayed rendering, dialogs, edits, and a later explicit input yielding to staged Enter. <!-- completed: 2026-12-18T20:22 -->

### Step 3: Verify the reduction and update the workflow

- [x] Update the CLI, runtime specification and shipped skills to describe automatic delivery and manual recovery. Run `mise //:test` and `mise //:lint`. Compare added and deleted production lines against `c426f60a` across all affected runtime, broker, CLI, schema and bundled configuration code, including production sections in mixed test files. Exclude tests, fixtures and prose. Require strictly more deletions than additions before proceeding. <!-- completed: 2026-12-18T20:23 -->

## Verification

- `mise //:test` with four test threads passed 1,533 tests with 11 ignored. The full suite requires access to local sockets and process information. Both PTY harnesses exercise delivery and dialogs. The Director fixture confirms that visibly quoted paste placeholders retain the exact-match path. Regression checks cover the independent inbox cadence, transient database contention, a missed inspection followed by dialog input and restoration of bracketed paste mode.
- `mise //:lint`, `mise //:build` and `mise //docs:build` passed.
- The release CLI used a temporary database with a space in its path and an isolated agent home. Fresh setup, untouched rejection of the prior application ID at the same release, exact 16,018-byte retrieval by ID, concurrent manual recovery and roster timestamps passed.
- Against `c426f60a`, production changes added 791 lines and removed 2,610, a net reduction of 1,819. Compare each changed Rust file after removing test-only code, blank lines and comment lines. Include the executable SQL block from SPEC §8 and bundled configuration, including preset front matter. Exclude prose and fixtures. Count unmatched lines per file with Python's `difflib.SequenceMatcher` with `autojunk=False`.
- PTY tests use controlled native screen and write fixtures. The live fleet remained on its installed version throughout the change.
- A temporary probe duplicated the pane lock descriptor across two runner turns 400 ms after restoring bracketed paste. With close alone, the second turn missed the lock and reset the quiet interval. Explicit unlock let the original Enter assertion pass with the same timing. The Ubuntu failure had the same missing Enter byte, though its log did not identify the lock holder.
