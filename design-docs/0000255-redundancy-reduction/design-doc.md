# Reduce duplicate maintenance in CAFleet

**Status**: In Progress
**Progress**: 12/12 tasks complete
**Last Updated**: 2026-12-02

## Overview

Give each reviewed detector expectation, executable database schema and repeated maintenance instruction one owner. Simplify the native capture registry and two runtime test setups, and reduce delivery-stage construction to the paths the shipped selector can reach.

## Success Criteria

- [x] Every regression case and independent assertion from the two Claude classification tables has a named surviving check. Replaying the original bundled data succeeds, a deliberately wrong expected key fails at the original path, and the recorder fills only missing expectations.
- [x] Each reader journey in the prose ownership table reaches the same command, decision, evidence and recovery action. The site builds, its affected links resolve, and deployed agent instructions work from the installed skill tree alone.
- [x] The executable DDL comes from SPEC §8. Its SQL body, schema records and application ID match the baseline, and malformed extraction boundaries fail the build with a diagnostic identifying the schema source.
- [x] The capture cases produce the same ordered records and command bytes. Park/shutdown and late-render scenarios preserve their distinct stimuli and outcomes. Planned and fallback delivery produce the baseline method, reason and byte sequence.
- [x] The required Rust tests, lint and site build pass. The final diff is within the paths and edits below and reports actual net lines and bytes by package, separately from this design record.

---

## Background

The audit inspected revision `83de971cbd38a7adfd8fdddc8ea5628ccce3993e`. It counted 130,391 lines under `src/`, including approximately 78,267 lines from inline test-module headers to file ends. The profile files contained 654 captured screens and 4,363,757 bytes. Living prose occupied 7,097 lines, bundled skills 2,024 and project-local skills 916. These counts motivate removing duplicate maintenance while keeping the independent evidence behind the tests. All estimates below are prospective. Design 0000254 supplies the runtime baseline.

---

## Specification

### Recorded observations and regression coverage

In `src/coding_agent/catalog.rs`, the two `CLASSIFICATION` arrays feed `bundled_claude_auto_fixtures_produce_their_primary_observation` and `each_2_1_312_fixture_classifies_with_its_rule_and_evidence`. All 46 kind/rule pairs and all 43 kind/rule/operation/choice tuples match their captured screen's `expected_observation.observe`. The existing `embedded_files` guard calls `ProfileCatalog::from_bundled_files` on the checked-in texts and compares the production detector's entire result, including ordinary observation, Director observation, composer text and answers. Keep this as the independent classification oracle.

| Current check | Surviving check |
|---|---|
| Two copies of expected classification fields | Delete duplicate tuples after mapping every old ID to the checked-in screen and its required regression owner. Preserve otherwise unreferenced required IDs in compact case lists that actually drive detector replay. A dynamic loop over whatever screens happen to remain cannot detect a deleted required case. |
| Auto fixtures supply run version 2.1.302 | Replay all 46 original IDs with `CLAUDE_VERSION`. For each result, compare its serialized kind and rule ID directly with that screen's checked-in `expected_observation.observe.kind` and `.rule_id`. Assert the raw native version equals the supplied run version even when the capture version differs. |
| 2.1.312 cases expose raw evidence and classification invariants | Replay all 43 original IDs with `VERSION_312`. Compare each result's serialized kind, rule ID and raw rule ID with the recorded kind and rule ID, and require complete match evidence. For every recorded interaction, compare raw operation and choices with the recorded values, require one raw operation row for a present operation (null otherwise), a fingerprint and false `verified_noninteraction`. Require true `verified_noninteraction` for the remaining cases. |
| Regenerate every screen, then replay the generated expectations | Use the existing two-screen synthetic `NativeFixtureCatalog`. Fill one missing expectation, verify its detector-derived value and check that a distinguishable pre-existing expectation survives verbatim. Feed valid results to the guard, then exercise the existing negative control for a deliberately differing field and its first-key diagnostic. |

Keep the per-answer citation test. Each answer needs a cited complete request and every such frame must carry its answer rule. Preserve the independent frame mutations, primary/alternate and cursor-free comparisons, actual answer bytes and interaction lifecycle cases. This tranche leaves their replay paths intact. The table removal is estimated at 325–405 Rust lines. Time the targeted recorder test before and after on the same build profile and report the result separately from line savings.

