# Preserve Director preview delivery across native UI changes

**Status**: Complete
**Progress**: 11/11 tasks complete
**Last Updated**: 2026-11-29

**Issue**: [#675](https://github.com/himkt/cafleet/issues/675)

## Overview

Keep Director message delivery moving through native UI changes. Recognize Codex's shared queue-and-goal footer, confirm Claude Code's fresh transcript input when its editor becomes bare, and recognize OpenCode mini's compact mode line when its menu hint is hidden.

## Success Criteria

- [x] On tmux and herdr, two pending Codex goal previews each produce one literal write, one Enter, and one matching native input in broker order. Each receives a confirmed notification stamp, with no active park, abandonment, or confirmation uncertainty.
- [x] On tmux and herdr, a Claude Code preview submitted from idle confirms once while the editor is bare and its fresh native input echo is visible. It receives a stamp without a pointer retry or `submit_unconfirmed`.
- [x] A measured Claude Code native queue block remains verifiable when the goal badge shares the update row. An unrelated row with the same words yields no queue evidence.
- [x] On tmux and herdr, two OpenCode mini previews each produce one literal write, one Enter, one native inbox entry in broker order, and a confirmed stamp with the compact footer visible at a fixed width of 78–80 PTY columns during ordinary and active-goal turns. A separate resize trial between typing and Enter verifies the same write and confirmation counts.
- [x] Full captures and conclusive tmux ranges agree on the editor and delivery verdict while the native goal status changes between the empty, staged, and post-submit screens.
- [x] A preexisting draft, ambiguous or clipped editor, or blocking native interaction results in zero literal and submit writes on the initial check. If the staged literal is replaced or obscured before Enter, the runner sends zero automatic Enter keys and leaves the delivery unconfirmed.
- [x] In live Claude Code ordinary and active-goal turns, a bare editor without independent empty evidence receives zero new writes. Once the styled editor is visible, the held message proceeds and is verified by native input evidence.

---

## Background

CAFleet 0.36.0 reproduced the stall with Codex 0.171.0 on tmux 3.8 twice and on herdr 0.9.5. The runner wrote a preview shortly after the native goal started. The literal remained editable while `tab to queue message` and the right-aligned `Pursuing goal (…)` indicator shared one row. On herdr it stayed parked when the indicator changed to `Goal achieved (6s)`. The oldest message remained unnotified, and a later message received zero typings in the tmux trial. A manual Enter submitted the staged literal. No-goal idle and busy controls automatically submitted their previews.

The Codex locator in `src/coding_agent/detector.rs` uses `codex_footer` to verify the boundary after the editor. `codex_queue_hint` currently accepts a styled queue instruction followed by an empty tail or an accepted warning. The right-aligned goal indicator invalidates this anchor and leaves pre-submit without a complete literal comparison. `DirectorSweep::attempt` in `src/runtime/service.rs` parks that result as `composer_unreadable`. A full read encounters the same layout; the tmux range fallback cannot restore the anchor by acquiring more rows. Codex 0.171.0 renders the goal indicator in a right-side slot independent of the left instruction. [Codex 0.171.0 footer source](https://github.com/openai/codex/blob/rust-v0.171.0/codex-rs/tui/src/bottom_pane/footer.rs)

The three locators use different evidence. Claude Code identifies the editor by paired borders and may confirm submission with a newly attributed native queue echo. OpenCode mini identifies the chat editor by its styled gutter, spacer, and native mode line. Its CAFleet goal plugin submits synthetic continuation turns through the OpenCode session API.

On Claude Code 2.1.330, a cold idle Director on each multiplexer accepted the preview on Enter and responded. Its submitted user input appeared in the transcript, while the framed editor rendered a bare prompt past the two-second verification window. The sweep stamped neither trial and recorded `submit_unconfirmed`. `director_composer` requires a styled placeholder as positive Claude empty-editor evidence. `submit_and_verify` also accepts a fresh native Claude queue echo, but a new turn started from idle displays a submitted transcript input instead of the queued-input block. Losing confirmation here can hold the next preview behind the unconfirmed head. In the ordinary and active-goal working controls on both multiplexers, the editor was already bare and the guard held with zero typings. The native `/goal active` badge appeared above the editor's opening border. A completed goal did not immediately restore the placeholder.

Manual native queue captures on both multiplexers revealed a separate goal interaction. The queue notice sits above a single row that combines the goal badge and update hint. `claude_queue` skips only a standalone update hint before it looks for a queue notice. Native tmux replay returned `Unavailable` for the composite row and `Present` after removing just the badge. Both versions had independent empty-editor evidence from the styled queue-editor placeholder, so this loss of queue evidence did not establish an additional automatic delivery stall.

On OpenCode mini 2.3.2 at 124 columns × 50 rows on tmux 3.8, two previews during an ordinary turn and two during a `/cafleet-goal` continuation were accepted with one typing each. At 110 columns on herdr 0.9.5, an idle preview and two active-goal previews were accepted. At 80 columns on tmux, the busy footer dropped `ctrl+p menu` as pending inputs occupied more room, in both goal and no-goal controls. At 78 PTY columns on herdr, the busy indicator and context fields alone crowded out the menu hint. `opencode_editors` requires that suffix and its styled key even when the rest of the mode line remains present. The same missing anchor caused three observed outcomes.

| When the marker disappeared | Observed effect |
| --- | --- |
| Before typing in a goal turn | New preview held with zero typings. Widening restored the marker and delivered it once. |
| After typing and before Enter in a goal turn | A resize from 124 to 80 columns parked the typed preview in the editor. Widening submitted the same literal without retyping. |
| After Enter in an ordinary turn | On tmux the first native pending item hid the marker. On herdr the newly started busy turn hid it before the runner could confirm. Both produced `submit_unconfirmed` and redundant pointer retries. |

The plugin's `queueContinuation` uses the normal inbox and adds no footer field. See `src/coding_agent/detector.rs`, `assets/profiles/opencode.json`, and `assets/extensions/opencode/cafleet.ts`.

---

## Specification

### Codex footer evidence

Recognize the exact left instruction `tab to queue message` or the measured compact form `tab to queue` after the native two-space inset, with the tab key cell bold. Match the full instruction first. Treat the right label as an independent slot when at least one blank terminal cell separates the left instruction and the complete right-aligned label. Allow the native right inset of one column or capture trimming of that blank. Support the native `Pursuing goal` and `Goal achieved` labels with an absent or complete parenthesized usage suffix. The allowed usage forms follow Codex 0.171.0: compact elapsed time for either label, a compact token count and budget for active goals, and a compact token count followed by `tokens` for completed goals with a budget. The label uses the native contextual style, including default foreground in the recorded frames. Preserve the existing standalone hint and warning forms. A partial left instruction, adjacent transcript text, or an arbitrary suffix outside the recognized native slot supplies no queue-hint evidence. Use the same queue-hint result when deciding whether a suggestion has positive empty-editor evidence. [Codex 0.171.0 goal status source](https://github.com/openai/codex/blob/rust-v0.171.0/codex-rs/tui/src/chatwidget/goal_status.rs#L63-L97)

Apply the same editor evidence to initial capture, complete literal comparison, parked recheck, and post-submit capture. Keep unique editor selection, native interaction checks, viewport coverage, profile geometry, cursor and shell-mode checks, and the staged literal comparison. Enter follows a fresh complete comparison inside the verified editor. Confirmation follows a verified empty editor or an existing backend-specific native acknowledgement. The database schema, CLI, and message selection and retry policy retain their current contracts.

### Claude Code submitted input evidence

Recognize a newly rendered native user input in the transcript as a post-Enter confirmation for the exact verified literal. Attribute the echo to the native transcript above the uniquely framed editor. In the measured layout, the submitted `❯` uses a regular space, while the live editor uses a nonbreaking space. The submitted marker and payload share a painted background. Tmux uses indexed colors 246 for the marker, 231 for the payload, and 237 for the background. herdr uses RGB (153, 153, 153), (255, 255, 255), and (55, 55, 55), respectively. The first row and the indented continuation rows must match the complete staged literal using the native wrapping layout. An echo in the editable region, a status line, assistant output, a native menu or an unverified region cannot establish submission.

Use a fresh whole-visible baseline captured at complete pre-submit comparison, including on the locked retry path. Track matching transcript evidence as absent, present, or unavailable independently of native queue evidence. An absent transcript echo arms the transcript confirmation path. A present or unavailable transcript baseline preserves normal submit authorization and the independent empty-editor and queue-echo confirmation paths. After Enter require the latest native user input block in the transcript tail to match the complete literal and require the staged text to have cleared from the verified editor. Correlate the transcript tail with the pre-submit frame so that clipping, scrolling, a resize or repaint that reveals an old echo cannot establish freshness. A bare Claude editor without attributable fresh input remains ineligible for both transcript confirmation and starting a new typing.

Treat the measured right-aligned `◐ medium · /effort` row immediately above the opening border as editor chrome when establishing the transcript baseline. Match the native gray style and two-cell inset from the border.

For queue attribution, recognize the measured composite chrome row immediately above the verified opening border. Require the exact `◎ /goal active` badge with an optional complete parenthesized elapsed value, the gray native separator, and the existing exact styled update hint. The badge uses indexed foreground 153 on tmux and RGB (161, 168, 227) on herdr. Treat the row as one unit before applying the existing notice, bounded gap, and exact wrapped echo checks. Use the same recognition for the whole-visible baseline and confirmation. An arbitrary or relocated status row supplies no permission to skip physical rows.

### OpenCode mini compact mode evidence

Use the existing full mode line with its styled `ctrl+p menu` suffix when it is visible. For the measured compact busy form, establish the boundary from the existing chat gutter and spacer and the leading native fields `esc interrupt` or `esc stop`, an optional complete `ctrl+x q N pending` field with a positive decimal count, and the complete chat mode label. The complete fields are separated by ` · `. The native key labels use RGB (238, 238, 238), with separators and pending count in the secondary RGB (128, 128, 128) style. The complete mode label uses the same foreground as the adjacent editor gutter. The spinner frame, model, provider, and active agent name can vary. Apply the existing chat-mode grammar and its shell/normal exclusions to the mode label. A missing or clipped mode label, unknown control, conflicting editor or blocking native menu yields an unverified result.

Use the same compact evidence at initial, pre-submit, parked and post-submit observation. Cover the transition from a full footer before Enter to a compact footer after the first pending item appears, and the next delivery with the compact footer already present. Preserve the editor padding and complete literal checks.

### Verification

The [verification record](.verify/verification.md) links each trial's native input and audited writes to its CAFleet disposition.

Capture a goal-free control and active-goal frames before typing, after typing, and after submission on both supported multiplexers. Replay the staged active-goal frame and a differential copy with only the right indicator changed. Test a time/status repaint with the same literal, an unrelated suffix, a partially clipped left hint, an unstyled lookalike, a typed draft, and a native modal. Compare absolute regions and verdicts between whole reads and accurately cropped tmux frames.

Run the live sweep with an ordinary busy turn and an active goal for each backend. Use `/goal` for Claude Code and Codex and `/cafleet-goal` with the CAFleet plugin in OpenCode mini. Record native and multiplexer versions, viewport dimensions, goal and busy evidence, draft location, typing and submit counts, pending or parked timestamps, and native queue or session input. A native queue or transcript entry tied to the message establishes submit evidence. `notified_at` alone is insufficient because an exhausted retry can also set it. Zero typings mark a preflight hold, a parked literal marks a pre-submit hold, and `submit_unconfirmed` follows an Enter attempt. Exercise a preexisting draft and modal under each changed backend locator.

---

## Implementation

### Step 1: Preserve native evidence

- [x] Register measured Codex captures for goal-free and active-goal cases and derive paired negative and differential frames. <!-- completed: 2026-11-29T05:53 -->
- [x] Add a runner regression that checks exact writes, confirmation, and delivery order across two pending messages. <!-- completed: 2026-11-29T05:53 -->
- [x] Register paired Claude Code pre- and post-Enter captures and derive stale, clipped, assistant, and status lookalikes. <!-- completed: 2026-11-29T05:53 -->
- [x] Register paired OpenCode mini full and compact busy/pending captures and derive false-mode and truncated-control layouts. <!-- completed: 2026-11-29T05:53 -->

### Step 2: Recognize native footer layout

- [x] Update Codex Director footer evidence to recognize the measured left queue instruction and right goal slot together. <!-- completed: 2026-11-29T05:39 -->
- [x] Carry a Claude Code transcript baseline from the complete-literal recheck into submission verification and recognize a fresh exact native user echo. <!-- completed: 2026-11-29T05:39 -->
- [x] Recognize the measured Claude Code goal badge and update row in queue attribution and verify the independent queue evidence with paired native frames. <!-- completed: 2026-11-29T05:39 -->
- [x] Recognize the verified OpenCode mini compact mode line and cover full-to-compact confirmation and a second delivery while compact. <!-- completed: 2026-11-29T05:39 -->
- [x] Assert unchanged guard behavior and agreement between conclusive reduced reads and whole captures. <!-- completed: 2026-11-29T05:39 -->

### Step 3: Verify live behavior

- [x] Run the idle, busy, and active-goal matrix on tmux and herdr and record the native input and CAFleet disposition for each trial. <!-- completed: 2026-11-29T05:53 -->
- [x] Run the Director detector and sweep tests and document any user-visible delivery behavior in the existing contract. <!-- completed: 2026-11-29T05:53 -->
