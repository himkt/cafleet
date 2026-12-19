# Move terminal behavior into the coding agent backends

**Status**: In Progress
**Progress**: 7/9 tasks complete
**Last Updated**: 2026-12-19

## Overview

Each backend has one embedded profile, and Rust already identifies its native editor. Put detection, submission and answers in the same backend implementation. Keep the captured screens as public conformance data and exclude them from the release binary.

## Success Criteria

- [ ] Every registered backend implements its terminal behavior directly in Rust. The ordinary release build excludes native recordings from its inputs and executable when the screen tree is present, and a clean release build succeeds with the tree absent.
- [x] Every screen in the migration baseline replays with its original expected results. Every existing citation and native measurement passes against the new implementation.
- [x] The same terminal traces yield the same input bytes, timing decisions, events and receipts. Existing databases and clients continue to use `method=profile`.
- [x] A reimplementer can determine each backend's behavior from the release specification and assets without consulting Rust.

---

## Specification

### Dispatch and ownership

Use exhaustive matches on [`CodingAgent`](../../src/coding_agent/mod.rs) to dispatch to sibling modules `claude.rs`, `codex.rs` and `opencode.rs`. Each module owns its native screen predicates, editor boundaries, text conventions, measured limits, version eligibility, key sequences and answer stages. Express decisions as functions over typed inputs. Compile constant regular expressions once and fail on invalid definitions. Remove the JSON interpreter, including the generic matcher and capture instructions. A static Rust transcription of the instruction set would retain the same maintenance cost.

| Entry point | Responsibility |
|---|---|
| `Detector::new(backend: CodingAgent, version: Option<&str>)` | Keep backend identity and version evidence. Dispatch `observe`, `inspect_composer` and `match_answers` against the supplied snapshot. |
| `CodingAgent::detection_coverage(self) -> Coverage` | Supply the same coverage at launch, observation initialization and recovery, including failed version probes. |
| `CodingAgent::composer_minimum(self) -> Option<(u16, u16)>` | Supply minimum rows and columns for layout and health from the same geometry used for fit. |
| `CodingAgent::composer_plan(self, operation: ComposerOperation) -> Option<ComposerPlan>` | Return the measured prompt or exec plan. Keep detection, editor verification and operation availability independent. |
| `CodingAgent::director_pty(self, version: &str) -> Option<&'static DirectorPty>` | Return the compatible frontend's Director PTY definition for an exact parsed native version match. |
| `Detector::answer_plans(&self, request: &str) -> Vec<AnswerPlan>` | Bind each supported decision or question choice to its request. Recheck the live region, choices, focus and continuation gates before the corresponding writes. |

Keep terminal cells, region operations, conflict resolution, editor text reconstruction and fit calculations shared. Return typed matches carrying the existing rule IDs, priority, regions and evidence. Resolve competing strongest matches as today, preserving unknown interactions, fingerprints and token inputs. Share the same production paths between the Director and members wherever their admission rules agree. Keep clocks, authorization, retry policy, PTY writes and persistence in the runtime.

Registration in [`src/runtime/director.rs`](../../src/runtime/director.rs) verifies the live PTY child's executable identity, probes its version and looks up the corresponding Director PTY definition. It inspects the current interactive editor with that definition before binding delivery. Keep launch independent of registration.

### Compatibility boundary

Member selection depends on the backend alone. Keep the native version in evidence. Preserve independent capability absence, including `coverage=unknown`, manual answers and the existing explicit-input fallback when no submission plan exists. A screen mismatch with a plan present still holds input. Treat a broken required definition as an invariant failure.

Preserve the full visible PTY snapshot, cursor and style checks, native borders, status lines, menus, clipping, wrapping and resize handling. In particular, a notification header in scrollback or a dialog cannot authorize Enter. Keep the verified chat, freshness and human input guards, the exact leading header and ten-minute alternate path, and release after a qualifying submit and fresh empty editor. Preserve explicit prompt and exec verification separately.

Keep CLI text, JSON, wire fields, rule and answer IDs, diagnostic strings and SQLite values byte-compatible. The delivery token `profile` continues to mean submission by the backend's measured plan. Keep the §8 constraint and historical reads unchanged. Native permission settings and model catalogs are outside this change.

### Independent specification and evidence

[SPEC.md](../../SPEC.md) §§1 and 3 distinguish executable release inputs from conformance inputs. §6.7 owns role eligibility and supported Director frontends and versions. In §6.9 replace the profile format with per-backend behavior tables covering every predicate, pattern and capture, priority, observation ID, editing convention, geometry function, plan limit, byte sequence and stage gate. Retain the common algorithms and precise matching semantics. Give §9.1 and §9.3 the corresponding behavioral checks. A change to a backend must update its contract and evidence together.

Native recordings give conformance tests an independent check on what frontends paint. Hand-built cases exercise edge conditions and can encode the same assumptions as the detector. Preserve distinct scenarios even when their cells match. In Claude Code 2.1.333 on tmux an idle empty editor and a spaces-only draft with the cursor returned home produced identical recordings. Maintain coverage through required subjects and scenarios as the corpus evolves.

Publish one UTF-8 JSON file per backend at `assets/conformance/screens/<backend>.json`. Its closed top-level object contains `backend` (the filename stem), `screens` (the original ID-to-screen object) and `citations` (an object mapping a subject to its original nonempty array of unique screen IDs). Use subjects `rule/<rule_id>`, `answer/<answer_rule_id>`, `submission/<operation>`, `detection`, `composer` and `director_pty`. Move each existing `fixture_ids` array to its subject. Preserve screen values, masks, styles, versions, measurements and reviewed expectations exactly.

