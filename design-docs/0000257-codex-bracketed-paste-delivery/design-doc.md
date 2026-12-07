# Codex Bracketed-Paste Director Delivery

**Status**: Complete
**Progress**: 29/29 tasks complete
**Last Updated**: 2026-12-07

## Overview

Director delivery types every `[cafleet msg …]` preview into a Codex Director pane as a plain literal, which Codex's paste-burst heuristic can turn into a buffered tail whose Enter becomes a newline instead of a submission. This design adds a measured `literal_framing` to the bundled Director delivery capability and makes the Director sweep write Codex previews inside bracketed-paste markers, as one pane write, on tmux and herdr, while Claude and OpenCode Director delivery stay plain. The member runner, which already brackets Codex input whenever the child enables DEC mode 2004, gains a regression test and live verification only.

## Success Criteria

- [x] `capabilities.director_delivery` requires `literal_framing` (`plain` or `bracketed_paste`); the bundled Codex profile declares `bracketed_paste` with `plain_limit: null`, and the bundled Claude and OpenCode profiles declare `plain` with their existing limits.
- [x] The Director sweep writes a Codex preview as `ESC [200~` + preview line + `ESC [201~` in a single pane write on tmux and herdr, compares the unframed line before Enter, and still writes Claude and OpenCode previews plainly.
- [x] On tmux, a bracketed preview reaches the pane only through one `paste-buffer` process; a stop or failure while the tmux buffer is being built writes zero pane bytes and ends as a zero-byte outcome.
- [x] A Codex Director preview whose full rung exceeds 1024 bytes is typed as the full rung when it fits the live composer (for example on a 40×120 pane), instead of falling to the compact rung.
- [x] `mise //:test` and `mise //:lint` pass after every implementation step, including new tests for the schema, provenance, both multiplexer writers, the sweep framing selection and the member runner's bundled-Codex bracketed full rung.
- [x] Provenance validation passes with new Codex 0.172.0 Director fixtures on tmux and herdr, including a bracketed 4000-scalar pre-submit fixture and a bracketed post-submit fixture on each multiplexer.
- [x] The full SPEC §6.7 Director delivery probe and § Live acceptance checks pass for Codex 0.172.0 on tmux 3.8 and herdr 0.9.5 on the shipped build in isolated sessions, with no working turn interrupted, and SPEC § Role eligibility plus the skill's Codex Role eligibility row record it.
- [x] Live member verification on Codex 0.172.0 shows the runner sees mode 2004 on and brackets Codex input on both multiplexers (an over-1024-byte `member prompt` submits idle and working).
- [x] SPEC, the documentation site and the bundled `cafleet` skill references describe the profile-selected Director framing; no surface still states that Director delivery is plain-only.

---

## Background

| Path | Framing today | Source |
|---|---|---|
| Member runner previews, `member prompt`, `member exec` for Codex | Bracketed when the Codex plan declares `bracketed_paste` (it does) and the runner's parsed child screen shows mode 2004 on; plain otherwise | `src/runtime/input.rs` `select_delivery`; SPEC §6.9 Measured submission plans and settle intervals |
| Director delivery for every backend | Plain only, limited by `director_delivery.plain_limit` (Codex: 1024 bytes); tmux `send-keys -l` chunks, herdr one `pane send-text` | `src/runtime/service.rs` Director sweep `attempt`; SPEC §6.9 Director delivery sweep, §6.5 Backend operations |

The Director path is plain-only because a multiplexer capture cannot observe whether the Director's application enabled mode 2004. Evidence from the requesting Director session (Codex 0.172.0, herdr 0.9.5):

1. A plain herdr `pane send-text` write over 1024 bytes renders the first 1024 bytes as `[Pasted Content 1024 chars]` and leaves the tail in Codex's paste-burst buffer indefinitely; the next Enter is appended to that buffer as a newline instead of submitting (codex-rs `tui/src/bottom_pane/paste_burst.rs` `append_control_char_if_active`; `chat_composer.rs` Enter handling while `paste_burst.is_active()`).
2. Bracketed paste (`ESC [200~ … ESC [201~` passed raw through `herdr pane send-text`) of 3000 bytes, followed by Enter 1.5 s later, submitted 5/5.
3. Plain writes of 1000 and 1024 bytes submitted 40/40 idle and 10/10 while working; short previews submitted 20/20 during streaming.
4. The user reports occasional newline-instead-of-submit on Codex Director and member panes even for short previews; that root cause is not established. Bracketed framing is chosen because Codex handles a bracketed paste as one paste event and bypasses the paste-burst heuristic entirely.
5. A live fleet recorded `director delivery: message 1079 uncertain: literal_mismatch` for a ~700-byte preview.

