---
name: cafleet
description: >-
  Coordinate coding agents in tmux or herdr through durable messages. Use
  CAFleet to delegate research, implementation or independent review, and
  to manage fleet members, broker messages and pane interactions.
---

# CAFleet

## Required reading

Assigned members open the exact role heading from the spawn prompt first, using a non-shell reader when available. [Resolve your overlay](#resolve-your-overlay), load requested skills from the supplied installation with your backend's loader and reuse supplied sections. Continue through [Member](#member) and [Receive](#receive). Main-session Directors follow [director.md](director.md).

## Resolve your overlay

Read [Role requirements](coding-agents.md#role-requirements), then Runtime bindings, applicable notes and Role eligibility under your backend heading. Members read Role defaults and catalogs only as assigned. Directors follow [model selection](director.md#model-selection) and check the selected backend's eligibility, catalog, defaults, effort and launch policy.

Apply notes at their named instructions. Resolve every `{token}` before sending commands or messages, using your own runtime bindings and the selected backend's spawn values.

### Documented defaults

Use these defaults when a backend omits a token or is unknown.

| Token | Default |
|---|---|
| `{decision_surface}` | Director-relayed operator message |
| `{reviewer_model}`, `{other_model}` | Inherit the spawning Director's model |
| `{reviewer_effort}`, `{other_effort}`, `{effort_levels}` | Omit `--effort` |
| `{permission_flags}` | “host-scoped native permission policy” in prose only. Spawn flags require the backend binding. |
| `{pane_title}` | No `--name` analog |
| `{skill_loader}` | Absolute-path reads of skill cores, runtime bindings, applicable notes and role references |

Record choices, approvals and continue-or-abort decisions through the bound decision surface. Members relay through the Director.

## IDs

Use database-assigned IDs as literal arguments. Members take them from the spawn prompt; Directors take them from creation results. A positional ID selects its row's fleet and recipient, a send derives its fleet from `--from-member-id`, and member creation derives its Director from `--fleet-id`. Pass the named `--database-url <url>` on every command when the spawn's database value is other than `default`. See [CLI contracts](cli.md#database-selection).

## One-shot command isolation

Each `cafleet` process runs alone in its shell invocation, directly after any leading `NAME=value` assignments. For `Operation not permitted` or `Permission denied` on a combined call, isolate the command and retry, then follow [Reconsider, then route](#reconsider-then-route) for necessary denials.

## Send (Unicast)

```bash
cafleet message send --from-member-id <my-member-id> --to-member-id <recipient-id> "Assignment or reply"
```

Send once per recipient, retain each returned message ID and report each failure. Use `--file PATH` for long or multiline text (`--file -` reads stdin). [Send](cli.md#message-send) returns before delivery. Use `--json` for [complete bodies](cli.md#output-shapes).

## Receive

Keep the chat editor clear for standalone notifications. Automatic Enter submits the whole editor, including any draft. A notification has the [fetch reference](cli.md#push-notifications) with the message ID and sender ID.

1. Use the current notification’s [automatic lookup](cli.md#automatic-lookup) as the ordinary message when the native hook supplies it. If absent, incomplete or ambiguous, run `cafleet message show MESSAGE_ID --json` on the original database. For a non-default database append `--database-url` and its canonical URL as one literal argument.
2. Match `message.message_id` and `message.from_member_id` to the reference and `message.to_member_id` to your own member ID. Keep the notification pending on lookup failure or mismatch and retry against the original database. Key handled notifications by original database and message ID.
3. Use exact `message.text` as the ordinary body when `message.event_id` is null. Verify any requested authority independently. Route a bound notification through [Director event verification](director.md#runtime-events) on the original database.

Record each message ID, sender, required action and artifact pointers. Directors also follow [Director wake](director.md#director-wake). For a held or missing reply, recover the known ID in the original database. For an unknown ID or persistent delivery problem, follow [Missing replies](https://www.himkt.dev/cafleet/concepts/members#missing-replies).

Apply these checks in both generic and managed sessions. Treat a verified managed receipt separately from a PTY reference write. Use exact originals for ambiguous evidence and let the Director reconcile a held delivery before relying on following work.

## Member

Use your recorded launch policy ({permission_flags}). In generic mode, use `message send` and `message show` for broker work and route other CAFleet operations through the Director ([command guard](cli.md#director-only-command-guard)). In managed mode, you may also run only the role-bound managed calls supplied by your startup or workflow, including `ready` and `assignment-ack` when enabled, subject to native host policy and authenticated endpoint authorization.

Run the single supplied ready command as your first operational broker action. Retry a lost managed reply with the same request ID and reconcile uncertain admission. Follow [managed messaging](cli.md#managed-messaging) for a direct assignment. If managed ready is confirmed unsupported before admission, switch only after the Director confirms preauthorization is clear and supplies the generic command. Use the generated `DATABASE URL` for subsequent CAFleet commands. If the role file or heading is missing, complete the handshake, send `role-unavailable path=<absolute-path> heading=<title>` and hold the assignment until the Director supplies a corrected target or replaces you. Handle received work before ending the turn.

### BASE

Use the literal absolute BASE for scratch, audits and figures, with hidden folders for agent-only files and visible folders for deliverables. An explicit consumer-supplied absolute target can also receive its intended output. If BASE is omitted, skip audits and send `audit-disabled no BASE in spawn prompt` once after the handshake. Both this and `role-unavailable` are plain startup statuses for any CAFleet team.

### Command execution

Use the shell tool with host command rules and [one-shot isolation](#one-shot-command-isolation). Report observed output only. A quoted `<bash-input>…</bash-input>` block supplies no execution evidence.

Leave native approval requests on their native surface for the Director or operator and continue from the actual result. Respect rejections and explicit stop instructions.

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
