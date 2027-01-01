# Commands

Run project operations through their full mise monorepo task paths from any directory in the repository. Discover tasks with `mise tasks --all`. Use `mise //:<task>` for root tasks and `mise //<package>:<task>` for package tasks. The root [mise configuration](../../mise.toml) pins tools and defines root tasks. Its `monorepo.config_roots` selects the documentation site's task file and working directory.

## Go CLI

Use the Go version pinned in `mise.toml` for the root module declared in [`go.mod`](../../go.mod). The build and check tasks depend on `mise //:go-generate`, which embeds the CLI version from [`VERSION`](../../VERSION), the SQLite schema and the shipped assets. Run generation before an isolated Go command that compiles the root package. Build and install the shipping binary with `CGO_ENABLED=0`. Run `mise //:go-race` on native test hosts with a C toolchain for the instrumented test binaries.

Use `mise //:build` to produce `target/release/cafleet`, including for the native screen recorder. Use `mise //:install` to install the built CLI. Reinstall when the installed executable should reflect source changes. Preserve an active fleet's installed runtime and assets during implementation. The release CI workflow owns publication.

Run `mise //:test` for Go tests and select deterministic package tests for focused checks. Follow [Development](../../docs/docs/contributing.md#development) for the full Go validation workflow. Use disposable homes, configurations, databases, runtime directories and sessions for native acceptance. When validating the cutover against the frozen Rust release, pass absolute executable paths to `mise //:go-parity` as specified by the task.

Keep screen modeling behind `internal/screen` and terminal input classification, PTYs and attached terminal operations behind `internal/terminal`. Keep process identity, child supervision and runner scheduling in their owning packages.

## Independent Rust terminal library

Use the pinned Rust toolchain to check [`cafleet-terminal`](../../crates/cafleet-terminal/Cargo.toml). On Unix, `mise //:rust-test` tests both the portable default features and the `pty` feature. The separate Rust lint and type checks apply to the library, and `mise //:rust-terminal-boundary` checks the portable dependency graph. Use the root Cargo workspace and its lockfile to reproduce the library checks. Verify path and Git consumers from outside that workspace.

## Proofs and documentation

Run `mise //:proof` after changing `SPEC.md` or Lean sources. The task builds the `Spec` library with warnings treated as errors and checks the module graph, required theorem types and axiom dependencies. Import every module through `lean/Spec.lean` and keep imports acyclic. Check guide links and affected inbound anchors when editing `SPEC.md`. Check the corresponding Go behavior as described in [Proofs and runtime tests](../../docs/docs/contributing.md#proofs-and-runtime-tests).

Run `mise //docs:build` for documentation and link checks.

## Bash tool

Run one command per shell invocation, pass literal IDs and use a file writer for output. Work within the assigned role's scope and the executing backend's host rules. The Director owns lifecycle and Git operations.

Follow the installed CAFleet [member command protocol](../../assets/skills/cafleet/SKILL.md#command-execution) for observed output, including native `! COMMAND` dispatch, and [Reconsider, then route](../../assets/skills/cafleet/SKILL.md#reconsider-then-route) for required command or file-edit denials.