Derive each backend's required citation subjects from the behavior declared in §6.9, independently of the conformance JSON. Require `detection`, `composer` and `director_pty` for each corresponding supported capability, `submission/<operation>` for each supported member submission operation, `answer/<answer_rule_id>` for every declared answer, and `rule/<rule_id>` for every permission continuation rule. Citations for other declared rules are optional. Check each subject's cited screens against the behavior and measurement obligations for that subject.

Recognize these files in the [test placement rule](../../.claude/rules/code-quality.md#test-placement) as normative §9.3 inputs alongside the §9.2 vectors. Load them only through inline `#[cfg(test)]` support. Keep generated and synthetic cases inline. Production build scripts, binary assets and setup installations exclude the screen tree.

Reject duplicate JSON keys, duplicate screen IDs across files, wrong backend identities, unknown subjects, dangling or cross-backend references and missing required evidence. Validate every screen, including uncited ones. Compare `observe`, `director`, `composer_text` and `answers` with the recorded values and identify the backend, screen ID and first differing field on failure. Replay the Director editor independently of capture version. Test live registration separately, including an exact supported version whose current editor fails verification, and assert that delivery remains unbound. Retain the per-multiplexer framing, limit, geometry, pre-submit, post-submit and answer-stage checks.

---

## Implementation

### Step 1: Establish the contract and baseline

- [x] Update SPEC first, then the affected site pages, README references, bundled skills and project rules in [maintenance order](../../.claude/rules/documentation-maintenance.md). Fix links to replaced sections. <!-- completed: 2026-12-19T12:15 -->
- [x] Extract the screen files and citations mechanically. Compare both against the original data by backend and subject before removing the source. Record the baseline revision, replay results and release binary size. <!-- completed: 2026-12-19T12:10 -->

### Step 2: Port behavior with parity checks

- [x] Separate shared answer, editor and submission types into [terminal.rs](../../src/coding_agent/terminal.rs). Add inline conformance validation and run it against the baseline implementation. Delete a required `answer/<answer_rule_id>` citation from the test input while leaving all its screens present, and assert that validation reports the missing subject. <!-- completed: 2026-12-19T12:31 -->
- [x] Port one backend at a time. Compare both paths over all its captures and synthetic boundary cases, including conflict resolution, missing capabilities, exact versions, paste limits, focus changes, altered footers and resized drafts. Compare plans and staged bytes in addition to screen observations. Resolve differences before switching callers. <!-- completed: 2026-12-19T12:31 -->

### Step 3: Switch callers and remove the catalog

- [x] Route launch, placement, observation, recovery, input, preview and Director registration through the typed entry points. Remove catalog arguments, clones and stored references. <!-- completed: 2026-12-19T12:50 -->
- [x] Replace synthetic JSON mutation with typed test builders. Pass named scenarios and typed parameters through the re-executed runner tests in `service.rs` and `input_client.rs`. Preserve capture provenance and fault injection. <!-- completed: 2026-12-19T12:50 -->
- [x] Delete `ProfileCatalog`, executable profile assets, schema-only tests, transitional comparisons and unused dependencies. Check references across code, documentation, skills and rules, retaining the public delivery contract. <!-- completed: 2026-12-19T12:50 -->

### Step 4: Verify the release

- [ ] Run `mise //:test`, `mise //:typecheck`, `mise //:lint` and `mise //docs:build`. With the screen tree present, run `mise //:build`. Verify that release build dependencies and generated embed tables exclude the screen tree, and inspect `target/release/cafleet` for the absence of recording-only screen IDs. Repeat `mise //:build` with an empty build output directory and the screen tree absent in a disposable checkout. Record the binary sizes under the same toolchain and flags. <!-- completed: -->
- [ ] Repeat the [backend acceptance checks](../../docs/docs/contributing.md#extend-a-coding-agent-backend) for both roles on tmux and herdr. Record versions, configuration, geometry, notification receipt, explicit delivery and permission outcomes here. Mark unavailable cases as unverified. <!-- completed: -->

## Verification notes

At `1111a8723091f48fbd1b7bcf97fe0ba34867f869`, `mise //:build` produced a 14,926,320-byte release executable. The bundled catalog replay passed. Extraction preserved all 733 distinct screen IDs, their complete JSON values and 50 ordered citation lists. The baseline workspace run failed in `live_receipt_cli_reconciles_real_exec_history_and_preserves_repeat_evidence` at the pane lock acquisition. The isolated rerun passed.

The baseline rerun with `mise //:test -- -- --test-threads=4` passed 1,604 tests with 13 ignored subprocess entry points. The release specification covers every migrated observation and answer ID. The executable database schema is unchanged.

The migration's nine `native_conformance` tests passed before and after moving editor boundaries into the backend modules. They compared the original and Rust detectors over every recording, modified terminal frames and the version and payload boundaries. The missing-answer test retained all referenced screens and rejected the missing citation.

The runtime now uses the backend entry points. The registration check with Codex 0.177.3 and a current startup screen left delivery unbound, with zero session rows and zero PTY writes. All 1,438 workspace tests passed with four test threads, with 13 ignored subprocess entry points. The typed tests preserve the public delivery token, explicit input limits and staged writes. The default parallel run also reproduced the baseline pane-lock failure.
