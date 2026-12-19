# Run arbitrary commands through `cafleet launch`

**Status**: Approved
**Progress**: 5/5 tasks complete
**Last Updated**: 2026-12-19

## Overview

Run `cafleet launch -- codex resume` to open Codex's native session picker. Run `cafleet launch -- bash` to open a shell in the same PTY runner. CAFleet executes the supplied command and keeps Director registration and automatic previews subject to their existing eligibility checks.

## Success Criteria

- [x] `codex resume`, `claude -p`, an executable path, and a wrapper all start with the supplied UTF-8 arguments in order. CAFleet leaves option validation and prompts to the command.
- [x] Arbitrary commands can run in an interactive terminal without a fleet database or multiplexer. CAFleet relays human input, output and terminal size changes. A relay-only launch performs zero agent probes and zero automatic message or submit writes.
- [x] An explicitly selected supported Director frontend can still register and receive previews on the existing verified path. An incompatible frontend, unverified version, different database or pane, or ineligible editor grants no authority to write a preview.
- [x] Installed and recommended host rules authorize the required broker verbs and leave `launch` to the host's normal approval policy.

---

## Specification

### Command and PTY

Keep the syntax `cafleet launch [--database-url URL] -- COMMAND [ARG...]`. Require a nonempty command token after `--`. The command and arguments use the CLI's existing UTF-8 domain. Invalid UTF-8 in a supplied token is a usage error. Resolve a bare command through `PATH` and a command containing `/` relative to the current working directory or as an absolute path. A resolved executable path must also be UTF-8. Spawn the executable directly in the existing PTY with the inherited environment and working directory. Preserve each argument, including empty arguments, spaces, leading dashes, a second `--`, and shell metacharacters. The caller can explicitly name a shell or wrapper for shell interpretation. CAFleet injects zero native arguments and leaves their grammar to the executable. `--database-url` before the separator applies only to CAFleet's Director facilities.

Use the same relay loop for every launch. Require terminal stdin and stdout, forward child stdout and stderr through the PTY, and preserve the relay's resize, signal, drain, child cleanup and terminal restoration behavior. Report missing syntax as usage exit 2 and terminal, executable resolution or spawn errors with their cause as exit 1. Return the child's exit code, or `128 + signal` when the child exits by signal. Preserve the existing exit 1 when the relay stops without observing a child exit.

### Director registration and delivery

Apply these checks in order.

1. Validate CLI syntax and UTF-8, require terminal stdin and stdout, and resolve the executable. For every command, verify complete process ancestry and reject any enclosing `cafleet launch` before spawning. Fail with exit 1 for ancestry, terminal or resolution errors.
2. Select a Director candidate from the invoked tokens. A bare `claude` invocation selects the existing Claude frontend. The leading tokens `codex --no-daemon` and `opencode mini --standalone` select their existing frontends and permit trailing native arguments. All other commands run relay-only, including `codex resume`, `claude -p`, paths and wrappers. The relay-only path opens no database, checks no pane and performs no native version probe. All paths forward the command arguments unchanged.
3. For a candidate, check for a multiplexer, open the selected database and verify the caller's pane, in that order. Run relay-only with a diagnostic when outside a multiplexer or when the default database is absent. In a multiplexer, fail with exit 1 for an unavailable explicitly selected database, an incompatible or unreadable database, or an unverifiable pane. These failures precede session creation and child spawn.
4. For a candidate that passed the prerequisite checks, run the existing bounded version probe against the resolved executable before session creation or spawn. The probe is a separate invocation with the backend's existing version arguments. Use the exact frontend and version from the bundled `director_pty` capability. Under the current registration contract, a failed probe or unsupported version still starts a session eligible to bind for manual polling and emits an unavailable diagnostic. If [design 0000266](../0000266-pty-only-messaging/design-doc.md) also applies, exit 1 before child spawn or session creation, so wrapped registration cannot succeed. Relay-only commands remain independent of this probe and policy.
5. Insert the unbound Director session, spawn the command in the shared PTY, and publish the native child generation. Session insertion failure exits 1 before spawn. If child publication fails while the child is alive, terminate it, restore the terminal, remove the session row and report the publication failure. If the child already exited, preserve its status and remove the row. On spawn failure, restore the terminal and remove the session row. Keep cleanup diagnostics with the primary result.

For wrapped `fleet create`, preserve the existing runner and child generations, executable, database, ancestry, verified pane and one-active-fleet checks. Refuse descendants of a relay-only wrapper before naming or writing a fleet. For current direct registration, start the Director outside `cafleet launch`. Only a verified, bound Director can stage message text or Enter. Keep the existing pane lock, editor and interaction gates, transactional write checks and draft ownership rules. Exiting a bound launch removes its session and preserves the fleet and inbox.

