# Whole-composer detection and submit verification

**Status**: Complete
**Progress**: 20/20 tasks complete
**Last Updated**: 2026-12-16

## Overview

CAFleet will inspect the whole native editor before typing, compare the entire staged input before pressing Enter, and verify that the editor released that input before recording success. Member runners and Director sweeps will use the same evidence rules, including when Enter leaves the text followed by a blank line. Automatic notifications remain available in a bare editor whose rendering cannot distinguish spaces from an empty buffer.

## Success Criteria

- [x] An OpenCode editor containing `draft\n` and a Claude Code editor containing `\nX` with the cursor on the first line both hold new input. Neither can confirm a submit.
- [x] For every verified preview path, a retained full preview with one or more extra blank edit rows yields `submit_unconfirmed` at verification expiry, leaves the first typing pending and returns the exact message on a subsequent poll. The same preview followed by a verified clear completes exactly once.
- [x] Both Codex 0.172.0 blank insets and 0.177.3 horizontal rules admit the measured idle and populated editors. A missing boundary, competing editor, menu or unsupported footer holds delivery.
- [x] A bare editor indistinguishable from empty can receive a notification. Visible extra spaces, a retained blank edit row or a changed character withhold Enter. A verified automatic typing issues at most one submit stage.
- [x] A preview of text ending in spaces compares completely after rendering. Stored bodies, direct input bytes, command syntax, receipt schemas and timing budgets remain unchanged.
- [x] The release checks below pass, and a payload-free diagnostic distinguishes a withheld submit from a retained literal after the key.

---

## Background

The investigation used CAFleet 0.37.4 at `5588e9c0`, herdr 0.9.5 and a 40-row viewport with 120 layout columns and 119 PTY columns. It replayed 87 pairs of real captures through the Director ANSI reader and the member PTY parser. The comparison used the same native state on both paths.

| Evidence | Finding |
|---|---|
| OpenCode mini 2.4.5 | Each editable row starts with `┃`. The member idle rule can select the last empty row while the preceding row still contains the message. |
| Claude Code 2.1.337 | Moving up to the empty first row above `X` satisfies the member's one-row idle rule. The Director sees both rows. |
| Codex 0.177.3 | The Director returned `Unknown` on all 23 captured screens, including idle. Replacing the horizontal rules with blanks restored idle recognition in replay. Matching a draft also required accounting for the blank final footer slot. |
| Cursorless herdr captures | Three spaces alone passed Claude and OpenCode Director admission. Appending `X` exposed the leading spaces and contradicted a staged `X`. |
| All measured member backends | `draft` followed by two spaces contradicted the expected string with those spaces. `draft\n` matched the shorter `draft`. |
| Runner simulation with a test database | Replaying the OpenCode screen with a full preview substituted for `draft` yielded `uncertain` and `input_required` for the retained line, but `accepted` and `completed` for the line plus a blank row, just as for a real clear. |

The live probes placed drafts and moved the cursor. The simulated post-submit state establishes a false success path. The cause of an agent turning Enter into a newline remains open. [Design 257](../0000257-codex-bracketed-paste-delivery/design-doc.md) measured a particular Codex paste burst. [Design 258](../0000258-compact-delivery-preview/design-doc.md) made verified full previews consume messages, so a false success can remove a message from the next poll.

---

## Specification

### Scope and integration

Apply these rules to verified member previews, `member prompt`, `member exec` and Director previews on tmux and herdr, including immediate, queued and parked paths where applicable. Preserve the existing fallback contract for operations without verification, direct human input, `member press`, permission answers, interaction reporting and self-sends. An unreadable frame on a verified path holds that path. It cannot trigger Escape or switch the operation to fallback.

Consolidate the evidence used by `Detector::observe`, `composer_geometry`, `composer_text` and `director_composer` in `src/coding_agent/detector.rs`. Introduce one internal inspection operation with the following inputs and result.

| Input or result | Contract |
|---|---|
| Screen | One immutable `ScreenSnapshot`, including absolute covered rows, painted width, cursor and screen mode when available |
| Context | Backend profile, member or Director source, phase (admission, pre-submit, parked, verification), operation, fit width and optional expected unframed chunks |
| Editor | Unique half-open editable row range, layout variant, matching text rule, clipping and scroll evidence, and optional `LiveComposer` derived from that range |
| Classification | Occupancy, literal relation, interaction guard and independent queue/transcript evidence, plus a bounded diagnostic reason |
| Identity | Member output sequence or Director capture order within the locked attempt. Keep evidence local to the same run, pane, attempt and staged input. |

The member uses the PTY cursor, screen mode, observer health and interaction tracker. The Director uses placement, capture coverage and the existing conservative fit width. A missing cursor carries no position evidence. Apply the same inspection to a full viewport and a provably sufficient tmux range. If a crop can hide a boundary, continuation, competing region, modal guard or required evidence, discard that verdict and read the full viewport once under the same deadline. Preserve the full herdr read and geometry recheck.