The bundled Codex profile's composer evidence was measured on Codex 0.167.0/0.169.0/0.170.0 and herdr 0.9.2; its Director fixtures are Codex 0.169.0 plain captures.

---

## Specification

### Scope

| Area | Change |
|---|---|
| Director delivery, `codex` backend, tmux and herdr | Bracketed framing, unconditionally, selected by the profile |
| Director delivery, `claude` and `opencode` | Unchanged plain framing; profiles gain an explicit `literal_framing: "plain"` |
| Member runner (previews, `member prompt`, `member exec`) | No behavior change; a regression test and live verification on Codex 0.172.0 |
| Director wait, attempt deadline, Codex runner settle | Unchanged (1 s wait after the first complete comparison, 5 s attempt deadline, 1 s Codex literal settle) |
| CLI surface, flags, output, database schema | Unchanged; no opt-out switch |

Out of scope, recorded as follow-up investigations without a claimed fix: the root cause of newline-instead-of-submit for short previews on Codex member panes, and the root cause of the ~700-byte `literal_mismatch` (message 1079). Bracketed framing is the mitigation for the Director path, and the live probe re-run is its acceptance gate.

### Profile schema: `director_delivery.literal_framing`

`capabilities.director_delivery` gains one required field. The bundled Codex capability becomes:

```json
"director_delivery": {
  "coverage": "tested",
  "composer_locator": "codex_editor",
  "multiplexers": ["tmux", "herdr"],
  "rule_ids": ["codex-idle-composer", "codex-suggestion-composer", "codex-composer-text"],
  "literal_framing": "bracketed_paste",
  "plain_limit": null,
  "fixture_ids": ["codex-0.172.0-director-idle-empty-tmux-120-1", "…"]
}
```

| Field | Requirement |
|---|---|
| `literal_framing` | Required: `plain` or `bracketed_paste`. `bracketed_paste` requires native evidence on every listed multiplexer that a bracketed preview and the prompt plan's submit key submit through the 4000-scalar inline preview (§ Provenance for Director framing) |
| `plain_limit` | Required, as today. With `literal_framing: "bracketed_paste"` it must be `null`, because the Director path brackets unconditionally and no plain write exists to bound |

`RawDirectorDelivery` declares the field like its neighbours `plain_limit` and `composer_locator`:

```rust
#[serde(default, deserialize_with = "present")]
literal_framing: Option<LiteralFraming>,
```

so an absent key yields `None` (the custom rejection below) while an explicit `null` reaches `LiteralFraming`'s deserializer and fails there. `DirectorDelivery` gains `literal_framing: LiteralFraming` with accessor `pub(crate) fn literal_framing(&self) -> LiteralFraming`; `crate::coding_agent::catalog::LiteralFraming` is reused unchanged.

Catalog loading rejects:

| Condition | Rejection (exact string) |
|---|---|
| `director_delivery` without the `literal_framing` key | `director delivery for <backend> requires a measured literal_framing` |
| `literal_framing` of `null`, a boolean, a number, `""` or any string other than `plain` / `bracketed_paste` | serde's invalid-type / unknown-variant error, as for composer-plan `literal_framing` |
| `literal_framing: "bracketed_paste"` with a non-null `plain_limit` | `director delivery for <backend> with bracketed_paste framing requires a null plain_limit` |

### Provenance for Director framing

Provenance validation (`src/coding_agent/catalog.rs` `ProvenanceDirectorDelivery`) adds `literal_framing` and enforces, over the fixtures `director_delivery.fixture_ids` cites:

1. Every record `{"operation":"prompt","multiplexer":M,"kind":"framing","literal_framing":F}` has `F` equal to `director_delivery.literal_framing`.
2. For `bracketed_paste`, each listed multiplexer `M` has at least one cited fixture with a prompt `framing` record of `bracketed_paste` for `M`, and at least one cited fixture with a record `{"operation":"prompt","multiplexer":M,"kind":"post_submit"}`.
3. Unchanged: each listed multiplexer cites a prompt pre-submit fixture whose `expected_literal` length equals `plain_limit` (in its unit), or 4000 scalars when `plain_limit` is `null`.