### Living prose and skill ownership

Apply these edits in the repository's documentation-first order. Preserve the deployed URLs already used for working destinations unless the replacement is verified. Total planning allowance is 129–193 unique lines across the low-risk prose and skill packages. It counts the model-refresh edit once. The skill portion is estimated at 3.7–5.1 kB of source across different readers.

| Edit surface | Owner and verification journey |
|---|---|
| `.claude/rules/documentation-maintenance.md` | Combine audience, owner and update trigger in one table. Keep the fact-class map, order of edits, user-path exceptions, one form-selection rule (including comparisons across both axes and ordered precedence), rendering checks and backend template. Walk a CLI change, a docs-only change and a backend addition through the rule. Check the existing overlay/template anchors, quoted-error and rendered-pipe guidance. |
| `docs/docs/contributing.md` | Keep the Director probe setup, isolated short database path, explicit URL, separate sender, literal IDs/timestamps and evidence-recording action. Link directly to SPEC's pane-delivery requirement for the seven cases and their failure disposition. Follow the link for an unreproducible dialog and a failed multiplexer. Keep separate release gates and diagnostic lookup. Change the schema source in the project map. |
| `CLAUDE.md`, `.claude/rules/commands.md` and contributor entry points | Give validation and argument forwarding to the command rule, test placement to the code-quality rule, and denied-command routing to the installed member role. Preserve primary commands at contributor entry, `mise tasks --all`, both separators for harness flags, active-fleet asset guidance, literal IDs, one-command/file-writer rules and the `#bash-tool` prompt anchor. |
| `README.md` and `.claude/skills/update-readme/SKILL.md` | Direct users to the release assets for platform selection and to site navigation for sections. Retain Homebrew and standalone archive install/extract/setup steps, the archive naming pattern, first-fleet entry, site landing page, SPEC and license. Walk both installation routes. Match the README sync trigger to these destinations. |
| `docs/docs/concepts/coding-agents.md` | Preserve `#launch-modes`, default-class differences and the manual-decision example. Route exact choices/defaults to installed `cafleet member create --help` and class mapping to SPEC's launch policy and capability registry. Trace a user from installed help to the configuration example. |
| `.claude/skills/cafleet-model-list-refresh/SKILL.md` | Keep one source/purpose table and one shared class, ordering, price and approval procedure. Retain Claude context suffix rules, Codex availability, Console name/ID joins and deprecation dates, Go chat-only filtering, price errors/multipliers and shared-ID ordering. Walk a changed rank and a missing price through approval and atomic failure. Preserve the shipped catalog values, sources and refresh date. |
| `.claude/skills/clean-docs/SKILL.md` | Consolidate the repeated model-resolution prose, team diagram, residue classification recap and repeated judgment guards at their existing procedure, invariant, exemption and P4 owners. Keep whole-file partitioning, mixed-case precedence, ambiguous KEEP with reason, cross-reference/qualifier checks, prompt fidelity, test comment limits, backend neutrality and correct defaults. Trace both roles through independent review, authorization, application and verification with the same artifact, messages and write authority. Preserve exact spawn constraints, scan commands and verdict semantics. |
| `assets/skills/cafleet/roles/director.md` and `assets/skills/cafleet/reference/cli.md` | Give delete/list/capture invocations and outputs to the CLI reference. Keep busy-delete inspection/retry, root fleet deletion, deeper capture and evidence of completion in the Director role. Route launch mode classes and effort lists to the installed backend overlay. Keep validation timing, exit class and error forms in CLI. Check inbound role anchors and walk a mixed-backend spawn, busy deletion and deeper capture offline from a temporary installation. |

### Executable schema from SPEC

The complete SQL in `SPEC.md` §8 and the body of `SCHEMA_SQL` in `src/db.rs` have 169 lines and 9,702 bytes after trimming boundary whitespace. Each produces application ID 1128351289 and identical 23 `sqlite_master` records on fresh in-memory connections. Keep §8's SQL directly copyable. The existing heading `## 8. Database schema` and caption `Exact schema DDL:` identify the fence, so the SPEC text itself can stay byte-identical.

