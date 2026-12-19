# Compact delivery previews, delivery-time consumption and Claude bare-editor recognition

**Status**: Complete
**Progress**: 56/56 tasks complete
**Last Updated**: 2026-12-19

## Overview

Every CAFleet message preview typed into a recipient's pane spends about 117 characters of header and clause overhead, and every preview — even one that carried the whole body — calls for a `message poll` that echoes that body a second time. This design shortens every preview literal (no timestamp, `#`-prefixed IDs, the resume clause and Escape clause moved before the body) and makes a confirmed whole-body (`full` rung) preview consume its message at delivery, so the recipient records it from the pane and runs no poll. It also makes the Claude Director-delivery classifier recognise the bare `❯` editor Claude Code shows after its first turn as empty, so Director previews stop holding under `composer_busy`.

## Success Criteria

- [x] `src/runtime/preview.rs` produces exactly the literals in [Preview literals](#preview-literals) for every rung and for delivery fallback, and `SPEC.md` §6.5 Push notifications and `assets/skills/cafleet/reference/cli.md` § Push notifications quote the same literals.
- [x] With message ID 57, sender 15 and recipient 16, per-rung overhead drops as recorded in [Overhead](#overhead) (full 117 → 67 characters).
- [x] A `full` rung whose post-submit verification confirms submission leaves the message `completed` with `status_timestamp` equal to its `notified_at`; a later `message poll` does not return it.
- [x] Every other outcome — `compact`, `pointer`, `cue`, `minimal`, an uncertain typing, an abandoned message and every preview from a run without composer verification — leaves the message `input_required` for the recipient's poll.
- [x] The cafleet skill (core, `roles/member.md`, `roles/director.md`, `reference/cli.md`, `reference/coding-agents.md`), the design-doc workflow spawn lines and the documentation site state the [recipient rule](#recipient-rule): a `full` preview is recorded from the pane; every other form calls for one poll.
- [x] `grep -rn "cafleet msg" SPEC.md assets/skills docs/docs .claude` returns no line.
- [x] On tmux and herdr, the Claude Director classifier reports `ComposerEmpty` for every bare-editor fixture the [bare-editor rule](#claude-director-bare-editor-recognition) accepts and holds every fixture it rejects; the fixtures are provenance-validated screens in `assets/profiles/claude.json` cited by `director_delivery.fixture_ids`.
- [x] A scenario test pins what the Director sweep does with an idle spaces-only draft, and `SPEC.md` §6.9 states that outcome.
- [x] The Director delivery probe, with its updated pass conditions, passes on claude, codex and opencode × tmux and herdr on the implementation build, and `SPEC.md` § Role eligibility plus each backend's coding-agents.md Director Basis cell record the new build, native versions and check date.
- [x] `mise //:test`, `mise //:lint` and `mise //docs:build` pass.

---

## Background

Today the canonical profile-delivery preview is:

```text
[cafleet msg 57 from 15 2026-12-09T00:40:02.247481+00:00] BODY [cafleet] Resume your work if something was still running.
```

The timestamp is redundant: `message poll --json` and `message show --json` return `created_at`, and recipients deduplicate previews by message ID. The resume clause sits after the body, so the `compact` rung must reserve room for it after the excerpt. Delivery fallback appends a second 164-character clause explaining Escape-dismissed prompts.

`message poll` consumes every `input_required` message of the member at once (SPEC §6.3 `message poll`). Every preview form is currently "a wake that calls for one `message poll`", so a `full` preview — which already showed the whole folded body — makes the recipient read the same body again in the poll JSON. A recipient cannot simply skip the poll, because the message would stay `input_required` and come back with its body from the next poll.

**Claude bare editor.** In the Director session that commissioned this design, the Claude Director pane held every preview under `composer_busy` for more than 17 minutes. After the first turn the Claude composer renders as a bare `❯` with no faint placeholder, and Director delivery requires positive empty-editor evidence. SPEC §6.9 Locator evidence says "When a genuine empty editor and a spaces-only draft remain indistinguishable at the same cursor position, or without cursor data, hold both", and the Director delivery sweep says "A bare framed editor holds new typings until positive empty-editor evidence appears". `director_composer` (`src/coding_agent/detector.rs`) therefore accepts a Claude editor as empty only with the styled placeholder. The detector tests `claude_idle_editor_requires_a_styled_placeholder_for_empty_evidence`, `claude_working_editor_requires_a_styled_placeholder_for_empty_evidence`, `claude_sixteenth_status_slot_cannot_certify_whitespace_draft` and `claude_custom_status_slots_cannot_certify_a_bare_editor` pin that rule.

A native measurement during design (Claude Code 2.1.332, tmux 3.8 with styles, written trailing cells and cursor; herdr 0.9.5 with styles and no cursor; auto permission mode; private scratch sessions) found:

| State | Editor row | tmux cursor column | Footer (tmux and herdr) |
|---|---|---|---|
| Idle, empty | `❯` + U+00A0, default foreground; identical written cells | 2 | `⏵⏵ auto mode on (shift+tab to cycle)` |
| Idle, 4-space draft, cursor at end | identical | 6 | identical |
| Idle, 4-space draft, Home | identical | 2 | identical |
| Running turn, empty | `❯` + U+00A0 in grey (tmux `38;5;246`, herdr `38;2;153;153;153`) | 2 | `⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt` |
| Running turn, 4-space draft, cursor at end or Home | identical (still grey) | 6 / 2 | `⏵⏵ auto mode on (shift+tab to cycle)`, with no `esc to interrupt`; the segment returns when the draft is cleared |

- At idle, no native signal separates an empty editor from a spaces-only draft on either multiplexer. Claude draws no cursor cell of its own, so herdr has no cursor evidence.
- The `· ← for agents` hint and the `◐ medium · /effort` indicator show only until the first keypress after launch or after the first turn. They do not return when a draft is cleared, so they are not emptiness signals.
- During a running turn, the footer's `· esc to interrupt` segment is present exactly when the editor is empty, on both multiplexers. This holds both during model output and during a foreground Bash tool call (a follow-up measurement during review).

The user chose to accept spaces-only drafts as empty at idle and to require the interrupt hint during a running turn ([Claude Director bare-editor recognition](#claude-director-bare-editor-recognition)).

---

## Specification

### Preview literals

All literals below use message ID 57, sender 15 and recipient 16. `RECIPIENT_ID` in the poll command is the message's `to_member_id`, as today; it never carries `--database-url`.

**Header.** A rung that names its sender opens with `[cafleet #MESSAGE_ID from #SENDER_ID]`; `cue` and `minimal` open with `[cafleet #MESSAGE_ID]`. Both IDs are decimal, with no padding. No timestamp appears in any form.

**Resume clause.** `resume your work if something was running` — lowercase, no trailing period — follows the header after one space.

**Escape clause (delivery fallback only).** `; if this Escape dismissed a prompt, the user did not reject it: re-issue it` follows the resume clause directly (no space before `;`).

**Separator.** ` | ` (space, U+007C, space) ends the clauses. The first ` | ` after the header is the boundary; the body may itself contain `|`.

| Rung | Literal |
|---|---|
| `full` | `[cafleet #57 from #15] resume your work if something was running \| BODY` |
| `compact` | `[cafleet #57 from #15] resume your work if something was running \| EXCERPT… (+N chars; run cafleet message poll 16 --json)` |
| `pointer` | `[cafleet #57 from #15] resume your work if something was running \| N chars; run cafleet message poll 16 --json` |
| `cue` | `[cafleet #57] run cafleet message poll 16 --json` |
| `minimal` | `[cafleet #57]` |

(The `\|` above is Markdown table escaping; the literal byte is `|`.)

Delivery fallback inserts the Escape clause into whichever literal it submits (the canonical line, or the pointer form when the body exceeds 4000 folded scalars):

```text
[cafleet #57 from #15] resume your work if something was running; if this Escape dismissed a prompt, the user did not reject it: re-issue it | BODY
```

`N` keeps its current meaning: the stored body's scalar count for `pointer`, and the stored scalars after the excerpt's prefix for `compact`. `EXCERPT` keeps its current definition (the fold of the longest stored prefix, ending on a stored scalar boundary, for which the compact literal fits, with each fold unit wholly inside or outside it). Folding (`⏎`, `␉`, `\xNN`), the 4000-scalar inline limit, headroom per rung, the second-typing restriction to `pointer`/`cue`/`minimal` and the two-typing limit are unchanged.

#### Ladder change: `full` always carries the whole body

Today the `full` rung's literal for a folded body above 4000 scalars is the pointer form. With the new literals that form is byte-identical to the `pointer` rung, so the ladder makes it one: `full` and `compact` are eligible only when the message has not been typed before **and** its folded body is inline (≤ 4000 scalars). A longer body starts at `pointer`. The bytes typed for a long body do not change; only the rung name does, which lets `Rung::Full` mean "the whole body was inline" everywhere.

A run without composer verification keeps its current selection: the canonical line (`full` literal for an inline body, `pointer` literal otherwise), with the plain limit replacing it by the `pointer` literal.

#### Overhead

Overhead is every character except `BODY`/`EXCERPT`, with a one-digit `N`:

| Rung | Before | After |
|---|---|---|
| `full` | 117 | 67 |
| Delivery fallback (canonical) | 282 | 143 |
| `compact` | 174 | 115 |
| `pointer` | 185 | 110 |
| `cue` | 51 | 48 |
| `minimal` | 16 | 13 |

### Delivery consumption

A *whole-body preview* is a `full`-rung preview typed by a verified-composer member run (SPEC §6.9 Runner pending-preview sweep) or by a Director delivery sweep (SPEC §6.9 Director delivery sweep). When post-submit verification confirms its submission, the runner stamps `notified_at` and consumes the message in the same write transaction:

```sql
UPDATE messages
   SET notified_at = :now,
       preview_parked_until = NULL,
       status_state = CASE WHEN status_state = 'input_required' THEN 'completed' ELSE status_state END,
       status_timestamp = CASE WHEN status_state = 'input_required' THEN :now ELSE status_timestamp END
 WHERE message_id = :message_id AND notified_at IS NULL;
```

`:now` is one clock reading (SPEC §5.1 Timestamps). A message a concurrent poll already consumed keeps its poll's `status_timestamp`. No runtime event is published for consumption.

| Outcome | `notified_at` | `status_state` |
|---|---|---|
| Whole-body preview, confirmed (immediately or by late submission) | stamped | `completed` |
| `compact`, `pointer`, `cue`, `minimal`, confirmed | stamped | unchanged (`input_required`) |
| Any rung, first typing uncertain (verified-composer run or Director) | null | unchanged |
| Second typing uncertain, or exhausted head (abandonment) | stamped | unchanged |
| Run without composer verification (profile plan without composer coverage, or delivery fallback), any outcome | stamped | unchanged |
| Late-submission park ended by a consuming poll (`park ended: consumed`) | as today | `completed` by the poll |

Rationale: only a verified-composer run or a Director sweep knows the whole literal reached the composer and was submitted; consuming on weaker evidence would also consume previews that never reached the composer. Confirmed submission does not prove the model read the preview; that remaining window is an [accepted consequence](#accepted-consequences). A second typing is never `full`, so the abandonment path never consumes.

Self-sends are unchanged: stored with `notified_at` set, they never preview and stay `input_required` until a poll.

`member list` `last_consumed` keeps its query (the latest `status_timestamp` of completed incoming messages); its definition now reads "the time its poll or a whole-body preview consumed them".

### Recipient rule

Every preview is a wake. The recipient classifies it by its shape:

| Preview shape | Rung | Recipient action |
|---|---|---|
| `[cafleet #ID from #SENDER] …` whose text after the first ` \| ` is exactly `N chars; run cafleet message poll R --json` | `pointer` | One `message poll R --json` |
| `[cafleet #ID from #SENDER] …` whose text after the first ` \| ` ends with `… (+N chars; run cafleet message poll R --json)` | `compact` | One `message poll R --json` |
| Any other `[cafleet #ID from #SENDER] … \| TEXT` | `full` | Record `TEXT` as message `ID` from `SENDER` (sender, required action, artifact pointers) before any other command; run no poll |
| `[cafleet #ID] run cafleet message poll R --json` | `cue` | One `message poll R --json` |
| `[cafleet #ID]` | `minimal` | One `message poll R --json` |

Misclassification only errs toward an extra poll: a body that happens to end like a compact or pointer tail makes the recipient poll, which returns `[]` or other pending messages. A `full` preview typed by a run without composer verification looks identical but is not consumed; the recipient's next poll (a later wake, a pre-report poll or a Director manual poll point) returns it with its body. That double read is accepted. Deduplication by message ID, `message show MESSAGE_ID --json` for rereading a known ID, members' poll before completion reports and the Director's manual poll points are unchanged.

A `full` preview with the Escape clause keeps today's delivery-dismissed-prompt rule: a rejection followed by such a preview is delivery-caused, and the member re-issues the tool call or re-asks.

**Spawn prompt line.** The verbatim line `When you see cafleet message poll output with a message from the Director, act on those instructions.` becomes `When you see a message from the Director, in a full preview or in cafleet message poll output, act on those instructions.` everywhere it is defined or rendered.

### Accepted consequences

- A first typing that ends uncertain but actually landed is retyped as `pointer`/`cue`/`minimal`; the recipient polls and reads the body twice. Deduplicate by ID.
- Director runtime events (e.g. `input_delivery_result`) delivered as `full` previews are consumed the same way; the Director records the event from the pane and verifies it with `event show` as today.
- After a session restart or context loss, a manual recovery poll does not return messages consumed by whole-body previews. Recovery uses `message show MESSAGE_ID --json` for IDs visible in the pane, or asks members to restate status (the existing recovery path). No history command is added.
- Confirmed submission proves the composer accepted the literal, not that the model read it. A preview submitted during a running turn waits in the host's input queue; if the host discards it or returns it to the composer (for example a user Escape interrupt followed by clearing the composer), or the native session exits before its next turn, the message is already `completed` and no poll returns it. Recovery uses `message show MESSAGE_ID --json` for an ID seen in the pane, or asks the sender to restate.

### Code changes

`src/runtime/preview.rs`:

- Constants: `RESUME_CLAUSE = "resume your work if something was running"`, `ESCAPE_CLAUSE = "; if this Escape dismissed a prompt, the user did not reject it: re-issue it"`, `SEPARATOR = " | "`.
- A private `header(message) -> String` returns `[cafleet #{message_id} from #{from_member_id}] {RESUME_CLAUSE}`; `full`, `compact` and `pointer` literals are `header + SEPARATOR + tail`.
- `body_pointer` returns `{N} chars; run {poll_command}`; the compact tail is `{fold(excerpt)}… (+{N} chars; run {poll_command})`.
- `cue_preview_line` → `[cafleet #{id}] run {poll_command}`; `minimal_preview_line` → `[cafleet #{id}]`.
- `fallback_preview_line(canonical: &str) -> String` inserts `ESCAPE_CLAUSE` immediately after the first occurrence of `RESUME_CLAUSE`, failing loudly (`expect`) when the canonical literal does not contain it.
- `select_rung` evaluates `full` and `compact` only when `typings == 0` and the folded body is within `INLINE_BODY_LIMIT`.
- `impl Rung { pub(crate) fn consumes_on_delivery(self) -> bool }` returns `true` only for `Rung::Full`.

`src/broker/runtime/inputs.rs`:

- `pub(crate) enum PreviewStamp { Notify, Consume }`.
- `stamp_preview(conn, owner, message_id, stamp: PreviewStamp)` and `stamp_director_preview(conn, owner, message_id, stamp: PreviewStamp)`: `Consume` runs the SQL above; `Notify` keeps today's statement.
- `PreviewSettlement::StampPending { stamp: PreviewStamp }`; its `input_required` branch applies the same consume columns for `Consume`.

`src/runtime/input.rs` (member runner):

- `DeliverySelection` becomes a named struct `DeliverySelection { method: storage::DeliveryMethod, reason: Option<&'static str>, stages: Arc<[Arc<[u8]>]>, stamp: storage::PreviewStamp }`, replacing the `(method, reason, stages)` tuple at every `DeliveryChoice::Ready` construction and destructuring site.
- The verified-composer preview branch of `select_delivery` matches `RungSelection::Selected { rung, literal }` and sets `stamp` to `PreviewStamp::Consume` when `rung.consumes_on_delivery()`, else `Notify`. The fallback branch, the unverified plain-limit branch and every prompt/exec selection set `Notify`.
- `ComposerDelivery` gains `stamp: storage::PreviewStamp`, beside `typing`, `late` and `literal`, copied from the selection when the attempt is built. A late-submission park keeps the same `ComposerDelivery` (its `late` field holds the park), so a parked preview's confirmation reads this same `stamp`.
- `record_state(.., Accepted)` for the sweep preview passes the pending `ComposerDelivery`'s `stamp` to `stamp_preview`. `record_uncertain` and the exhausted-head abandonment pass `Notify`.

`src/runtime/service.rs` (Director sweep):

- The rung is decided once, in the attempt that runs `select_rung`. `DirectorOutcome::Delivered { stamp: storage::PreviewStamp }` and `DirectorOutcome::Parked { stamp, .. }` carry `PreviewStamp::Consume` when `rung.consumes_on_delivery()`, else `Notify`; `DirectorPark` stores the `Parked` value as `stamp`.
- An immediate `Delivered { stamp }` passes its `stamp` to `stamp_director_preview`.
- Late submission (`submit_and_verify` on a park) runs no `select_rung` and returns `Delivered { stamp: Notify }` from its verification. The late-submission handler ignores that value: it maps `Delivered { .. }` to `end_park(.., DirectorParkEnd::Confirmed)`, and `settle_park` maps `Confirmed` to `StampPending { stamp: park.stamp }`. The park's stored `stamp` is the only source for a late-submitted preview.
- `settle_park` maps an uncertain second typing to `StampPending { stamp: Notify }`, and the abandonment helper `abandon` passes `Notify`.

### Claude Director bare-editor recognition

**Scope.** This applies only to the Claude Director-delivery classifier (`director_composer` with the `ClaudeFrame` locator), on tmux and herdr. Ordinary Claude members keep their runner-owned PTY rules, and the Codex and OpenCode locators are unchanged.

**Rule.** A *bare editor* is a Claude Director editor that the existing guards already admit: a uniquely located, unclipped, unscrolled single-row editor whose cell 0 is the ordinary `❯` prompt and whose text satisfies the existing `bare` match (`❯` followed by U+00A0, `text == "❯\u{a0}"` in `director_composer`), with no competing prompt or editor, and with the cursor at column 2 when the capture carries one. A bare editor counts as empty by the prompt glyph's style:

| Prompt glyph style | State | Empty when |
|---|---|---|
| Default foreground | Idle | Always. A spaces-only draft is accepted as empty (see below) |
| Running-turn grey: tmux `38;5;246`, herdr `38;2;153;153;153` (measured on the glyph) | Running turn, model output or a foreground tool call | The native footer row carries the ` · esc to interrupt` hint segment in the native hint style |
| Any other style | — | Never; the classifier holds `composer_busy` |

The styled placeholder remains positive empty evidence in either state, as today.

**Native footer row.** The footer row is the last captured row below the editor's closing border that begins with the native mode line: the two-space margin and the `⏵⏵ … mode on` indicator, or the mode line measured for another permission mode. Only that row can certify a running-turn bare editor. Text in Claude's custom status slots, between the closing border and the footer row, never certifies, even when it contains `esc to interrupt`. The hint segment is ` · esc to interrupt`, matched as a ` · `-separated segment of the footer row in the native hint style. The measured footer (`.evidence/claude-bare-editor-2.1.332.md`, foreground tool call) renders the run ` (shift+tab to cycle) · esc to interrupt` as one run of tmux `38;5;246` / herdr `38;2;153;153;153`, after the `⏵⏵ auto mode on` indicator in tmux `38;5;220` / herdr `38;2;255;193;7`. The classifier checks the glyph style on the editor row and the hint style on the footer row independently; the two values coincide today but are separate measurements. The implementation takes both from the Step 8 `running-*` fixtures rather than from this paragraph. Step 8 also captures the running-turn footer in the `default` permission mode. If `default` renders the hint differently, the rule matches the measured form, and its fixture is cited.

A capture taken inside Claude's repaint window can still show the hint just after a keystroke; the measurement saw this on herdr for a read issued immediately after typing. The Director sweep's 1 s settle-and-recheck before Enter and the complete pre-submit comparison cover that race, as they do for every classifier.

**Spaces-only drafts at idle.** An idle spaces-only draft renders exactly like an empty editor, so the classifier reports it empty and the Director sweep types the preview after the spaces. The pre-submit comparison of the complete literal is the safety net. Either it matches and Enter is sent, and Claude submits the preview with the leading spaces. Or it reports `literal_mismatch`, Enter is withheld, and the literal stays in the composer as a leftover that holds delivery until the operator clears or submits it. Step 8 pins which outcome the shipped comparison produces, in a scenario test on a fixture-driven spaces-draft screen, and SPEC §6.9 states that outcome. A spaces-only draft carries no human content, so both outcomes are acceptable.

**Code changes (`src/coding_agent/detector.rs`).**

- A `pub(crate)` helper on the screen-rows type, `claude_bare_editor_empty(&self, editor_row: u16, footer_rows: Range<u16>) -> bool`, applies the glyph-style table above. It locates the native footer row within `footer_rows` (the rows below the closing border) and checks it for the interrupt hint segment with a private `claude_interrupt_hint(&self, row: u16) -> bool`.
- In `director_composer`, the `empty` expression adds `|| (bare && locator == DirectorComposerLocator::ClaudeFrame && rows.claude_bare_editor_empty(editable.top, editable.bottom + 1..screen.covered_rows.end))` beside the existing placeholder and OpenCode padding alternatives. The existing `!clipped`, `!scroll`, `single_row`, `ordinary_prompt`, cursor-column and competing-prompt guards stay in force.

**Native fixtures (`assets/profiles/claude.json`).** Capture, on the Claude Code version installed at implementation time, tmux at 120 columns with cursor and herdr with a null cursor. Save each capture as a `screens` entry in the profile's existing screen format (`native_version`, `rows`, `cols`, `alternate_screen`, `screen_seq`, `cursor_row`, `cursor_col`, `lines`), with ids `claude-<version>-bare-<state>-<mux>-<cols>-1`, and cite every id from `capabilities.director_delivery.fixture_ids`:

| `<state>` | Screen |
|---|---|
| `idle-empty` | Idle bare editor after a completed turn |
| `idle-spaces-end` | Idle 4-space draft, cursor after the spaces |
| `idle-spaces-home` | Idle 4-space draft after Home (tmux) or Ctrl+A (herdr) |
| `running-empty` | Bare editor during a running turn, footer with `esc to interrupt` |
| `running-spaces-end` | Running turn, 4-space draft, cursor after the spaces |
| `running-spaces-home` | Running turn, 4-space draft after Home / Ctrl+A |
| `running-empty-default-mode` | `running-empty` under `--permission-mode default` |
| `running-tool-empty` | Bare editor while a foreground Bash tool call runs (for example `python3 -c 'import time; time.sleep(60)'`), footer with `esc to interrupt` |
| `running-tool-spaces-end` | The same foreground tool call, 4-space draft, cursor after the spaces |

The rule's form during a foreground tool call is the same as during model output: a measurement on Claude Code 2.1.332 (tmux and herdr, recorded in the evidence file) showed the grey glyph, `· esc to interrupt` on the footer only while the editor is empty, its absence with a spaces-only draft (cursor at end or Home), and its return after clearing. The probe's Busy and Burst steps run during such a call.

**SPEC changes.**

- §6.9 Locator evidence: keep the general rule and add the Claude Director exception: an idle bare Claude editor counts as empty without a measured empty-only signal, and a running-turn bare Claude editor counts as empty with the native footer's interrupt hint.
- §6.9 Director delivery sweep: replace "A bare framed editor holds new typings until positive empty-editor evidence appears" with the glyph-style rule, the footer-row rule, and the spaces-only-draft outcome.
- §6.9 Director delivery capability, the Claude bundled-profile entry and the Director outcome table's `composer_busy` row: replace any wording that requires the styled placeholder for Claude.

### Surfaces to update

Follow the documentation-maintenance order: `SPEC.md` first, then the site, then skills and rules, then code.

| Surface | Change |
|---|---|
| `SPEC.md` §6.5 Push notifications | Literals, header/clause/separator grammar, Escape clause, ladder eligibility (`full`/`compact` require an inline body), consumption by confirmed whole-body previews, recipient rule; replace "Every rung is a wake that calls for one `message poll`" and "Delivery leaves `status_state` unchanged" |
| `SPEC.md` §6.5 Accepted trade-offs | Intro: "both conditional trailing clauses" becomes "both conditional clauses in the header"; the dismissed-prompt bullet names the header's Escape clause; the retried-notification bullet uses `[cafleet #ID …]`; the first-uncertain-typing bullet's "reaches its recipient through the next `message poll`" stays (an abandoned message is never consumed) and gains that a first typing that landed is read twice; the OpenCode `mini` bullet's "establishes its consumption by the member's poll" becomes "by the member's poll or a whole-body preview" |
| `SPEC.md` §6.2 Broker (pending preview selection paragraph) | Stamp may consume a whole-body preview; other delivery leaves `status_state` unchanged |
| `SPEC.md` §6.3 `member list` (`last_consumed`) and §6.3 `message send` | `last_consumed` definition; `message send` cross-reference wording where it says the poll reads every message |
| `SPEC.md` §6.6 Receiving and pane input | The Director polls once per preview that calls for a poll |
| `SPEC.md` §6.7 Host evidence and native-input authorization | The claude and codex paragraphs' `[cafleet msg …]` becomes `[cafleet #…]`; "a `[cafleet msg …]` line ending with the Escape-dismissal clause" becomes "a `[cafleet #…]` preview whose header carries the Escape clause"; "A profile-delivered preview ends with the resume clause only" becomes "A profile-delivered preview's header carries the resume clause only" |
| `SPEC.md` §6.7 Pane delivery requirement | Probe pass conditions ([Director delivery probe](#director-delivery-probe)) |
| `SPEC.md` §6.7 § Role eligibility | New probe rows for each backend after Step 9 |
| `SPEC.md` §6.9 Locator evidence, Director delivery sweep, Director delivery capability (Claude entry, `composer_busy` outcome row) | The [Claude bare-editor rule](#claude-director-bare-editor-recognition) and the spaces-only-draft outcome |
| `assets/profiles/claude.json` | The bare-editor screens, cited by `capabilities.director_delivery.fixture_ids` |
| `SPEC.md` §6.9 Uncertain preview, Runner pending-preview sweep (Delivery state, typing table, late submission), Director delivery sweep (Stamp row, outcome table), Director consumption and continuation | Consumption on confirmed whole-body previews; "since a preview only notifies" becomes "since an uncertain preview never consumes"; the Director records a whole-body runtime event from the pane |
| `SPEC.md` §6.9 storage invariants (`messages` row, shared-lock paragraph) | `completed` is set by the consuming poll or a confirmed whole-body preview |
| `docs/docs/concepts/overview.md` | Core-terms rows *inline preview* and *Director delivery* |
| `docs/docs/concepts/members.md` § Pane size | Form table (no timestamp; Full carries the whole body and needs no poll; long bodies start at Pointer); the "Every form asks the member to poll" sentence |
| `docs/docs/mixed-backend-team.md` § Receive results | Preview opening `[cafleet #ID …]`; the Director polls on every form except a full preview, which it records from the pane |
| `docs/docs/concepts/coding-agents.md` § Director requirements | Keep "shorter forms ask for `message poll`"; state that a Claude Director's empty editor is recognised without its placeholder and that a spaces-only draft counts as empty, so typing spaces does not hold delivery |
| `assets/skills/cafleet/SKILL.md` § Send and § Poll | Preview range `[cafleet #ID from #SENDER] …` to `[cafleet #ID]`; full previews consume, other forms call for one poll |
| `assets/skills/cafleet/reference/cli.md` § Push notifications, § Director previews, `message poll` | Literals, the recipient rule table, Director wake instruction |
| `assets/skills/cafleet/roles/member.md` § On spawn and § Command execution | Poll on every wake that calls for a poll; record full previews from the pane; Escape-clause wording |
| `assets/skills/cafleet/roles/director.md` § Director wake and the spawn-skeleton constraint row | Wake steps 1–2 by the recipient rule; the new spawn prompt line |
| `assets/skills/cafleet/reference/coding-agents.md` | Each Director Basis cell: "each a wake for one `message poll`" becomes "a full preview consumes its message; each shorter form is a wake for one `message poll`", plus the new probe build/version/date |
| `assets/skills/cafleet-design-doc/create/create.md`, `assets/skills/cafleet-design-doc/execute/execute.md`, `.claude/skills/clean-docs/SKILL.md` | The new verbatim spawn prompt line |
| `.claude/skills/skill-author/SKILL.md` | Receiving row: "Poll once per preview typed into the Director pane" becomes "Record a full preview from the pane and poll once per other preview"; Messaging paragraph: members poll "on each wake whose preview calls for a poll" |

**Piped literals in tables.** Every table cell in `SPEC.md`, `assets/skills/` and `docs/docs/` that quotes a literal containing ` | ` follows `.claude/rules/documentation-maintenance.md` Rendering conventions: a raw `<code>` element with `&#124;` for the pipe (plus `&lt;`/`&gt;` where needed), never a backslash-escaped pipe in a code span. After `mise //docs:build`, inspect the rendered HTML of each changed piped cell on the site pages.

`README.md` and `docs/docs/contributing.md` quote no preview text and stay unchanged. Existing native screen fixtures in `assets/profiles/*.json`, and detector and multiplexer test inputs, that contain old-format preview text are recorded native evidence or arbitrary literals; they stay unchanged.

### Director delivery probe

SPEC §6.7 Pane delivery requirement probe table changes:

| Step | New pass condition |
|---|---|
| Idle | Starting after the Director's previous turn has completed, the preview starts a turn without other input, arrives as `full`, and `message show MESSAGE_ID --json` reports `completed` with no Director poll |
| Busy | Unchanged: the command is not interrupted; both previews are read no later than the end of that turn |
| Burst | Every preview is accepted, and every message ID ends `completed` — by its whole-body preview or by the polls the shorter previews prompt |
| Long preview | The first preview arrives intact as `full` and its message is `completed`; the second arrives as `compact` with the excerpt and remaining character count, and stays `input_required` until the Director's poll returns it |
| Draft hold, Interaction hold, Settle race | Unchanged |

Step 9 re-runs the full probe on the implementation build for claude, codex and opencode on tmux and herdr. It records backend, native version, multiplexer version, pane geometry, message IDs and check date in § Role eligibility, and updates each backend's coding-agents.md Director Basis cell. The claude probe runs every step in one Director session, so the Idle, Busy and Burst steps exercise the idle and running-turn bare editor. On each multiplexer, one extra claude trial types a 4-space draft into the idle Director composer, sends one message, and records whether the preview is submitted or held as a leftover literal; the result must match the outcome SPEC §6.9 states.

**Merge gate.** This design does not merge while any claude probe step or the claude spaces-draft trial fails, because the bare-editor fix is part of it. A codex or opencode failure follows SPEC §6.7 Pane delivery requirement as written.

### Testing

Place tests per `.claude/rules/code-quality.md` § Test placement; write related cases as one table-driven test over a named case array.

- `src/runtime/preview.rs`: one table over every rung literal and the fallback literal for message 57/15/16 (inline body, body containing ` | `, folded controls); `full`/`compact` ineligible above 4000 folded scalars (selection starts at `pointer` with the same bytes as `pointer_preview_line`); `consumes_on_delivery` true only for `Full`; `fallback_preview_line` inserts after the header's resume clause even when the body contains the clause text. Re-derive existing fit-boundary expectations (Codex rows, Claude compact prefix) from production functions rather than hard-coded counts.
- `src/broker/runtime/inputs.rs`: table over `PreviewStamp` × prior state (`input_required`, `completed` by poll, already notified) asserting `notified_at`, `status_state` and `status_timestamp`; `PreviewSettlement::StampPending { stamp }` both ways.
- `src/runtime/service.rs` scenario harness: verified member `full` confirmed → row `completed`, poll returns `[]`; `compact`/`pointer` confirmed → `input_required`; first `full` typing uncertain → `input_required`, pointer retry; run without composer verification → canonical literal with the Escape clause in the header, row `input_required`; Director `full` → `completed`; Director `compact` → `input_required`; Director parked `full` confirmed by late submission → `completed`; consuming poll during a park → `park ended: consumed`.
- `src/runtime/input.rs`: update the fallback-literal tests to the new clause placement.
- Every test outside `preview.rs` derives preview text from the `preview.rs` production functions (`canonical_preview_line`, `compact_preview_line`, `pointer_preview_line`, `cue_preview_line`, `minimal_preview_line`, `fallback_preview_line`), so only `preview.rs` tests spell out literals. In `src/runtime/service.rs` this replaces the local `RESUME_CLAUSE` and hand-built `format!("[cafleet msg {} from {} {}] …")` helper in the scenario tests and the `format!("[cafleet msg {}", …)` prefix checks; each prefix check becomes an equality or containment check against the expected rung's full literal.
- `src/coding_agent/detector.rs`: one table-driven test over the new `claude.json` bare-editor fixtures, both multiplexers. `idle-empty`, `idle-spaces-home`, `running-empty` (both modes) and `running-tool-empty` are `ComposerEmpty` on both multiplexers. `idle-spaces-end` is held on tmux by the cursor-column guard and is `ComposerEmpty` on herdr, which has no cursor. `running-spaces-end`, `running-spaces-home` and `running-tool-spaces-end` are held on both. Rewrite the four placeholder-only tests named in [Background](#background) to the new rule. Replace `claude_idle_editor_requires_a_styled_placeholder_for_empty_evidence` with an idle case table: placeholder, bare, bare with the agents hint and Home on a spaces draft are empty; cursor at column 6 is held. Replace `claude_working_editor_requires_a_styled_placeholder_for_empty_evidence` with a running-turn table: the interrupt hint on the footer row is empty; no hint and an unstyled hint are held. The two status-slot tests keep their editor-location assertions and now assert that a custom status slot carrying `esc to interrupt` cannot certify a running-turn bare editor.
- `src/runtime/service.rs` scenario harness: a Claude Director pane showing the `idle-spaces-end`-equivalent screen (herdr, no cursor) receives a preview typing, and the test asserts the pinned outcome: submit key written and message stamped, or `literal_mismatch` with no submit key and a held head.

---

## Implementation

> Task format: `- [x] Done task <!-- completed: 2026-02-13T14:30 -->`
> When completing a task, check the box and record the timestamp in the same edit.

### Step 1: Specification (`SPEC.md`)

- [x] Rewrite §6.5 Push notifications: header/clause/separator grammar, the canonical and fallback literals, the rung table, ladder eligibility, whole-body consumption and the recipient rule, rendering every piped table cell per [Piped literals in tables](#surfaces-to-update) <!-- completed: 2026-12-10T01:11 -->
- [x] Update the §6.5 Accepted trade-offs intro and its dismissed-prompt, retried-notification, first-uncertain-typing and OpenCode `mini` bullets <!-- completed: 2026-12-10T01:11 -->
- [x] Update §6.2 Broker pending-preview paragraph and §6.3 `last_consumed` / `message send` wording <!-- completed: 2026-12-10T01:11 -->
- [x] Update §6.6 Receiving and pane input to the recipient rule <!-- completed: 2026-12-10T01:11 -->
- [x] Update the claude and codex paragraphs of §6.7 Host evidence and native-input authorization (`[cafleet #…]`, the Escape-clause and resume-clause sentences) <!-- completed: 2026-12-10T01:11 -->
- [x] Update the §6.7 Director delivery probe pass conditions (Idle, Burst, Long preview) <!-- completed: 2026-12-10T01:11 -->
- [x] Update §6.9 Uncertain preview, Runner pending-preview sweep (Delivery state, late submission), Director delivery sweep (Stamp row, outcome table) and Director consumption and continuation <!-- completed: 2026-12-10T01:11 -->
- [x] Update the §6.9 storage invariant rows for `messages` consumption <!-- completed: 2026-12-10T01:11 -->
- [x] Update §6.9 Locator evidence, the Director delivery sweep's bare-editor sentence and the Claude Director delivery capability / `composer_busy` wording to the bare-editor rule (the spaces-draft outcome sentence follows Step 8) <!-- completed: 2026-12-10T01:11 -->

### Step 2: Documentation site

- [x] Update `docs/docs/concepts/overview.md` core-terms rows <!-- completed: 2026-12-10T01:11 -->
- [x] Update `docs/docs/concepts/members.md` § Pane size form table and poll sentence, rendering piped literals with `<code>`/`&#124;` <!-- completed: 2026-12-10T01:11 -->
- [x] Update `docs/docs/mixed-backend-team.md` § Receive results <!-- completed: 2026-12-10T01:11 -->
- [x] Update `docs/docs/concepts/coding-agents.md` § Director requirements for the recipient rule and Claude bare-editor recognition <!-- completed: 2026-12-10T01:11 -->
- [x] Run `mise //docs:build` and inspect the rendered HTML of every changed piped table cell <!-- completed: 2026-12-10T01:11 -->

### Step 3: Skills and rules

- [x] Update `assets/skills/cafleet/SKILL.md` § Send and § Poll <!-- completed: 2026-12-10T01:11 -->
- [x] Update `assets/skills/cafleet/reference/cli.md` § Push notifications (literals and recipient rule table, piped cells as raw `<code>` with `&#124;`), § Director previews and `message poll` <!-- completed: 2026-12-10T01:11 -->
- [x] Update `assets/skills/cafleet/roles/member.md` § On spawn and § Command execution <!-- completed: 2026-12-10T01:11 -->
- [x] Update `assets/skills/cafleet/roles/director.md` § Director wake and the spawn-skeleton constraint row <!-- completed: 2026-12-10T01:11 -->
- [x] Update the spawn prompt line in `assets/skills/cafleet-design-doc/create/create.md`, `assets/skills/cafleet-design-doc/execute/execute.md` and `.claude/skills/clean-docs/SKILL.md` <!-- completed: 2026-12-10T01:11 -->
- [x] Update `.claude/skills/skill-author/SKILL.md` Receiving row and Messaging paragraph to the recipient rule <!-- completed: 2026-12-10T01:11 -->
- [x] Update the three Director Basis cells' wake wording in `assets/skills/cafleet/reference/coding-agents.md` (probe data follows in Step 9) <!-- completed: 2026-12-10T01:11 -->
- [x] Confirm `grep -rn "cafleet msg" SPEC.md assets/skills docs/docs .claude` returns no line <!-- completed: 2026-12-10T01:11 -->

### Step 4: Preview literals (`src/runtime/preview.rs`)

- [x] Write the table-driven literal test and the ladder/`consumes_on_delivery`/fallback-insertion tests; confirm they fail <!-- completed: 2026-12-10T02:10 -->
- [x] Implement the constants, `header`, the new tails, `cue`/`minimal`, `fallback_preview_line` insertion and `Rung::consumes_on_delivery` <!-- completed: 2026-12-10T02:10 -->
- [x] Restrict `full`/`compact` to inline bodies in `select_rung` <!-- completed: 2026-12-10T02:10 -->
- [x] Re-derive the existing fit-boundary tests in `preview.rs` and `src/coding_agent/catalog.rs` from production functions <!-- completed: 2026-12-10T02:10 -->

### Step 5: Consuming stamp (`src/broker/runtime/inputs.rs`)

- [x] Write the `PreviewStamp` × prior-state table test and the `StampPending { stamp }` tests; confirm they fail <!-- completed: 2026-12-10T02:10 -->
- [x] Add `PreviewStamp`, extend `stamp_preview`, `stamp_director_preview` and `PreviewSettlement::StampPending` <!-- completed: 2026-12-10T02:10 -->

### Step 6: Member runner (`src/runtime/input.rs`)

- [x] Write the scenario tests for member `full` consumption, non-full rungs, uncertain first typing and the unverified run; confirm they fail <!-- completed: 2026-12-10T02:10 -->
- [x] Convert `DeliverySelection` to a named struct with `stamp` and update every `DeliveryChoice::Ready` site <!-- completed: 2026-12-10T02:10 -->
- [x] Set `stamp` from the selected rung in `select_delivery` and copy it onto `ComposerDelivery` <!-- completed: 2026-12-10T02:10 -->
- [x] Pass `ComposerDelivery.stamp` from `record_state(.., Accepted)` and `Notify` from `record_uncertain` and abandonment <!-- completed: 2026-12-10T02:10 -->
- [x] Update the fallback-literal tests to the new clause placement <!-- completed: 2026-12-10T02:10 -->

### Step 7: Director sweep (`src/runtime/service.rs`)

- [x] Write the scenario tests for Director `full`, `compact`, parked-confirmed `full` and park-consumed outcomes; confirm they fail <!-- completed: 2026-12-10T02:10 -->
- [x] Add `stamp` to `DirectorOutcome::Delivered`, `DirectorOutcome::Parked` and `DirectorPark` <!-- completed: 2026-12-10T02:10 -->
- [x] Stamp an immediate `Delivered`, map a late submission's `Confirmed` to `StampPending { stamp: park.stamp }`, and pass `Notify` on uncertain second typings and `abandon` <!-- completed: 2026-12-10T02:10 -->
- [x] Replace the hand-built preview format in `service.rs` tests (local `RESUME_CLAUSE`, `format!("[cafleet msg …")` helpers and prefix checks) with `preview.rs` production functions, and re-derive rung-boundary expectations <!-- completed: 2026-12-10T02:10 -->
- [x] Run `mise //:test`, `mise //:lint` and `mise //docs:build`; fix every failure <!-- completed: 2026-12-10T02:10 -->

### Step 8: Claude bare-editor recognition (`src/coding_agent/detector.rs`, `assets/profiles/claude.json`)

- [x] Capture the nine bare-editor screens on tmux and herdr in private scratch sessions (installed Claude Code; `auto` mode, `default` mode for `running-empty-default-mode`, and a foreground Bash call for the `running-tool-*` screens) <!-- completed: 2026-12-10T02:10 -->
- [x] Add the screens to `assets/profiles/claude.json` and cite them from `capabilities.director_delivery.fixture_ids`; confirm provenance validation passes <!-- completed: 2026-12-10T02:10 -->
- [x] Write the fixture-table detector test and rewrite the four placeholder-only tests to the new rule; confirm they fail <!-- completed: 2026-12-10T02:10 -->
- [x] Implement `claude_bare_editor_empty` and `claude_interrupt_hint`, and add the Claude alternative to `director_composer`'s `empty` expression <!-- completed: 2026-12-10T02:10 -->
- [x] Write the idle spaces-draft Director scenario test, record the outcome the comparison produces, and pin it <!-- completed: 2026-12-10T02:10 -->
- [x] State the pinned spaces-draft outcome in SPEC §6.9 Director delivery sweep <!-- completed: 2026-12-10T02:10 -->
- [x] Run `mise //:test` and `mise //:lint`; fix every failure <!-- completed: 2026-12-10T02:10 -->

### Step 9: Director delivery probe and eligibility records

- [x] Build and install the implementation build without disturbing the active fleet's installed runtime <!-- completed: 2026-12-10T03:50 -->
- [x] Run the probe for claude on tmux and herdr in one Director session per multiplexer, plus the spaces-draft trial on each <!-- completed: 2026-12-10T03:50 -->
- [x] Run the probe for codex on tmux and herdr <!-- completed: 2026-12-10T03:50 -->
- [x] Make the OpenCode Director locator read the footer, menu and bare-editor padding through relative styling, so the OpenCode 2.4 theme palette (gutter `118;153;254`, keys `255;255;255`) is recognized; state it in SPEC §6.9 and the site <!-- completed: 2026-12-10T05:45 -->
- [x] Make the Claude and Codex Director locators and the OpenCode placeholder read native styles relative to each other instead of fixed palette colours, pinned by a test that repaints every bundled Director screen in another palette; state it in SPEC §6.9 and the site <!-- completed: 2026-12-10T09:30 -->
- [x] Run the probe for opencode on tmux and herdr, plus the spaces-draft trial on each <!-- completed: 2026-12-10T05:45 -->
- [x] Record each run (build, native version, multiplexer version, geometry, message IDs, date) in `SPEC.md` § Role eligibility <!-- completed: 2026-12-10T03:50 -->
- [x] Update each backend's Director Basis cell in `assets/skills/cafleet/reference/coding-agents.md` with the new native version and check date <!-- completed: 2026-12-10T03:50 -->
- [x] Route any failing step, with its message IDs and observed failure, to the Director; hold the merge on any claude failure per [Merge gate](#director-delivery-probe), and apply SPEC §6.7 to codex and opencode failures <!-- completed: 2026-12-10T03:50 -->

### Step 10: Final validation

- [x] Re-run `mise //:test`, `mise //:lint` and `mise //docs:build` after the eligibility edits <!-- completed: 2026-12-10T03:50 -->
- [x] Verify the Overhead table against `preview.rs` output for message 57/15/16 <!-- completed: 2026-12-10T02:10 -->

---

## Changelog

| Date | Changes |
|------|---------|
| 2026-12-09 | Initial draft |
| 2026-12-09 | Review round 1: delivery-selection carrier, Director park stamp source, §6.5/§6.7 surfaces, skill-author, piped-cell rendering, test format reuse; accepted the submitted-but-unread loss window; claude bare-`❯` probe failure is a merge blocker |
| 2026-12-09 | Scope addition: Claude Director bare-editor recognition in this design (idle bare editor counts as empty, spaces-only drafts included; running-turn bare editor needs the footer's `esc to interrupt`), from a native measurement on Claude Code 2.1.332; new fixtures and detector tests; dropped the fresh-session probe recipe and separate-design dependency; any claude probe failure blocks merge |
| 2026-12-09 | Review round 3: bare match is `❯` + U+00A0; footer hint style measured and matched independently of the glyph; foreground tool-call state measured, with `running-tool-*` fixtures and detector cases; split a fused Surfaces row |
| 2026-12-10 | Scope addition from the Step 9 opencode probe: OpenCode 2.4.3 changed its default theme palette and the Director locator held every preview, so the locator reads the footer, menu and bare-editor padding through relative styling; a cursor-free spaces-only draft follows the Claude bare-editor outcome |
| 2026-12-10 | Scope addition after review: the Claude and Codex Director locators and the OpenCode placeholder also read styles relative to the other native parts, so a theme palette change no longer holds Director delivery |
| 2026-12-19 | Marked complete after reviewing PR #709 (`66943ed2`) and the Director delivery probe results recorded on 2026-12-10. The success criteria refer to the behavior at merge. [Design 0000264](../0000264-message-delivery/design-doc.md) later revised the notification format and delivery states. |