A violation of rule 1 or 2 fails with `director delivery for <backend> requires a measured literal_framing`. Director fixtures carry no `plain_limit` record: rule 3 reads the `expected_literal` length.

### Director sweep framing

In `src/runtime/service.rs` (`attempt`), with `framing = pane.delivery.literal_framing()`:

1. **Rung selection.** Call `select_rung(&message, typings, live, framing, allowed)`, where `allowed` is `|literal| framing == LiteralFraming::BracketedPaste || pane.delivery.plain_literal_allowed(literal)`. With Codex's null limit every inline rung is allowed, so the live composer geometry alone selects the rung. `collapsed_paste` stays `null` for every bundled composer, so a bracketed literal's fit counts its fully wrapped rows (conservative).
2. **Encoding.** Encode the selected `line` with the prompt plan in plain form exactly as today (`plan.stages(&line, LiteralFraming::Plain)`); the multiplexer writer applies the paste markers. The plain-encoded literal is the *comparison literal*.
3. **Write.** Call the multiplexer writer with the comparison literal and `framing` (§ Multiplexer bracketed writes).
4. **Comparison, park, late submission and verification** all use the unframed comparison literal, unchanged. § Composer-text extraction already excludes paste markers from the compared chunks and accounts a complete Codex `[Pasted Content N chars]` for exactly `N` scalars.

**Mode 2004 reliance.** The Director path does not observe mode 2004; the design relies on Codex keeping bracketed paste enabled for the whole lifetime of its TUI. That reliance is established live in two places this design requires: § Member runner verification shows the runner's parsed screen with mode 2004 on for Codex 0.172.0, idle and working, on both multiplexers, and the Director fixtures of § Native evidence and fixtures show a single bracketed 4000-scalar write rendered as one `[Pasted Content 4000 chars]` placeholder on both multiplexers. What Codex does with the markers while mode 2004 is off is not measured: its input parser may still decode them as a paste, show them as text, or read `ESC` as an Escape key. The design makes no claim about that case.

### Multiplexer bracketed writes

`Multiplexer::type_literal_until` gains a framing parameter and returns a `LiteralWrite`:

```rust
fn type_literal_until(
    &self,
    pane: &str,
    literal: &str,
    framing: LiteralFraming,
    stopped: &dyn Fn() -> bool,
) -> Result<LiteralWrite, MultiplexerError>;

pub(crate) enum LiteralWrite {
    Complete,
    StoppedUnwritten, // stopped before any pane byte
    StoppedPartial,   // stopped after some pane bytes
}
```

The `#[cfg(test)] type_literal` helper passes `LiteralFraming::Plain`. `Plain` keeps today's behavior on both adapters, returning `Complete` or, on tmux after the first chunk, `StoppedPartial`.

| Adapter | `BracketedPaste` write |
|---|---|
| tmux | Build a named tmux buffer, then paste it in one process. The buffer content is `ESC [200~` + literal + `ESC [201~`, split into `LITERAL_CHUNK_CHARS` chunks with today's trailing-`;` escape. The first chunk is `tmux set-buffer -b <buffer> -- <chunk>`, which replaces any earlier content, and each further chunk is `tmux set-buffer -a -b <buffer> -- <chunk>`. Then `tmux paste-buffer -d -r -S -b <buffer> -t <pane>` writes the whole buffer, unchanged, into the pane and deletes it; `-S` is required because tmux 3.8 otherwise sanitizes control characters and would deliver each `ESC` as the visible text `^[`. The only control bytes in the buffer are the two markers' `ESC`s, because the canonical preview folds every C0/DEL control to a visible escape before encoding. `<buffer>` is `cafleet-director-<runner pid>`. Every process is an acknowledged run under the bounded adapter's deadline |
| herdr | One acknowledged `herdr pane send-text <pane> <ESC[200~ + literal + ESC[201~>`, the markers passed as raw bytes in the single text argument, as the live evidence used |

On tmux, `set-buffer` writes no pane bytes, so the buffer-building stages carry no partial-input state:

