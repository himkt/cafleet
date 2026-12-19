# Extract terminal observation into a Rust crate

**Status**: In Progress
**Progress**: 12/12 tasks complete
**Last Updated**: 2026-12-19

## Overview

Add `cafleet-terminal` to the Cargo workspace so CAFleet and other Rust programs can use the same terminal primitives. CAFleet drives the primitives in its existing event loops. A synchronous session combines them for callers that want to run a TUI and wait for a screen condition.

## Success Criteria

- [x] Consumers can use path and Git dependencies. The screen model and input classifier build without PTY dependencies, and CAFleet and standalone sessions use one PTY implementation on Linux and macOS.
- [x] Existing runner and Director scenarios preserve observation boundaries, input accounting, process ownership checks, and exact child status. Startup and cleanup tests cover aliased stdin and stdout.
- [x] A standalone client can spawn a local TUI, send bytes, resize, obtain a snapshot, and wait for a screen predicate. Tests distinguish timeout, final-screen match, EOF, and I/O failure and verify direct-child cleanup.
- [x] Workspace validation exercises all workspace members, rejects direct terminal dependencies and known terminal API calls in CAFleet production and ordinary test code, and verifies that the portable build excludes PTY dependencies. Review covers generic descriptor APIs and the inline outer-terminal fixture.

## Background

The [runtime transport](../../src/runtime/transport.rs) parses child output and classifies input from the attached terminal. The runner uses parser progress to retry interrupted observation and classification to account for human and pointer input. [Process supervision](../../src/runtime/process.rs) prepares the PTY before spawning and scans the native process group before reaping its leader. The runner and Director combine these pieces in different startup and cleanup sequences.

---

## Specification

### Workspace and ownership

Keep the root as the `cafleet` package and workspace root. Add `crates/cafleet-terminal` as a workspace member with Rust import name `cafleet_terminal`. Keep the root manifest version field, shared lockfile, target layout, CAFleet binary name, and path-based install entry point. Use the root as the default package for unqualified package commands. Support path and Git consumers from this repository and defer registry publication.

Build `screen` and `input` with default features. Enable `pty` for the Linux and macOS `pty`, `attached`, and `session` modules. Enabling `pty` on another target produces a build diagnostic identifying the supported targets. Keep `vt100`, `portable-pty`, and `filedescriptor` private to the crate. CAFleet may use `nix` and `rustix` for nonterminal work such as sockets, clocks, and process signals.

- CAFleet runner and Director → `Pty`, `AttachedTerminal`, `ScreenModel`, and `InputClassifier`.
- Standalone caller → `Session` → the same `Pty` and `ScreenModel`.

| Responsibility | Owner |
|---|---|
| VT parsing, screen reads, input protocol classification | `cafleet-terminal` |
| PTY allocation, command launch, master I/O, resize, and exact exit status | `cafleet-terminal` |
| Attached terminal detection, descriptor duplication, size, raw mode, and terminal status flags | `cafleet-terminal` |
| Runner and Director scheduling, signals including SIGWINCH, process identity and group ownership, and verified shutdown | CAFleet |
| Agent profiles, composer and interaction detection, submit tracking, input decisions, delivery, diagnostics and broker storage | CAFleet |
| tmux and herdr CLI calls and their output text cleanup | CAFleet |
| Standalone session scheduling and direct-child cleanup | `cafleet-terminal::session` |

### Portable screen model

Provide `ScreenModel::new(size: Size)`, `feed(&[u8])`, `feed_observed(&[u8], observe)`, `resize(size: Size)`, `view()`, and `snapshot()`. `Size` has public `rows: u16` and `cols: u16`. Construction and resize reject zero dimensions. The parser grid uses at least two columns to handle wide and combining characters. The PTY uses the exact requested size. Start with an empty grid and zero scrollback.

Use a crate-owned borrowed `ScreenView<'_>` and an owned `ScreenSnapshot` which can produce the same view after the model advances or is dropped. Expose dimensions, cursor, alternate-screen and bracketed-paste flags, contents, row text and wrap flag, rectangular text extraction, and cells with the same coordinate and rendering behavior used by the CAFleet detectors. Cell coordinates are zero-based and lookup outside the grid returns `None`. Provide a borrowed `Cell<'_>` for contents, wide-cell continuation, and style, with foreground and background represented by `Color::{Default, Indexed(u8), Rgb(u8, u8, u8)}`. Keep the underlying parser and its types private.