Use these internal classifications. Occupancy and comparison are separate so a blocked editor can still supply negative evidence during verification.

| Classification | Meaning |
|---|---|
| `Empty` | One complete blank edit row with ordinary chat prompt and sufficient evidence under the bare-editor policy below |
| `Suggestion` | One complete edit row with a nonblank, entirely native-styled suggestion and no typed cells |
| `Draft` | Typed content, distinguishable spaces or multiple edit rows, including empty continuation rows |
| `Interaction` | A higher-priority active or candidate interaction, continuation or native menu blocks typing |
| `Unknown` | Missing, ambiguous, unsupported or incomplete evidence cannot certify emptiness |
| `LiteralComplete` | Complete editor and expected chunks match to both ends under the existing prefix, wrap and placeholder rules |
| `LiteralWithTrailingNewline` | Removing one or more final blank edit rows alone leaves a complete literal match. This describes the screen and makes no claim about which key caused it. |

Map only `Empty` and `Suggestion` to the existing `ComposerEmpty` projection, subject to every existing guard. Preserve the established interaction evidence, geometry holds and public observation fields. Expose a draft to the Director as `ComposerText` and hold the member under its existing nonempty gate. Keep the literal relations internal and map other results through the existing partial, contradicting and unreadable comparisons.

### Locate the editor before deciding whether it is empty

1. Evaluate request, continuation, menu and mode guards on the same frame. Keep precedence over composer rules. A shell prompt cannot admit a chat preview. Allow a shell editor only while comparing an already staged exec with its measured mode prefix.
2. Bound the entire active editor using the layout below. Use known cursor position and screen mode to reject incompatible regions. Resolve transcript echoes by native structure and the live-region guards. Merge identical bounds with compatible evidence. Hold when competing candidates remain.
3. Read all editable physical rows inside the boundaries, including rows above and below the cursor. Exclude borders, native insets and footer rows. A missing continuation prefix in a nonblank row invalidates the extraction. A blank interior row never terminates the scan. Preserve clipping and scroll evidence and the existing geometry limits.
4. Treat each profile's idle and suggestion matchers as evidence about that region. A high-priority one-row match alone cannot certify it. Require a single unscrolled, unclipped row and, where present, a cursor immediately after the prompt for admission. Verify actual nonblank styled suggestion cells before suppressing them. Preserve typed cells of mixed styles.
5. Derive geometry, comparison and emptiness from those same bounds. Use the shared result for `ObservationController::apply`, the tracker eligibility projection, initial selection and every zero-byte revalidation. A new snapshot invalidates the prior decision.

| Layout | Required boundaries and guards |
|---|---|
| Claude Code | Preserve the paired native border and style checks, `❯` plus U+00A0, continuation margin, competing prompt check and clipped marker. Read through to the closing border. Ignore custom status rows outside the editor. |
| OpenCode mini | Expand in both directions over the entire contiguous `┃` edit block, including bare gutter rows. Require the framing gap and measured chat footer, with relative gutter, separator and key styles. Use the idle rule's three-row limit for local footer evidence and the text rule's bound for the full region. |
| Codex | Keep the alternate-screen guard when known, styled prompt, scroll gutter, approval and queue guards. Accept the paired layouts below. Preserve mode-specific prompt handling for exec. |

For OpenCode, a measured shell footer with the `esc normal` segment, including the measured preceding `esc interrupt` spinner, qualifies only for pre-submit comparison of an already staged member exec. Preserve the native shell-prefix consumption rule in that comparison. A shell footer blocks admission, chat comparison and empty confirmation. Menus block every write.

**Codex variants.** Keep the measured blank-inset layout and its existing clipped-edge handling. Also accept a pair of equal-width, uniformly styled horizontal rules made of U+2500 from column zero spanning the native painted width. Require the same foreground on both rules and exactly `painted_cols` rule glyphs per row (119 in the herdr capture). Ignore only cells beyond that width in the replay rectangle. The upper rule immediately precedes the first editable row. The lower rule immediately follows the last one. Require the existing styled prompt and a valid native footer following that lower rule. Reject mixed, incomplete or mismatched pairs. A line of dashes in the transcript cannot establish the editor.

For both layouts, allow one final blank viewport row after recognized status items when shortcuts disappear during editing. The status items must still satisfy `codex_footer`. An interior blank, an arbitrary footer line, a missing status and anchor together, or a blank inside the borders cannot use this exception. Preserve shortcut, warning, queue, goal and wrapped-status checks. Keep the cursor-based tmux optimization only when its lookbehind and footer coverage include the new boundaries.

Select layouts by measured structure. A Director has no probed native version. A member's version remains provenance and diagnostic context. Add new positive and negative fixture coverage on an agent update before expanding accepted layouts. An unsupported layout at normal size holds as unknown and reports the reason.

