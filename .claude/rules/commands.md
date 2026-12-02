# Commands

Run project operations through their full mise monorepo task paths from any directory in the repository. Discover tasks with `mise tasks --all`. The root `mise.toml` pins tools and defines the Rust tasks. Its `monorepo.config_roots` selects the documentation site's task file and working directory.

Use `mise //:<task>` for root tasks and `mise //<package>:<task>` for package tasks. Run `mise //:test` and `mise //:lint` for Rust validation and `mise //docs:build` for documentation and link checks. Forward positional arguments directly, as in `mise //:test test_name`. Place two standalone `--` separators before test-harness flags, as in `mise //:test test_name -- -- --exact`. Mise consumes the first separator and Cargo forwards the harness flags after the second.

Use the pinned build and installation tasks to embed skills, presets and extensions. Reinstall the CLI when the installed binary should reflect Rust changes. Preserve an active fleet's installed runtime and assets during implementation. The release CI workflow owns publication.

## Bash tool

Run one command per shell invocation, pass literal IDs and use a file writer for output. Work within the assigned role's scope and the executing backend's host rules. The Director owns lifecycle and Git operations.

Follow the installed CAFleet [member command protocol](../../assets/skills/cafleet/roles/member.md#command-execution) for observed output, including native `! COMMAND` dispatch, and [Reconsider, then route](../../assets/skills/cafleet/roles/member.md#reconsider-then-route) for required command or file-edit denials.