Feeding bytes is infallible. Incomplete UTF-8 and VT sequences carry between calls. `feed_observed` takes `FnMut(ScreenView<'_>, usize) -> ControlFlow<B>` and returns `ControlFlow<(usize, B)>`. Apply each contiguous run of non-ASCII-control bytes and each ASCII control byte as a separate step, in order within the supplied slice. After each step, pass the view and its exclusive byte end offset in that slice. On `Break(value)`, return the consumed offset and value. The caller owns the unconsumed suffix. An empty slice yields no steps. Use `ScreenView::snapshot()` to own the screen at a particular step.

Offer `ScreenModel::with_title_handler(size, handler: impl FnMut(&[u8]) + Send + 'static)` for applications that use OSC window titles. The handler receives raw title bytes synchronously when the parser completes a title update. The application owns storage and decoding. The default model discards title events.

```rust
use cafleet_terminal::{Size, screen::ScreenModel};
use std::ops::ControlFlow;

let mut screen = ScreenModel::new(Size { rows: 24, cols: 80 })?;
let _ = screen.feed_observed(b"ready\r\n", |view, end| {
    println!("{end}: {}", view.contents());
    ControlFlow::<()>::Continue(())
});
```

### Input protocol classification

Provide an independent `InputClassifier` for bytes from an outer terminal. It starts in ground state and resolves each byte exactly once. The caller chooses when to flush pending input and what to do with each classification.

| Operation | Contract |
|---|---|
| `push(byte: u8) -> InputUpdate<'_>` | Return `resolved: Option<Resolved<'_>>` and `boundary: Option<PasteBoundary>`. A resolution carries `bytes: &[u8]` in stream order and `kind: InputKind`, one of `Manual`, `Paste`, `Pointer { motion_only: bool }`, or `Reply`. The bytes can include a prefix from earlier pushes. A boundary is `Start` or `End` if this byte completes a delimiter. |
| `flush() -> Option<&[u8]>` | Resolve the pending protocol prefix as manual, returning its bytes and resetting reply and pointer recognition to ground. Keep paste delimiter matching and active paste intact. Call at EOF to resolve remaining bytes, then discard the classifier. |
| `has_pending_prefix() -> bool`, `paste_state() -> PasteState` | Report whether a reply or pointer prefix is unresolved and whether paste is `Outside`, `Opening { matched: usize }`, or `Active`. Delimiter progress survives a prefix flush. |

Export `PASTE_START` and `PASTE_END` from `input`. Track the opener across pushes, independently of pending reply and pointer recognition. Its bytes resolve as `Manual`. Inside paste, resolve each byte as `Paste`, including the closer, and resume ordinary classification on the following byte.