Audit every existing idle, suggestion and pre-submit citation against the new reader. Preserve genuinely supported small editors and older measured variants, including the Codex member's blank status slot immediately before native shortcuts in the blank-inset layout. If a fixture lacks required evidence, such as the missing OpenCode styles in `opencode-2.2.5-composer-prompt-idle-mode-2004-tapped-v2-herdr-119-1`, recapture with native cell styles and replace the citation. Reclassify an unsupported old screen as a hold case, replace required positive coverage with real measured evidence and keep the eligibility record accurate. Never synthesize styles on a captured fixture or relax the whole-editor checks to pass it.

### Bare editors and whitespace

Preserve automatic notifications for genuinely indistinguishable spaces. Apply this policy only after the whole-editor and interaction checks.

| Evidence | Admission |
|---|---|
| Nonblank content, any additional editable row, cursor beyond the prompt or a native draft-specific style | Hold without typing |
| Claude bare prompt | Preserve the default-foreground idle rule and, during a running turn, require the matching interrupt hint on the native mode line. Custom status text cannot certify it. |
| OpenCode bare gutter | Require the measured margin-coloured blank padding and valid chat footer. A distinguishable typed-space colour holds. |
| Codex bare prompt | Require the measured member idle evidence or the measured styled suggestion. Keep the Director's positive empty-evidence requirement. |
| Missing cursor or cursor returned to the prompt, with spaces otherwise indistinguishable from an admitted bare row | Allow the notification to type under the corresponding rule above. Record the ambiguity for verification. |

Require the same complete comparison before Enter even after ambiguous admission. Visible leading spaces before the staged line contradict it. A cursor returned to the prompt can leave spaces after the inserted text. Preserve every independently observable trailing cell and reject proven extra text. If the native display erases all distinction between trailing spaces and terminal padding, the complete visible match remains the authorization boundary. Neither identical captures nor waiting reveals hidden bytes. This trade-off keeps warmed-up sessions reachable. Never erase an operator's draft to manufacture a match.

For an automatic preview admitted on an indistinguishable bare row, carry a `require_visible_literal` flag through staging, parking and locked revalidation. Recompute it on zero-byte reselection and pin it at the first byte. Select the longest eligible preview by the existing rung order and longest compact prefix, applying a full-visibility filter to each candidate. Require room for ordinary expanded wrapping with the rung's headroom and exclude a predicted collapse (bracketed framing at or above `collapsed_paste.min_scalars` when declared). Keep the existing framing and plain limits. A null threshold predicts no collapse. If none fits, hold with zero bytes under `composer_too_small`.

With this flag, require the entire rendered literal in actual text cells under the measured wrap rules. A wholly or partly collapsed preview cannot authorize Enter from a matching count. If unexpectedly collapsed and otherwise consistent, report `composer_unreadable` at pre-submit expiry and use the existing park. Require full visibility under lock before late submission. A proven mismatch still contradicts. For positive empty evidence retain the measured placeholder comparison below, including fully collapsed and mixed text where counts and visible segments account for the entire staged input.

**Preview rendering.** In `src/runtime/preview.rs`, apply the existing control fold first. Render each U+0020 in the maximal trailing whitespace run of the folded body as `␠` (U+2420). Render each other remaining Unicode White_Space scalar in that run as the ASCII sequence `\u{hex}` with lowercase unpadded hex digits. Thus `draft` followed by two spaces displays as `draft␠␠`. Preserve interior spaces and the existing CRLF, CR, LF, tab and control rendering. Treat each escape as one indivisible fold unit with its stored scalar span. Derive compact excerpts from the same whole-body units, without reclassifying an interior space at the excerpt boundary.

Use the final rendered scalar count for the 4000-scalar threshold and the actual rendered bytes, width and scalar count for framing limits and geometry. Preserve the stored-scalar counts in compact and pointer suffixes. Use one canonical representation for profile and fallback previews, including the pinned retry and park expectations. Preview glyphs are a display convention. `message show` and `message poll` retain the original text. Preserve explicit prompt and exec bytes, prefix rules, input digest and validation. For direct input with trailing spaces require exact visible evidence, including a measured cursor endpoint or distinct painted suffix where available. If the required suffix cannot be established, withhold Enter. On pre-submit window expiry with that evidence, record `uncertain/composer_unreadable` at stage `partial` and leave the input for reconciliation.

### Compare, submit and verify

In `src/coding_agent/catalog.rs`, give `ComposerTextSpec::read_rows` a shared row model. Strip a row prefix before interpreting blank payload. Represent the edit boundaries, payload cells, terminal padding, soft wraps, explicit blank continuations and unknown boundaries separately. Retain the final row even when its trimmed text is empty. Remove the member path's early successful prefix on an invalid continuation. Only a measured wrap can consume the existing word-wrap space allowance. An empty edit row contributes a hard boundary, including at either end. Keep physical evidence until comparison finishes. Ordinary right padding never proves a user-typed space.

