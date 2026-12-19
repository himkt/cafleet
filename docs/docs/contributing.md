# Contributing

Develop changes through reviewed designs and the bundled CAFleet workflows, running repository tasks through their full mise monorepo paths. [SPEC.md](https://github.com/himkt/cafleet/blob/main/SPEC.md) is the specification for the CLI, runtime and storage contracts.

## Project structure

| Entry | Responsibility |
|---|---|
| `src/` | Rust CLI, typed synchronous SQLite broker and multiplexer/process adapters. The root build embeds the `assets/` tree and compiles the SQL from [SPEC §8](https://github.com/himkt/cafleet/blob/main/SPEC.md#8-database-schema). |
| `crates/cafleet-terminal/` | Portable VT screen model and terminal input classifier. The `pty` feature adds Unix PTYs, attached terminals, and synchronous sessions on Linux and macOS. |
| `assets/` | The binary embeds installed skills and references in `assets/skills/`, permission presets in `assets/presets/`, Director goal tools in `assets/extensions/` and runner profiles with native screen fixtures in `assets/profiles/`. |
| `docs/` | Independent operator documentation and its Node/pnpm site tooling |
| `design-docs/` | Numbered design documents and local evidence |

## Rust boundaries

Broker queries return typed records; CLI presenters construct wire output. Shared diagnosis validates database identity and schema. Keep durable storage separate from synchronous notification, runner-owned preview retries, input ownership and multiplexer I/O. Required state fails at its read boundary. Preserve process pipe draining, owned-child cleanup, pane ownership compensation and layout cleanup.

Follow the [test placement rule](https://github.com/himkt/cafleet/blob/main/.claude/rules/code-quality.md#test-placement) when adding unit tests or choosing a runner harness.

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

Implement a typed permission adapter as the single source of truth for launch-policy choices/default, literal argv mapping and the backend's detector/composer/answer profile. Each backend has one bundled profile, used for every native version; extend it in place when an observed native change requires different rules or plans. [Bundled profiles](https://github.com/himkt/cafleet/blob/main/SPEC.md#bundled-profiles-and-native-screen-fixtures) owns the profile shape, capability independence and coverage. Preserve omitted defaults, native/managed restrictions and sandbox boundaries.

These herdr references, pinned to commit `5608de0608918aba2f9d501e7793b984a0ca9cfa`, provide implementation patterns; each CAFleet profile still requires its own native contract and acceptance evidence.

| Pinned reference | Purpose |
|---|---|
| [Backend manifests](https://github.com/herdrdev/herdr/tree/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/detect/manifests) | Backend-specific live-screen/title rules and controls that distinguish current forms from old transcript text. |
| [Manifest evaluator](https://github.com/herdrdev/herdr/blob/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/detect/manifest.rs) | Region extraction, priority and combined matching conditions for adapting rules with explicit conflicts. |
| [Pane processing](https://github.com/herdrdev/herdr/blob/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/pane.rs) | Ordered PTY-byte processing into terminal state and detector observations. |
| [Terminal snapshots](https://github.com/herdrdev/herdr/blob/5608de0608918aba2f9d501e7793b984a0ca9cfa/src/pane/terminal.rs) | Live screen and title evidence without treating scrollback as a current request. |

Map herdr’s broad `blocked` state into CAFleet’s typed interaction classes, returned-result observations and input-eligibility states. Questions, trust and update screens retain their own classes; a permission request needs the live operation and choice/input region together. Conflicting strongest rules produce an unknown interaction and preserve the native surface. CAFleet owns its runner, profiles, classification, persistence and notification; herdr APIs remain diagnostic, not runtime detection dependencies.

Use safe terminal APIs behind deterministic transport traits. The CAFleet package denies unsafe code and scopes its macOS `kern.proc` exception to the helper that reads `KERN_PROC_PID` and `KERN_PROC_PGRP` into size-checked `kinfo_proc` buffers. Keep its safety invariants beside the call. Preserve bounded shutdown independently of SQLite waits.

Open a candidate design with a `## Role evaluation` section. Record the findings in a table with this format:

| Role | Requirement | Source | Eligible | Evidence |
|---|---|---|---|---|
| Director | `goal` | `native` or `extension` | `yes` or `no` | Mechanism, installed version, check date and evidence. |
| Director | `PTY delivery` | `director_pty` | `yes` or `no` | Frontend, exact native version, check date, fixtures and probe results per multiplexer. |
| Director | `verdict` | — | `yes` or `no` | Outcome of both requirements and any unmet requirement. |
| Member | `verdict` | — | `yes` or `no` | Runner lifecycle, default policy, approval-form coverage and layout limits, with installed version and check date. |

Apply [SPEC Role requirements](https://github.com/himkt/cafleet/blob/main/SPEC.md#role-requirements). For native host capabilities, use official documentation and the installed `--help` and `--version` output. For the Director PTY requirement, collect native PTY fixtures for the declared frontend and exact version and run the [Director delivery probe](#run-a-cafleet-director-delivery-probe). For Member evaluation, exercise each approval form the default mode can render and its request-bound allow and deny plans. Record geometry limits, including clipping and wrapping. Use the table below when claiming optional coverage.

Record `yes` when every applicable requirement is established. Record `no` with the observed failure or the requirement still to establish. Ship each role marked `yes`. In [SPEC Role eligibility](https://github.com/himkt/cafleet/blob/main/SPEC.md#role-eligibility), publish the current verdicts and goal mechanism. Declare the preview frontend and exact version in the shipped `director_pty` capability. Update the backend's Role eligibility rows and runtime bindings in `assets/skills/cafleet/coding-agents.md`. Keep evaluation records in the candidate design.

| Capability | Required native evidence |
|---|---|
| Permission detection | Live captures of each permission form the claimed policies reach. |
| Composer plans | For prompt and native exec each, empty-composer, typed-literal and post-submit captures with separate literal and submit-key stages. |
| Request-bound answers | Allow and deny pre-stage captures and a continuation capture for each decision. Pin single-request semantics, focus/key stages, request-token revalidation and human/output race behavior. |

Every claimed detector/composer/answer capability requires CAFleet-owned positive and adversarial replay fixtures, including redraw, wrapping, fragmented ANSI/UTF-8, alternate screens, competing forms and quoted transcript false positives. Every capture is real native PTY evidence from the installed native version on each registered multiplexer, including concurrent output/input and the observed-state race boundary. A submission plan is measured, not an assumed Enter mapping. [Release acceptance](#release-acceptance) owns the minimum policies, evidence fields and fault cases. A launch-help probe supplies no detector/composer/answer claim; missing minimum native evidence fails feature acceptance.

### Run a CAFleet Director delivery probe

Install the candidate build through `mise //:install`. Run the probe on tmux and herdr against the frontend and exact version declared by the candidate's `director_pty` capability. Use [SPEC PTY delivery requirement](https://github.com/himkt/cafleet/blob/main/SPEC.md#pty-delivery-requirement) for selection and [Recipient PTY delivery](https://github.com/himkt/cafleet/blob/main/SPEC.md#recipient-pty-delivery) for expected outcomes.

1. Create a fresh short absolute directory, such as one from `mktemp -d`, so the member runtime socket path fits. Run `cafleet setup --database-url <probe-url>` with a SQLite URL for a new database in that directory. Use the same URL on every CAFleet command in the probe.
2. In the multiplexer under test, start the candidate with `cafleet launch --database-url <probe-url> -- COMMAND [ARG...]` using the [native frontend for the backend](concepts/director.md#launch-and-register). Have the agent run `cafleet fleet create --name <name> --coding-agent <backend> --database-url <probe-url>` from the running conversation. Record the returned fleet and Director IDs, confirm a repeat reports the active binding and verify another registration after deleting the fleet in the same relay.
3. Have the Director spawn one probe member on a Member-eligible backend. Its spawn prompt carries the `{database_url}` placeholder and asks it to send `ready`, then end its turn. Use the member's ID as the probe sender. From a separate shell run `cafleet message send --from-member-id <probe-id> --to-member-id <director-id> --database-url <probe-url> "<text>"` and record each message ID and timestamp.
4. Exercise plain and resumed Claude, session-local Codex and standalone OpenCode Mini as applicable to the capability under test. Capture exact-version idle and busy registration evidence and confusable unsupported frames. Register Claude during a busy tool call, then send a unique short preview to the resumed conversation. Verify zero automatic bytes before commit and while verified chat is unavailable, followed by the full preview and exactly one automatic submission in the same conversation.
5. Exercise idle and busy delivery, dialogs, resize, draft insertion and edits, long text, paste across reads and a FIFO burst. Use synthetic drafts and record PTY bytes and message state. Verify both [automatic submission](concepts/director.md#automatic-submission) thresholds and that the next message waits for a qualifying submit and stable empty chat. Verify a zero-byte write leaves its original timestamp and queue position. After staging, verify `sent` before Enter even with delayed rendering. Check delivery and geometry through `cafleet doctor`.
6. Open a dialog, send the last ordinary member's report, delete that member and close the dialog. Confirm receipt by message ID with no ordinary runner left. Check self-send through the same PTY path. Verify that direct, noninteractive and unowned shared-server calls fail before naming and create no fleet. After relay exit, check terminal restoration and retained messages through known-ID lookup.
7. Record backend and native version, multiplexer and its version, pane geometry, message IDs and check date in the candidate design. For a profile declaring `bracketed_paste` framing, capture bracketed paste on each multiplexer and check that the Director's turn continues during busy or streaming output without receiving Escape.

## Testing and release acceptance

[SPEC §9 Testing strategy](https://github.com/himkt/cafleet/blob/main/SPEC.md#9-testing-strategy) states the conformance levels; this section covers how the CAFleet test suite and release process check them.

### Bundled catalog provenance checks

The bundled-catalog guard tests in `src/coding_agent/catalog.rs` check every provenance rule of [SPEC Detection conformance](https://github.com/himkt/cafleet/blob/main/SPEC.md#93-detection-conformance) against the embedded profile files, so a build whose bundled profile files fail them does not pass `mise //:test`. The guard validates every screen of every profile file, including screens that no profile capability cites. The production catalog loader skips the contents of each file's `screens` and of every `fixture_ids` value, so only the guard reads them, and screen validation parses capture versions with the version probe's SemVer rule. The guard reports these errors; the provenance errors carry the prefix `invalid native profile: `, and the pattern-syntax error is a bare line:

| Condition | Error |
|---|---|
| A profile file's `schema_version` differs from `1` | `unsupported profile schema` |
| A profile file's `backend` differs from its file name or test-catalog key | `profile file backend differs from its file` |
| A fixture id is a screen key in two profile files | `duplicate fixture id <ID>` |
| An object in a profile file's text repeats a key, a screen id written twice included | `duplicate object key <KEY>` |
| A `fixture_ids` value names no screen of its own profile file | `<BACKEND> cites unknown fixture <ID>` |
| A `fixture_ids` value is empty | `capability provenance required` |
| A bundled screen's fields differ from the screen field set, which includes `expected_observation` | `exact required object fields expected` |
| A screen's recorded `expected_observation` differs from what the detector yields for the replayed screen | `fixture <ID> expected observation differs: <key path>` |
| A pattern-bearing field (a rule matcher, frame guard, region matcher, `prompt_pattern` or any other pattern the catalog decoder compiles) contains a Perl class or boundary (`\s \S \d \D \w \W \b \B`) or an escape outside the [pattern syntax](https://github.com/himkt/cafleet/blob/main/SPEC.md#pattern-syntax) | The backend, rule ID and construct, for example `` claude rule claude-bash-command: `\s` `` |

Test catalogs exercise rule and capability validation with stub screens, and the test loader derives missing composer evidence from each composer plan. The guard requires complete captured screens in the bundled catalog.

### Native screen fixture capture

The capture-to-fixture conversion inserts the converted screen under its fixture id in `screens` of `assets/profiles/<backend>.json`, recording the capture's `native_version` and any `composer_evidence` in the screen. It derives `cell_backgrounds` from the capture grid's per-cell `bg` and `cell_styles` from its per-cell foreground, faint, bold and inverse attributes, and fixture replay writes each row's text first, then applies the background and style runs over the written cells ([SPEC Fixture replay and expected observation](https://github.com/himkt/cafleet/blob/main/SPEC.md#fixture-replay-and-expected-observation)). The conversion records `expected_observation` with the values the capturer verified on the live screen, and any change that alters detector output updates the affected screens' `expected_observation` in the same change. The terminal-screen parser gives a continuation cell default attributes whenever its leading cell receives a wide character, both on the runtime screen and in replay, so replay writes a run's attributes onto the leading cell and leaves the continuation cell to the parser. Use the [fixture schema and replay oracle](https://github.com/himkt/cafleet/blob/main/SPEC.md#93-detection-conformance) to validate the converted screen.

### Terminal conformance vectors

A test in `src/runtime/transport.rs` reads `SPEC.md` with `include_str!`, extracts every `vt-vector` block of [SPEC §9.2](https://github.com/himkt/cafleet/blob/main/SPEC.md#92-terminal-conformance-vectors) and drives the screen model through each, naming the vector ID in every assertion. Editing a vector, or changing the screen model, fails `mise //:test` until the two agree again.

### Storage deadline mechanisms

A runner SQLite attempt enforces the storage deadlines that SPEC states as outcomes: it replaces the connection's default five-second busy wait with its bounded budget, cancels long-running statements within that deadline and restores the prior handler and connection hooks after the attempt.

### Release acceptance

Acceptance evidence for every declared detector, composer and answer capability consists of synthetic terminal replay and real native PTYs on each registered multiplexer.

The release minimum is a real interactive permission request under Claude's native `default` policy and under Codex's native `on-request` policy with `workspace-write`, each on both tmux and herdr. Acceptance records pin exact installed CLI versions alongside the backend's bundled profile, and their permitted disposable fixtures actually reach the native approval surface. Every minimum case demonstrates blocked-model-independent detection, a committed actionable event/inbox record, Director receipt and a preserved original request. Separate fresh requests cover verified Director-auto allow and deny, user-authorized responses under non-auto/unknown modes, manual original-surface input and a user-executed complete bound command. The records show zero response bytes before required user permission. Missing native availability, unknown coverage or an unobserved required case fails overall feature acceptance; unknown coverage is only the compatibility path for other versions/backends. Other backends' profiles retain their own declared acceptance gates.

Automatic-mode acceptance covers Claude `auto` and Codex `approve-for-me` on both tmux and herdr, with automatic review available for the account and model: the omitted-default launch, an auto-approved fixture, an auto-refused fixture whose refusal the member routes to the Director, and, where the native host shows one, an escalated form answered allow and deny. A later-version case repeats the launch, auto-approved, auto-refused and escalated cases on a native version newer than the profile's captures, recording each UI difference that failed to match. A fixture that does not produce its intended screen is a recorded limit for that backend, not a pass.

Delivery acceptance covers every bundled backend on each registered multiplexer, using isolated native sessions and databases and benign marker commands:

| Case | Required evidence |
|---|---|
| Complete profile reuse | Detection, both composer operations and each available semantic answer resolve the same profile and retain actual run/capture identities |
| Native operation plans | A message preview and a direct prompt each create a native user turn. Native exec runs a harmless marker command and exposes its result. |
| Fallback operation | Missing-plan and no-profile cases show the rule-5 fallback sequence of [SPEC Delivery method and interaction priority](https://github.com/himkt/cafleet/blob/main/SPEC.md#delivery-method-and-interaction-priority) and explicit fallback results |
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
| Codex messages at 1007 and 1037 bytes | Check measured framing or a fetch notice and verify submission with sufficient pane space. |

Unit coverage replays each unsubmitted-literal fixture through post-submit verification and obtains `submit_unconfirmed`, and exercises interaction stops, close-stage failures, schema constraints and projection/recovery actions. Measurements establish submitted native input separately from model consumption, permission decisions and command completion.

Live acceptance records carry the source/installed CAFleet version, native CLI version, native configuration/mode, detector and answer profiles, request identity/token, receipt/stage, multiplexer, terminal size, cwd and metadata evidence. They include a permitted operation, an ordinary command failure after allow, an actual permission refusal, an approval that blocks the model, both supported answer routes and observed continuation. The exercised cases cover stale tokens/epochs/events, same/different operation keys, a second answer for an already answered episode, partial writes/lost replies, redraw, fragmented ANSI/UTF-8, primary/alternate screens, resize, title-only prompts, question/trust/update screens, transcript quotes, identical requests, concurrent human/output/input, slow display, database locks, event-channel pressure, startup compensation, runner hard kill and deletion. Unavailable native modes or unobserved cases remain explicit coverage limits and cannot pass that profile's release gate.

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
