# Make SPEC.md sufficient for a fresh CAFleet implementation

**Status**: Draft
**Progress**: 0/10 tasks complete
**Last Updated**: 2026-12-18

## Overview

An implementer with `SPEC.md`, the matching shipped `assets/` tree and a conforming host should be able to reproduce CAFleet without reading Rust, design documents or research records. Give each observable behavior one definition, resolve conflicting instructions and remove the chronology of how the behavior was discovered. This change is confined to documentation and preserves product behavior.

## Success Criteria

- [ ] Every requirement in §§1–9 has a destination or a documented disposition in the review of the change. Each retained rule determines an observable, a validity condition, an interoperability requirement or a conformance check.
- [ ] Reading the result requires no dated evaluation, change narrative, experiment report, implementation map or external research. Every version, date and provenance field that remains has a concrete effect on compatibility, validation, output or test input.
- [ ] The cases under **Consistency checks** each yield one outcome from the specification and shipped data alone. The corresponding implementation and behavioral checks agree, and any unresolved product decision blocks acceptance.
- [ ] The extracted schema and ordered terminal vectors are byte-identical to the pre-edit inputs. Terminal and bundled fixture replay pass. All internal references and incoming links resolve to the intended rules.
- [ ] The project test, lint and documentation build tasks pass. The change touches only `SPEC.md` and the directly dependent instructions in `docs/docs/contributing.md`.

---

## Specification

### What an implementer needs

Treat the shipped assets as input data. Point to the exact file or discovery rule for each data set. State how to find, validate, select, transform, install and interpret it, including defaults, collisions, invalid data and failure effects. Keep executable semantics such as the goal extension's state transitions in the specification. A reference to a plugin implementation or a fixture alone cannot define an algorithm. A builder may reuse the actual bytes of a shipped preset, profile, skill or extension.

Apply this test to each paragraph, table row, example, diagram and code block. Could removing it allow two implementations to produce different permitted results for the same input, host state and clock, or make a required test impossible to run? Preserve the missing distinction at the rule that owns it. Delete a restatement once that rule covers the case. Keep a worked example only when it fixes an ambiguity, and identify variable values explicitly.

| Material | Editorial decision |
|---|---|
| Research dates, checked releases, links used to establish capabilities, trials, failed reproductions, PR references, introductions of features and retired settings | Remove the narrative and any instructions to maintain it. Express any resulting precondition, supported range, failure or host limitation directly. |
| Values used by a selector, minimum supported hosts, release tag and filename rules, exact fixture identities, provenance checked for bundled conformance, timestamps in rows and examples | Keep the decision rule and the required representation. Read data-driven values from the matching asset. Distinguish captured versions from versions that gate execution. |
| Prior rows, durable operation history, stale owners, restarts and incompatible databases | Specify what a reader, retry, recovery or cleanup does with each reachable state. These are inputs to current behavior. |
| Private module boundaries, development tooling, contributor procedures, anecdotes and speculative causes | Keep the externally visible boundary, hazard or guarantee. Contributor and release procedures belong in the existing contributor guide. Shipped agent instructions own the operator workflow. |
| Unspecified behavior | Name the precise freedom and its limits in §1.1 or link it there. Preserve authored bytes, ordering, rejection boundaries and required side effects even when a host supplies part of the result. |

For example, replace the checked-version history of native suggestions with the rule for accepting a fully styled suggestion and the outcome for user text with a returned cursor. Replace a daemon's release history with the shared-server ancestry predicate, its error and the applicable explicit-pane route. Keep the distinction between a successful submit and the host executing an operation.

### Where each rule lives

Keep section numbers used by consumers and meaningful headings behind public anchors. Use short cross-references for callers of a rule. Within each owner describe inputs and initial state, ordered checks, state changes, output and recovery, including what remains committed on failure.