Compare the unframed operation prefix and literal chunks under the measured mode-prefix and placeholder rules. Match a measured collapsed-paste token only in its profile context. A scalar placeholder consumes exactly its stated number of Unicode scalars and a lines placeholder one whole chunk of that line count. Require all other visible segments and both ends to agree. A count is evidence about hidden length only. An unrecognized, truncated or ambiguous placeholder is unreadable and a definite count mismatch contradicts the literal. Explicit scroll markers, hidden rows and incomplete boundaries prevent complete comparison. Keep contiguous partial matches for late submission. A window exactly filled without a scroll indicator can still match completely if both boundaries and the entire staged literal are accounted for.

| Phase | Decision |
|---|---|
| Before typing | Require the admitted editor, clear interaction and health gates, a fitting rung or operation and the existing ownership and lock checks. Holds write zero bytes and retain the pending work. |
| Before Enter | Reinspect under the pane lock after settling. Only `LiteralComplete` authorizes the submit stage. A trailing blank row or other proven difference maps to `literal_mismatch`. Preserve `composer_clipped` and `composer_unreadable` for partial and indeterminate evidence. |
| Parked | Reapply the same comparison under lock before late submission. Keep the exact reservation, head, placement and deadline checks. A consuming poll ends the matching park without a key. |
| After Enter | Require the transition below within the verification window. A failed verification ends as `uncertain`, stage `submitted`, cause `submit_unconfirmed`. Leave any retained text intact. |

The member retains its 500 ms literal settle (1 s for Codex) and up to 1 s pre-submit comparison window. The Director waits 1 s from the first complete comparison and rechecks, restarting the wait on incomplete evidence. Preserve the 5 s attempt, 250 ms write margin, 2 s verification window and existing 120 s preview park, including Director render waits and deadline parks. Only pre-submit uncertainty eligible under SPEC §6.9 can park. A written Enter never enters late submission. A short submit write remains `write_failed`.

**Submission proof.** Capture a baseline from the last locked complete comparison. Retain the staged chunks, editor layout and bounds, run and placement identity, applicable interaction episode and measured queue/transcript baselines in memory. Bind it to the submitted stage of that attempt. In `src/runtime/input.rs` extend `PostSubmitVerification` and use the current drain proof in `verify_submit`. In `src/runtime/service.rs` make `DirectorPhase::PostSubmit` always carry the comparison literal, including when Claude evidence is unavailable.

1. Inspect new child output after the member's submit sequence boundary, or a Director capture started after the submit acknowledgment. Validate the existing ownership, stop and observation gates. A fresh sequence, cursor motion or status repaint alone proves no transition.
2. Look for retained content using the complete editor, including during queue and interaction checks. A visible staged literal, its trailing-newline form, any other draft or a partially visible possible match vetoes confirmation on that sample. Keep observing until positive evidence or expiry. Re-localize after a resize and discard incompatible transcript anchors.
3. Accept the transition from the matched editor to a complete `Empty` or `Suggestion` editor of the same backend and operation context, with no blocking interaction. For exec expect return to ordinary chat. A changed frame with a missing editor supplies no empty proof.
4. Preserve the following independent positive evidence only with the same retention veto. For Claude preview delivery, require a complete matching queue echo and adjacent native notice, absent before Enter and present afterward. Use the measured placement and style guards. For a Claude Director, also accept the latest newly appended complete native input under the existing transcript anchor, displacement, cleared-editor and chrome checks. A structurally cleared single-row bare editor may corroborate these paths even without an idle placeholder. For members retain the newly opened interaction path only for a confirmed new episode after the key which replaces the editor or accompanies a proven clear. A candidate, stale episode or ambiguous overlay is insufficient. Never infer a permission answer.
5. Keep polling within the existing deadline if no proof applies. New operator input stays live. If it changes the final comparison before Enter, withhold the key. Input arriving between the last observation and the write can still join the submission. A newly visible draft during verification holds confirmation. Never issue a second Enter to repair an unconfirmed result.

### Review decisions

For a cursorless Codex blank-inset capture without a full-width native boundary, the widest reported row supplies a lower bound. Use the conservative viewport width for overflow proof, and withhold Enter when that proof fails. Fit selection still uses its separate conservative lower bound.

The 0.172.0 recapture on both multiplexers measured a blank final shortcuts slot after nonblank native status items in the populated blank-inset layout, matching the paired-rule suffix. Apply the same guarded exception to both. Preserve the separate ambiguity checks for a blank status slot before visible shortcuts.

Use the backend identity to select the member locator independently of Director capability. A verified profile without a supported locator holds. Keep menu vetoes separate from interaction tracking. Only positive evidence of an ordinary editor may close a tracked request. Reserve both OpenCode gaps and the footer when predicting fit. Use the legacy Codex status slot only when independent native styling, cursor or layout evidence resolves the boundary. Hold ambiguous boundaries. Preserve bold, inverse, painted width and styled padding in new fixtures and retain legacy field defaults. Validate the production locator and operation on both applicable sources.

