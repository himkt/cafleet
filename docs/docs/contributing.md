# Contributing

Develop changes through reviewed designs and the bundled CAFleet workflows, running repository tasks through their full mise monorepo paths. Start at the [specification guide](https://github.com/himkt/cafleet/blob/main/SPEC.md) for operations and their Lean contracts.

## Project structure

| Entry | Responsibility |
|---|---|
| `src/` | Rust CLI, typed synchronous SQLite broker and multiplexer/process adapters. The CLI embeds the shipped assets and the executable SQLite schema. |
| `crates/cafleet-terminal/` | Portable VT screen model and terminal input classifier. The `pty` feature adds Unix PTYs, attached terminals, and synchronous sessions on Linux and macOS. |
| `assets/` | The binary embeds installed skills and references in `assets/skills/`, permission presets in `assets/presets/`, Director goal tools in `assets/extensions/` and leaves native recordings in `assets/conformance/screens/` for conformance tests. |
| `docs/` | Independent operator documentation and its Node/pnpm site tooling |
| `SPEC.md` | Reader guide and database schema |
| `lean/` | Executable contracts, proofs and conformance checks |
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

### Go port development

Keep the current Rust build, test and install workflow during coexistence. Run `mise //:go-test` for candidate tests and `mise //:go-build` to cross-build the release targets into `target/go-candidate/` and check the native executable's version. Both tasks regenerate assets through `mise //:go-generate` before compiling and run with `CGO_ENABLED=0`. For an offline build in a stripped checkout, provision Go and the required module cache, then run `mise run --skip-tools //:go-build`.

Run `mise //:go-parity` to build the same-version Rust reference and compare embedded inputs, CLI version output, protocol clocks, terminal observations and SQLite lock contention. Keep parity state in disposable homes, configurations, databases, runtime directories and sessions. Run `mise //:go-race` on a supported native host with a C compiler to check the Go candidate with the race detector. This testing task enables cgo.

The root Go package `cafleet` exposes `Version` and `SchemaSQL` as strings and `Skills`, `Presets` and `Extensions` as `map[string]string`. The generator in `internal/cmd/genassets` reads `VERSION` (one `X.Y.Z` line ending in a newline), the shared `assets/schema.sql` and the shipped asset roots. It atomically replaces the ignored `cafleet_generated.go` with deterministic Go source. The shared schema preserves the Rust schema bytes and initialization behavior.

Keep Rust tests inline and use Go's `testing` package in `_test.go` files beside the owning code. Share versioned native screen inputs and keep synthetic fixtures in the owning tests. Use test-only entry points for internal parity scenarios and compare effects such as command output, persisted rows and child bytes.

### Proofs and runtime tests

Change observable behavior in the owning module under `lean/Spec/` and connect the decision to its public conformance entry point. Import every module through `lean/Spec.lean` and keep imports acyclic. Label checked declarations with `[spec_entry]` in their defining modules. Group guide entries by operation and shared guarantees. Link representative contracts by defining module and verify affected links and inbound anchors when changing the guide. Compare the parser's public commands with the task map and CLI reference when changing the command inventory.

Keep executable scenarios in `lean/*Review.lean`. The proof task runs every matching file.

State required theorem obligations with independent propositions in the verifier and review the `#print axioms` output when adding a result. Run `mise //:proof` locally on Linux or macOS. CI checks Lean on Ubuntu and Rust on both platforms. The proof task builds a temporary copy with the pinned Lean and Lake versions, treats warnings as errors and checks the module graph, independently stated theorem types and axiom dependencies. Each checked declaration's transitive axiom dependencies must be among `propext`, `Classical.choice` and `Quot.sound`.

Run `mise //:test` separately to check the Rust implementation. Verify command output, database changes and terminal writes in tests that exercise the corresponding behavior. Use the guide’s operation links to identify the guarantees to check.

| Model and contract | What to verify in Rust |
|---|---|
| `Layout.lean` · Manage member panes | In `src/multiplexer/layout.rs`, check that `admits` uses a nonnegative height, a positive representable count after insertion and the fixed 14-row allowance plus native chrome. The short overflow window test covers the first member of an empty overflow column separately. |
| `Messaging.lean` · Follow a message | Check `QUEUED_HEAD` in `src/broker/messaging.rs` against reservation priority, least message ID with reversed timestamps, and ownership on release and retry. |
| `Messaging.lean` · Recipient PTY delivery | Compare `PendingAccounting::retry` in `src/runtime/preview/accounting.rs` with the rollback and retry scenarios in `src/runtime/service.rs`. Check exclusive takeover in `src/runtime/recovery.rs` even at zero recorded progress. |
| `Input.lean` · Recover interrupted input | Check `reserve_pending` in `src/runtime/input.rs` for the distinction between a confirmed insert and a receipt reread. Check the pane lock and runner synchronization in `src/runtime/input_client.rs` and the conditional settlement in `src/broker/runtime/inputs.rs`. |
| `Input.lean` · Deliver terminal input | Compare `advance_zero_transition` and `finalize_zero_bytes` in `src/runtime/input.rs` with the tests for retained handoffs, expiry, suffix writes and reconciliation after possible progress. |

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

Implement launch policy and literal argv in the typed backend adapter. Put native screen predicates, editor behavior, submission plans and answer stages in that backend's Rust module. Member behavior applies across native versions. Update [backend terminal behavior](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-terminal-behavior) and its native evidence together.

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

Apply the [role requirements](https://github.com/himkt/cafleet/blob/main/SPEC.md#role-requirements). For native host capabilities, use official documentation and the installed `--help` and `--version` output. For the Director PTY requirement, collect native PTY fixtures for the declared frontend at the proposed minimum version and run the [Director delivery probe](#run-a-cafleet-director-delivery-probe). For Member evaluation, exercise each approval form the default mode can render and its request-bound allow and deny plans. Record geometry limits, including clipping and wrapping. Use the table below when claiming optional coverage.

Record `yes` when every applicable requirement is established. Record `no` with the observed failure or the requirement still to establish. Ship each role marked `yes`. In the [backend bindings](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/coding-agents.md), publish the current verdicts and goal mechanism. Declare the preview frontend and minimum version in the shipped `director_pty` capability. Update the backend's Role eligibility rows and runtime bindings in `assets/skills/cafleet/coding-agents.md`. Keep evaluation records in the candidate design.

| Capability | Required native evidence |
|---|---|
| Permission detection | Live captures of each permission form the claimed policies reach. |
| Composer plans | For prompt and native exec each, empty-composer, typed-literal and post-submit captures with separate literal and submit-key stages. |
| Request-bound answers | Allow and deny pre-stage captures and a continuation capture for each decision. Pin single-request semantics, focus/key stages, request-token revalidation and human/output race behavior. |

Every claimed detector/composer/answer capability requires CAFleet-owned positive and adversarial replay fixtures, including redraw, wrapping, fragmented ANSI/UTF-8, alternate screens, competing forms and quoted transcript false positives. Every capture is real native PTY evidence from the installed native version on each registered multiplexer, including concurrent output/input and the observed-state race boundary. A submission plan is measured, not an assumed Enter mapping. [Release acceptance](#release-acceptance) owns the minimum policies, evidence fields and fault cases. A launch-help probe supplies no detector/composer/answer claim; missing minimum native evidence fails feature acceptance.

### Run a CAFleet Director delivery probe

Use the candidate executable from the isolated release build and configure disposable backend homes. Run the probe on tmux and herdr against the frontend at the minimum version listed in the candidate's PTY delivery requirements. Use the [backend bindings](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/coding-agents.md) for selection and [Recipient PTY delivery](https://github.com/himkt/cafleet/blob/main/SPEC.md#recipient-pty-delivery) for expected outcomes.

1. Create a fresh short absolute directory, such as one from `mktemp -d`, so the member runtime socket path fits. Run `cafleet setup --database-url <probe-url>` with a SQLite URL for a new database in that directory. Use the same URL on every CAFleet command in the probe.
2. Start the candidate with `cafleet launch --database-url <probe-url> -- COMMAND [ARG...]` using the [interactive frontend](concepts/director.md#launch-and-register). Have the agent run `cafleet fleet create --name <name> --coding-agent <backend> --database-url <probe-url>`. Record the fleet and Director IDs, compare the JSON placement label with the live window label and confirm the wrapper binds only once. Verify live Director delivery status before creating a member.
3. Spawn a Member-eligible probe with a literal assignment to run the generated `READY COMMAND` and end its turn. Verify the generated identities and the non-default database argument. From a separate shell run `cafleet message send --from-member-id <probe-id> --to-member-id <director-id> --database-url <probe-url> "<text>"`. Swap endpoints for the return path. Record each receipt ID and timestamp and verify exact body retrieval with `message show --json`, including both endpoints and a null event association for an ordinary message.
4. Exercise idle and busy delivery, resume, dialogs, resize, split paste, long messages and message-ID ordering on both roles. Record PTY bytes, timestamps, native submissions, stored rows and geometry. Verify that a draft holds delivery and editing disarms [automatic submission](concepts/director.md#automatic-submission) even after restoring the reference. Clear the ID, check the hold, submit a lookup request manually and observe a fresh empty frame before continuation. Check zero-byte retry, delayed accounting and the fit boundary of the fetch reference. For both roles, assert the exact inline or fetch PTY literal and retrieve the exact body from the isolated database after each boundary trial, including after resize. A complete recorded write marks the row `sent`. For a bound event, verify the message and event association, identities and canonical payload on that database, then derive `permission inspect` from the verified IDs and isolated URL for an open request.
5. Open a dialog, send the last ordinary member's report, delete that member and close the dialog. Confirm receipt by message ID with no ordinary runner left. Check self-send through the same PTY path and confirm `fleet create` refuses an unwrapped Director. After wrapper exit, check terminal restoration and retained messages by ID.
6. Record backend and native version, multiplexer and its version, pane geometry, message IDs and check date in the candidate design. For a backend supporting `bracketed_paste` framing, capture bracketed paste on each multiplexer and check that the Director's turn continues during busy or streaming output without receiving Escape.

### Recipient delivery evidence

For message reconciliation, record PTY bytes, durable state and native consumption separately. Include the default macOS database layout. Exercise a busy reader that forces accounting rollback after a complete write. Observe a later sweep record the original attempt without another write for each recipient role. Check that a fresh accounting failure waits for the next eligible sweep and record any environment coverage gaps.

## Testing and release acceptance

Check observable behavior at the shortest independent level that can establish each requirement. Use the [test selection rule](https://github.com/himkt/cafleet/blob/main/.claude/rules/code-quality.md#test-placement) for test placement and shared helpers.

### Native screen conformance

Run `mise //:test` to replay the files in `assets/conformance/screens/` for [backend terminal behavior](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-terminal-behavior). Validate every capture, including uncited screens, and derive required citation subjects from the backend registry. Keep synthetic Rust cases inline. Test Director registration with a live editor independently of replay.

For every `unsubmitted_literal` fixture, replay the screen, extract the composer text and compare it with `expected_literal`, including the operation prefix.

Use representative runtime scenarios to check [submission verification](https://github.com/himkt/cafleet/blob/main/SPEC.md#shared-terminal-guarantees). A draft that persists after the submit key keeps verification pending until the deadline. Check that the runner then records `uncertain` with cause `submit_unconfirmed` at stage `submitted` without sending a second submit key. As a positive control, verify that consistent observations of an empty editor confirm submission before the deadline.

### Native screen recording

Use the repository's `cafleet-screen-refresh` skill with the candidate executable, isolated homes and databases, and disposable tmux and herdr sessions. Record native screens, compare them with the detected events, and check inline and fetch inbox delivery and exact body recovery for both roles on each multiplexer. Keep the raw traces private. Review each new layout and its expected result before adding a sanitized recording.

Add each converted fixture by screen ID to `screens` in `assets/conformance/screens/<backend>.json`. Encode geometry family membership in the screen ID and notification membership and role in `notification_evidence`. Keep explicit `citations` for the remaining semantic subjects, including prompt cases outside the derived matrix. Record `native_version`, applicable `composer_evidence` and the `expected_observation` values verified on the live screen. Preserve separate captures even when their cells match and update affected expected observations when detector behavior changes.

Derive `cell_backgrounds` from the capture grid's per-cell `bg` and `cell_styles` from its per-cell foreground, faint, bold and inverse attributes. Fixture replay writes each row's text before applying the background and style runs. For a wide character, replay applies the run's attributes to the leading cell and lets the terminal-screen parser assign default attributes to the continuation cell, just as it does at runtime. See [Native screen conformance](#native-screen-conformance) and validate the fixture against the [detection contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-terminal-behavior).

### Storage deadline mechanisms

A runner SQLite attempt uses a bounded budget in place of the connection’s default five-second busy wait, cancels long-running statements within that deadline and restores the prior handler and connection hooks after the attempt.

### Release acceptance

Build the candidate in an isolated checkout with the normal release version and run `mise //docs:build` for the site. Preserve the active fleet’s installed executable and assets. Verify fresh setup in isolated homes, including the versioned schema and packaged skill, preset and extension bytes. Launch disposable tmux and herdr fleets with the candidate. Verify that an explicitly selected database from a different release is refused before mutation and that its database and existing sidecars retain their bytes. Inspect the old history with its matching release. Verify the candidate’s control protocol 3 and refusal of a version 2 frame before dispatch.

Verify release build isolation in a fresh copy without `SPEC.md`, `lean/` or recorded screens. Run `mise //:build` and exercise the publication workflow's build and packaging commands for each configured target in a clean tool environment with Lean and Lake absent and automatic provisioning disabled. Inspect dependencies and package contents, then run setup from the stripped build and compare the database schema and installed asset bytes with a full-input build.

Acceptance evidence for every declared detector, composer and answer capability consists of synthetic terminal replay and real native PTYs on each registered multiplexer.

The release minimum is a real interactive permission request under Claude's native `default` policy and under Codex's native `on-request` policy with `workspace-write`, each on both tmux and herdr. Acceptance records pin exact installed CLI versions alongside the candidate CAFleet version, and their permitted disposable fixtures actually reach the native approval surface. Every minimum case demonstrates blocked-model-independent detection, a committed actionable event/inbox record, Director receipt and a preserved original request. Separate fresh requests cover verified Director-auto allow and deny, user-authorized responses under non-auto/unknown modes, manual original-surface input and a user-executed complete bound command. The records show zero response bytes before required user permission. Acceptance requires native availability and direct evidence for every required case. Apply the declared acceptance gates for every exercised backend.

Automatic-mode acceptance covers Claude `auto` and Codex `approve-for-me` on both tmux and herdr, with automatic review available for the account and model: the omitted-default launch, an auto-approved fixture, an auto-refused fixture whose refusal the member routes to the Director, and, where the native host shows one, an escalated form answered allow and deny. A later-version case repeats the launch, auto-approved, auto-refused and escalated cases on a native version newer than the current native recordings, recording each UI difference that failed to match. A fixture that does not produce its intended screen is a recorded limit for that backend, not a pass.

Delivery acceptance covers every bundled backend on each registered multiplexer, using isolated native sessions and databases and benign marker commands:

| Case | Required evidence |
|---|---|
| Backend selection | Detection, both composer operations and each available semantic answer select by backend and retain actual run/capture identities |
| Native operation plans | A fetch reference and a direct prompt each create a native user turn. Exact message lookup verifies the original payload. Native exec runs a harmless marker command and exposes its result. |
| Busy composer | Both explicit input and notifications wait for verified empty chat. After a reserved notification clears, observe eligible explicit input before the next fresh notification. Check release of a due draft before the next inbox sweep in the controlled runner case. |
| Interaction deferral | Permission and question remain open with no Escape/literal bytes; answering on the original native surface yields closure, the queued prompt first and then the pending preview, without another send |
| Adversarial transition | A candidate or superseding interaction appearing during chunks/settles stops the write at its complete prefix, keyboard/pointer input there leaves the write running, and observer/owner loss and partial stages follow the complete-prefix stop outcomes |
| Durable retry | A queued prompt or exec uses the measured submission plan and retains one ID/digest after composer changes and repeated queries; duplicate keys, conflicting digests, lost replies and storage failures avoid duplicate dispatch |
| Deferred failure and liveness | After closure with a busy pane lock and no further output/commands, the runner timer either delivers when the lock frees or publishes not submitted at the deadline; temporary storage/observer failure and terminal-commit recovery preserve deferred-input FIFO and result visibility |
| Schema and reporting | Fresh-schema initialization, canonical digest validation, referential integrity, sequence preservation, self-send/no-pane output and durable reason/state projection for ordinary and history receipts |

Run each submission probe separately for every bundled backend on both tmux and herdr using the installed evidence versions. Verify versions from the capturing server's pane. Record commands, screen fixtures, literal and submit bytes, and timing. Identify the actual stage at each intervention.

| Operation and probe | Required result |
|---|---|
| Prompt and exec separately, pointer at 0.3 s | Hover, wheel and click during settle or between chunks leave the write running. Verify submission for unchanged text and revocation of any permission token. |
| Verified prompt and exec separately, type `x` at 0.3 s | A visible edit that persists through the pre-submit check withholds Enter. Verify `uncertain` with `literal_mismatch` at stage `partial`. |
| Verified prompt and exec separately, key racing the final check | A key arriving between the last check and Enter can join submission. Record the submitted text and post-submit result. |
| Verified prompt and exec separately, ineffective submit key | Post-submit verification ends as `uncertain/submit_unconfirmed` at stage `submitted`. |
| Uncertain prompt or exec | A queued exec and a notification both wait for receipt reconciliation. After a possible explicit literal write, notification admission also waits for fresh, verified empty chat. |
| Staged message, pointer or keyboard at 0.3 s | Verify that editing disarms Enter, motion alone preserves eligibility and the recorded row stays `sent`. |
| Message write boundaries | Zero bytes leave the message `queued`, a short or uncertain write yields `uncertain`, and a complete write becomes `sent` before Enter. Finish a known open paste frame before forwarding human input. |
| Message reference fit on both roles | Use a pane that holds the reference and a pane where it cannot fit. Check exact reference bytes and body lookup at the passing boundary, zero bytes while held, and delivery after fresh admissible output. Exercise ordinary and bound records. |

Unit tests also exercise interaction stops, close-stage failures, schema constraints, projection and recovery. Measurements establish submitted native input separately from model consumption, permission decisions and command completion.

Live acceptance records carry the source/installed CAFleet version, native CLI version, native configuration/mode, matched rule and answer IDs, request identity/token, receipt/stage, multiplexer, terminal size, cwd and metadata evidence. They include a permitted operation, an ordinary command failure after allow, an actual permission refusal, an approval that blocks the model, both supported answer routes and observed continuation. The exercised cases cover stale tokens/epochs/events, same/different operation keys, a second answer for an already answered episode, partial writes/lost replies, redraw, fragmented ANSI/UTF-8, primary/alternate screens, resize, title-only prompts, question/trust/update screens, transcript quotes, identical requests, concurrent human/output/input, slow display, database locks, event-channel pressure, startup compensation, runner hard kill and deletion. Unavailable native modes or unobserved cases remain explicit coverage limits and cannot pass the required release gate.

Acceptance also covers these transport, lifecycle and persistence cases:

- In the controlled startup fixture, capture the computed permission segment in the test-only sink before the prepared acknowledgment. Compare it with the positional slice of the synthetic child’s actual argv and with independently expected tokens for the declared mode. Use distinct prompt, model and unrelated flag values and require the sink to contain exactly the permission tokens.
- On tmux and herdr, run the candidate binary through the isolated native shim and compare the positional permission slice of the real child argv with resolved mode and independently expected tokens. Use a distinctive valid startup prompt and supported native model and flags. Keep the journal, provider records, command arguments, snapshots, traces and raw errors in a private working directory. Export only an allowlisted report with versions, backend, mode, permission tokens and comparison status or a fixed failure checkpoint. Scan the report for the prompt, model and unrelated argument markers before export, including on failure.
- Equal run IDs across sibling databases, and replacement at an unchanged path. Verify permission frame authority from the envelope and answer binding from the current request token.
- Balanced overflow placement, safe refill, shared-window skip, and identity preservation across live layout changes and deletion.
- Identical flat doctor checks on terminal and redirected stdout, with the same check order and values in JSON.
- A held write transaction and a long statement, showing that restoration and exit are independent of the connection's default timeout.
- A child exiting while its descendant holds the slave, exit during a stalled display and a locked database, and deadline-bounded terminal restoration.
- Timeout followed by the original runner's recovery, and concurrent recovery attempts.
- A command containing a known secret, which is absent from every database/message field.
- Hard kill with uncommitted transitions, loss closure after a committed opening, concurrent recovery, interruption during recovery, and deregistration before recovery with archived rather than fabricated inbox records.
- A live unlinked lock resolved by `member delete`, verified death, unknown identity reporting `live_or_unreachable` and concurrent database-only recovery.
- Cross-invocation accepted-then-failed-stamp recovery, queued-then-drained delivery after interaction closure, disconnected partial writes, receipt retirement followed by a delayed request, and a lost explicit-command stdout result.
- Every registered backend's omitted-policy argv and each adapter-declared explicit policy.
