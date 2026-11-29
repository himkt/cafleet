# End CAFleet Support for Hermes and pi

**Status**: Complete
**Progress**: 12/12 tasks complete
**Last Updated**: 2026-11-29

## Overview

Remove Hermes and pi from both CAFleet roles in one release. Operators shut down existing fleets with the CAFleet release that owns their database and recreate them on supported backends with the new release.

## Success Criteria

- [x] `fleet create`, `member create`, and `setup` expose only `claude`, `codex`, and `opencode` through `--coding-agent`. Passing either removed value yields the standard invalid-value error (exit 2) before any database, pane, or install side effect.
- [x] Default `setup` and `doctor` install or inspect only the supported integrations, including on hosts with the former executables, environment variables, and CAFleet assets still present. Setup updates paths shared with a supported integration and preserves files at distinct retired targets. The packaged binary ships only the supported profiles and extensions.
- [x] The new release initializes a fresh versioned database. Pointing it at a populated prior-release database reports the existing incompatibility and leaves the original database and existing sidecars intact.
- [x] Supported backend launch, message delivery, prompt and approval handling, goal tools, and orderly shutdown continue to work with the existing capabilities on tmux and herdr.
- [x] The change removes all live Hermes and pi references from the repository and preserves prior design documents as history.

---

## Background

Both backends currently use bundled terminal profiles for Director delivery and Member supervision. Hermes additionally resolves a native config path at spawn and records native session identity so CAFleet can stop work that outlives the client pane. pi installs a CAFleet extension for Member permissions and Director decisions and goals. Those integrations touch setup, pane identification, lifecycle and storage as well as the backend registry.

---

## Specification

### Supported backend selection

`CodingAgent` in `src/coding_agent/mod.rs` supplies `claude`, `codex`, and `opencode`, in the existing order, for the CLI, setup defaults, doctor checks, and runtime profiles. Use the ordinary value-enum parser and invalid-value diagnostic. Omitted `member create --coding-agent` inherits the registered Director backend as before. If a same-release database contains an unrecognized placement value where a backend must be resolved, use the existing invalid-stored-value error. The release-version guard handles prior-release databases before that lookup.

Remove the two backends' executable and environment handling, model and effort rules, launch argv, permission modes, and Hermes gateway caller signature. Preserve supported caller verification, including Codex shared-server detection and explicit pane selection. Remove pi's spawn-only leading-`@` rule and thinking-suffix validation. Keep the shared prompt-body validation, OpenCode model validation, and the bounded native-version probe with its existing nonfatal warning behavior.

### Runtime and storage

Remove the bundled profiles `assets/profiles/hermes.json` and `assets/profiles/pi.json`, their catalog entries, the Hermes module `src/coding_agent/hermes.rs`, and the pi extension `assets/extensions/pi/cafleet.ts`. Keep the detector, composer, permissions, and runner machinery used by supported profiles. Delete the Hermes home preflight and native-session write during member creation, and its work-settlement hooks and separate deadline during member and fleet deletion and failed-spawn compensation. Preserve the pane and layout locks, user-visible lifecycle outcomes, runner shutdown and recovery, and the deadline rules that apply to supported backends.

In `src/db.rs` `SCHEMA_SQL` and `SPEC.md` §8, narrow `member_runs.backend` to `CHECK(backend IN ('claude','codex','opencode'))` and remove the Hermes-only `member_runs.native_session_json` column, readers, writers, and diagnostics. Keep `member_placements.coding_agent` and its current validation, the existing application ID, the `cafleet_database.cafleet_version` identity record, and the remaining run and event formats. The complete new schema applies on fresh initialization. Publish the schema and binary in a release with a distinct version from the last shipped release according to the normal release process.

With the default URL, the installed release selects its own `cafleet_<VERSION>.db`. For an explicit `--database-url`, select a fresh path for the new release. A prior-release file explicitly selected by `setup` or a guarded command receives `database format is incompatible at 'PATH'; choose an empty database path and run 'cafleet setup'.` (exit 1). `doctor` reports the same database incompatibility in its diagnostics. The guard preserves the prior database and its existing sidecars and `setup` refuses it before installing assets. Prior history remains accessible using the matching release. The new fleet, Member, run, and message records begin in the fresh database.

### Setup and diagnostics

Derive default installation targets and per-backend doctor rows from the supported registry. Preserve explicit selection of supported targets, their existing skill and preset paths, and OpenCode's plugin and executable record. Keep OpenCode's existing goal commands and tools and the permission action that gates them. Remove the pi extension installation and checks. Setup updates supported targets normally, including shared paths such as skill directories when `CODEX_HOME` and the old `HERMES_HOME` point to the same directory. Setup leaves distinct retired targets intact. Doctor inspects supported targets read-only.

### Operator upgrade