In `build.rs`, read `SPEC.md` from `CARGO_MANIFEST_DIR` and require exactly one matching section heading in Markdown prose. Treat headings inside backtick- or tilde-fenced examples as literal code. End the section at the next level-two ATX heading in prose, with a space, tab or end of line after `##` and up to three leading spaces. Require the exact caption once and the existing `Column semantics:` label once after it. Between these markers, require a blank line and exact SQL opening fence after the caption, a nonempty SQL body, and one exact closing fence followed only by blank lines. Spaces and tabs count as blank around both ends. Preserve the body's SQL bytes and internal newlines. Fail on missing, duplicate, nested or incomplete delimiters and on a raw level-two ATX heading inside the SQL. Extract only from the bounded region so later prose and fenced examples remain independent. Identify `SPEC.md` §8 in failures, propagate I/O errors, and write the extracted SQL to `OUT_DIR/schema.sql`. Add `cargo:rerun-if-changed=SPEC.md` alongside the asset trigger. `SCHEMA_SQL` uses `include_str!(concat!(env!("OUT_DIR"), "/schema.sql"))`. Keep the existing `execute_batch` call and transaction boundaries. Update `.claude/rules/code-quality.md` to direct schema authors to §8.

In a temporary build checkout compare the baseline literal and generated body byte-for-byte after removing only boundary whitespace. On independent fresh connections compare `PRAGMA application_id` and all rows of `SELECT type, name, tbl_name, rootpage, sql FROM sqlite_master ORDER BY type, name`. Retain fresh and concurrent initialization, same-version reopening, foreign/older-version rejection, rejected database/WAL/SHM bytes, connection settings and rollback checks. In separate builds remove, double and truncate the marked region, insert an early closing fence with a valid fenced example in later prose, and insert a tab-separated level-two heading inside the SQL. Verify that later examples alone preserve the generated bytes. Restore the source and verify successful regeneration on incremental build. The build uses ordinary Cargo inputs and adds no runtime SPEC read, schema migration or dependency. Estimated net reduction is 140–155 lines.

### Capture and runtime simplifications

| Owner | Change and acceptance |
|---|---|
| `src/runtime/observation.rs` native capture driver | Replace the first 23 repeated `ApprovedCase` literals with typed constructors using reviewed defaults. Keep each exceptional value visible and retain `validate`, `select`, the ignored `native_capture_prepare_start_driver`, generic exporter and subprocess fixtures. Before and after, materialize the same ordered registry with a temporary probe. Compare every field, including actual database/socket names, stage/prefix byte sequences, dimensions, baseline, decision, empty and absent values, config, nudge and file probes. Compare derived executable, argv, environment and paths using the same base paths. Exercise valid selection and rejected binding changes offline. Estimated 165–245 lines. |
| `src/runtime/service.rs` Director shutdown tests | Share run/message creation, pause channels, clock, clipped fake pane and worker construction among `stop_between_passes`, the committed-park-after-deadline and failed-second-stamp tests, and `stop_during_park_storage_wait`. Supply scenario hooks where the worker installs them. Keep trigger creation/removal, lock acquisition/release, pause timing, join deadline, diagnostics and successor sweep in their scenarios. Assert exact typed bytes, submit count, typing count, park deadline and notification state for first/second typing, blocked read/settlement, late committed write and failed stamp. Estimated 35–65 lines. |
| `src/runtime/input.rs` pre-submit tests | Run the unreadable-then-rendered and clipped-then-revealed paths as two named rows. Preserve their original initial frame bytes, half-window wait, complete echo, accepted receipt, absent stop cause and exact written bytes. Keep the permanent unreadable, clipped and literal-mismatch rows with their distinct stop causes and zero submit. Estimated 12–18 lines. |
| `src/runtime/input.rs::InputCoordinator::select_delivery` | A present plan selects `Profile` when eligible, returns `NoFit("composer_too_small")` at a geometry hold, and otherwise returns `Waiting`. In the eligible branch use the literal and submit bytes from `plan.stages`; remove the impossible Escape/substituted-Enter path and redundant method comparisons. An absent plan still selects `Fallback` with `submission_plan_unavailable` and `fallback_stages` emits Escape, prefix plus literal, then Enter. Verify plain and bracketed planned frames, preview dismissal clause, size limits, geometry failures and busy screens. Preserve pre-write checks, owner/lock transitions and partial-write settlement. Estimated 10–16 lines, counted once. |

### Deferred decisions

These estimates describe alternatives on the same baseline. Each future proposal needs its own acceptance decision.

