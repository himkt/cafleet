# Contributing

Develop changes through reviewed designs and the bundled CAFleet workflows, running repository tasks through their full mise monorepo paths. Start at the [specification guide](https://github.com/himkt/cafleet/blob/main/SPEC.md) for operations and their Lean contracts.

## Project structure

| Entry | Responsibility |
|---|---|
| `cmd/cafleet/` | Go CLI entry point |
| `internal/` | SQLite broker, native runtime, terminal handling, multiplexer adapters and asset generator |
| `assets/` | Executable SQLite schema, embedded skills, presets and extensions, and native recordings for conformance tests |
| `docs/` | Independent operator documentation and its Node/pnpm site tooling |
| `SPEC.md` | Reader guide and database schema |
| `lean/` | Executable contracts, proofs and conformance checks |
| `design-docs/` | Numbered design documents and local evidence |

## CLI boundaries

Broker queries return typed records; CLI presenters construct wire output. Shared diagnosis validates database identity and schema. Keep durable storage separate from synchronous notification, runner-owned preview retries, input ownership and multiplexer I/O. Required state fails at its read boundary. Preserve process pipe draining, owned-child cleanup, pane ownership compensation and layout cleanup.

Select tests that expose distinct material failures or supply required conformance evidence. Follow the [test placement rule](https://github.com/himkt/cafleet/blob/main/.claude/rules/code-quality.md#test-placement) when adding unit tests.

Keep Go screen modeling, input classification and terminal I/O behind the CLI's terminal boundary. Process identity, owned-child supervision and scheduling belong in their owning packages.

## Development

```bash
git clone https://github.com/himkt/cafleet.git
```

Enter the checkout and run the root build and install tasks with mise. The root tool configuration pins the Go toolchain. A build generates its embedded inputs and produces `target/release/cafleet` with `CGO_ENABLED=0`.

```bash
mise //:build
```

```bash
mise //:install
```

Run `cafleet setup` after installing the built version. Use an isolated home and database for setup and live tests while an installed fleet is active.

Run `mise //:test`, `mise //:lint`, and `mise //:typecheck` for Go CLI changes. Run `mise //:go-race` on a supported native host with a C compiler and use `mise //:coverage` for CLI line coverage. CI checks the CLI on Linux and macOS. See the [command rule](https://github.com/himkt/cafleet/blob/main/.claude/rules/commands.md) for task discovery and argument forwarding.

The generator in `internal/cmd/genassets` reads `VERSION`, the executable schema in `assets/schema.sql` and the shipped asset roots. It writes deterministic Go source to the ignored `cafleet_generated.go`. Use the build task to regenerate that file before compiling.

Keep Go unit tests in `_test.go` files beside the owning code. Share versioned native screen inputs and keep synthetic fixtures in the owning tests. Use controlled dependencies to check return values, state transitions and output bytes.

### Proofs and runtime tests

Change observable behavior in the owning module under `lean/Spec/` and connect the decision to its public conformance entry point. Import every module through `lean/Spec.lean` and keep imports acyclic. Label checked declarations with `[spec_entry]` in their defining modules. Group guide entries by operation and shared guarantees. Link representative contracts by defining module and verify affected links and inbound anchors when changing the guide. Compare the parser's public commands with the task map and CLI reference when changing the command inventory.

Keep executable scenarios in `lean/*Review.lean`. The proof task runs every matching file.

State required theorem obligations with independent propositions in the verifier and review the `#print axioms` output when adding a result. Run `mise //:proof` locally on Linux or macOS. CI checks Lean on Ubuntu and the Go runtime on Linux and macOS. The proof task builds a temporary copy with the pinned Lean and Lake versions, treats warnings as errors and checks the module graph, independently stated theorem types and axiom dependencies. Each checked declaration's transitive axiom dependencies must be among `propext`, `Classical.choice` and `Quot.sound`.

Use the specification guide’s operation links to select the guarantees affected by a change. Run `mise //:test` for the Go tests. For changes to native interactions, verify the affected behavior in an isolated session.

| Model and contract | What to verify in Go |
|---|---|
| `Layout.lean` · Manage member panes | Check the available height, the representable count after insertion, and the fixed 14-row allowance plus native chrome. Exercise the first member of an empty overflow column separately. |
| `Messaging.lean` · Follow a message | Check reservation priority, least message ID with reversed timestamps, and ownership on release and retry. |
| `Messaging.lean` · Recipient PTY delivery | Exercise accounting rollback and retry without a second terminal write. Check exclusive takeover even at zero recorded progress. |
| `Input.lean` · Recover interrupted input | Distinguish a confirmed insert from a receipt reread. Check pane locking, runner synchronization and conditional settlement. |
| `Input.lean` · Deliver terminal input | Exercise retained handoffs, expiry, suffix writes and reconciliation after possible progress. |

The models assume atomic transactions, correct ownership checks and exclusive writers. A retry from the beginning requires evidence of zero cumulative bytes under that exclusion. A short write followed by its remaining suffix counts as one attempt. Check these assumptions against SQLite state and the bytes written to the child. Verify native execution and progress separately.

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

Implement launch policy, literal argv and submission plans in the backend adapter. Keep native screen predicates, editor recognition and observed answer stages with the corresponding detector. Member behavior applies across native versions. Update [backend terminal behavior](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-terminal-behavior) and its native evidence together.

These herdr references, pinned to commit `5608de0608918aba2f9d501e7793b984a0ca9cfa`, provide implementation patterns; each CAFleet backend still requires its own native contract and acceptance evidence.

| Pinned reference | Purpose |
|---|---|
| [Backend manifests](https://github.com/herdrdev/herdr/tree/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/detect/manifests) | Backend-specific live-screen/title rules and controls that distinguish current forms from old transcript text. |
| [Manifest evaluator](https://github.com/herdrdev/herdr/blob/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/detect/manifest.rs) | Region extraction, priority and combined matching conditions for adapting rules with explicit conflicts. |
| [Pane processing](https://github.com/herdrdev/herdr/blob/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/pane.rs) | Ordered PTY-byte processing into terminal state and detector observations. |
| [Terminal snapshots](https://github.com/herdrdev/herdr/blob/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/pane/terminal.rs) | Live screen and title evidence without treating scrollback as a current request. |

Map herdr’s broad `blocked` state into CAFleet’s typed interaction classes, returned-result observations and input-eligibility states. Questions, trust and update screens retain their own classes; a permission request needs the live operation and choice/input region together. Conflicting strongest rules produce an unknown interaction and preserve the native surface. CAFleet owns its runner, classification, persistence and notification; herdr APIs remain diagnostic, not runtime detection dependencies.

Use terminal APIs behind deterministic transport interfaces. Keep OS process identity and supervision in the host boundary, with platform checks beside the relevant calls. Preserve bounded shutdown independently of SQLite waits.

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

For each new detector, composer or answer capability, capture the native behavior on each supported multiplexer. Record the frontend version, pane geometry and observed result. For submission and permission handling, verify the input bytes and the resulting native state. Add [replay fixtures](#native-screen-recording) and adversarial Go tests for redraws, fragmented ANSI and UTF-8, alternate screens, competing forms and quoted transcript text.

### Run a CAFleet Director delivery probe

Build the candidate with `mise //:build` and configure disposable backend homes. Run the probe on tmux and herdr against the frontend at the minimum version listed in the candidate's PTY delivery requirements. Use the [backend bindings](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/coding-agents.md) for selection and [Recipient PTY delivery](https://github.com/himkt/cafleet/blob/main/SPEC.md#recipient-pty-delivery) for expected outcomes.

1. Create a fresh short absolute directory, such as one from `mktemp -d`, so the member runtime socket path fits. Run `cafleet setup --database-url <probe-url>` with a SQLite URL for a new database in that directory. Use the same URL on every CAFleet command in the probe.
2. Start the candidate with `cafleet launch --database-url <probe-url> -- COMMAND [ARG...]` using the [interactive frontend](concepts/director.md#launch-and-register). Have the agent run `cafleet fleet create --name <name> --coding-agent <backend> --database-url <probe-url>`. Record the fleet and Director IDs, compare the JSON placement label with the live window label and confirm the wrapper binds only once. Verify live Director delivery status before creating a member.
3. Spawn a Member-eligible probe with a literal assignment to run the generated `READY COMMAND` and end its turn. Verify the generated identities and the non-default database argument. From a separate shell run `cafleet message send --from-member-id <probe-id> --to-member-id <director-id> --database-url <probe-url> "<text>"`. Swap endpoints for the return path. Record each receipt ID and timestamp and verify exact body retrieval with `message show --json`, including both endpoints and a null event association for an ordinary message.
4. Exercise idle and busy delivery, resume, dialogs, resize, split paste, long messages and message-ID ordering on both roles. Record PTY bytes, timestamps, native submissions, stored rows and geometry. Verify that a draft holds delivery and editing disarms [automatic submission](concepts/director.md#automatic-submission) even after restoring the reference. Clear the ID, check the hold, submit a lookup request manually and observe a fresh empty frame before continuation. Check zero-byte retry, delayed accounting and the fit boundary of the fetch reference. For both roles, assert the exact inline or fetch PTY literal and retrieve the exact body from the isolated database after each boundary trial, including after resize. A complete recorded write marks the row `sent`. For a bound event, verify the message and event association, identities and canonical payload on that database, then derive `permission inspect` from the verified IDs and isolated URL for an open request.
5. Open a dialog, send the last ordinary member's report, delete that member and close the dialog. Confirm receipt by message ID with no ordinary runner left. Check self-send through the same PTY path and confirm `fleet create` refuses an unwrapped Director. After wrapper exit, check terminal restoration and retained messages by ID.
6. Record backend and native version, multiplexer and its version, pane geometry, message IDs and check date in the candidate design. For a backend supporting `bracketed_paste` framing, capture bracketed paste on each multiplexer and check that the Director's turn continues during busy or streaming output without receiving Escape.

### Recipient delivery evidence

For message reconciliation, record PTY bytes, durable state and native consumption separately. Include the default macOS database layout. Exercise a busy reader that forces accounting rollback after a complete write. Observe a later sweep record the original attempt without another write for each recipient role. Check that a fresh accounting failure waits for the next eligible sweep and record any environment coverage gaps.

## Testing

Check observable behavior at the shortest independent level that can establish each requirement. Use the [test selection rule](https://github.com/himkt/cafleet/blob/main/.claude/rules/code-quality.md#test-placement) for test placement and shared helpers.

### Native screen conformance

Run `mise //:test` to replay the files in `assets/conformance/screens/` for [backend terminal behavior](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-terminal-behavior). Validate every capture, including uncited screens, and derive required citation subjects from the backend registry. Keep synthetic terminal cases in the owning Go packages. Test Director registration with a live editor independently of replay.

For every `unsubmitted_literal` fixture, replay the screen, extract the composer text and compare it with `expected_literal`, including the operation prefix.

Use representative runtime scenarios to check [submission verification](https://github.com/himkt/cafleet/blob/main/SPEC.md#shared-terminal-guarantees). A draft that persists after the submit key keeps verification pending until the deadline. Check that the runner then records `uncertain` with cause `submit_unconfirmed` at stage `submitted` without sending a second submit key. As a positive control, verify that consistent observations of an empty editor confirm submission before the deadline.

### Native screen recording

When a frontend introduces a new layout, capture it in a disposable session with an isolated home and database. Compare the visible screen with the detected event and derive the expected observation from the native screen. Keep raw traces private and review the sanitized fixture before adding it.

Add each converted fixture by screen ID to `screens` in `assets/conformance/screens/<backend>.json`. Encode geometry family membership in the screen ID and notification membership and role in `notification_evidence`. Keep explicit `citations` for the remaining semantic subjects, including prompt cases outside the derived matrix. Record `native_version`, applicable `composer_evidence` and the `expected_observation` values verified on the live screen. Preserve separate captures even when their cells match. When the detector changes, check the affected expectations against the native captures.

Derive `cell_backgrounds` from the capture grid's per-cell `bg` and `cell_styles` from its per-cell foreground, faint, bold and inverse attributes. Fixture replay writes each row's text before applying the background and style runs. For a wide character, replay applies the run's attributes to the leading cell and lets the terminal-screen parser assign default attributes to the continuation cell, just as it does at runtime. See [Native screen conformance](#native-screen-conformance) and validate the fixture against the [detection contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#backend-terminal-behavior).

### Storage deadline mechanisms

A runner SQLite attempt uses a bounded budget in place of the connection’s default five-second busy wait, cancels long-running statements within that deadline and restores the prior handler and connection hooks after the attempt.

## Releasing the CLI

Run the [bump workflow](https://github.com/himkt/cafleet/blob/main/.github/workflows/bump.yml) and choose the version increment. Review the generated pull request against the root `VERSION` file and check the [CI](https://github.com/himkt/cafleet/blob/main/.github/workflows/ci.yml), [documentation](https://github.com/himkt/cafleet/blob/main/.github/workflows/docs.yml) and [release](https://github.com/himkt/cafleet/blob/main/.github/workflows/release.yml) workflow results.

The release workflow builds the CLI with `CGO_ENABLED=0` and packages an archive and a Homebrew bottle for each target in its build matrix. To publish, merge the generated pull request into `main`. The workflow checks that the source branch belongs to this repository and starts with `bump-`. It rebuilds the packages at the merge commit and publishes them on GitHub Releases with the version from `VERSION` as the tag.