Apply the same admission to explicit input as to notifications. Require a complete visible match for either on a bare row. A declared null collapse threshold keeps expanded fit and may lead to a park on unexpected collapse. Match a visible exact literal before interpreting measured tokens. Check count arithmetic. Use the painted text width after native margins to prove a join by overflow of the next cell or wrapped word. Require an independently painted suffix or a cursor at the exact endpoint with no contradictory painted cells for ASCII trailing spaces. Treat visible Unicode whitespace as literal. A shorter cursor position alone leaves the length unknown. Consume an exec prefix only in a measured shell editor. Ordinary chat requires the intact literal.

Revalidate on the last drain before every write, releasing unwritten selections on lost fit. Under lock check a parked member's original reservation, head, typing count and expiry through the final comparison. Require child bytes after submit independently of resize. A bare clear alone requires a second consistent observation at least 50 ms later, within the same verification window. Reset on intervening uncertainty or a draft. Count only observations completed strictly before expiry, subject to stop and ownership checks. A confirmed new interaction requires independent clear evidence or a measured replacement shape. Hold fully occluded editors lacking such evidence.

Screen release can also result from a manual clear. In that case a consumed message is recoverable by the sender's message ID and `message show`. Require successful delivery and recovery on supported combinations with zero unauthorized keys or false completions in the live matrix. Record unavailable combinations as blocked and experimental outcomes separately.

### Durable outcomes and recovery

Keep the current §6.9 receipt, event, ordering, typing reservation, crash recovery and stamp transactions. Only a verified submission can consume a full preview. A confirmed editor transition proves native acceptance, with model processing still outside this guarantee.

| Outcome | Durable effect |
|---|---|
| Confirmed verified `full`, including late submission | Stamp `notified_at` and complete a pending message atomically. Preserve a winning poll's timestamp. |
| Confirmed shorter rung | Stamp notification only. The recipient poll consumes the body. |
| First uncertain verified typing | Leave `notified_at` null and `status_state=input_required` unless a poll won. A fresh admitted editor permits one shorter retry with the same ID. |
| Second uncertain typing or exhausted reservation | Record abandonment and stamp notification only. Keep the message available to poll. |
| Uncertain prompt or exec | Preserve its receipt and stop the FIFO until the Director reconciles the input using evidence. |

Member previews retain the deduplicated `input_delivery_result` event with `message_id` and null `input_id`. Director previews retain diagnostics only. Preserve the three-minute stall and geometry exemptions. For a leftover draft, inspect the native pane and the matching event or diagnostic. The operator can submit or clear the draft after checking its contents and any open dialog. Recover pending messages by recipient poll, deduplicate by message ID and reread a known ID with `message show`. Manual submission can race a later short retry. A held Director head keeps its existing oldest-first ordering and manual poll recovery.

### Diagnostics

Preserve existing outcome messages and public JSON shapes. Add a companion diagnostic for an uncertain verification, a failed pre-submit comparison at expiry, or the first existing persistent hold report for an ambiguous or unsupported editor. Emit once per outcome through `preview_sweep` for member previews, `director_delivery` for Director previews and `observation` for explicit input. A hold before the first byte can report unknown framing and no staged length.

For a zero-byte composer hold, emit the companion only when `watch_head` or `watch_preview` publishes the existing three-minute member stall, or when `note_hold` emits the Director's three-minute `composer_busy` diagnostic. Use `phase=admission`, `stage=zero_bytes`, `cause=composer_busy` and `after=unsupported_layout` for missing layout evidence or `after=ambiguous_layout` for competing editors. An admitted ambiguous bare row has no hold report. Exclude geometry, interaction, FIFO blocker, ownership and storage waits. Reuse each watcher's reported flag per runner and current input or message ID, resetting with its existing wait when the head changes or the watch ends. Do not emit per sample or restart a timer on a repaint. Identical records aggregate by run, source and text.

```text
composer message=57 role=member backend=opencode mux=herdr phase=verify stage=submitted layout=opencode_mini cursor=known before=literal_complete after=literal_with_trailing_newline framing=plain bytes=72 scalars=72 settle_ms=500 cause=submit_unconfirmed
```

Use `input=<id>` for an explicit receipt. Record configured settle duration, unframed UTF-8 byte and scalar counts, bounded classification tokens, cursor availability and the existing cause or hold reason. Use `unknown` for unavailable observations and omit counts before selection. Prefer a retained newline observed during a failed verification over a later unreadable repaint. Use the existing run identity, timestamps, counts and deduplication limits. Keep each record within 512 UTF-8 bytes and exclude pane contents, message text, commands, raw keys, credentials and digests. Retrieve through the responsible runner's `member show MEMBER_ID --json` diagnostics. Preserve the latest-five projection and the 32-entry buffer and 256-row retention limits. No database migration, flag, new runtime event or public stop cause is required.

### Verification matrix

Run table-driven replay against both capture sources wherever the frame supplies the required evidence. Include the native version, multiplexer, geometry, mode, cursor availability, styles and provenance in each reviewed fixture. Keep artificial mutations and simulated post-submit frames in test code, separate from captured native fixtures.