| Event | Action | Return → sweep outcome |
|---|---|---|
| `stopped()` before a `set-buffer` after the first, or before `paste-buffer` | Run `tmux delete-buffer -b <buffer>` | `Ok(StoppedUnwritten)` → `NotStarted` |
| A `set-buffer` process fails | Run `tmux delete-buffer -b <buffer>` | The error, not marked after-write → the existing zero-byte write failure (hold with capture-failure backoff) |
| `paste-buffer` fails before its process started | Run `tmux delete-buffer -b <buffer>` | The error, not marked after-write → zero-byte write failure |
| `paste-buffer` fails after its process started | — | The error marked after-write → `uncertain: write_failed`, stage `partial` |
| `paste-buffer` succeeds | — | `Ok(Complete)` |

A `delete-buffer` failure leaves the outcome unchanged: the leftover buffer holds only preview text in that tmux server, and the next attempt's first `set-buffer` replaces it. Because no pane write happens while the buffer is built, no paste close reserve, mandatory close stage or partial-marker state exists on either multiplexer. herdr writes in one process, so `stopped()` is not consulted once its write starts.

The sweep maps `StoppedUnwritten` to `DirectorOutcome::NotStarted`, which releases the reserved typing as for every zero-byte outcome, and `StoppedPartial` to `uncertain: runner_stopped`, as today's `Ok(false)`.

**Why not `paste-buffer -p`.** tmux's `-p` adds the markers only when the pane's application has enabled mode 2004, which would make tmux mode-aware but silently fall back to the plain write this design removes. The user chose unconditional bracketing on both multiplexers, so tmux pastes a buffer that already contains the markers; the single `paste-buffer` write still sends no standalone `ESC`.

**Escape safety.** Each marker reaches the pane in the same write as the literal, never as a separate key event. Whether Codex can still split a marker's `ESC` into an Escape key is checked live: the busy-turn probe step and the streaming check of § Live acceptance must show no interrupted turn and no Escape effect on either multiplexer.

### Member runner verification

The member runner already selects `bracketed_paste` for Codex whenever the child has enabled mode 2004 and plain otherwise; this design keeps that rule and adds no forced framing when mode 2004 is off. `bracketed_framing_is_selected_only_while_mode_2004_is_enabled` and `assert_immediate_limit_rejection` in `src/runtime/input.rs` already cover marker bytes with mode 2004 on/off and the over-limit refusal against configured profiles.

- **Unit test (the delta).** In `src/runtime/input.rs` `mod tests`, using the same `with_catalog_host` harness as those neighbours but the *bundled* catalog: a Codex child on a 40×120 screen with mode 2004 enabled receives a preview whose full rung is about 1100 bytes of ASCII. At 40 rows the bundled Codex text window is uncapped (`text_window.uncapped_from` is 21), so the roughly ten-row full rung fits. The test first asserts that `select_rung` with the live composer selects `full`, then asserts that the child bytes are `1b5b3230307e` + full-rung literal + `1b5b3230317e`, followed by the submit stage `0d`.
- **Live verification** on Codex 0.172.0, tmux and herdr: a `cafleet member prompt` of a 1500-byte single-line ASCII body to a Codex member submits (no refusal, the composer clears), once idle and once while working. Success proves the runner saw mode 2004 on. A refusal naming mode 2004 means it did not; the implementer then stops and escalates to the Director instead of changing the member path.

### Native evidence and fixtures

Capture on Codex 0.172.0 with tmux 3.8 and herdr 0.9.5, in isolated sessions only (`herdr --session <name>` and a dedicated tmux server via `tmux -L <name>`), never touching the user's live fleet 2 panes. Each capture is a Director pane at 120 columns (herdr 40 rows, tmux 39 rows, as the 0.169.0 Director series), written with the shipped writer of § Multiplexer bracketed writes. Verify the version from actual `codex --version` output in a pane of the capturing multiplexer server before each capture series (SPEC §6.9 Bundled profiles and native screen fixtures).

New Director fixtures per multiplexer `<mux>` (`tmux`, `herdr`), named `codex-0.172.0-director-<case>-<mux>-120-1`. Every record carries `"operation": "prompt"` and `"multiplexer": "<mux>"`:

