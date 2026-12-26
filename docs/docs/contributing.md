# Contributing

Develop changes through reviewed designs and the bundled CAFleet workflows, running repository tasks through their full mise monorepo paths. Start at the [specification guide](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md) to find the contracts, release inputs and conformance evidence.

## Project structure

| Entry | Responsibility |
|---|---|
| `src/` | Rust CLI, typed synchronous SQLite broker and multiplexer/process adapters. The CLI embeds the shipped assets and the executable SQLite schema. |
| `crates/cafleet-terminal/` | Portable VT screen model and terminal input classifier. The `pty` feature adds Unix PTYs, attached terminals, and synchronous sessions on Linux and macOS. |
| `assets/` | The binary embeds installed skills and references in `assets/skills/`, permission presets in `assets/presets/`, Director goal tools in `assets/extensions/` and leaves native recordings in `assets/conformance/screens/` for conformance tests. |
| `docs/` | Independent operator documentation and its Node/pnpm site tooling |
| `spec/` | Reader guide, Lean contracts and checks, executable SQLite schema and ordered terminal vectors |
| `design-docs/` | Numbered design documents and local evidence |

## Rust boundaries

Broker queries return typed records; CLI presenters construct wire output. Shared diagnosis validates database identity and schema. Keep durable storage separate from synchronous notification, runner-owned preview retries, input ownership and multiplexer I/O. Required state fails at its read boundary. Preserve process pipe draining, owned-child cleanup, pane ownership compensation and layout cleanup.

