# Run a fleet

Create independent coding-agent sessions in tmux or herdr, assign work and receive durable replies through fetch references typed into the Director's pane.

## Prerequisites

Follow Quickstart to [install](quickstart.md#install) and [configure](quickstart.md#configure), then resolve any native [working-directory consent](concepts/coding-agents.md#working-directory-trust). Put each selected backend on PATH. For automatic delivery [launch the Director](concepts/director.md#launch-and-register) before asking it to create the fleet. Use literal returned IDs and one CAFleet command per shell-tool invocation.

## Prompt

```text
Use CAFleet to delegate independent reviews of this change, collect both reports, resolve their findings, and close the team.
```

Your agent loads the Director instructions, creates members and assigns each after its ready, then consumes broker events and checks evidence, preserving the host's supplied continuation and user gates.

## Manual lifecycle

This example uses HOME `/home/cafleet-demo` and workspace `/home/cafleet-demo/work/demo`. Substitute actual absolute paths and the installed skill root, including any [relocated config directory](quickstart.md#configure).

```bash
cafleet doctor --json
```

Resolve diagnosis issues. For this example, use `cafleet launch -- claude` in your project directory. Load the CAFleet skill, resolve your backend bindings and read the installed Director guide before registering the calling session:

```bash
cafleet fleet create --name demo --coding-agent claude
```

Example output `1 director=2` identifies fleet 1 and Director 2. Creation registers the calling pane and server and binds this session to the fleet.

### Create and dispatch a member

Save this prompt as `/home/cafleet-demo/work/demo/.prompts/member.md` with a fresh filename. Write the literal body. CAFleet adds the registration header and ready command.

```text
You are an ordinary CAFleet member.
ROLE DEFINITION: Open /home/cafleet-demo/.claude/skills/cafleet/SKILL.md at the "Member" section before any other action. Use a non-shell text reader when available.
Resolve your CODING AGENT heading in /home/cafleet-demo/.claude/skills/cafleet/coding-agents.md, then load cafleet through your backend's loader. For absolute-path loading read /home/cafleet-demo/.claude/skills/cafleet/SKILL.md. Reuse supplied sections and follow Member for BASE, broker and command procedures.
BASE: /home/cafleet-demo/work/demo
Honor the session's host rules and route missing prerequisites before dependent work.
Run the generated READY COMMAND as your first operational broker command. Run each command separately. If DATABASE URL is other than default, append --database-url with its canonical value to subsequent CAFleet commands.

If the role file or heading is unavailable, complete the handshake, send role-unavailable path=<absolute-path> heading=<title> and hold work until the Director resolves it.
Keep the editor clear to receive your assignment as a standalone message.
```

```bash
cafleet member create --fleet-id 1 --name alice --file /home/cafleet-demo/work/demo/.prompts/member.md
```

If the returned ID is `3`, the default-database prompt begins with this header, a blank line and your file exactly as written.

```text
FLEET ID: 1
DIRECTOR MEMBER ID: 2
YOUR MEMBER ID: 3
CODING AGENT: claude
DATABASE URL: default
READY COMMAND: cafleet message send --from-member-id 3 --to-member-id 2 "ready"
```

For an existing prompt file, keep the assignment and role instructions in the file and use ordinary braces for literal examples. See [Storage](concepts/storage.md#backend) for the non-default database form.

Record the member's ready message, then dispatch the assignment.

```bash
cafleet message send --from-member-id 2 --to-member-id 3 "Review the change and report findings."
```

A successful send returns the stored message ID in the text message header or in `message.message_id` with `--json`. The recipient's runner delivers the preview asynchronously. To recover message `93`, run `cafleet message show 93 --json`.

### Receive results

[Fetch and verify the message by ID](concepts/members.md#pane-size) from the Director session. For held or unavailable delivery, follow [Missing replies](concepts/members.md#missing-replies).

Record each message's ID, sender, required action and artifact pointers. Keep deferred questions and approvals in host-owned task state. For a missing message or text left in the editor, follow [generated input recovery](concepts/members.md#deliver-generated-input).

### Handle an observed permission request

Follow [Consume a runtime event](concepts/members.md#consume-a-runtime-event) to verify and answer the request and check the result.

### Run a command for a member

A member can ask `Need to run: mise //:test. My harness denied it.` Authorize and dispatch the exact command:

```bash
cafleet member exec 3 --from-member-id 2 "mise //:test"
```

Keep the input ID from the submission report. For example, if the ID is `17`, inspect the receipt and the actual command output separately.

```bash
cafleet input show 17 --json
```

```bash
cafleet member capture 3 --lines 80
```

Once the command has finished, explicitly continue a member that has not resumed:

```bash
cafleet member prompt 3 --from-member-id 2 "Use the native command output and continue your assignment."
```

For a failed or uncertain attempt, inspect the pane and [resolve the receipt](concepts/members.md#explicit-prompts-and-commands) before authorizing a retry.

### Close the fleet

While the Director is active, read outstanding PTY replies and recover missing messages by ID and resolve pending work and approvals. Then [close the fleet](concepts/members.md#teardown).

```bash
cafleet fleet delete 1
```

```bash
cafleet fleet list
```

After deletion, read retained history by known ID with `cafleet message show 93 --json`. If deletion exits 1, resolve the reported cause and rerun it. Limit cleanup to the team you own.

## Backend variations

Create a mixed team with explicit member backend/model flags, resolving role defaults and models through [model choice](concepts/coding-agents.md#model-choice). OpenCode members work through their selected provider/model, workspace tools, broker and native shell path. Give each member an absolute role path, the exact heading, the installed skill root, shared BASE and host prerequisites.
