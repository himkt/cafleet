# CLAUDE.md

This file provides repository guidance to coding agents.

## Skills

Load relevant skills through the executing backend's supported loader. Assigned CAFleet members continue their existing team workflow with the installed role/core/backend references from their spawn prompt.

## Project: CAFleet

CAFleet multiplexes coding-agent sessions and coordinates them through durable point-to-point messages. The Rust package at the repository root builds the unified CLI with clap, rusqlite and an embedded SQL schema. The binary embeds its data files from `assets/`; the documentation site retains its own Node/pnpm toolchain.

## Commands

Follow the [command rule](.claude/rules/commands.md) for project tasks and validation, and the [test placement rule](.claude/rules/code-quality.md#test-placement) when adding Rust tests.

## Development models

Launch these backends with the model below for development sessions, experiments and live probes:

| Backend | Launch |
|---|---|
| `opencode` | `--model opencode-go/gpt-6-luna` |
