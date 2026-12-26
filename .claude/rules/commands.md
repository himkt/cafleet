# Commands

Run project operations through their full mise monorepo task paths from any directory in the repository. Discover tasks with `mise tasks --all`. The root `mise.toml` pins tools and defines the Rust tasks. Its `monorepo.config_roots` selects the documentation site's task file and working directory.

Use `mise //:<task>` for root tasks and `mise //<package>:<task>` for package tasks. Run `mise //:test` and `mise //:lint` for Rust validation and `mise //docs:build` for documentation and link checks. Forward positional arguments directly, as in `mise //:test test_name`. Place two standalone `--` separators before test-harness flags, as in `mise //:test test_name -- -- --exact`. Mise consumes the first separator and Cargo forwards the harness flags after the second.

Use the pinned build and installation tasks to embed skills, presets and extensions. Reinstall the CLI when the installed binary should reflect Rust changes. Preserve an active fleet's installed runtime and assets during implementation. The release CI workflow owns publication.

Run `mise //:typecheck` to check the workspace and the portable terminal library in separate Cargo invocations. Use `cafleet-terminal` for VT parsing, input classification, PTYs, and attached terminals. Keep independent terminal fixture operations inline with the CAFleet tests that exercise them and scope terminal lint exceptions to those operations. `mise //:lint` checks the dependency and source boundaries.

Run `mise //:proof` after changing the specification guide, Lean contracts, terminal width dependency or conformance data. The task derives terminal widths from the locked dependency, builds the `Spec` library with the pinned Lean toolchain and warnings treated as errors, checks the module graph, verifies public links, required theorem types and checked axiom dependencies, and replays the corpus. Import every module through `spec/lean/Spec.lean` and keep imports acyclic. Run `mise //:proof index` to generate the full checked declaration listing. Check the corresponding Rust behavior as described in [Proofs and runtime evidence](../../docs/docs/contributing.md#proofs-and-runtime-evidence).

## Bash tool

Run one command per shell invocation, pass literal IDs and use a file writer for output. Work within the assigned role's scope and the executing backend's host rules. The Director owns lifecycle and Git operations.

Follow the installed CAFleet [member command protocol](../../assets/skills/cafleet/SKILL.md#command-execution) for observed output, including native `! COMMAND` dispatch, and [Reconsider, then route](../../assets/skills/cafleet/SKILL.md#reconsider-then-route) for required command or file-edit denials.