| Owner | Contract |
|---|---|
| §§1–4 | Define inputs, host assumptions, compatibility, conformance and process responsibilities. Replace module lists and dependency diagrams with the observable boundaries among CLI, database, multiplexer, recipient PTYs and native hosts. |
| §5, §§6.1–6.2, §8 | Define identities, timestamps and domain invariants in §5, transactions, broker operations, ordering and error precedence in §§6.1–6.2, and exact DDL, stored values, constraints and read validation in §8. Reference stored enums from their definition. |
| §§6.3–6.4 | Give each command one ordered path from parsing and authorization through effects and failure. Include help literals, flags, defaults, text, ordered JSON, nulls, stream and exit status. Centralize encoding, truncation, escaping and shared formatting in §6.4. |
| §§6.5–6.6 | Own multiplexer selection, argv, reply parsing, placement, pane layout, locks, signals, capture and explicit keys. Keep preview literals, folding, fit order and recipient interpretation together. Refer to §6.9 for PTY write authority, timing and accounting. |
| §§6.7–6.8, §7 | Define backend selection, role eligibility, native argv, model and effort, permission policy, configuration, presets, extensions and host boundaries. Link common environment, exit, output and clock rules to their owners. Retain packaging, isolation and cleanup requirements. |
| §6.9 | Define catalog and fixture interpretation, resident processes, terminal model, classification, episodes, control protocol, durability, queues, preview delivery, responses and continuation. Keep limits, timing, concurrency, privacy and failure outcomes with the relevant state transition. |
| §9 | Keep the observable comparisons at command, function, runtime and operating-system levels, the terminal vector language and cases, and the fixture replay oracle. A conformance check specifies input and expected result independently of the Rust test harness. |

### Consistency checks

Use the following cases as acceptance checks for the rewrite. The source references here locate evidence for the editor. Express the resulting contract in `SPEC.md` without those implementation references. Compare competing statements with the executable path, behavioral tests, schema and shipped data. Prefer an outcome demonstrated by those checks. If they disagree on a product guarantee, record the specific input, competing outcomes and evidence in review, leave that decision open and continue the independent edits. Resolve it explicitly before accepting the rewrite. Product changes require separate work.

#### Commands, placement and ownership

| Check | Required resolution and evidence |
|---|---|
| Setup and configuration (§§3, 5, 6.3, 6.7–6.8, 7–8) | Describe installed files and the executable record as filesystem state. The version in an installation success line is stdout. Remove the implied database entity for asset installation. Distinguish database URL selection from backend config lookup and the availability check that reads `HOME` even with a config override. Check `src/assets.rs`, `src/cli/setup.rs` and `src/coding_agent/mod.rs`. |
| Parsing and validation (§§6.3, 7.2) | Scope duplicate-option rejection around repeatable `setup --coding-agent`. For `message send` and `member create`, blank positional text exits 2 and empty or blank file/stdin text exits 1. For `member exec`, strip one terminal LF or CRLF from file/stdin only, then reject an invalid line, including a blank one, with exit 2. File/stdin read and UTF-8 failures exit 1 for all these commands. Trace competing errors and warnings through the first failing check in `src/cli/mod.rs` and the command handlers. |
| Launch and fleet creation (§§6.3, 6.5, 6.8–6.9) | Include `launch` among mux environment readers. Follow dispatch, schema guard, interactive terminal checks, executable and version probe, ancestry, pane verification, session publication, spawn and cleanup in `src/cli/mod.rs`, `src/runtime/director*.rs` and `src/cli/fleet.rs`. Distinguish bare explicit pane selection from a wrapped caller, which must match the recorded identity and placement. Specify nested launch refusal, binding exclusivity and unbinding on deletion. |
| Placement and deletion (§§5.5, 6.2–6.3, 6.5, 8) | A pending assignment has a window ordinal and column side before concrete identifiers. Distinguish atomic deregistration of a pending member from deletion of a concrete pane. State the order of concrete pane locks before the layout lock, sorted acquisition for a fleet, revalidation and partial failure effects. Check `src/cli/member.rs` and `src/cli/fleet.rs`. |
| Public projections (§§6.3–6.4, 6.9) | Correct root name and window examples against actual creation. Keep `member list` a roster. Define the runtime object for create, show and event views with show-only observation and diagnostics. Match `DirectorPane::checks` in `src/cli/setup.rs` for manual poll, live health and probe failure, including which rows report geometry, thresholds, severity and exact messages. |

#### Delivery and terminal input

