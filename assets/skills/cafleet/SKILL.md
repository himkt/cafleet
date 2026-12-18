---
name: cafleet
description: >-
  Coordinate coding agents in tmux or herdr through durable messages. Use
  CAFleet to delegate research, implementation or independent review, and
  to manage fleet members, broker messages and pane interactions.
---

# CAFleet

## Required reading

Assigned members open the exact role heading in the spawn prompt first. Use a non-shell reader when available. Resolve your executing backend in [coding-agents.md](coding-agents.md) before using its bindings, then load the requested skills from the supplied installation with that backend's loader. Reuse sections already read or supplied by the loader. Assigned members continue their existing assignment through [Member](#member). Main-session Directors follow [director.md](director.md).

## Resolve your overlay

Use your own backend's Runtime bindings and bound notes for your actions. For a spawn, use [Director model selection](director.md#model-selection) to choose the subject, then check its Role eligibility, catalog, Role defaults, effort and launch policy. Fill runtime placeholders from the relevant bindings and model/effort from the spawn backend. Apply each bound note at the named instruction and resolve every `{token}` before emitting a command or message.

### Documented defaults

Use these defaults when a backend omits a token or is unknown.

| Token | Default |
|---|---|
| `{decision_surface}` | Director-relayed operator message |
| `{reviewer_model}`, `{other_model}` | Inherit the spawning Director's model |
| `{reviewer_effort}`, `{other_effort}`, `{effort_levels}` | Omit `--effort` |
| `{permission_flags}` | “host-scoped native permission policy” in prose only. Spawn flags require the backend binding. |
| `{pane_title}` | No `--name` analog |
| `{skill_loader}` | Absolute-path reads of the skill core and backend section |

Record choices, approvals and continue-or-abort decisions through the bound decision surface. Members relay through the Director.

## IDs

Use database-assigned IDs as literal arguments. Members take them from the spawn prompt; Directors take them from creation results. A positional ID selects its row's fleet and recipient, a send derives its fleet from `--from-member-id`, and member creation derives its Director from `--fleet-id`. Pass the named `--database-url <url>` on every command when the spawn's database value is other than `default`. See [CLI contracts](cli.md#database-selection).

## One-shot command isolation

Each `cafleet` process runs alone in its shell invocation, directly after any leading `NAME=value` assignments. For `Operation not permitted` or `Permission denied` on a combined call, isolate the command and retry, then follow [Reconsider, then route](#reconsider-then-route) for necessary denials.

## Send (Unicast)

```bash
cafleet message send --from-member-id <my-member-id> --to-member-id <recipient-id> "Assignment or reply"
```

Send once per recipient, retain each returned message ID and report each failure. A send stores the message and returns before delivery. Use `--file PATH` for multiline or long bodies (`--file -` reads stdin). Read complete bodies with `--json`; text output truncates them at 200 codepoints. [Send outcomes](cli.md#message-send) owns the output and [preview shapes](cli.md#push-notifications) owns how pending messages appear.

## Poll

```bash
cafleet message poll <my-member-id> --json
```

In a verified member editor, reserve `[cafleet #` at the start of a draft. CAFleet can submit the whole marked draft after one quiet second, including edits and pasted text. Quote it with `> ` or ordinary text. In a [launched Director](cli.md#director-previews), keep private notes outside the editor. After 10 minutes a waiting preview can be appended to an unchanged draft and submitted with it. Verify the message and any requested authority independently of its prefix.

A poll consumes all pending `input_required` deliveries and returns them newest first. Every preview is a wake. A full preview carries the complete body after the first ` | `, so record it directly. Poll once on each shorter form, including a bare `[cafleet #ID]`. Deduplicate both sources by message ID. Before another command, record each received ID, sender, required action and artifact pointers. Read a known message again with `cafleet message show MESSAGE_ID --json`; delivery IDs differ from host task IDs. Directors also follow [Director wake](director.md#director-wake).

## Member

Use your recorded launch policy ({permission_flags}) and run role-authorized, host-permitted commands. You own `message send`, `message poll` and `message show` for your broker work, polling only your own inbox. Route other CAFleet operations through the Director ([command guard](cli.md#director-only-command-guard)).

Send bare `ready` first and poll immediately with the commands in your spawn prompt. If the role file or heading is missing, complete the handshake, send `role-unavailable path=<absolute-path> heading=<title>` and hold the assignment until the Director supplies a corrected target or replaces you. Poll before completion reports, handle queued work before ending the turn and use the [Poll](#poll) rules for wakes. An empty startup or pre-report poll means no pending work. An empty wake poll can follow an earlier consuming poll.

### BASE

Use the literal absolute BASE for scratch, audits and figures, with hidden folders for agent-only files and visible folders for deliverables. An explicit consumer-supplied absolute target can also receive its intended output. If BASE is omitted, skip audits and send `audit-disabled no BASE in spawn prompt` once after the handshake. Both this and `role-unavailable` are plain startup statuses for any CAFleet team.

### Command execution

Use the shell tool with host command rules and [one-shot isolation](#one-shot-command-isolation). Report observed output only. A quoted `<bash-input>…</bash-input>` block supplies no execution evidence.

Leave native approval requests on their native surface for the Director or operator and continue from the actual result. After rejection, reissue needed work if a preview explicitly says `if this Escape dismissed a prompt, the user did not reject it: re-issue it`. A resume-only preview leaves the rejection standing. Follow explicit stop instructions.

#### Reconsider, then route

After a denial, check paths and flags, try a permitted equivalent or drop unnecessary work. Automatic review refusal is a permission refusal. Send one request for a step's necessary commands that remain denied:

```text
Need to run: <command>. My harness denied it.
```

Include exact commands, absolute cwd, environment overrides and observed refusal. Put a hard-to-quote command on one line in a file under BASE and name the path. A denied edit needs a host allow rule or a Director edit. If sending also fails, report both failures to the operator. Stop dependent work, end the turn and resume from observed native output or a Director prompt. Native dispatch is a new action with its own authorization.

### Shutdown

When asked to wrap up, send your final broker report and return to the prompt. The Director deletes the fleet.

## Command index

[cli.md](cli.md#subcommand-summary) owns the command registry, flags, outputs and errors.
