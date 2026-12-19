# Submit and release notifications on the first eligible inspection

**Status**: Complete
**Progress**: 4/4 tasks complete
**Last Updated**: 2026-12-19

## Overview

Keep one delivery loop per PTY in the bound Director and each ordinary member. Let the existing inspections trigger Enter and release as soon as the editor qualifies, then give the next queued message a delivery opportunity on the release turn.

## Success Criteria

- [x] Both roles submit a matching leading header on the first eligible inspection and release on the first verified empty editor after a qualifying submit. A blank before submission keeps the slot occupied.
- [x] A proven zero-byte Enter permits one retry under the current editor rule. A possible write disarms further automatic Enter. Other verified nonempty starts still require ten quiet minutes.
- [x] With two queued messages and no blockers, the turn that releases the first stages the second exactly once, whether or not the inbox is due. Explicit input keeps its priority.
- [x] Deterministic replays verify the timing and PTY bytes. Native probes establish that Enter submits or queues the intended text and consecutive notifications stay separate.

---

## Specification

### Schedule

Use the shared `PreviewSchedule` in [preview.rs](../../src/runtime/preview.rs). Keep [design 269](../0000269-notification-submit/design-doc.md)'s editor classification and change the timing of automatic notifications only.

| Operation | Current | Proposed |
|---|---|---|
| Idle transport loop | Up to 2 ms sleep | Unchanged |
| Regular inbox check | First live turn, then every 250 ms | Unchanged |
| Occupied editor inspection | First occupied turn, then every 50 ms | Unchanged |
| Matching leading header | One quiet second | First eligible inspection |
| Other verified nonempty start | Ten quiet minutes | Unchanged |
| Retry after a proven zero-byte Enter | Repeat the full quiet interval | Next eligible inspection for a matching header, new ten-minute interval for other text |
| Empty chat after submit | One quiet second | First qualifying inspection |
| Next admission after release | Next due inbox check, up to one extra 250 ms period | Same turn |
| Deferred explicit input retry | 100 ms or earlier on a gate change | Unchanged |

Keep the regular deadlines independent. Advance each due deadline from the current monotonic time, including held turns. Inspect once when both are due. The first turn after staging can inspect immediately. The 50 ms interval paces subsequent inspections, including when the frontend is slow to repaint. Keep forwarding terminal traffic and tracking activity between inspections. Explicit prompt and command submission, interaction detection and database timeouts retain their existing behavior.

For example, stage A at 0 ms. If the first occupied inspection at 2 ms sees an old frame, the inspection at 52 ms can submit A and the one at 102 ms can release A and stage B. Roughly 100 ms between literals illustrates this trace. Actual latency depends on repaint, eligibility and scheduling.

### Enter and release