| Case | Assertion |
|---|---|
| Idle, working, suggestion, clear, ordinary text with cursor returned home | Admit the first three when the editor is empty and admit a verified clear. Preserve the home-position draft. |
| `\nX`, `draft\n`, `draft\n\n`, `draft\nX`, blank rows alone, wrapped and clipped variants | Inspect every row. Hold admission and reject a false complete comparison, including the Claude and OpenCode reproductions and the synthetic Codex first-blank case. |
| Bare and painted spaces, cursor absent, after spaces and at home | Distinguishable drafts receive zero bytes. Ambiguous admitted previews receive one literal, with no Enter on exposed extra spaces. |
| Trailing ASCII and Unicode spaces, tabs, CRLF, literal fold glyphs, Japanese text, combining cells and wrapping | Check exact preview bytes, compact prefix boundaries, 4000-scalar and plain-limit crossings, geometry, exact storage and unchanged direct operation bytes. |
| Both Codex layouts | Verify idle, draft, complete comparison and clear. Accept the extra final blank only after status items in either measured layout. Reject mismatched rules, invalid status, transcript lookalikes, shell-mode admission, clipped evidence and menus. |
| Codex queue hint | Hold empty admission. Preserve the populated editor and complete literal comparison above a verified native queue hint on full and sufficient ranged captures. |
| Measured and unexpected collapse | Test wholly and partially collapsed previews under positive and ambiguous admission. Verify rung reduction, zero-byte no-fit, withheld key, park, late expansion and expiry. |
| Small and legacy screens | Test fitting short rungs at the supported minimum, resize below minimum with insufficient evidence, and recovery after growth. Replay all retained citations including older status slots. |
| Matched preview followed by retained literal, retained literal plus newline, or verified clear | The first two remain unconfirmed at expiry. Only the clear consumes. Assert byte offers, stage, event or diagnostic, typing count, stamp and status. |
| Fresh and stale Claude echoes, new and candidate interactions, repaint, manual edit, poll, resize, park expiry and shutdown | Prove transition ordering, retention veto, no extra Enter, lock release, unchanged recovery and no competing stamp. |

Run the decisive OpenCode scenario through the real coordinator and temporary SQLite database. Withhold the harness's automatic clear. After one full preview and submit, replay each terminal outcome separately. For both uncleared cases, assert that the next recipient poll returns the original body and ID exactly once before any retry. A separate winning-poll case preserves that poll's completion time. Repeat the failed and successful transitions through the Director sweep harness. Include immediate and deferred prompt/exec receipts and late-preview coverage.

### Live acceptance and paste investigation

Use isolated sessions and a dedicated database. Record native and multiplexer versions, pane size, policy, run/message IDs, date and observed results. Exercise both roles on tmux and herdr with the bundled backends, including warmed editors after a turn, active work, a genuine draft, an interaction and a resize. Use `--model opencode-go/gpt-6-luna` for OpenCode development probes. Compare what the native UI actually accepted with the event, diagnostic and database state. Run the complete shipped-build Director delivery probe in SPEC §6.7, including its busy, burst, long-preview and settle-race steps. Apply its failed-step capability and eligibility rules. Record a missing environment or unreproduced symptom explicitly.

For Claude Code and OpenCode, compare plain and bracketed input in an isolated experimental harness. Use identical short and near-plain-limit synthetic texts, idle and working, at least five trials per combination on each multiplexer and role. Keep the submit byte, application state and role's settle policy fixed. Verify native bracketed-paste support before those trials and mark unsupported cases separately. Count true submission, queue, retained newline, withheld key and other uncertainty separately. Record elapsed write, render and verification intervals only in the probe report. Check Codex with its current profile, including a bracketed preview over 1024 bytes where it fits and a mode-2004-off member within the plain limit. Keep production framing unchanged. Any framing change requires measured plan and provenance evidence and a separate review. A successful comparison establishes no universal cause for intermittent newline insertion.

### Probe report, 2026-12-16

**Shipped delivery.** Built CAFleet 0.37.4 from this branch with `mise //:build`. Each probe used an isolated SQLite database, a registered Director (1), a member (2) and run 1. The Director PTYs measured 120×39 on tmux 3.8 and 117×38 on herdr 0.9.5. Use the installed versions and policies below to interpret these observations.

| Backend | Director launch policy | Member policy for the delivery probe | Accepted run on tmux / herdr |
|---|---|---|---|
| Claude Code 2.1.337 | default, prompt suggestions off | auto | D / D |
| Codex CLI 0.177.3 | read-only, on-request, user review | approve-for-me | D / D |
| OpenCode Mini 2.4.5 | standalone, cafleet-ask, opencode-go/gpt-6-luna | cafleet-ask, same model | D / G |

All six sessions produced these outcomes through the release CLI and native panes.