| Case | Screen | `composer_evidence` | Rule `fixture_ids` it joins |
|---|---|---|---|
| `idle-empty` | Idle Director, empty composer | none | The empty-composer rule the screen matches (`codex-idle-composer` or `codex-suggestion-composer`) |
| `busy` | Working Director, empty composer | none | As `idle-empty` |
| `one` | Bracketed one-row literal typed, before Enter | `{"kind":"unsubmitted_literal","expected_literal":{"repeat":"a","count":31,"prefix":"Reply OK. "}}` | `codex-composer-text` |
| `wrap` | Bracketed wrapped literal, before Enter | `{"kind":"unsubmitted_literal","expected_literal":{"repeat":"a","count":200,"prefix":"Reply OK. "}}` | `codex-composer-text` |
| `paste-4000` | Bracketed 4000-scalar literal, rendered as `[Pasted Content 4000 chars]`, before Enter | `{"kind":"unsubmitted_literal","expected_literal":{"repeat":"a","count":4000,"prefix":""}}` | `codex-composer-text` |
| `paste-4000-post-submit` | The same after the 1 s wait and Enter: verified empty composer | `{"kind":"framing","literal_framing":"bracketed_paste"}`, `{"kind":"post_submit"}` | The empty-composer rule the screen matches |

Each record must be established by its native capture. Citation changes in `assets/profiles/codex.json`:

1. `director_delivery.fixture_ids` is replaced entirely by the twelve 0.172.0 screens above; it cites no 0.169.0 screen, because those were plain writes.
2. Each new screen joins the rule `fixture_ids` named in the table.
3. The four `codex-0.169.0-director-plain-1024-*` screens evidence only the removed 1024-byte Director limit: remove them from `codex-composer-text` `fixture_ids` and delete the screens (no test cites them).
4. The 0.169.0 `idle-empty`, `busy`, `one` and `wrap` Director screens stay, still cited by `codex-suggestion-composer` and `codex-composer-text` as rule evidence.

The member composer plans keep their existing fixtures unless the member verification step shows a change.

### Live acceptance

Run on the shipped build installed through `mise //:install`, in isolated sessions, for Codex 0.172.0 on tmux 3.8 and herdr 0.9.5, at 120×38 or larger (record the geometry):

1. The full SPEC §6.7 Director delivery probe (idle, busy, draft hold, interaction hold, burst, long preview, settle race). The long-preview step reads unchanged under a null limit: its longer body exceeds the available rows, so it arrives as compact.
2. **Full above 1024 bytes.** On a 40×120 pane, a body whose full rung is about 1100 bytes arrives as the full rung.
3. **Streaming.** 20 short previews to a streaming Director; each submits with `notified_at` stamped and no newline left in the composer.
4. **No Escape effect.** During steps 1 (busy) and 3, the Director's working turn is never interrupted and no Escape effect (cancelled turn, closed popup, cleared draft) appears.

If any check fails, re-run it once with the Director wait (`DIRECTOR_RENDER_SETTLE`) raised to 1.5 s in a local build to diagnose, then stop and escalate to the Director with both results. The Director decides between adopting 1.5 s (the constant and the SPEC §6.9 Director delivery sweep `Attempt` row, which apply to every Director backend), removing the failed multiplexer per SPEC §6.7 Pane delivery requirement, or reverting Codex to `plain` with its 1024-byte limit.

### Documentation

| Owner | Update |
|---|---|
| `SPEC.md` §2 | Director delivery sends no Escape keypress; a Director profile declaring `bracketed_paste` writes the paste markers within the same pane write as the literal |
| `SPEC.md` §6.5 Backend operations, `Director literal write` row | Plain: tmux `send-keys -l` chunks, herdr `send-text <literal>`; bracketed: tmux `set-buffer`/`set-buffer -a` chunks plus one `paste-buffer -d -r -S` (`-S` keeps the marker `ESC` bytes unsanitized), herdr one `send-text` with embedded markers |
| `SPEC.md` §6.5 Push notifications | Replace "Director delivery is profile delivery with a plain literal only, never delivery fallback or bracketed paste" (paragraph 1) and "The Director uses plain framing with its own profile limit" (paragraph 4) with the profile-selected framing; the Director limit applies only to plain framing |
| `SPEC.md` §6.7 Role eligibility | Codex `pane delivery` row: build, Codex 0.172.0, tmux 3.8, herdr 0.9.5, geometry, message IDs, check date |
| `SPEC.md` §6.9 Director delivery capability | `literal_framing` field; null `plain_limit` with bracketed framing; the new rejection rows; the `fixture_ids` row's maximum-length fixture "at `plain_limit`, or 4000 scalars when `plain_limit` is `null`"; provenance rules 1–2 |
| `SPEC.md` §6.9 Director delivery sweep | `Attempt` row: "write the literal with the profile's framing" instead of "write the plain literal"; **Literal**: profile-selected framing, unframed comparison literal, mode 2004 reliance; **Writes**: the buffer-building zero-byte rows and the paste row; **Stop and deadlines**: stop checks before each buffer chunk and before the paste, the buffer stages being zero-byte; replace "herdr `pane send-text` takes literal text with no paste option" with the marker-in-argument write |
| `SPEC.md` §6.9 Bundled profiles | Codex native evidence version for the Director fixture series |
| `docs/docs/concepts/coding-agents.md` | Director delivery typing uses the backend's measured framing (bracketed paste for Codex) |
| `assets/skills/cafleet/reference/cli.md` | Director previews section: framing per Director profile instead of "plain literal with no Escape and no bracketed paste"; the Director's limit applies only to plain framing |
| `assets/skills/cafleet/reference/coding-agents.md` | Codex Role eligibility `pane delivery` versions and date |
| `docs/docs/contributing.md` | Director delivery probe: a `bracketed_paste` Director profile also records the paste-fixture evidence and the no-Escape-effect observation |

