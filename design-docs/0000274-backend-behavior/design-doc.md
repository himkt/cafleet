# Move terminal behavior into the coding agent backends

**Status**: In Progress
**Progress**: 9/9 tasks complete
**Last Updated**: 2026-12-19

## Overview

Each backend has one embedded profile, and Rust already identifies its native editor. Put detection, submission and answers in the same backend implementation. Keep the captured screens as public conformance data and exclude them from the release binary.

## Success Criteria

- [x] Every registered backend implements its terminal behavior directly in Rust. The ordinary release build excludes native recordings from its inputs and executable when the screen tree is present, and a clean release build succeeds with the tree absent.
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

- [x] Run `mise //:test`, `mise //:typecheck`, `mise //:lint` and `mise //docs:build`. With the screen tree present, run `mise //:build`. Verify that release build dependencies and generated embed tables exclude the screen tree, and inspect `target/release/cafleet` for the absence of recording-only screen IDs. Repeat `mise //:build` with an empty build output directory and the screen tree absent in a disposable checkout. Record the binary sizes under the same toolchain and flags. <!-- completed: 2026-12-19T12:57 -->
- [x] Repeat the [backend acceptance checks](../../docs/docs/contributing.md#extend-a-coding-agent-backend) for both roles on tmux and herdr. Record versions, configuration, geometry, notification receipt, explicit delivery and permission outcomes here. Mark unavailable cases as unverified. <!-- completed: 2026-12-19T12:57 -->

## Verification notes

At `1111a8723091f48fbd1b7bcf97fe0ba34867f869`, `mise //:build` produced a 14,926,320-byte release executable. The bundled catalog replay passed. Extraction preserved all 733 distinct screen IDs, their complete JSON values and 50 ordered citation lists. The baseline workspace run failed in `live_receipt_cli_reconciles_real_exec_history_and_preserves_repeat_evidence` at the pane lock acquisition. The isolated rerun passed.

The baseline rerun with `mise //:test -- -- --test-threads=4` passed 1,604 tests with 13 ignored subprocess entry points. The release specification covers every migrated observation and answer ID. The executable database schema is unchanged.

The migration's nine `native_conformance` tests passed before and after moving editor boundaries into the backend modules. They compared the original and Rust detectors over every recording, modified terminal frames and the version and payload boundaries. The missing-answer test retained all referenced screens and rejected the missing citation.

The runtime now uses the backend entry points. The registration check with Codex 0.177.3 and a current startup screen left delivery unbound, with zero session rows and zero PTY writes. All 1,438 workspace tests passed with four test threads, with 13 ignored subprocess entry points. The typed tests preserve the public delivery token, explicit input limits and staged writes. The default parallel run also reproduced the baseline pane-lock failure.

### Release checks on 2026-12-19

At `a06a3947`, `mise //:test` passed with default parallelism (1,438 passed and 13 ignored). An earlier run during concurrent builds missed the closing call in the two-second recovery test at `src/cli/fleet.rs:1752`. Both that test and the receipt test passed on the final run. `mise //:typecheck`, `mise //:lint`, `mise //docs:build` and `mise //:build` passed.

The workspace release measured 9,424,720 bytes, down 5,501,600 bytes. Under Rust 1.100.1 on aarch64-apple-darwin with the same default release flags, separate archived checkouts measured 14,942,832 bytes at the baseline and 9,441,232 bytes at the candidate. Clean candidate builds with and without the screen tree produced byte-identical executables. All 733 recording IDs appeared in the baseline executable and none appeared in either candidate. Release dependencies, generated asset tables, build-script inputs and disposable setup installations excluded the screen tree. Generated SQL matched the baseline byte for byte.

### Live checks on 2026-12-19

CAFleet 0.39.2 at `a06a3947` ran native clients with disposable homes, working directories, databases, multiplexer sessions and a loopback provider. Each run started with fresh IDs. Both roles registered in every combination. Dimensions are rows × columns observed by `doctor` for Member and Director, respectively. Tmux started at 46 × 260 before the split and resized to 32 × 180 during editing. Herdr used pane zoom. Message IDs refer to confirmed delivery to the indicated role within each run. Explicit delivery means input 1 reached the provider as a prompt and input 2 executed the temporary marker command, both with `method=profile`.

| Native configuration | Host and dimensions | Confirmed results | Limits and unverified cases |
|---|---|---|---|
| Claude Code 2.1.337, default policy, prompt suggestions off for Director | tmux 3.8, 46 × 130 and 46 × 129 | Explicit delivery. Member 1–8 with edited draft and resize in run 5. Director 8–15 and final report 16 after Member deletion in run 2. | Run 2 held the Member draft. Run 5 timed out during Director FIFO. A Bash approval menu produced no actionable event. |
| Same Claude configuration | herdr 0.9.5, 38 × 57 and 40 × 119 | Explicit delivery. Member 1–8 and Director 9–16, including FIFO, long text, fetch notices and resized drafts. Final report 17 in run 5. | Run 2 started editing before the prior receipt cleared. The approval menu produced no actionable event on either run. |
| Codex 0.177.3, no daemon, workspace-write, on-request | tmux 3.8, 46 × 130 and 46 × 129 | Explicit delivery. Member 1–4 and Director 6–9 reached the provider in order in run 4. In run 7, allow for event 1 and interaction 1 created the expected marker. | Long input remained unconfirmed, including uncertain Director message 10. The deny response closed the interaction but the provider result was unverified. |
| Same Codex configuration | herdr 0.9.5, 38 × 57 and 40 × 119 | Director 1–4 reached the provider in order in run 4. | The Member prompt stayed queued. Explicit exec, later Member notifications, permission outcomes and long Director input remain unverified. |
| OpenCode 2.4.5 Mini standalone, `opencode-go/gpt-6-luna`, `cafleet-ask` Member | tmux 3.8, 46 × 130 and 32 × 89 | Explicit delivery. Member 1–8 and Director 9–16 in run 6, including FIFO, long text, fetch notices and resized drafts. | No actionable permission event arrived. The final-report menu precondition was unverified. |
| Same OpenCode configuration | herdr 0.9.5, 38 × 57 and 40 × 119 | Director 1–8 in run 6, including long text, fetch notice and resized draft. | Member prompt 1 remained queued. Subsequent Member operations, permissions and the final-report menu precondition remain unverified. |

Runs 1–3 exposed startup timing and probe assumptions about ANSI styling and wrapped output. Later runs waited for the native editor to settle and checked the rendered marker. The probe kept the backend admission checks intact. The archived baseline also held Codex long submissions and the narrow herdr Member prompt, and displayed a Claude approval menu without a managed event. Account-backed automatic approval modes, newer frontends and all live fault or permission cases without an observed result remain unverified. These checks establish migration evidence only. Full release acceptance remains open.

### Review checks

The review added regressions for unrelated citations, wrong answer focus, masked evidence, altered staged text and missing or inconsistent geometry measurements. The 733 recordings and 50 citation lists still match the baseline. One detection-only question contains private prose between visible detection anchors. The revised §9.3 defines the cited evidence while retaining the original masks. The default workspace suite passed 1,444 tests with 13 ignored subprocess entry points. Typecheck, lint and documentation builds passed. Rebuilding the workspace release after the specification and test changes produced the same SHA-256 digest as before the review. The isolated release checks also confirmed byte-identical JSON for a historical `method=profile` receipt.

A second review added checks for unmasked empty editors after submission and for required literal rows at the visible window boundary. The unstyled Codex 0.167.0 suggestion and narrow OpenCode 2.3.2 screens use the recorded evidence described in §9.3. Live delivery conditions stay unchanged. The default workspace run passed 1,447 tests with 13 ignored subprocess entry points. Typecheck, lint and the documentation build passed.