| Decision | Measured opportunity and condition |
|---|---|
| Change §9.2 terminal vector encoding | 77 of 88 vectors share three explicit assertions. A true-only opt-in saved 154 lines/4,004 bytes gross (120–140 lines net estimated). Require complete expansion parity including absent keys, reject conflicting keys, run all production-model vectors and decide independent decoder compatibility. |
| Change the native profile corpus or release projection | Ten exact duplicate payloads account for 893 lines/26,271 bytes. Equal pixels can support distinct capture provenance. Interning 175 unique expectations among 654 screens saved 15,027 lines/456,453 bytes gross. Compare every expanded value and citation. Projecting only the runtime fields could omit about 4.24 MB of embedded source payload, with zero source JSON lines saved. Measure the executable and load cost and decide the packaging contract separately. |
| Retire capture preparation | About 3,100–3,210 test-tooling lines at the cost of reproducible native preparation and capture for reviewed cases. Requires a replacement maintainer procedure. This alternative includes the registry compacted above. |
| Reduce preview forms or retire automatic fallback | The current selector has five forms. Removing compact excerpts or using cue/minimal only trades inline context for shorter wakes. Retiring Escape-first fallback requires a zero-byte hold and manual continuation for a missing plan. Net line savings were unmeasured. Preserve broker contents, poll, stamps, two typings and late recovery in any future comparison. |
| Change the clean-docs scan or verdict workflow | The exclusion-only residue scan found 13 hits across the checkout against zero for a positive README slice. A further 25–39 lines might be removed after testing disjoint positive slices and replaying reviewer-final, pending, rejected and outstanding P4 rows together. Full retirement removes 603 lines/35,984 bytes and loses the staged independent workflow. Residue-only removes 155 lines/8,426 bytes of branch body before integration. |
| Split or narrow agent references | Moving catalogs could spare a whole-section OpenCode member 12,381 bytes per read, with near-zero repository savings. A branch-specific clean-docs reader could skip roughly 8–10 kB when loading complete files. Narrow doctor output lookup could save 28–34 lines, and shortlisting the 116 OpenCode catalog rows trades offline model selection for up to 116 minus retained rows. Measure each reader and retain provider-specific prices and ordering. |
| Change user or reimplementer documentation | A shorter manual tutorial offers 10–18 lines, or retirement 80–95 at the cost of the copy-and-run journey. Giving matcher literals to shipped profiles would change the standalone SPEC contract. A portable-whitespace notation in SPEC could save about 5.1 kB gross if exact expansion and rendering are verified. |
| Adjacent code changes | Carrying the initial delivery selection (14–23 lines) and sharing unstarted composer construction (12–27) need separate owner/reselection/lock evidence. Installer and native extension simplification (12–20) needs installed error-path verification. Permission fixture/poll setup (30–45) and delegation/test-only declarations (18–23) remain independent candidates. Recalculate overlapping runtime edits against the resulting code. |

### Tracked diff and accounting

The implementation touches only the living prose paths named in the ownership table, the schema ownership rule, `build.rs`, `src/db.rs`, `src/coding_agent/catalog.rs`, `src/runtime/observation.rs`, `src/runtime/service.rs`, `src/runtime/input.rs` and this design record. SPEC supplies an existing build input. Preserve its bytes, the profile JSON, extension and preset bytes, backend overlay data, historical designs and release configuration. Keep one-off comparison probes, generated outputs and baseline measurements outside tracked paths.

Record the implementation base commit. Use `git diff --name-only <base> <result>` to verify the boundary and `git diff --numstat <base> <result>` for added/deleted lines. Compute UTF-8 byte deltas from the same revisions' Git blobs. Attribute a shared file's changed hunks to one package each, report additions as well as deletions, and reconcile the sums to the overall tracked diff with the new design record reported separately. Measure elapsed test time separately. Evidence parity and reduced duplicate ownership determine acceptance; the estimates are planning ranges.

---

## Implementation

> Task format: `- [x] Done task <!-- completed: 2026-02-13T14:30 -->`
> When completing a task, check the box and record the timestamp in the same edit.

### Step 1: Record baselines and consolidate guidance