---

## Implementation

> Task format: `- [x] Done task <!-- completed: 2026-02-13T14:30 -->`
> When completing a task, check the box and record the timestamp in the same edit.

Every step ends with `mise //:test` and `mise //:lint` passing. The bundled Codex profile keeps `literal_framing: "plain"` with its 1024-byte limit until Step 6; tests of bracketed Codex Director behavior before then use a configured test catalog.

### Step 1: Specification and documentation

- [x] Update `SPEC.md` §2, §6.5 Backend operations, §6.5 Push notifications, §6.9 Director delivery capability and §6.9 Director delivery sweep (`Attempt` row, Literal, Writes, Stop and deadlines, herdr paragraph) per § Documentation <!-- completed: 2026-12-07T08:16 -->
- [x] Update `docs/docs/concepts/coding-agents.md`, `docs/docs/contributing.md` and `assets/skills/cafleet/reference/cli.md` per § Documentation <!-- completed: 2026-12-07T08:16 -->
- [x] Run `mise //docs:build` and confirm it passes <!-- completed: 2026-12-07T08:16 -->

### Step 2: Profile schema and catalog validation

- [x] Add `literal_framing` (with `#[serde(default, deserialize_with = "present")]`) to `RawDirectorDelivery`, plus the `DirectorDelivery` field, accessor and the two new rejection strings in `src/coding_agent/catalog.rs` <!-- completed: 2026-12-07T08:26 -->
- [x] Add `literal_framing` to `ProvenanceDirectorDelivery` and enforce provenance rules 1 and 2 <!-- completed: 2026-12-07T08:26 -->
- [x] Add `"literal_framing": "plain"` to the `director_delivery` objects of every bundled profile in `assets/profiles/`, Codex included as an interim value with its 1024-byte limit unchanged <!-- completed: 2026-12-07T08:26 -->
- [x] Table-driven tests in `catalog.rs` `mod tests::director_delivery`: missing key, `null` and other invalid values, bracketed with non-null limit, accepted plain/bracketed combinations, framing-record mismatch, missing bracketed framing record, missing bracketed `post_submit` record <!-- completed: 2026-12-07T08:26 -->
- [x] Run `mise //:test` and `mise //:lint` <!-- completed: 2026-12-07T08:26 -->

### Step 3: Multiplexer bracketed writers