| Message IDs | Observation |
|---|---|
| 1 | The warmed member received a body with trailing spaces, answered and completed the message with one typing and one stamp. |
| 2–3 | The idle Director started a turn without a poll. An operator draft stayed intact for ten seconds at zero typings. Clearing it allowed delivery. |
| 4 | An injected character during settle remained in the editor with the literal. The diagnostic reported `literal_mismatch`, with one typing and no stamp. After manual clear a shorter retry and poll completed the message. |
| 5–6 | The full body completed, including a bracketed Codex body over 1024 bytes. The compact excerpt showed its remaining count and had a stamp while pending. Poll returned ID 6. |
| 7 | A native approval dialog held the message at zero typings. Answering the isolated request allowed delivery. |
| 8–19 | During an 80-second foreground sleep the first pair completed within 11 seconds and the burst of ten followed. The busy indicator remained at 60 seconds. Every ID had one typing, a stamp and completion without polling. |
| 20–21 | With spaces alone, tmux held at the end of the draft. Cursorless herdr on Claude and OpenCode exposed extra leading spaces after one typing, withheld the key and returned ID 20 on poll. At Home, Claude withheld the key on both multiplexers, OpenCode withheld it on tmux and accepted one fully visible preview on herdr, and Codex held on both. |

Run C exposed a missing OpenCode warm footer at 57 columns. The compact-layout correction passed in D and G. The first OpenCode/herdr burst in D began with the approval dialog still open. Its poll returned untyped messages, invalidating that trial. F did not open the required dialog. G waited for the native approval form and its dismissal before starting the foreground test. The eligibility records use the successful runs above. Run N repeated IDs 1–6 after the final review fixes on all six combinations. Each passed member delivery, idle, draft, race and long-preview checks.

Run H repeated draft protection across resize and restoration in both roles on each backend and multiplexer. tmux resized the window to 202×34 and back to 242×40. Herdr switched between split and zoomed panes. Messages 1 (to the member) and 2 (to the Director) were pending with zero typings before shrink. All twelve recovered after growth and draft clear. Both Claude Directors accepted the native text but required the shorter retry and poll for completion. The harness sampled before shrink and after growth. It made no intermediate database assertion. The four-row Codex hold uses captured PTY replay. The resize trial itself kept the panes above that minimum.

**Member interactions.** Run I used Claude default on tmux (IDs 1, 2) and the OpenCode ask preset on both multiplexers (1, 3). A narrow Claude herdr form remained open during earlier probes and pending messages were recovered by poll. M canceled the visible dialog (1, 2). J ran Codex on-request with user review on both multiplexers (2, 5). Every dialog held the first message at zero typings. In each successful control both recipient rows subsequently completed with one typing and one stamp. J used a PTY adapter to turn native mode 2004 enable into disable. Both short Codex controls (ID 1) recorded a plain literal and Enter, without paste markers. The initial adapter lacked terminal size propagation and supplied no usable evidence.

**Capture audit.** Added 53 reviewed native snapshots. Codex 0.172.0 and 0.177.3 have positive idle, populated and clear coverage. The older cursorless wrap measured only 117 painted columns in a 120-column viewport and deliberately withholds authorization. Member captures with measured PTY width confirm the wrap. Old captures missing required boundary or style evidence remain holds. Release checks passed with 1668 Rust tests, 11 ignored, Clippy, formatting, the documentation build and branch whitespace validation. A separate four-thread test run exceeded a 300 ms process deadline in the native-version test. The normal full run passed without changing that test.

**Paste experiment.** The isolated PTY harness observed mode 2004 before each matrix. The tmux PTYs were 242×40 and the herdr PTYs were 119×40. Each row covers both role settle intervals (500 ms member, 1 s Director), both starting states (idle and working), short and near-limit texts (456 Claude, 380 OpenCode scalars for the longer text), and five repetitions per combination. The same text and carriage return were used for each pair. Durations are median milliseconds from start to write return, write return to first matching render and submit return to the end of observation.

The first series inspected accumulated history and could misattribute an old echo. The replacement series recorded a pair-specific token, the pre-write frame, the last complete pre-key frame and subsequent observations. The analysis counted a submission only when the complete prompt-prefixed text appears more often outside the editor than in both baselines, normalizing whitespace across wrapped rows. It counted a queue only with the matching new Claude echo and adjacent queue notice or a native OpenCode pending count above both baselines. A clear without attributable evidence remains indeterminate.