Preserve the allowlist, 64-byte CSI parameter and intermediate limit, 4096-byte string-body limit, and malformed-prefix recovery in [Terminal reply classification](../../SPEC.md#terminal-reply-classification). An invalid continuation releases the pending bytes as manual. An invalid `ESC` starts a fresh prefix and stays pending. Any other invalid byte joins that manual run. Keep buffering bounded by the longest accepted protocol form.

For X10, the button code is `Cb - 0x20`. For SGR, use the first parameter as the button code when it fits in `u8` and the report ends in uppercase `M`. In either case, clear modifier bits 4, 8, and 16 and set `motion_only` when the result is 35. Other complete reports, including SGR releases and codes above 255, remain pointer actions with `motion_only: false`.

### Shared Unix PTY and child handle

Use one `Pty` over `portable-pty` for CAFleet and standalone sessions. Own the master, the slave until spawn, and a nonblocking master descriptor. `Pty::prepare(size)` opens and configures them before any command starts. Expose a `Command` builder for the literal executable, OS-native arguments, optional working directory, and environment entries. Inherit the environment and apply explicit entries over it. When `SHELL` is absent, the Unix backend supplies a default. Resolve an omitted working directory from the caller at spawn and resolve relative overrides against it. Validate that the result is a directory before supplying it explicitly to the Unix command builder, whose fallback is the home directory. Return an error for a missing directory before launching. Resolve executable paths containing a slash against the child working directory and use `PATH` for bare names. Validate the executable, embedded NULs, and environment variable names. CAFleet retains its executable resolution, argument validation, and agent environment setup.

| Operation | Contract |
|---|---|
| `pty.spawn(&command) -> Result<PtyChild, PtyError>` | Permit one successful spawn per prepared PTY. Connect the slave as the child's controlling terminal and standard streams, release the parent's slave, and transfer the owning child handle before CAFleet attempts identity lookup. |
| `pty.try_read(buf)` and `pty.try_write(bytes)` | Perform one nonblocking operation with ordinary short counts, `WouldBlock`, and `Interrupted`. Normalize master read `EIO` at end of slave to EOF. A write after close returns a closed-endpoint error. |
| `pty.resize(size)` and `pty.close()` | Resize to the exact validated dimensions. Close terminal descriptors idempotently. Closing or dropping the PTY releases descriptors independently of the child. |
| `pty.as_fd()` | Borrow the live master I/O descriptor for readiness registration, with absence indicating a closed endpoint. |
| `child.pid()` and `child.try_wait()` | Expose the PID and caller-controlled reap. Return `None` while running and cache `Exit::Code(i32)` or `Exit::Signal(i32)` after reap. |

Keep native child downcasting and status conversion in the crate. The low-level child handle transfers signaling and reaping responsibility to its caller and performs no implicit reap.

### Attached terminal

Provide `attached::is_terminal(&impl AsFd) -> bool`, `attached::size(&impl AsFd) -> Result<Size, TerminalError>`, and an `AttachedTerminal` owner. Duplicate the input descriptor for size and termios access without changing state. Give the owner explicit operations to enter raw mode and duplicate and configure input/output descriptors for nonblocking I/O. `endpoints(&mut self) -> Result<(Input<'_>, Output<'_>), TerminalError>` lends both configured endpoints at once. The wrappers implement `Read` and `Write` respectively. Read size via the owner before lending the endpoints when both are needed in the same turn. Keep descriptor and termios types private.

Capture both streams' original status flags before changing either, then set input followed by output. Restore terminal mutations in reverse order on normal shutdown, partial setup failure, and unwind, including when stdin and stdout share an open file description. Attempt each applicable restoration and retain all errors. An explicit restore reports errors for CAFleet's cleanup handling, and Drop retries outstanding restoration. Duplication shares status flags with the original open file description. Saving both originals before mutation keeps restoration valid even if a previous attempt failed midway.

### Synchronous session

Expose `Size` at the crate root. With the `pty` feature, also expose `Command`, `Session`, and `WaitFrom` there. `Session` exclusively owns the PTY, child, and model. The calling thread drives I/O.

```rust
impl Session {
    pub fn spawn(command: Command, size: Size) -> Result<Self, SessionError>;
    pub fn send(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), SendError>;
    pub fn resize(&mut self, size: Size) -> Result<(), SessionError>;
    pub fn snapshot(&self) -> ScreenSnapshot;
    pub fn wait_for(
        &mut self,
        from: WaitFrom,
        deadline: Instant,
        predicate: impl FnMut(ScreenView<'_>) -> bool,
    ) -> Result<ScreenSnapshot, WaitError>;
    pub fn shutdown(&mut self) -> Result<Exit, SessionError>;
}
```

`spawn` prepares the screen and PTY before launch. `snapshot` returns the modeled screen without polling. On `resize`, validate dimensions, model the retained suffix at the previous geometry, resize the PTY, then commit the screen resize. A failed PTY resize keeps the old geometry and the suffix's already-modeled output. The PTY delivers stdout and stderr together. The caller supplies input bytes, including any key encoding or query responses.

`send` succeeds once the kernel accepts every byte. An empty send on an open session succeeds immediately. On failure, `SendError` contains the exact accepted prefix length and either a timeout, a closed endpoint, or a source I/O error. A caller can retry the suffix if its protocol allows. While blocked on a write, apply any retained output before reading and modeling more output so a TUI that writes before reading can make progress. EOF during this read returns the closed-endpoint error with the accepted prefix. A zero-byte write of a nonempty slice returns `WriteZero` with the accepted prefix.

`WaitFrom::Current` evaluates the current view first and then evaluates after each output step. `WaitFrom::NextOutput` begins evaluating after the first output step applied by this call, including bytes retained from an earlier call or already waiting in the kernel. Either mode can match text already on screen once its predicate runs. Return the exact matching snapshot and retain any suffix from the current read to model before further reads. A timeout also keeps modeled state and any retained output for a later call.

Use an absolute monotonic deadline, fixed read buffers of at most 16 KiB, nonblocking I/O, and readiness waits on the shared PTY. Check the deadline before I/O, before invoking the predicate, and after predicate evaluation. Limit work per turn and check time between steps, including under continuous output and repeated interruptions. Preserve completed I/O progress across expiration. A synchronous predicate has to return control to the session.

Evaluate buffered output through EOF and latch the endpoint closed when a read observes EOF. Subsequent sends and resizes return a closed-endpoint error. A later `wait_for` in `Current` mode can match the frozen screen. On EOF without a match, return `WaitError::Eof { status: Option<Exit> }`, sampling the direct child with `None` indicating it is still running. Child exit and PTY EOF are distinct, so final output can match after child exit and a descendant can hold the slave open until the deadline.

Once `shutdown` starts, `snapshot` and `shutdown` remain available. `send`, `resize`, and `wait_for` return a closed-session error even if cleanup fails. Close the PTY and reap an already exited child. If the child remains live, send `SIGKILL` and reap it so cleanup also works for children that ignore hangup. Signal only while the exclusive child handle is unreaped. Cache the status for repeated shutdown calls and retain unfinished cleanup ownership on failure. Drop makes a best-effort call to the same cleanup path. Shutdown can block on OS process termination. The guarantee covers the direct child. CAFleet uses its own verified group shutdown.

```rust
use cafleet_terminal::{Command, Session, Size, WaitFrom};
use std::time::{Duration, Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        r#"stty -echo; printf 'ready\n'; read -r line; printf 'got:%s\n' "$line""#,
    ]);
    let mut session = Session::spawn(command, Size { rows: 24, cols: 80 })?;
    let deadline = Instant::now() + Duration::from_secs(5);

    session.wait_for(WaitFrom::Current, deadline, |screen| screen.contents().contains("ready"))?;
    session.resize(Size { rows: 30, cols: 100 })?;
    session.send(b"hello\n", deadline)?;
    let reply = session.wait_for(WaitFrom::Current, deadline, |screen| {
        screen.contents().contains("got:hello")
    })?;
    println!("{}", reply.view().contents());
    session.shutdown()?;
    Ok(())
}
```

### CAFleet integration

**Screen observation.** Keep three checked `u64` values in the adapter, initialized to zero. Reserve the sequence range for the supplied child slice with checked arithmetic before feeding. At each callback, set the current sequence and last child-output sequence to the starting sequence plus the consumed offset before calling the observer. A resize reserves one sequence increment and records it as the current and last resize sequence after success. Empty input leaves all three values intact. Fence observation permanently on sequence or model failure and preserve the existing parser-failure notification. On observer failure, retain the suffix, feed it before the next read, and retry observation of the current view if that suffix is empty.

Pass `ScreenObserver::observe_step` a closure that snapshots the borrowed view on demand and pairs it with the adapter sequence and any CAFleet metadata for that step. Keep replay, capture coverage, reported width, and optional captured cursor and screen mode in the adapter. CAFleet capture fixtures use the generic OSC handler to store the latest lossy-decoded title and copy it into fixture snapshots on demand. Use the default model in production.

Keep the exact last PTY size in `Transport::resize`. Return immediately on an identical report, before changing quiet time, progress, drain proof, or verified submit evidence. A change from one to two PTY columns advances resize progress even though both use a two-column parser grid.

**Input accounting.** Iterate the original read in order and forward it unchanged. Use each push's one-based offset in that read when a manual resolution completes the submit matcher. Count `Manual` and `Paste` toward human generation, and `Pointer` toward pointer generation. Manual and paste bytes and pointer activity other than buttonless motion affect editor evidence. Keep editor updates at the existing read and flush boundaries. Replies leave these counters unchanged. Reset the submit matcher on `Start` and skip its manual resolution and all `Paste` runs. Use the shared paste delimiters at the existing framing call sites.

Track the last byte of an unresolved protocol prefix with the injected clock. At the start of each outer read phase and drain round, flush once 100 ms have elapsed since that byte. Flush at outer EOF as well. Apply the flushed manual bytes to accounting and the submit matcher without scheduling a forwarded submit. Preserve the forwarded-screen boundary for a flushed lone Escape. Once later child output proves a redraw, that lone Escape can stop blocking preview while delimiter matching survives for split paste. Keep drain readiness, preview policy, and write authorization in CAFleet.

For example, flush after receiving `ESC [`, then read `200~ ESC [ I ESC [ 201~ CR` with spaces marking groups. The flush resolves two manual bytes. In the new read, `200~` resolves as manual and offset 4 reports `Start`, resetting the matcher before it sees the final `~`. Offsets 5–13 are paste, with `End` at offset 13. The manual `CR` can schedule a submit at offset 14.

**Process ownership and terminal setup.** Store the child handle before fallible identity reads and retain it after PTY close. Keep the stopped-process check and group scan before `try_wait`, verified signals, cleanup deadlines, exit-code presentation, and the member and Director's distinct spawn diagnostics. Adapt attached endpoints to the transport traits for each tick or drain.

- The member duplicates and sizes the terminal, prepares the PTY, enters raw mode, and configures both nonblocking endpoints. It sets up control and observation, installs signals, and spawns after the creator handshake authorizes the start. After shutdown and final output, restore output flags, input flags, and raw state.
- The Director checks both streams, duplicates stdin and prepares any broker attachment. It sizes and prepares the PTY and relay, configures both nonblocking endpoints, installs signals, enters raw mode, and rereads size before spawning. After shutdown and final output, restore raw state, output flags, and input flags. Attachment publication and removal remain with the Director.
- Port terminal detection in `cli/member.rs`, `runtime/director.rs`, and `runtime/diagnostics.rs`. Keep fallback sizing, launch eligibility, and diagnostic echo policy at their call sites. SIGWINCH stays an application event that prompts size lookup and transport resize.

### Validation and source boundaries

Keep Rust tests inline in the module owning the entry point. Move screen, classifier, PTY, and attached terminal tests into the crate, including syscall-level attribute and flag assertions. Keep agent conformance vectors, injected-clock scheduling tests, and runner and Director lifecycle scenarios in CAFleet.

Keep the outer-terminal setup and assertions inline in the existing CAFleet service fixture. Use dev-only `nix/term` and `rustix/termios` for the fixture's independent PTY allocation, raw window sizes, terminal modes and restoration checks. Share the restoration observation with the Director test. `ServiceFixture` retains `std::process::Command`, `TestChild`, piped stderr, its retained slave, and explicit SIGWINCH after resizing. Keep the shell children under test.

For the live-child failure scenario, set a raw zero window size on the fixture's outer PTY before sending SIGWINCH so validation fails in the runner. Assert degradation before reap, the invalid-dimensions diagnostic, exit status 137, and the existing cleanup and child-identity outcomes.

Keep mixed paste and submit cases in the CAFleet adapter tests. Replace `Transport::backdate_reply_prefix` with advancement of the injected test clock across the expiration threshold.

Make `mise //:test` run workspace tests with the existing forwarding of filters and harness flags. The root dependency enables `cafleet-terminal/pty`, so that run includes the PTY and session tests. Use `cargo check -p cafleet-terminal --lib` in a separate invocation to verify the portable default build. Make lint, formatting and typecheck workspace-wide. Run the same checks in Linux and macOS CI. Keep binary build, install, and release paths rooted at the CAFleet package.

Use Cargo metadata to check direct dependencies of the root package across dependency kinds, targets, and aliases. Reject direct `vt100`, `portable-pty`, and `filedescriptor` dependencies. Reject requests for `nix/term` and `rustix/termios` outside dev-dependencies. With only the portable crate selected at default features, verify its normal dependency graph excludes PTY dependencies.

Run Clippy over all targets of the root package with a scoped configuration that denies `disallowed_methods` and `disallowed_types`. Cover `IsTerminal::is_terminal`, platform terminal detection, PTY allocation, termios and winsize getters and setters, and their terminal types. Scope any lint exceptions to the individual inline fixture operations identified above. Verify the lint rejects representative calls in ordinary code and inline tests. Run ordinary Clippy over the other workspace members. Review remaining platform calls and feature changes for terminal operations through generic APIs such as `ioctl` and `fcntl`. Use those generic APIs in CAFleet for nonterminal work.

---

## Implementation

### Step 1: Add the workspace member and portable screen model

- [x] Add the workspace member, feature split, dependency edges, and root defaults. Preserve release version and binary paths. <!-- completed: 2026-12-19T16:30 -->
- [x] Move VT parsing, borrowed views and owned snapshots into the crate. Verify step offsets and early stop, fragmented UTF-8 and ANSI, resize, title events, wide cells and alternate screens. <!-- completed: 2026-12-19T16:30 -->
- [x] Adapt the CAFleet transport, capture replay, detectors, and conformance fixtures. Verify lazy snapshots with step progress and title, ordered retry, duplicate size handling, and the one-to-two-column resize. <!-- completed: 2026-12-19T16:30 -->

### Step 2: Extract input classification

- [x] Move protocol classification and prefix and paste state to the crate. Verify byte conservation, split points, explicit flush, prefix limits, and motion classification with modifiers, SGR releases, and large SGR codes. <!-- completed: 2026-12-19T16:37 -->
- [x] Share delimiter constants and adapt CAFleet submit and editor accounting. Verify submit offsets, paste across prefix expiry, malformed prefixes, lone Escape expiry with the test clock, and partial writes. <!-- completed: 2026-12-19T16:37 -->

### Step 3: Share Unix PTY and terminal primitives

- [x] Move PTY preparation, literal spawn, descriptor I/O, resize, close and exact reap into the crate. Preserve CAFleet process supervision. Test default working directory outside home, missing working directory before spawn, close before reap, and capture of code or signal. <!-- completed: 2026-12-19T16:53 -->
- [x] Move attached terminal operations into the crate. Preserve both startup sequences and restore state in reverse order, with coverage for aliased streams, partial setup and explicit restore. <!-- completed: 2026-12-19T16:53 -->
- [x] Migrate production terminal call sites. Keep the outer PTY fixture inline, verify zero-size injection and restrict root terminal feature requests to dev-dependencies. <!-- completed: 2026-12-19T17:00 -->

### Step 4: Provide and verify standalone sessions

- [x] Implement session operations over the shared PTY and screen types. Add low-level and session examples to the API docs. <!-- completed: 2026-12-19T17:02 -->
- [x] Exercise both wait modes on a live PTY, including timeout and retry under continuous output, final output, retained output before a successful resize, EOF and shutdown, and direct-child cleanup when the child ignores hangup. Use private scripted I/O in session tests for short and zero writes, EOF during a blocked send, source I/O errors, and resize failure. Assert the exact accepted prefix on send failures and the consumed suffix and old geometry after resize failure. <!-- completed: 2026-12-19T17:02 -->

### Step 5: Enforce the boundary in workspace validation

- [x] Wire workspace validation, portable and PTY checks, and the source-boundary check into mise and CI. Verify external path and Git dependency resolution. <!-- completed: 2026-12-19T17:08 -->
- [x] Run workspace tests and lint on Linux and macOS and verify CLI build and path install behavior. <!-- completed: 2026-12-19T17:08 -->

## Verification

- `mise //:test -- -- --quiet` passed on macOS and Linux with Rust 1.100.1. CAFleet passed 1,561 and 1,562 tests respectively, with 13 ignored on each platform. Both ran 42 terminal unit tests and three API examples successfully. Coverage includes runner and Director restoration with aliased descriptors, a zero-size window, input accounting, retained final output and exact process status. The descendant case timed out before EOF on Linux. macOS also permits immediate EOF when the controlling process exits.
- `mise //:lint` and `mise //:typecheck` passed on both platforms, including a standalone portable library check. The default normal dependency graph excludes PTY dependencies. Review of generic descriptor calls found socket, pipe and file operations in production and independent outer-terminal operations in the inline fixture.
- In the isolated Linux checkout, `mise //:lint-cafleet` rejected `IsTerminal::is_terminal` in both the binary and an inline test. `mise //:terminal-boundary` rejected a normal PTY dependency, a dev dependency on `filedescriptor`, a renamed target-specific build dependency on `vt100`, a forwarded `nix/term` feature and a direct `rustix/termios` request. The clean sources passed after both checks.
- Cargo resolved the path dependency and a local Git dependency at `31c926cb` with `pty` using `cargo add --dry-run -p cafleet`. The workspace builds use the path dependency. `mise //:build` on macOS and `mise //:install -- --locked --offline` in the Linux container each produced a CLI reporting `cafleet 0.39.1`. `mise //docs:build` passed on macOS. The CI matrix was checked locally.