- [x] Change `Multiplexer::type_literal_until` to take `LiteralFraming` and return `LiteralWrite`; update the `#[cfg(test)] type_literal` helper and every implementation <!-- completed: 2026-12-07T08:33 -->
- [x] Implement the tmux buffer-building write (`set-buffer`, `set-buffer -a`, `paste-buffer -d -r -S`, `delete-buffer` on zero-byte exits) in `src/multiplexer/tmux.rs` <!-- completed: 2026-12-07T08:33 -->
- [x] Implement the herdr single `send-text` with embedded markers in `src/multiplexer/herdr.rs` <!-- completed: 2026-12-07T08:33 -->
- [x] Teach the test multiplexer emulation in `src/runtime/service.rs` `test_support` the `set-buffer`, `set-buffer -a`, `paste-buffer` and `delete-buffer` argv forms, delivering the pasted bytes to the emulated pane <!-- completed: 2026-12-07T08:33 -->
- [x] Table-driven tests in `tmux.rs`: exact argv sequence for a bracketed write, including chunk splitting, the trailing-`;` escape and the final `tmux paste-buffer -d -r -S -b <buffer> -t <pane>`; stop before a later chunk and before the paste returns `StoppedUnwritten` after `delete-buffer`; a `set-buffer` failure is not after-write; a started `paste-buffer` failure is after-write <!-- completed: 2026-12-07T08:33 -->
- [x] Tests in `herdr.rs`: exact single argv with both markers; plain argv unchanged <!-- completed: 2026-12-07T08:33 -->
- [x] Run `mise //:test` and `mise //:lint` <!-- completed: 2026-12-07T08:36 -->

### Step 4: Director sweep framing

- [x] In `src/runtime/service.rs` `attempt`, select the rung with the profile framing and the bracketed-aware `allowed` predicate, write with the framing, and keep the unframed comparison literal for comparison, park and verification <!-- completed: 2026-12-07T08:36 -->
- [x] Map `LiteralWrite::StoppedUnwritten` to `NotStarted` and `LiteralWrite::StoppedPartial` to `uncertain: runner_stopped` <!-- completed: 2026-12-07T08:36 -->
- [x] Sweep tests through the scenario harness with a configured catalog whose Codex `director_delivery` is `bracketed_paste` / null limit: a 40×120 Codex Director preview above 1024 bytes takes the full rung and reaches the pane bracketed; a screen rendering `[Pasted Content N chars]` with the right count submits; a stop during buffer building writes no pane bytes and releases the typing. With the bundled catalog: a Claude Director preview stays plain and limited <!-- completed: 2026-12-07T08:36 -->
- [x] Run `mise //:test` and `mise //:lint` <!-- completed: 2026-12-07T08:36 -->

### Step 5: Member runner regression test

- [x] Add the bundled-Codex full-rung bracketed test in `src/runtime/input.rs` per § Member runner verification <!-- completed: 2026-12-07T08:42 -->
- [x] Run `mise //:test` and `mise //:lint` <!-- completed: 2026-12-07T08:42 -->

### Step 6: Native evidence on Codex 0.172.0

- [x] Install the build with `mise //:install` and start isolated herdr (`herdr --session <name>`) and tmux (`tmux -L <name>`) sessions; verify `codex --version` reports 0.172.0 in each <!-- completed: 2026-12-07T08:58 -->
- [x] Run the live member verification of § Member runner verification on both multiplexers; escalate to the Director if `member prompt` is refused for mode 2004 <!-- completed: 2026-12-07T08:58 -->
- [x] Capture the twelve Director fixtures of § Native evidence and fixtures and add them to `assets/profiles/codex.json` with their records and rule citations <!-- completed: 2026-12-07T08:58 -->
- [x] Switch the Codex `director_delivery` to `literal_framing: "bracketed_paste"`, `plain_limit: null` and the new `fixture_ids`; remove the `codex-0.169.0-director-plain-1024-*` citations from `codex-composer-text` and delete those four screens <!-- completed: 2026-12-07T08:58 -->
- [x] Update SPEC §6.9 Bundled profiles evidence text for the Codex Director capture series; run `mise //:test` and `mise //:lint` <!-- completed: 2026-12-07T08:58 -->

### Step 7: Live acceptance and eligibility

- [x] Run the four checks of § Live acceptance on tmux and herdr; on a persisting failure follow its escalation rule <!-- completed: 2026-12-07T13:27 -->
- [x] Record the results in `SPEC.md` § Role eligibility (Codex `pane delivery`) and the Codex Role eligibility row of `assets/skills/cafleet/reference/coding-agents.md` <!-- completed: 2026-12-07T13:27 -->
- [x] Record the two follow-up investigations (member short-preview newline, message 1079 `literal_mismatch`) in the hand-off to the Director <!-- completed: 2026-12-07T13:27 -->

---

## Changelog

| Date | Changes |
|------|---------|
| 2026-12-07 | Initial draft |
| 2026-12-07 | Review round 1: tmux buffer-and-paste write, serde attribute, mode 2004 reliance, fixture records and citations, step ordering, live-acceptance escalation, documentation gaps |