| Check | Required resolution and evidence |
|---|---|
| Writer and transport (§§6.3, 6.5–6.6, 6.9) | Keep mux operations for placement, capture and explicit key dispatch. Remove Director screen metadata, `api snapshot` parsing and literal/submit acknowledgment rules with no issuing command. Retain explicit-key acknowledgment errors. Trace prompt and exec through the member runner and automatic previews through each recipient's own PTY. A bound Director can receive with no live members. Bare, detached and unsupported Directors poll manually. |
| Selection and eligibility (§§6.5, 6.9) | Distinguish the bound Director's 250 ms sweep from the member's 1 s sweep, FIFO priority and backoff. Pick the oldest eligible unnotified head. Preserve self-send exclusion, interaction and geometry holds, stall conditions and explicit input priority. Distinguish a missing plan that permits member fallback from a busy verified composer that must wait. Director delivery uses its verified plan only. |
| Verified preview lifecycle (§6.9 Recipient PTY delivery) | Trace reservation before the first byte, zero-byte release, partial writes, bracket cleanup, delayed rendering, quiet interval, bounded Enter attempts and editor release separately from accounting. Check polls before, during and after typing. Preserve the member's reserved prefix and the Director's exact staged draft match, including the ten-minute append rule, exclusions, resets and private suffix handling. Distinguish manual edits permitting member submission from proof that authorizes consumption. |
| Message accounting (§§6.2–6.6, 6.9, 8) | For each delivery path tabulate changes to `preview_typings`, `notified_at` and `status_state`. A poll consumes pending rows and can race a preview. Only confirmed attributable whole-body delivery can consume automatically. Keep abbreviated, unverified, uncertain and proven-no-effect outcomes separate. A poll cannot erase an editor draft. Check the recipient loops, broker transactions and transport tests under `src/runtime/` and `src/broker/`. |
| Input guards (§6.9) | Compare the keyboard and pointer generations for verified previews and request-bound answers. Distinguish these gates from ordinary prompt and exec validation. Specify which changes cancel a write, preserve a staged prefix, invalidate a token or merely delay progress. Keep the race after the final readiness check explicit. |

#### Backends, profiles and terminal interpretation

| Check | Required resolution and evidence |
|---|---|
| Roles (§6.7) | Keep `Role requirements`, `PTY delivery requirement` and `Role eligibility` as current definitions. State the eligibility verdict and goal mechanism, and how to select the supported frontend and exact Director version from `director_pty`. Distinguish role eligibility from live delivery availability and from member coverage. Remove the Evidence column, date format and trial narratives. Keep launch constraints, shared-server signatures, extension behavior and authorization requirements. |
| Member argv (§6.7) | Resolve model and effort placement with one token sequence in `src/coding_agent/mod.rs`. Follow the backend prefix with optional `--model MODEL`, then the optional supported effort (`--effort EFFORT` for Claude or one `--config=model_reasoning_effort=EFFORT` token for Codex), then the prompt. OpenCode prefixes the prompt with `--prompt` and rejects effort before spawn. Check both options together, each alone and both omitted. |
| Catalog (§§6.7, 6.9, 9.3) | Compare the closed object schemas with `src/coding_agent/catalog.rs`. At runtime accept `text_geometry` and `scroll_marker` only on `composer_text` rules and leave the contents of `screens` and `fixture_ids` unread. The bundled conformance check validates citations, required screens, provenance, masking and replay. Require `expected_observation` on each screen and default absent `painted_cols` to `cols` in that check. Distinguish missing, explicit null, unknown and malformed fields at each boundary. |
| Editor and styles (§§6.7, 6.9, 9.2–9.3) | Resolve cursor-only emptiness claims against the whole-editor inspection in `src/coding_agent/catalog.rs` and `src/coding_agent/detector.rs`. Cover suggestions, spaces, wrapped drafts, clipping, shell mode, footer guards, painted padding and minimum geometry. Specify inverse video including SGR 7, its reset and its effect on inspection. Reconcile style capture, fixture replay and terminal attributes without changing vector data. |

#### Runtime, storage and responses