1. Before replacing the binary, use the matching pre-removal CAFleet release with each database in use. Retain the task and configuration details needed to recreate each fleet. Use `cafleet fleet list` to identify active fleets and `cafleet fleet delete FLEET_ID` to end Members and deregister each fleet. Pass the original `--database-url` for custom databases. Resolve a shutdown failure using that release's existing recovery procedure, including any unconfirmed Hermes work settlement, and retry deletion. Confirm `fleet list` is empty for each database, then exit the old Director sessions and confirm any native work from those fleets has stopped.
2. Keep the old databases and any needed copy of the matching binary. Install the new release, run `cafleet setup` against its default database or a fresh custom path, and run `cafleet doctor`. Recreate the fleets with supported Directors and Members. Carry forward needed task context explicitly when starting the new sessions.
3. After old sessions have stopped, optionally archive or remove only verified CAFleet-installed files from the retired homes. Hermes setup installed `skills/cafleet` and `skills/cafleet-design-doc` under the base selected at installation (`HERMES_HOME` or `~/.hermes`). pi setup installed the same skill directories under its install-time base (`PI_CODING_AGENT_DIR` or `~/.pi/agent`) as well as `extensions/cafleet.ts` and `extensions/cafleet.executable`. Compare the resolved file and directory paths with those in use by supported integrations. Keep every active target, including targets reached through a path alias. Retain customized copies and files needed for the old release, and leave the host configuration, native sessions, and other assets intact. An installed pi extension can still auto-load in pi until the operator archives or removes it. Cleanup is independent of running the new release.

---

## Implementation

> Task format: `- [x] Done task <!-- completed: 2026-02-13T14:30 -->`
> When completing a task, check the box and record the timestamp in the same edit.

### Step 1: Update the contract and maintained guidance

- [x] Update `SPEC.md` in place. Cover CLI choices and validation order, setup and doctor output, role eligibility and evidence, launch and pane verification, lifecycle and recovery, profile and fixture contracts, errors, and the exact schema. Preserve section numbering for retained sections. <!-- completed: 2026-11-29T04:16 -->
- [x] Update the affected documentation pages, then `README.md` if its entry-point content changes. Remove retired backend examples, links, and support claims, and check that the remaining setup and mixed-team examples work with supported choices. <!-- completed: 2026-11-29T04:16 -->
- [x] Update the bundled skills' backend overlays, CLI reference, model selection and Director workflow, then project instructions such as the development models in `CLAUDE.md`. Preserve supported backend evidence and settings. <!-- completed: 2026-11-29T04:16 -->

### Step 2: Remove the launch and packaged integrations

- [x] Remove the obsolete `CodingAgent` variants and their branches in registry lookup, config, policy, model, effort, version parsing, argv and caller identification. Update shared CLI, placement and launch fixtures to exercise supported values. <!-- completed: 2026-11-29T04:31 -->
- [x] Remove the install paths, embedded extension and doctor checks specific to pi. Keep the shared install path for supported backends and the OpenCode extension checks. Update setup and doctor tests and mixed-backend fixtures against the supported registry. <!-- completed: 2026-11-29T04:31 -->
- [x] Delete the two bundled profiles and prune their catalog entries, captures, geometry cases and runtime scenarios. Retain shared profile validation and supported coverage, including composer state, preview delivery and permission-answer behavior. <!-- completed: 2026-11-29T04:31 -->

### Step 3: Remove Hermes lifecycle code and storage

- [x] Remove the Hermes home preflight and session capture from member creation and keep the bounded native-version probe in the existing launch order. <!-- completed: 2026-11-29T04:31 -->
- [x] Remove settlement from fleet/member deletion and creation compensation, then delete the Hermes module. Retain the common rollback, fencing, recovery, termination and cleanup paths and their regression scenarios. <!-- completed: 2026-11-29T04:31 -->
- [x] Edit `SCHEMA_SQL`, remove the broker accessors and diagnostic for `native_session_json`, and update the schema and runtime fixtures to match. Exercise the existing incompatible-database path and exact backend constraint using the in-file tests. <!-- completed: 2026-11-29T04:31 -->

### Step 4: Verify the release boundary and supported behavior

- [x] Use a disposable host fixture to verify help and exit behavior for all three `--coding-agent` command paths. Check `setup` text output and successful installs, then `doctor` in text and `--json` modes. Seed retired executable stubs and old CAFleet assets at both distinct and shared targets. Verify setup refreshes shared supported targets, distinct retired targets stay byte-identical, and no retired integration is probed. <!-- completed: 2026-11-29T04:53 -->
- [x] Run `mise //:test`, `mise //:lint` and `mise //docs:build`. Use disposable tmux and herdr sessions to exercise registration, spawning, Director message delivery, a supported approval flow, the OpenCode Director goal tools, and shutdown. Cover each supported backend and both multiplexers according to their existing capabilities. <!-- completed: 2026-11-29T04:53 -->
- [x] Search tracked live source, assets, docs, skills, rules and release configuration for retired names, paths, environment keys, removed storage fields, and stale support counts or anchors. Keep historical design documents out of the search. Before publication, verify the release boundary using a binary built from the version-bumped release candidate and the previous shipped binary. If the verification precedes the release bump, build the removal change in a disposable checkout with a distinct test package version using the repository's version-bump procedure. Confirm the two binaries report different versions with `--version` before creating any fixture databases. Verify refusal and preservation of the old binary's populated database and existing sidecars, then verify setup and fleet creation against the candidate's fresh database. <!-- completed: 2026-11-29T04:53 -->