| Backend | Mux | Framing | Submission | Queue | Indeterminate | Working indicator still visible at Enter | Write / render / verify |
|---|---|---|---:|---:|---:|---:|---|
| claude | tmux | plain | 40 | 0 | 0 | 0/20 | 9.5 / 9 / 368 |
| claude | tmux | bracketed | 40 | 0 | 0 | 0/20 | 10 / 9.5 / 378 |
| claude | herdr | plain | 40 | 0 | 0 | 0/20 | 13 / 12.5 / 370 |
| claude | herdr | bracketed | 40 | 0 | 0 | 0/20 | 13 / 11 / 371.5 |
| opencode | tmux | plain | 29 | 3 | 8 | 13/20 | 10 / 10.5 / 553 |
| opencode | tmux | bracketed | 30 | 3 | 7 | 12/20 | 10 / 9.5 / 552 |
| opencode | herdr | plain | 29 | 7 | 4 | 16/20 | 13 / 36 / 553 |
| opencode | herdr | bracketed | 30 | 8 | 2 | 17/20 | 12.5 / 43 / 554.5 |

All 320 final trials showed a cleared editor with no retained newline or withheld key. The stricter comparison identified 278 submissions and 21 queues, leaving 21 indeterminate. All pre-write frames matched the requested initial state. Of 160 working trials, 58 retained the working indicator at Enter. Both halves retained it in 11 of 20 OpenCode pairs on tmux and 16 of 20 on herdr. The other pairs cannot support a comparison under sustained work. The cause of intermittent newline insertion remains open. Production framing stays unchanged.

---

## Implementation

> Check each task when complete and record its completion timestamp in the same edit.

### Step 1: Contracts and regression evidence

- [x] Update SPEC §§6.5, 6.7 and 6.9 for preview folding, whole-editor evidence, transitions, diagnostics and the bare-editor trade-off. Align affected conformance examples and §6.3 references. <!-- completed: 2026-12-16T21:46 -->
- [x] Update the site delivery and recovery guidance, then the bundled CLI and role references. Check README and project rules for affected instructions under the documentation maintenance rule. <!-- completed: 2026-12-16T21:46 -->
- [x] Capture privacy-reviewed member and Director fixtures for the measured layouts, including warm, blank-row, whitespace and footer cases. Audit and update idle and pre-submit citations in the owning backend profiles. <!-- completed: 2026-12-16T22:30 -->
- [x] Add failing detector and delivery scenarios for the verification matrix, including the temporary-database OpenCode control cases. <!-- completed: 2026-12-16T22:07 -->

### Step 2: Shared editor inspection

- [x] Implement the shared inspection result and guarded region selection in `src/coding_agent/detector.rs`. Cover coordinates, cropped ranges, interaction priority and operation mode. <!-- completed: 2026-12-16T22:07 -->
- [x] Bound Claude and OpenCode editors across all continuation rows and apply the bare-editor and suggestion rules. <!-- completed: 2026-12-16T22:07 -->
- [x] Recognize both Codex layouts and the measured footer suffix. Recheck scroll, modal, geometry and tmux coverage bounds. <!-- completed: 2026-12-16T22:30 -->
- [x] Unify row extraction and comparison in `src/coding_agent/catalog.rs`. Preserve blank rows and distinguish a trailing newline from partial, contradictory and unreadable evidence. <!-- completed: 2026-12-16T22:30 -->
- [x] Route member eligibility and geometry through the shared observation in `src/runtime/observation.rs` and feed the same result to Director classification. <!-- completed: 2026-12-16T22:07 -->

### Step 3: Rendering and submission

- [x] Render trailing preview whitespace in `src/runtime/preview.rs` and apply the full-visibility filter after ambiguous admission. Verify all selection, count, framing and storage boundaries. <!-- completed: 2026-12-16T22:07 -->
- [x] Apply the complete comparison gate to immediate, deferred, Director and late submission paths. Preserve exact direct prompt and exec inputs. <!-- completed: 2026-12-16T22:07 -->
- [x] Capture the locked baseline and implement shared retention and transition checks in `src/runtime/input.rs` and `src/runtime/service.rs`. <!-- completed: 2026-12-16T22:07 -->
- [x] Verify queue, transcript and interaction evidence against stale, ambiguous and retained-content frames. <!-- completed: 2026-12-16T22:20 -->
- [x] Exercise receipt, stamp, park, FIFO, retry, poll-race and recovery invariants through the runtime harness and `src/broker/runtime/inputs.rs` tests. <!-- completed: 2026-12-16T22:20 -->
- [x] Add bounded diagnostics and test timing, deduplication, redaction, presentation and diagnostic retention. <!-- completed: 2026-12-16T22:07 -->

### Step 4: Release verification

- [x] Run the isolated member and Director matrix and record the paste comparison and Codex controls. <!-- completed: 2026-12-16T22:30 -->
- [x] Run the shipped-build §6.7 probes on both multiplexers, apply capability outcomes and synchronize SPEC and the bundled coding-agent eligibility records. <!-- completed: 2026-12-16T22:30 -->
- [x] Validate catalog provenance, geometry, pre-submit fixture coverage and all newly captured regressions. <!-- completed: 2026-12-16T22:30 -->
- [x] Run `mise //:test` and `mise //:lint` and resolve failures. <!-- completed: 2026-12-16T22:30 -->
- [x] Run `mise //docs:build` and inspect the changed delivery and recovery pages. <!-- completed: 2026-12-16T22:07 -->