In [marker.rs](../../src/runtime/marker.rs), keep quiet-time evidence only for `OtherText`. Apply the [existing chat and freshness checks](../../SPEC.md#recipient-pty-delivery) on every inspection. Require a committed pending write, verified active chat, a known cursor and current child output newer than the literal and any applicable human input or resize boundary before automatic Enter.

| Observed state | Action |
|---|---|
| Awaiting Enter, exact `[cafleet #MESSAGE_ID from #SENDER_ID]` at logical offset zero | Request the profile submit key immediately, even with a clipped or changed tail or a human draft after the header. |
| Awaiting Enter, verified different start or known end of a shorter nonempty draft | Require 600,000 ms of unchanged eligible evidence. A header later in the draft belongs here. |
| Awaiting Enter, blank, unknown start, ambiguous partial header or unreadable editor | Hold the slot and clear any elapsed quiet time. |
| Awaiting clearance | Release on complete, verified empty chat from fresh child output newer than the qualifying submit. Hold otherwise. |

Reset the ten-minute interval on a classification change, visible editor or cursor change, keyboard or pointer activity, genuine resize, observation gap or lost eligibility. A skipped inspection or identical size report preserves elapsed time. A matching header can qualify immediately after a change once the guards pass again. Preserve command, dialog, queue hint and paste-mode checks. Pending human input takes priority.

Keep one nonblocking Enter attempt per eligible inspection. Pre-write deferrals consume no attempt. On a proven zero-byte write clear elapsed quiet time and re-evaluate the current editor on the next due inspection, even if the same frame remains current. A second zero-byte result disarms automatic Enter. A complete or possibly written Enter disarms it immediately and records the submit boundary. A complete manual submit forwarded against verified active chat also supplies a boundary. An unverified manual submit disarms Enter and requires a later verified submit for release.

**Enter submits the entire editor.** A leading notification can now send unfinished or private text on the first inspection. A single qualifying empty repaint after submission can release the slot before old text reappears. Treat returning text as ordinary draft content under the current slot's rules. Keep automatic Enter disarmed for a submitted slot. A PTY write and an empty editor establish local progress only. Verify actual receipt separately in the native probes.

### Admission on release

1. In [director.rs](../../src/runtime/director.rs) and [service.rs](../../src/runtime/service.rs), run delivery on a due occupied inspection or a regular inbox turn with a free slot. Pass `due.inbox || due.draft` as the scheduling permission to attempt admission. Keep Director binding refresh on the regular inbox cadence. Preserve [input.rs](../../src/runtime/input.rs)'s additional `allow_stage` checks for queued explicit work and outstanding explicit literals.
2. In `Delivery::drive`, observe the occupied slot first. An Enter request owns the turn. Only a free slot after observation can use the admission permission. Use the same inspected editor's admission guard and the existing single-use drain proof for at most one FIFO head lookup and one literal attempt, including on coincident turns. Maintain the transactional head recheck, pane lock, binding or run validation, zero busy wait, shutdown, resize and final input/output readiness checks.
3. When the message ID changes, clear the occupied deadline even for a direct A-to-B transition. A blocked or empty admission opportunity leaves the slot free until the next regular inbox check. An extra opportunity keeps the regular inbox deadline intact. Preserve `sent` at committed literal write, uncertain-write handling, storage fencing and Director diagnostics. Enter and release leave broker rows unchanged.

---

## Implementation

### Step 1: Update the shared marker

- [x] Implement the editor transitions and retry rules. Use the injected clock in inline tests for first-observation eligibility, 599,999 and 600,000 ms, reset conditions, manual submit evidence, stale screens, pre-submit blanks, post-submit release and both zero-byte attempts. Replay clipped headers, partial repaints, changed tails, mixed drafts and late input against the bundled profiles. <!-- completed: 2026-12-19T20:25 -->

### Step 2: Admit queued messages on release

- [x] Wire the scheduling permission through both loops. Exercise the timing example, coincident deadlines and delayed turns with virtual clocks. Assert inspection and head-read counts, FIFO bytes and timestamps, explicit-input priority, queue hints, resize vetoes, lost ownership and uncertain writes. Check that a returning draft cannot trigger a second Enter for a submitted message. <!-- completed: 2026-12-19T20:30 -->

  Run both post-release traces through the Director and ordinary-member loops with the next regular inbox check due at 250 ms.

  - Queue B before A's release. At 102 ms, assert one FIFO head lookup and one literal write for B. Present fresh child output with B's matching leading header on the next turn at 104 ms. Assert one inspection and one Enter write for B on that turn, before the previous occupied deadline of 152 ms.
  - Leave the queue empty when A releases at 102 ms. Assert one head lookup on the release turn, then enqueue B at 103 ms. Assert zero additional head lookups through 249 ms and exactly one head lookup at 250 ms.

### Step 3: Verify native delivery

- [x] Use isolated PTYs, temporary databases and synthetic drafts for both roles on each supported frontend. Compare the baseline and candidate with idle and working editors, short and wrapped messages, paste, resize during repaint, manual input and queued bursts. Record versions, multiplexer, per-stage latency, submitted or queued payloads and coverage gaps. Check for newline insertion, premature release, duplicates, lost messages and unintended combinations. Investigate any regression before accepting the timing change. <!-- completed: 2026-12-19T20:34 -->

### Step 4: Publish the behavior and validate

- [x] Update `SPEC.md` under Recipient PTY delivery, the documentation site's automatic submission and verification guidance, and the bundled CAFleet skill's CLI and Director references. Describe whole-editor submission and first-frame release. Run `mise //:test`, `mise //:lint` and `mise //docs:build`. <!-- completed: 2026-12-19T20:31 -->

## Verification notes

On 2026-12-19, the same deterministic trace passed in the Director and member loops. A staged at 0 ms and submitted at 52 ms. The first verified empty frame at 102 ms admitted B, whose fresh header submitted at 104 ms. When the queue was empty at release, B arriving at 103 ms waited until the regular 250 ms check.

The native comparison used tmux 3.8, private databases and a loopback provider with synthetic input. Each cell shows one empty-editor trial. The interval between the two broker `sent` timestamps measures consecutive committed notification writes to the PTY. Provider observations independently confirmed both notices. Repaint and scheduling affect these intervals.

| Frontend | Recipient | 0.39.2 interval (ms) | Candidate interval (ms) |
|---|---|---:|---:|
| Claude Code 2.1.337 | Director | 2261.3 | 156.5 |
| Claude Code 2.1.337 | Member | 2261.1 | 105.1 |
| Codex 0.177.3 | Director | 2261.9 | 54.6 |
| Codex 0.177.3 | Member | 2262.9 | 68.8 |
| OpenCode 2.4.5 | Director | 2261.8 | 251.0 |
| OpenCode 2.4.5 | Member | 2258.1 | 194.4 |

During held work, Codex and OpenCode delivered both notifications as separate, ordered user items in the same follow-up request. Claude Code kept the second notification queued until the first cleared and preserved the message boundaries in separate text blocks. The probes used temporary homes and a synthetic provider that returned a controlled error after recording its input. They cover local delivery and request construction up to that boundary. The virtual clock tests cover the ten-minute wait.