| Check | Required resolution and evidence |
|---|---|
| Events and control (§§6.3–6.4, 6.9, 8) | Define the exact ordered event body per kind, size bound, action derivation, identity checks and replay from `src/broker/runtime/events.rs`. A payload format label adds no serialized version key. Keep control `protocol_version` separate. Complete the lifecycle reply table with the shutdown result from `src/runtime/lifecycle.rs` and the control codec. Only `native_exit` is nullable. Require `cleanup_state` as an enum and `diagnostics` as an array of strings. |
| Durable operations (§§6.3, 6.9, 8) | Limit durable input receipts to prompt and exec. Reconcile reason codes and stages with the actual write outcome. Preserve identity, digest, deadline, queue ordering, storage-pressure and owner checks. An unreachable writer leaves an unsettled input uncertain, even when requesting `abandoned-uncertain`. A matching settled disposition can be read idempotently. Distinguish evidence-based settlement from proof of zero bytes. Check `src/runtime/input_client.rs` and the runner's receipt handler. |
| Inspection and answers (§§6.3, 6.9, 8) | A tested inspection can have a null `answer_rule_id` when supported plans differ. Validate a supplied common rule and resolve the chosen plan on response. Preserve token binding, revocation, transit and gated continuation. A zero-byte refusal leaves the episode answerable. The first positive byte bars a second answer while allowing the active plan to finish. Use in-memory episode state and response evidence in the continuation table. Distinguish diagnostic persistence from a durable answer receipt. Verify against the control codec and input client. |

### Protect executable and linked content

- `build.rs::schema_sql` extracts SQL from §8 for the binary. Preserve the unique `## 8. Database schema` heading and the complete span from `Exact schema DDL:` through `Column semantics:` byte for byte, including blank lines and fences. Keep the markers outside unrelated fences and within the same section. Review the surrounding field semantics against the DDL.
- `src/runtime/transport.rs` reads §9.2 directly. Compare the ordered list of complete `vt-vector` fenced blocks with the pre-edit list, including delimiters. Check the explanatory tables against the vector parser. For §9.3 replay the bundled native fixtures through the production catalog and detector, including expected observations and composer stages.
- Inventory incoming links to `SPEC.md` and references by heading, section and rule number in active documentation, rules, skills and source. Check GitHub heading slugs including duplicate suffixes, local links and prose references against the rewritten document. Keep a referenced heading attached to its actual rule. Check the numbered delivery priority rules against the contributor guide's busy-composer and fallback cases.
- In `docs/docs/contributing.md` keep candidate evidence in the candidate design and probe procedure in the guide. Make the shipping step publish only the current role decision and mechanism to §6.7. Make the evaluation table format and manual probe instructions independent of removed SPEC research material. Preserve the links to the operative requirements and the conformance levels.

---

## Implementation

### Step 1: Establish the comparison inputs

- [ ] Capture the pre-edit SPEC bytes, schema span, ordered terminal blocks and incoming references. Inventory headings through §9.3 and record each passage's destination, merge, removal or conflict in temporary review notes. <!-- completed: -->
- [ ] Trace the consistency cases through code, assets and behavioral tests. Record the controlling evidence and resolve any product decisions separately before accepting a conflicting rule. <!-- completed: -->

### Step 2: Consolidate the public contract

- [ ] Rewrite §§1–5 and §§6.1–6.2 around the implementation boundary, conformance exceptions, domain invariants and transaction effects. Align §8 prose with the preserved schema. <!-- completed: -->
- [ ] Reconcile §§6.3–6.4, §6.8 and §7 against command parsing, dispatch, diagnostic and presentation paths, including competing errors and partial success. <!-- completed: -->
- [ ] Consolidate §§6.5–6.6 with the recipient delivery rules in §6.9. Verify mux argv, locks, ownership, message state and editor transitions for each delivery path. <!-- completed: -->

### Step 3: Consolidate host and runtime contracts

- [ ] Reduce §6.7 to current role, configuration, launch and host requirements. Align the contributor guide's evaluation, shipping and probe instructions with that boundary. <!-- completed: -->
- [ ] Reconcile §6.9 profile, terminal and detection semantics with the shipped catalog and §§9.1–9.3. Preserve the executable fixtures and vectors. <!-- completed: -->
- [ ] Complete §6.9 lifecycle, events, recovery, input, answer and continuation rules. Check their public projections and durable effects against §§6.3–6.4 and §8. <!-- completed: -->

### Step 4: Verify sufficiency and compatibility

- [ ] Read the result using only the declared inputs. Walk each consistency case to an expected output and final state. Check the coverage notes, all references and remaining dates, versions, historical language, source paths, research links and duplicate rules in context. <!-- completed: -->
- [ ] Compare schema and vector bytes, run `mise //:test`, `mise //:lint`, `mise //docs:build` and `git diff --check`, and verify the file scope. Report comparison results, case outcomes and any remaining failures in review. <!-- completed: -->
