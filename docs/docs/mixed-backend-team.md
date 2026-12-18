# Run a fleet

Create independent coding-agent sessions in tmux or herdr, assign work and receive durable replies as previews typed into the Director's pane.

## Prerequisites

Follow Quickstart to [install](quickstart.md#install) and [configure](quickstart.md#configure), then resolve any native [working-directory consent](concepts/coding-agents.md#working-directory-trust). Put each selected backend on PATH. For automatic previews [launch the Director](concepts/director.md#launch-and-register) before asking it to create the fleet. Use literal returned IDs and one CAFleet command per shell-tool invocation.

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

Example output `1 director=2` identifies fleet 1 and Director 2. Creation registers the calling pane and server and binds this session to the fleet. A direct session may require [explicit placement](concepts/members.md#director-pane-verification) and uses manual polling.

### Create and dispatch a member

Save this prompt as `/home/cafleet-demo/work/demo/.prompts/member.md` with a fresh filename. Keep identity placeholders and double other literal braces:

```text
You are an ordinary CAFleet member.
ROLE DEFINITION: Open /home/cafleet-demo/.claude/skills/cafleet/SKILL.md at the "Member" section before any other action. Use a non-shell text reader when available.
Resolve your CODING AGENT heading in /home/cafleet-demo/.claude/skills/cafleet/coding-agents.md, then load cafleet from /home/cafleet-demo/.claude/skills through your backend's loader. Reuse sections the loader supplied. Follow the Member section for BASE and command execution, and honor host prerequisites before dependent actions.
FLEET ID: {fleet_id}
DIRECTOR MEMBER ID: {director_member_id}
YOUR MEMBER ID: {member_id}
BASE: /home/cafleet-demo/work/demo
CODING AGENT: {coding_agent}
DATABASE URL: {database_url}
Send ready as your first operational broker command. Use separate shell invocations and append --database-url with the rendered value to each command when the database is non-default.
cafleet message send --from-member-id {member_id} --to-member-id {director_member_id} "ready"

Read the body after the first " | body: " or use cafleet message show MESSAGE_ID --json for a fetch notice. Use the same database throughout.
```

```bash
cafleet member create --fleet-id 1 --name alice --description "Independent review" --file /home/cafleet-demo/work/demo/.prompts/member.md
```

Suppose the returned ID is `3`. Record its ready message, then dispatch the assignment:

```bash
cafleet message send --from-member-id 2 --to-member-id 3 "Review the change and report findings."
```

A successful send returns the stored message ID in the text message header or in `message.message_id` with `--json`. The recipient's runner delivers the preview asynchronously. To recover message `93`, run `cafleet message show 93 --json`.

### Receive results

A bound Director receives messages oldest first, even after the last member exits. Read the [inline body or fetch notice](concepts/members.md#pane-size). In a direct session or when automatic delivery is unavailable, retrieve pending messages with the Director ID.

```bash
cafleet message poll 2 --json
```

Record each message's ID, sender, required action and artifact pointers. Keep deferred questions and approvals in host-owned task state. For a missing message or text left in the editor, follow [generated input recovery](concepts/members.md#deliver-generated-input).

Keep the editor clear between turns. The oldest queued message precedes newer ones. If the Director session ends, use its original ID and database for [manual polling](concepts/director.md#manual-polling).

### Handle an observed permission request

Handle the request as [Consume a runtime event](concepts/members.md#consume-a-runtime-event) describes. The Director decides allow or deny itself only when its own session runs in verified auto mode, otherwise it obtains your permission; without answer coverage the request is answered manually on the member's native surface.

### Run a command for a member

A member can ask `Need to run: mise //:test. My harness denied it.` Authorize and dispatch the exact command:

```bash
cafleet member exec 3 --from-member-id 2 "mise //:test"
```

The CLI returns submission metadata. Inspect the native command and result:

```bash
cafleet member capture 3 --lines 80
```

Once the command has finished, explicitly continue a member that has not resumed:

```bash
cafleet member prompt 3 --from-member-id 2 "Use the native command output and continue your assignment."
```

Inspect failed or uncertain input before authorizing any retry. [Command routing](concepts/members.md#command-routing) explains the evidence boundary.

### Close the fleet

Complete approval gates and delete the fleet. See [teardown](concepts/members.md#teardown) for the effect on remaining members.

```bash
cafleet fleet delete 1
```

```bash
cafleet fleet list
```

Fleet deletion retains history, and pending messages stay available for later reads. When `cafleet fleet delete` exits 1, resolve the reported cause and rerun it. Limit cleanup to the team you own.

## Backend variations

Create a mixed team with explicit member backend/model flags, resolving role defaults and models through [model choice](concepts/coding-agents.md#model-choice). OpenCode members work through their selected provider/model, workspace tools, broker and native shell path. Give each member an absolute role path, the exact heading, the installed skill root, shared BASE and host prerequisites.