Select tests that expose distinct material failures or supply required conformance evidence. Follow the [test placement rule](https://github.com/himkt/cafleet/blob/main/.claude/rules/code-quality.md#test-placement) when adding tests or choosing a runner harness.

Use `cafleet-terminal` for terminal modeling and I/O. Keep child identity, process-group supervision and scheduling in CAFleet. Independent outer-terminal fixture operations live inline in the runner tests. Use dev-dependency features and item-scoped Clippy expectations for those operations.

Other Rust projects can depend on `cafleet-terminal` by path or from the CAFleet Git repository. Use default features for portable observation and input classification, or enable `pty` for terminal I/O. The crate's API documentation includes examples for screen observation, low-level PTY I/O, and synchronous sessions.

## Development

```bash
git clone https://github.com/himkt/cafleet.git
```

Enter the checkout, then install the CLI through its root task:

```bash
mise //:install
```

```bash
cafleet setup
```

Run `mise //:test`, `mise //:lint`, and `mise //:typecheck` to validate Rust changes. These tasks run workspace tests and formatting checks, enforce terminal dependency and API boundaries, and check the portable library in a separate Cargo invocation. CI runs the same tasks on Linux and macOS. CI sets `CARGO_PROFILE_TEST_OPT_LEVEL=1` for tests. Local tests use opt-level 0 for faster incremental rebuilds. Run `mise //:coverage` for CAFleet line coverage and reinstall the binary to use Rust changes. The [command rule](https://github.com/himkt/cafleet/blob/main/.claude/rules/commands.md) explains argument forwarding and task discovery.

### Proofs and runtime evidence

Change observable behavior in the owning module under `spec/lean/Spec/` and connect the decision to its public conformance entry point. Import every module through `spec/lean/Spec.lean` and keep imports acyclic. Label checked declarations with `[spec_entry]` in their defining modules. Add `[guide_entry]` to the checked declarations that serve as public starting points, and link each one once by fully qualified name to its defining file in `spec/SPEC.md`. Use the operation's entry to describe its observations and point readers to the relevant guarantees. When adding a CLI command, map it to its entry in `commandEntry` in `spec/lean/check/Verify.lean`.

State required theorem obligations with independent propositions in the verifier and review the `#print axioms` output when adding a result. Run `mise //:proof` locally on Linux or macOS. CI runs the combined proof on Ubuntu and the Rust tests on both platforms. The task builds a temporary copy of the specification with the Lean and Lake versions selected by `mise.toml` and treats warnings as errors. It checks the module graph, command coverage in the guide, public link names and defining files, and independently stated theorem kinds and full types. Every checked declaration's transitive axiom dependencies must be among `propext`, `Classical.choice` and `Quot.sound`. Run `mise //:proof index` to generate the full checked declaration listing from the Lean environment.

The proof task derives scalar widths and presentation changes from the locked `unicode-width` library before building Lean. The terminal model uses at most two cells per scalar. When updating the library, run both `mise //:proof` and `mise //:test` to check the model and cursor movement in the parser.

The proof task collects Rust observations in a temporary directory and passes them to the Lean checks. The CLI driver exercises the Clap tree, including hidden leaves, against the specification. The delivery checks match the required inventory by case and observation. Set both `CAFLEET_EXTERNAL_DELIVERY_EVIDENCE` and `CAFLEET_EXTERNAL_DELIVERY_EXPECTED` to absolute paths to include the native and prior-release cases. Without those inputs, the task checks the local inventory.

For a full rehearsal, use an arm64 Mac with Python 3.11 or later and authenticated GitHub CLI access to published releases. From the checkout root, build with `mise //:build -- --locked`. Follow the [delivery job](https://github.com/himkt/cafleet/blob/main/.github/workflows/ci.yml) to save the expected identities from `prepare_external_delivery.py` and collect the JSONL observations in a separate file with `collect_external_delivery.py`. Keep the expected identities from before collection for the comparison. Run the proof with both paths set. CI transfers the observations as an artifact and the expected identities as a separate job output. A failed producer blocks the combined verdict.

The proof task also compares the ordered terminal vector IDs and the set of unique native screen IDs across the successful Rust and Lean replays, including uncited recordings. Keep fixture expectations independent of the observations the checker computes. Run `mise //:test` for independent Rust replay and use observable Rust outcomes to check correspondence whenever a decision, guard or observation changes. The [safety proofs](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#safety-proofs) identify the guarantees to compare.

| Model and contract | What to verify in Rust |
|---|---|
| `Layout.lean` · §6.5 | In `src/multiplexer/layout.rs`, check that `admits` uses a nonnegative height, a positive representable count after insertion and the largest slot including chrome. The short overflow window test covers the first member of an empty overflow column separately. |
| `Messaging.lean` · §6.2 Messaging | Check `QUEUED_HEAD` in `src/broker/messaging.rs` against reservation priority, clock rollback, release and timestamp ties. |
| `Messaging.lean` · §6.9 Message accounting | Compare `PendingAccounting::retry` in `src/runtime/preview/accounting.rs` with the rollback and retry scenarios in `src/runtime/service.rs`. Check exclusive takeover in `src/runtime/recovery.rs` even at zero recorded progress. |
| `Input.lean` · §6.9 Durable input receipts and settlement | Check `reserve_pending` in `src/runtime/input.rs` for the distinction between a confirmed insert and a receipt reread. Check the pane lock and runner synchronization in `src/runtime/input_client.rs` and the conditional settlement in `src/broker/runtime/inputs.rs`. |
| `Input.lean` · §6.9 Runner-owned deferred delivery | Compare `advance_zero_transition` and `finalize_zero_bytes` in `src/runtime/input.rs` with the tests for retained handoffs, expiry, suffix writes and reconciliation after possible progress. |

The models assume atomic transactions, correct ownership checks and exclusive writers. A retry from the beginning requires evidence of zero cumulative bytes under that exclusion. A short write followed by its remaining suffix counts as one attempt. Use Rust tests to check these assumptions against SQLite state and child bytes. Literal delivery alone establishes neither native execution nor eventual progress.

### Installing the skills from your checkout

For Codex, `cafleet setup` installs the binary's embedded skills under `$CODEX_HOME/skills` (by default `~/.codex/skills`). The checkout task uses `gh skill install`, which installs Codex skills separately under `~/.agents/skills`. Refresh both locations when upgrading a checkout:

1. Let active teams finish with their current installed skills.
2. From the repository root, build this checkout with `mise //:build`, then run `target/release/cafleet setup` to install the assets embedded in that build.
3. In `~/.agents/skills`, find existing directories whose names match the parent directories of `assets/skills/*/SKILL.md`. Move those directories to a backup outside skill discovery so the checkout install starts with clean targets. Leave unrelated skills in place.
4. Run `mise //:skill-install`. Select the bundled skills at each agent's interactive prompt.
5. Compare the installed bundle paths with `assets/skills/`. Each bundled Markdown file should sit directly in its skill directory.

Keep bundled Markdown files at the root of their skill directory. CAFleet's `SKILL.md` owns the member handshake and command routing, `director.md` owns supervision, spawn rendering and model selection, and `cli.md` owns command contracts. Put runtime bindings, notes, eligibility and model data under the corresponding backend heading in `coding-agents.md`.

Give each spawn prompt the installed absolute role path and exact heading. Members open that section first, resolve their own backend bindings and load the requested skills. The design-document workflows own their role sections in `create.md` and `execute.md` and share coordination through the design-document manifest. See the [rendered member example](mixed-backend-team.md#create-and-dispatch-a-member) for the handshake and preview rules.

## Building docs locally

The documentation site retains its Node/pnpm toolchain and lockfile. Run `mise //docs:install`, then `mise //docs:build`; the build checks links. Use `mise tasks --all` for preview and other available documentation operations. Update dependencies through the manifest and regenerate its pnpm lockfile deliberately.

## Contributing changes

Follow the [design document workflow](concepts/overview.md#prompts). Preserve role boundaries, clarification, review and user approval. The active session's host rules determine Git and artifact handling.

## Documentation style

State intended behavior directly and describe growing groups through their selecting property or registry; [documentation maintenance](https://github.com/himkt/cafleet/blob/main/.claude/rules/documentation-maintenance.md) owns audiences, shared enumerations, tables and literal formatting.

## Extend a coding-agent backend

Implement launch policy and literal argv in the typed backend adapter. Put native screen predicates, editor behavior, submission plans and answer stages in that backend's Rust module. Member behavior applies across native versions. Update [backend terminal behavior](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#backend-terminal-behavior) and its native evidence together.

These herdr references, pinned to commit `5608de0608918aba2f9d501e7793b984a0ca9cfa`, provide implementation patterns; each CAFleet backend still requires its own native contract and acceptance evidence.

| Pinned reference | Purpose |
|---|---|
| [Backend manifests](https://github.com/herdrdev/herdr/tree/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/detect/manifests) | Backend-specific live-screen/title rules and controls that distinguish current forms from old transcript text. |
| [Manifest evaluator](https://github.com/herdrdev/herdr/blob/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/detect/manifest.rs) | Region extraction, priority and combined matching conditions for adapting rules with explicit conflicts. |
| [Pane processing](https://github.com/herdrdev/herdr/blob/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/pane.rs) | Ordered PTY-byte processing into terminal state and detector observations. |
| [Terminal snapshots](https://github.com/herdrdev/herdr/blob/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/pane/terminal.rs) | Live screen and title evidence without treating scrollback as a current request. |

Map herdr’s broad `blocked` state into CAFleet’s typed interaction classes, returned-result observations and input-eligibility states. Questions, trust and update screens retain their own classes; a permission request needs the live operation and choice/input region together. Conflicting strongest rules produce an unknown interaction and preserve the native surface. CAFleet owns its runner, classification, persistence and notification; herdr APIs remain diagnostic, not runtime detection dependencies.

Use safe terminal APIs behind deterministic transport traits. The CAFleet package denies unsafe code and scopes its macOS `kern.proc` exception to the helper that reads `KERN_PROC_PID` and `KERN_PROC_PGRP` into size-checked `kinfo_proc` buffers. Keep its safety invariants beside the call. Preserve bounded shutdown independently of SQLite waits.

Open a candidate design with a `## Role evaluation` section. Record the findings in a table with this format:

| Role | Requirement | Source | Eligible | Evidence |
|---|---|---|---|---|
| Director | `goal` | `native` or `extension` | `yes` or `no` | Mechanism, installed version, check date and evidence. |
| Director | `PTY delivery` | `director_pty` | `yes` or `no` | Frontend, exact native version, check date, fixtures and probe results per multiplexer. |
| Director | `verdict` | — | `yes` or `no` | Outcome of both requirements and any unmet requirement. |
| Member | `verdict` | — | `yes` or `no` | Runner lifecycle, default policy, approval-form coverage and layout limits, with installed version and check date. |

Apply [SPEC Role requirements](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#role-requirements). For native host capabilities, use official documentation and the installed `--help` and `--version` output. For the Director PTY requirement, collect native PTY fixtures for the declared frontend at the proposed minimum version and run the [Director delivery probe](#run-a-cafleet-director-delivery-probe). For Member evaluation, exercise each approval form the default mode can render and its request-bound allow and deny plans. Record geometry limits, including clipping and wrapping. Use the table below when claiming optional coverage.

Record `yes` when every applicable requirement is established. Record `no` with the observed failure or the requirement still to establish. Ship each role marked `yes`. In [SPEC Role eligibility](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#role-eligibility), publish the current verdicts and goal mechanism. Declare the preview frontend and minimum version in the shipped `director_pty` capability. Update the backend's Role eligibility rows and runtime bindings in `assets/skills/cafleet/coding-agents.md`. Keep evaluation records in the candidate design.

| Capability | Required native evidence |
|---|---|
| Permission detection | Live captures of each permission form the claimed policies reach. |
| Composer plans | For prompt and native exec each, empty-composer, typed-literal and post-submit captures with separate literal and submit-key stages. |
| Request-bound answers | Allow and deny pre-stage captures and a continuation capture for each decision. Pin single-request semantics, focus/key stages, request-token revalidation and human/output race behavior. |

Every claimed detector/composer/answer capability requires CAFleet-owned positive and adversarial replay fixtures, including redraw, wrapping, fragmented ANSI/UTF-8, alternate screens, competing forms and quoted transcript false positives. Every capture is real native PTY evidence from the installed native version on each registered multiplexer, including concurrent output/input and the observed-state race boundary. A submission plan is measured, not an assumed Enter mapping. [Release acceptance](#release-acceptance) owns the minimum policies, evidence fields and fault cases. A launch-help probe supplies no detector/composer/answer claim; missing minimum native evidence fails feature acceptance.

### Run a CAFleet Director delivery probe

Install the candidate build through `mise //:install`. Run the probe on tmux and herdr against the frontend at the minimum version listed in the candidate's PTY delivery requirements. Use [SPEC PTY delivery requirement](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#pty-delivery-requirement) for selection and [Recipient PTY delivery](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#recipient-pty-delivery) for expected outcomes.

1. Create a fresh short absolute directory, such as one from `mktemp -d`, so the member runtime socket path fits. Run `cafleet setup --database-url <probe-url>` with a SQLite URL for a new database in that directory. Use the same URL on every CAFleet command in the probe.
2. In the multiplexer under test, start the candidate with `cafleet launch --database-url <probe-url> -- COMMAND [ARG...]` using the [interactive frontend for the backend](concepts/director.md#launch-and-register). Have the agent run `cafleet fleet create --name <name> --coding-agent <backend> --database-url <probe-url>`. Record the returned fleet and Director IDs, confirm the wrapper can bind only once, and verify live Director delivery status before creating a member.
3. Have the Director spawn one probe member on a Member-eligible backend. Its spawn prompt carries the `{database_url}` placeholder and asks it to send `ready`, then end its turn. From a separate shell run `cafleet message send --from-member-id <probe-id> --to-member-id <director-id> --database-url <probe-url> "<text>"`. Swap the sender and recipient IDs to probe delivery to the member. Record each message ID and timestamp.
4. Exercise idle and busy delivery, interactive resume, dialogs, resize, draft insertion and edits, long text, paste across reads and a FIFO burst. Probe both recipient roles using synthetic drafts. Record PTY bytes, message state and the timing of the literal, Enter, empty repaint and next literal. Verify the [automatic submission](concepts/director.md#automatic-submission) rules for a matching leading header and other text, including one retry after a proven zero-byte Enter. Verify that an empty frame before a qualifying submit keeps the slot occupied and that the first fresh, verified empty frame after submit allows admission on the release turn. Check that a proven zero-byte literal write preserves the original timestamp and queue position, and that only the final committed literal marks the message `sent` before Enter even with delayed rendering. Independently confirm the native submitted or queued text, including any draft text, and check that consecutive notifications remain separate when the editor is clear. Check delivery and geometry through `cafleet doctor`. Capture both roles at the notification boundary and one scalar beyond it. Keep the native screen for each part, its exact insertion, the original body, the multiplexer and the recipient role together. Verify a held part resumes after pane growth without changing its number.
5. Open a dialog, send the last ordinary member's report, delete that member and close the dialog. Confirm receipt by message ID with no ordinary runner left. Check self-send through the same PTY path and verify that direct registration fails before naming. After wrapper exit, check terminal restoration and retained messages through known-ID lookup.
6. Record backend and native version, multiplexer and its version, pane geometry, message IDs and check date in the candidate design. For a backend supporting `bracketed_paste` framing, capture bracketed paste on each multiplexer and check that the Director's turn continues during busy or streaming output without receiving Escape.

For delivery reconciliation changes, follow the [message reconciliation and delivery diagnostics cases](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#message-reconciliation-and-delivery-diagnostics). Record delivery and observation independently, including on the default macOS database path layout. Keep PTY byte and database observations distinct from native receipt, and record any environment coverage gaps.

## Testing and release acceptance

[SPEC §9 Testing strategy](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#9-testing-strategy) states the conformance levels; this section covers how the CAFleet test suite and release process check them.

### Native screen conformance

Run `mise //:proof` and `mise //:test` to replay the files in `assets/conformance/screens/` through the independent Lean and Rust paths for [detection conformance](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#93-detection-conformance). Validate every capture, including uncited screens, and derive required citation subjects from each implementation's backend registry. Keep synthetic Rust cases inline. Test Director registration with a live editor independently of replay.

For every `unsubmitted_literal` fixture, replay the screen, extract the composer text and compare it with `expected_literal`, including the operation prefix.

Use representative runtime scenarios to check [submission proof](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#submission-proof). A draft that persists after the submit key keeps verification pending until the deadline. Check that the runner then records `uncertain` with cause `submit_unconfirmed` at stage `submitted` without sending a second submit key. As a positive control, verify that consistent observations of an empty editor confirm submission before the deadline.

### Native screen recording

Use the repository's `cafleet-screen-refresh` skill to record installed frontends in disposable fleets, compare native screens with the detected events and check inbox delivery on each multiplexer. Keep the raw traces private. Review each new layout and its expected result before adding a sanitized recording.

Add each converted screen under its screen ID in `screens` of `assets/conformance/screens/<backend>.json` and reference it under each subject it evidences in `citations`. Record `native_version` and any `composer_evidence` on the screen. Preserve separately captured scenarios even when their cells match. It derives `cell_backgrounds` from the capture grid's per-cell `bg` and `cell_styles` from its per-cell foreground, faint, bold and inverse attributes, and fixture replay writes each row's text first, then applies the background and style runs over the written cells ([SPEC Fixture replay and expected observation](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#fixture-replay-and-expected-observation)). The conversion records `expected_observation` with the values the capturer verified on the live screen, and any change that alters detector output updates the affected screens' `expected_observation` in the same change. The terminal-screen parser gives a continuation cell default attributes whenever its leading cell receives a wide character, both on the runtime screen and in replay, so replay writes a run's attributes onto the leading cell and leaves the continuation cell to the parser. Use the [fixture schema and replay oracle](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#93-detection-conformance) to validate the converted screen.

### Terminal conformance vectors

Keep vectors in the ordered JSON array at [`spec/terminal-vectors.json`](https://github.com/himkt/cafleet/blob/main/spec/terminal-vectors.json). The Lean replay driver and the inline Rust tests in `src/runtime/transport.rs` validate and replay each vector in order. Follow the [terminal conformance guide](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#92-terminal-conformance-vectors) and use the vector ID and first differing step or field to investigate a failure.

### Storage deadline mechanisms

A runner SQLite attempt enforces the storage deadlines that SPEC states as outcomes: it replaces the connection's default five-second busy wait with its bounded budget, cancels long-running statements within that deadline and restores the prior handler and connection hooks after the attempt.

### Release acceptance

Verify release build isolation in a fresh copy with the guide, Lean sources, terminal vectors and recorded screens removed. Run `mise //:build` and exercise the publication workflow's build and packaging commands for each configured target in a clean tool environment with Lean and Lake absent and automatic provisioning disabled. Inspect dependencies and package contents, then run setup from the stripped build and compare the database schema and installed asset bytes with a full-input build.

Acceptance evidence for every declared detector, composer and answer capability consists of synthetic terminal replay and real native PTYs on each registered multiplexer.

The release minimum is a real interactive permission request under Claude's native `default` policy and under Codex's native `on-request` policy with `workspace-write`, each on both tmux and herdr. Acceptance records pin exact installed CLI versions alongside the candidate CAFleet version, and their permitted disposable fixtures actually reach the native approval surface. Every minimum case demonstrates blocked-model-independent detection, a committed actionable event/inbox record, Director receipt and a preserved original request. Separate fresh requests cover verified Director-auto allow and deny, user-authorized responses under non-auto/unknown modes, manual original-surface input and a user-executed complete bound command. The records show zero response bytes before required user permission. Missing native availability, unknown coverage or an unobserved required case fails overall feature acceptance; unknown coverage is only the compatibility path for other versions/backends. Apply the declared acceptance gates for every exercised backend.

Automatic-mode acceptance covers Claude `auto` and Codex `approve-for-me` on both tmux and herdr, with automatic review available for the account and model: the omitted-default launch, an auto-approved fixture, an auto-refused fixture whose refusal the member routes to the Director, and, where the native host shows one, an escalated form answered allow and deny. A later-version case repeats the launch, auto-approved, auto-refused and escalated cases on a native version newer than the current native recordings, recording each UI difference that failed to match. A fixture that does not produce its intended screen is a recorded limit for that backend, not a pass.

Delivery acceptance covers every bundled backend on each registered multiplexer, using isolated native sessions and databases and benign marker commands:

| Case | Required evidence |
|---|---|
| Backend selection | Detection, both composer operations and each available semantic answer select by backend and retain actual run/capture identities |
| Native operation plans | A message preview and a direct prompt each create a native user turn. Native exec runs a harmless marker command and exposes its result. |
| Fallback operation | An operation without a plan follows the rule-5 fallback sequence of [SPEC Delivery method and interaction priority](https://github.com/himkt/cafleet/blob/main/spec/SPEC.md#delivery-method-and-interaction-priority) and explicit fallback results |
| Busy composer | Explicit input follows rule 4 and waits for an empty editor. With no earlier explicit input, verify notification insertion into an eligible draft. |
| Interaction deferral | Permission and question remain open with no Escape/literal bytes; answering on the original native surface yields closure, the queued prompt first and then the pending preview, without another send |
| Adversarial transition | A candidate or superseding interaction appearing during chunks/settles stops the write at its complete prefix, keyboard/pointer input there leaves the write running, and observer/owner loss and partial stages follow the complete-prefix stop outcomes |
| Durable retry | A queued prompt or exec drains by fallback and retains one ID/digest after composer changes and repeated queries; duplicate keys, conflicting digests, lost replies and storage failures avoid duplicate dispatch |
| Deferred failure and liveness | After closure with a busy pane lock and no further output/commands, the runner timer either delivers when the lock frees or publishes not submitted at the deadline; temporary storage/observer failure and terminal-commit recovery preserve FIFO/result visibility |
| Schema and reporting | Fresh-schema initialization, canonical digest validation, referential integrity, sequence preservation, self-send/no-pane output and durable reason/state projection for ordinary and history receipts |

Run each submission probe separately for every bundled backend on both tmux and herdr using the installed evidence versions. Verify versions from the capturing server's pane. Record commands, screen fixtures, literal and submit bytes, and timing. Identify the actual stage at each intervention.

| Operation and probe | Required result |
|---|---|
| Prompt and exec separately, pointer at 0.3 s | Hover, wheel and click during settle or between chunks leave the write running. Verify submission for unchanged text and revocation of any permission token. |
| Verified prompt and exec separately, type `x` at 0.3 s | A visible edit that persists through the pre-submit check withholds Enter. Verify `uncertain` with `literal_mismatch` at stage `partial`. |
| Verified prompt and exec separately, key racing the final check | A key arriving between the last check and Enter can join submission. Record the submitted text and post-submit result. |
| Verified prompt and exec separately, ineffective submit key | Post-submit verification ends as `uncertain/submit_unconfirmed` at stage `submitted`. |
| Uncertain prompt or exec, with and without composer verification | A queued exec and a notification both wait for receipt reconciliation. After a possible explicit literal write, notification admission also waits for fresh, verified empty chat. |
| Staged message, pointer or keyboard at 0.3 s | Check that activity restarts timing, the new leading text selects the interval and the row stays `sent`. |
| Message write boundaries | Zero bytes leave the message `queued`, a short or uncertain write yields `uncertain`, and a complete write becomes `sent` before Enter. Finish a known open paste frame before forwarding human input. |
| Codex messages at 1007 and 1037 bytes | Check each numbered part and its framing, verify exact reassembly and confirm the next message arrives. |

Unit tests also exercise interaction stops, close-stage failures, schema constraints, projection and recovery. Measurements establish submitted native input separately from model consumption, permission decisions and command completion.

Live acceptance records carry the source/installed CAFleet version, native CLI version, native configuration/mode, matched rule and answer IDs, request identity/token, receipt/stage, multiplexer, terminal size, cwd and metadata evidence. They include a permitted operation, an ordinary command failure after allow, an actual permission refusal, an approval that blocks the model, both supported answer routes and observed continuation. The exercised cases cover stale tokens/epochs/events, same/different operation keys, a second answer for an already answered episode, partial writes/lost replies, redraw, fragmented ANSI/UTF-8, primary/alternate screens, resize, title-only prompts, question/trust/update screens, transcript quotes, identical requests, concurrent human/output/input, slow display, database locks, event-channel pressure, startup compensation, runner hard kill and deletion. Unavailable native modes or unobserved cases remain explicit coverage limits and cannot pass the required release gate.

Acceptance also covers these transport, lifecycle and persistence cases:

- Exact child argv for the selected native policy, with native/managed restrictions and sandbox boundaries preserved.
- Equal run IDs across sibling databases, and replacement at an unchanged path.
- A held write transaction and a long statement, showing that restoration and exit are independent of the connection's default timeout.
- A child exiting while its descendant holds the slave, exit during a stalled display and a locked database, and deadline-bounded terminal restoration.
- Timeout followed by the original runner's recovery, and concurrent recovery attempts.
- A command containing a known secret, which is absent from every database/message field.
- Hard kill with uncommitted transitions, loss closure after a committed opening, concurrent recovery, interruption during recovery, and deregistration before recovery with archived rather than fabricated inbox records.
- A live unlinked lock resolved by `member delete`, verified death, unknown identity reporting `live_or_unreachable` and concurrent database-only recovery.
- Cross-invocation accepted-then-failed-stamp recovery, queued-then-drained delivery after interaction closure, disconnected partial writes, receipt retirement followed by a delayed request, and a lost explicit-command stdout result.
- Every registered backend's omitted-policy argv and each adapter-declared explicit policy.