- [x] Record the base revision, schema comparison data, Claude ID/assertion mapping, recorder-test timing and ordered capture registry with derived commands. <!-- completed: 2026-12-02T10:27 -->
- [x] Confirm the SPEC owners, update the affected site pages and README, then consolidate the specified skill passages and project rules in documentation-first order. <!-- completed: 2026-12-02T10:31 -->
- [x] After editing the bundled skills, run `mise //:build` and invoke the resulting candidate binary's `setup` with all installation roots isolated in a temporary directory. Compare the affected installed skill files byte-for-byte with their edited sources, then walk the offline agent decisions from those copies. Walk the remaining reader journeys and inspect rendered destinations and affected table cells. <!-- completed: 2026-12-02T10:36 -->

### Step 2: Transfer the test oracle

- [x] Replace the classification tuples with their mapped checks and retain each required case and supplied-version invariant. <!-- completed: 2026-12-02T10:36 -->
- [x] Replace full-corpus expectation regeneration with the mixed two-screen recorder check and run positive corpus replay, negative key diagnostics, answer witnesses and mutation tests. Record the targeted timing. <!-- completed: 2026-12-02T10:36 -->

### Step 3: Compile the normative SQL

- [x] Implement §8 extraction and its rebuild trigger in the existing build script, then include its generated SQL at the current database initialization entry point. <!-- completed: 2026-12-02T11:18 -->
- [x] Compare SQL bytes and fresh schema records, exercise malformed boundaries and incremental recovery, and run the initialization and compatibility cases. <!-- completed: 2026-12-02T11:18 -->

### Step 4: Simplify the selected fixtures and selector

- [x] Replace the repeated capture literals, compare the before/after registry and derived commands, and exercise positive and negative bindings. <!-- completed: 2026-12-02T10:43 -->
- [x] Factor the park-shutdown setup and table-drive the transient pre-submit screens, then exercise every distinct shutdown, recovery and permanent-stop outcome. <!-- completed: 2026-12-02T10:43 -->
- [x] Remove unreachable mixed staging and check the production selector's method, reason, byte ordering and refusal outcomes through the existing input harness. <!-- completed: 2026-12-02T10:47 -->

### Step 5: Verify the complete change

- [x] Run `mise //:test`, `mise //:lint` and `mise //docs:build` on the resulting checkout. Record actual results and the role-walkthrough evidence. <!-- completed: 2026-12-02T11:18 -->
- [x] Audit the tracked diff and report the measured package deltas, separate design record and recorder timing against the recorded baseline. <!-- completed: 2026-12-02T11:19 -->

### Verification record

Compare the implementation with base `83de971cbd38a7adfd8fdddc8ea5628ccce3993e`. The deltas below exclude this design record and count schema ownership prose in the guidance package.

| Package | Insertions | Deletions | Net lines | Net bytes |
|---|---:|---:|---:|---:|
| Guidance and schema ownership prose | 69 | 382 | −313 | −17,100 |
| Claude classification and recorder tests | 150 | 448 | −298 | −8,758 |
| Schema build and database initialization | 130 | 173 | −43 | −4,738 |
| Runtime test fixtures | 283 | 630 | −347 | −13,251 |
| Production delivery selector | 73 | 98 | −25 | −1,337 |
| Total implementation | 705 | 1,731 | −1,026 | −45,184 |

The final Linux suite passed 1,579 tests with 0 failures and 11 ignored. Clippy, rustfmt, the release build and the eight-page site build passed. The candidate initialized an isolated SQLite database and installed all 17 skill files byte-for-byte. The rendered site and independent offline walkthroughs reached the probe, recovery, launch-policy and skill decisions. All 89 Claude replay cases retained their version-specific assertions. The single recorder test took 7.13 seconds before and 0.06 seconds after on the same test profile, excluding compilation.

The generated 169-line DDL matched the previous literal after trimming boundary whitespace, including all 23 SQLite schema records and application ID 1128351289. All 17 malformed extraction test builds failed with source diagnostics, including the independently reproduced boundary failures, a schema heading inside a code example and a nonblank separator. Standalone and list-item fenced examples, examples containing schema labels, and a whitespace-only separator preserved the emitted bytes when the real schema was present. An incremental SPEC-only edit regenerated the output. The before/after capture registry probes matched byte-for-byte for all 98 cases and their derived commands. The test suite exercised distinct park, pre-submit and planned/fallback outcomes. SPEC, profile JSON, presets, extensions and release configuration matched the baseline bytes.
