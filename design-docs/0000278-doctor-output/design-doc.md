# Group Doctor Output for Terminal Readers

**Status**: In Progress
**Progress**: 4/4 tasks complete
**Last Updated**: 2026-12-20

## Overview

Organize interactive `cafleet doctor` output by environment, active sessions, and coding backend. Show the status, complete diagnostic, and any existing recovery guidance together so operators can scan the report and act on the affected check.

## Success Criteria

- [ ] On a terminal, every collected check appears once in its group and retains its full name, status, escaped detail, and any recovery command. The backend headings follow the registry.
- [ ] At a glance, the aligned `OK`, `INFO`, `WARN`, and `ERROR` labels distinguish outcomes in plain text. Automatic color affects only the labels and respects `NO_COLOR`.
- [ ] Redirected text and `--json` retain their stdout bytes for the same checks, and every presentation preserves the command's exit and stderr behavior.

---

## Specification

### Output selection

| Invocation | Output |
|---|---|
| `cafleet doctor --json` | The current compact array in check order, with keys `name`, `status`, and `detail` in that order, lowercase status values, and original detail strings. |
| `cafleet doctor` with terminal stdout | The grouped report below. Use `cafleet_terminal::attached::is_terminal` on stdout to identify the terminal boundary. |
| `cafleet doctor` with nonterminal stdout | The current flat `<status> <name>: <detail>` rows in check order, with lowercase status values and escaped details. This covers redirects, pipes, and captured output. |

The Director pre-registration workflow consumes `--json` to inspect individual checks, including `multiplexer.caller_pane`. Keeping the structured report gives that workflow and other automated readers a stable contract while the human-facing layout evolves. The existing CLI flag set is sufficient.

### Terminal report

Render the following sections in check order.

| Heading | Rows |
|---|---|
| `Environment` | The multiplexer, caller pane, and database checks. |
| `Sessions` | All emitted ordinary member and fleet Director checks. Preserve member and fleet ordering, including each subject's runtime, delivery, and geometry rows in the order they were gathered. Emit this section when it has rows. |
| `Backends` | All emitted coding backend checks, in registry order. Print one subheading with the registry name per backend followed by its checks in check order. |

Print headings at the left margin and put one blank line between sections. Inside `Backends`, indent each subheading by two ASCII spaces and put one blank line between backend blocks. Indent environment and session check rows by two spaces and backend rows by four. Write the uppercase label, right-padded with ASCII spaces to five characters, then two spaces and `<name>: <escaped detail>`. Keep full stable names, including the backend name and any member or fleet ID, so the operator can locate the corresponding JSON record. Write long rows in full and let the terminal wrap them at its own width.

Use the existing doctor text encoding for CR and LF in the detail. Any recovery instruction supplied by a check stays inline as part of that row, including arguments such as an explicit `--database-url`. Rows with diagnostic context alone show that context in full.

Enable ANSI color when stdout is a terminal, `TERM` is set to a nonempty UTF-8 value other than `dumb`, and `NO_COLOR` is unset or empty. Treat a nonempty `NO_COLOR` value as an opt-out even if its bytes are invalid UTF-8. Use SGR foreground codes 32 for `OK`, 36 for `INFO`, 33 for `WARN`, and 31 for `ERROR`. Reset the SGR style immediately after each label with SGR 0, then write its padding and the rest of the row. When color is disabled, emit the same visible layout as plain text. Missing or invalid `TERM` selects plain text.

### Examples

Healthy terminal report, excerpt in plain text.

```text
Environment
  OK     multiplexer: tmux server=main
  OK     multiplexer.caller_pane: TMUX_PANE=%4 session=work window=@1
  OK     database: cafleet 0.42.0 at /home/dev/.local/share/cafleet/cafleet_0.42.0.db

Backends
  codex
    OK     codex.configuration: /home/dev/.codex
    OK     codex.executable: codex is on PATH
    OK     codex.version: 0.177.3 supports Director PTY delivery
    OK     codex.skills: /home/dev/.codex/skills
```

Plain-text excerpt with a failed member health probe and missing CAFleet skills for an installed backend.

```text
Sessions
  ERROR  member.8.runtime: run=31 health probe failed: Connection refused (os error 61); inspect with `cafleet member show 8 --json`; if it does not recover, run `cafleet member delete 8` and create a replacement member
  INFO   member.8.geometry: run=31 geometry=unavailable

Backends
  codex
    OK     codex.executable: codex is on PATH
    WARN   codex.skills: skills not installed at /home/dev/.codex/skills; run 'cafleet setup --coding-agent codex'
```

### Command behavior

Gather the full report once using the existing read-only checks, discovery order, and probe deadlines. All formats use the same results. Write the report to stdout with the shared output writer, including its final newline and existing broken-pipe handling. After a successful write or broken pipe, exit 1 and emit `Error: doctor found errors` on stderr if any check has status `error`. Otherwise exit 0, including when a check has status `warn`. Use the existing stdout write diagnostic and exit 1 for other write failures.

---

## Implementation

### Step 1: Select the report presentation

- [x] In `src/cli/setup.rs`, select JSON first for `--json`, otherwise select grouped or flat text through the stdout terminal boundary. Resolve the color policy only for grouped text. Pass the resulting presentation into the formatter while retaining the existing command writer and error path. <!-- completed: 2026-12-20T20:50 -->

### Step 2: Render terminal groups

- [x] Carry presentation groups from check construction into the gathered report, reusing the existing environment, session, and per-backend collection boundaries. Use these boundaries for headings and the same ordered checks for JSON, flat text and error detection. Render the terminal rows with the specified padding, detail encoding, and optional label color. <!-- completed: 2026-12-20T20:50 -->

### Step 3: Verify command output

- [x] Extend the existing doctor coverage in `src/cli/setup.rs`. Keep the redirected-text and JSON assertions, including ordering, escaping, and the warning and error exit paths. Exercise terminal stdout through the existing doctor subprocess fixture and repository PTY support. Cover the omission of an empty Sessions section, session rows preceding backend rows when present, and the exact visible layout with inline guidance. Check that automatic color and its plain-text cases yield the expected bytes, including when `--json` targets a terminal. Run `mise //:test doctor` and `mise //:lint`. <!-- completed: 2026-12-20T20:50 -->

### Step 4: Document the output contract

- [x] Update the doctor entry in the CLI output table and the Environment Diagnosis section of `SPEC.md`, plus the doctor description in `assets/skills/cafleet/cli.md`. Describe terminal grouping, automatic color, and the stable outputs for scripts. Run `mise //docs:build`. <!-- completed: 2026-12-20T20:52 -->
