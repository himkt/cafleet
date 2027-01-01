# CLAUDE.md

This file provides repository guidance to coding agents.

## Skills

Load relevant skills through the executing backend's supported loader. Assigned CAFleet members continue their existing team workflow with the installed role/core/backend references from their spawn prompt.

## Project: CAFleet

CAFleet multiplexes coding-agent sessions and coordinates them through durable point-to-point messages. The Go CLI embeds its SQLite schema from `assets/schema.sql` and its shipped data from `assets/`. The root Cargo workspace maintains [`cafleet-terminal`](crates/cafleet-terminal/Cargo.toml) as an independent Rust library for path and Git consumers. Start at [the specification guide](SPEC.md) for operations, observable guarantees and their Lean contracts. The documentation site has its own build process.

## Commands

Follow the [command rule](.claude/rules/commands.md) for project tasks and validation.

## Test selection

Before adding a test or table row, identify the observable failure it would catch and check which existing tests already cover it. Add a case only for a distinct material failure or a check required by the [conformance and release requirements](docs/docs/contributing.md#testing-and-release-acceptance). If existing checks already cover the change, leave the suite as it is.

- Prefer the shortest clear check at each required level. Extend an existing scenario or fixture when it can expose the failure. Derive expected results from the contract. Check observable effects such as persisted rows or bytes written to the child instead of internal call counts.
- Replay every recorded screen. Use representative runtime scenarios for distinct boundaries and outcomes. For example, compare every `unsubmitted_literal` fixture with its `expected_literal`, then test submission with a draft that persists until the deadline and an empty editor that confirms success.
- When cases overlap, transfer unique assertions to the surviving checks and remove superseded cases, fixtures and test-only hooks in the same change. Follow the [test placement rule](.claude/rules/code-quality.md#test-placement) for placement and shared helpers.

## Development models

Launch these backends with the model below for development sessions, experiments and live probes:

| Backend | Launch |
|---|---|
| `opencode` | `--model opencode-go/gpt-6-luna` |