### Compatibility and related design

Keep the existing command and separator, with `COMMAND [ARG...]` in help. Director setup examples supply the explicit frontend selectors above. Claude invocations with arguments use the relay-only path. Database schema, broker routing and ordinary member launch stay outside this design.

Replace the shipped Codex CAFleet-wide outside-sandbox allow and the recommended Claude `Bash(cafleet *)` allow with `cafleet message VERB` prefixes for required broker operations. These grants cover `cafleet message VERB --database-url URL`. A leading `--database-url URL` follows normal host review unless the operator adds a separate grant for the exact URL and broker verb. Document that optional grant in `docs/docs/concepts/coding-agents.md`. Director-only commands and `launch` follow the host's normal policy. Rerun `cafleet setup`, replace operator-owned broad grants, and restart affected sessions to load the scoped rules.

---

## Implementation

### Step 1: Specify and wire literal PTY execution

- [x] Update the launch and host permission contracts in `SPEC.md` first, then the Director site guide, `docs/docs/quickstart.md`, the README first-fleet example through the `update-readme` procedure, and affected bundled skills. Verify first-fleet examples use eligible frontends. <!-- completed: 2026-12-19T00:43 -->
- [x] Update the `launch` CLI and reuse the existing PTY preparation, spawn, relay and cleanup for an executable plus its original argument vector. Defer database settings and connection work to Director attachment. <!-- completed: 2026-12-19T01:01 -->

### Step 2: Keep Director attachment optional

- [x] Remove `native_argv` and retain only positive Director frontend selection. Apply the ordered pre-spawn checks and share the relay and cleanup. Update the installed Codex rules and recommended Claude grants, preserving the independently enforced Director command guard. <!-- completed: 2026-12-19T01:01 -->

### Step 3: Verify execution and registration

- [x] Exercise exact argv, including a path with spaces, an empty argument and a literal second `--`. Assert invalid UTF-8 exits 2 before spawn. Cover exit status, terminal cleanup and nested ordinary launch refusal. Verify bare Codex resume and Claude print run relay-only without database, mux, native probe or automatic input. <!-- completed: 2026-12-19T01:02 -->
- [x] Exercise candidate prerequisite failures, probe-before-spawn ordering, child publication cleanup, relay-only descendant refusal and verified delivery. Test the failed-probe and unsupported-version outcomes under the applicable registration policy. Verify the broker grant covers a URL after the verb. Verify a leading URL follows normal host review by default and that the optional grant covers only the matching URL and broker verb. Verify `launch` still follows normal host review. Run `mise //:test`, `mise //:lint` and `mise //docs:build`. <!-- completed: 2026-12-19T01:02 -->

## Verification (2026-12-19)

The release CLI ran in disposable PTYs. Argument recorders confirmed exact tokens, including a second `--`, an empty argument, a path with spaces, Unicode and shell metacharacters. The actual `codex resume` opened the session picker and exited 0 on cancellation. With no prompt, `claude -p` returned Claude's own missing-input error. Its help exited 0. Invalid UTF-8 and an empty command exited 2.

With no multiplexer or database, a shell received human input, inherited the environment, relayed standard error, observed a resize from 25×103 to 33×99 and returned 37. SIGTERM returned 143. The terminal settings were restored. A separate raw-mode round trip reproduced macOS's transient PENDIN flag. A nested command was refused. The test harness supplies isolated ancestry so the same checks can run inside a real Director. A blocked version probe reproduced a stale 40×120 launch after a resize. With the fix the child started at 31×101 without a second resize. A non-root owner could skip a mode 0641 file for a runnable PATH match and received permission denied when it was the only match.

Controlled executables on tmux confirmed prerequisite and version-probe order. An absent default database ran the relay. An explicit missing database, an incompatible database and a wrong pane prevented the probe. Failed and unsupported probes stopped before spawn. Session insertion, child spawn and publication failures left no session. A relay-only descendant could not register.

Codex 0.177.3 and OpenCode 2.4.5 registered through their explicit frontends on tmux 3.8 and herdr 0.9.5. Both held a queued message behind a human draft, delivered it after release and displayed the fetch notice for a long message. Candidate setup used private locations with existing native sign-in.

The installed Codex rules passed 22 `codex execpolicy check` cases with and without an exact leading URL and verb grant. Both broker verbs matched with trailing URLs. An unmatched leading URL, another verb and `launch` stayed subject to host review. An exact leading URL and verb grant also matched a command with a second selector after the verb. The command selected that second URL, verified by pointing it to an absent file. The recommended Claude prefixes were checked against the documented commands. `mise //:test`, `mise //:lint` and `mise //docs:build` passed.
