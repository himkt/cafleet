# Run a fleet

Create independent coding-agent sessions in tmux or herdr, assign work and receive durable replies as previews typed into the Director's pane.

## Prerequisites

Follow Quickstart to [install](quickstart.md#install) and [configure](quickstart.md#configure), then resolve any native [working-directory consent](concepts/coding-agents.md#working-directory-trust). Put each selected backend on PATH. Use literal returned IDs and one CAFleet command per shell-tool invocation.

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

Resolve diagnosis issues. Load the CAFleet skill, resolve your backend bindings and read the installed Director guide before registering the calling session:

```bash
cafleet fleet create --name demo --coding-agent claude
```

Example output: `1 director=2`. Creation registers the current pane and its multiplexer server without starting another session, and the backend flag declares the calling coding agent; every later command targets that pane and server. When CAFleet cannot confirm the Director's pane, as usually happens for a Codex Director, it asks for the pane ID and server, and the Director reruns with `--pane <pane-id> --mux-server <server>` ([Director pane verification](concepts/members.md#director-pane-verification)). From then on, the fleet's member runners type each message addressed to the Director into this pane; the [host evidence contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#host-evidence-and-native-input-authorization) states how each backend takes a preview during a running turn.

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
When DATABASE URL is not default, pass --database-url <that URL> on every cafleet command.
Send ready as your first operational broker command, then poll. Use separate shell invocations and append --database-url with the rendered value to each command when the database is non-default.
cafleet message send --from-member-id {member_id} --to-member-id {director_member_id} "ready"
cafleet message poll {member_id} --json
If the role file or heading is unavailable, complete that handshake, send role-unavailable with the path and heading, and hold work until the Director resolves it.
Record full previews directly and poll once per shorter preview. Deduplicate by message ID, poll before reporting completion, and handle queued work before becoming idle.
```

```bash
cafleet member create --fleet-id 1 --name alice --description "Independent review" --file /home/cafleet-demo/work/demo/.prompts/member.md
```

Suppose the returned ID is `3`. Record its ready from the full preview or poll on a shorter preview, then dispatch the assignment:

```bash
cafleet message send --from-member-id 2 --to-member-id 3 "Review the change and report findings."
```

A successful send returns the stored message ID in the text message header or in `message.message_id` with `--json`. The recipient's runner delivers the preview asynchronously. For example, if a send to member `17` returns message `93`, `cafleet message poll 17 --json` consumes every pending message for that member. Find `message_id` `93` in the result, or use `cafleet message show 93 --json` to read the stored message again.

### Receive results

Each message addressed to the Director arrives in its pane as one preview opening with `[cafleet #ID …]`, typed by a live member runner of the fleet, oldest first across senders. The preview is the full message when the pane fits it, and otherwise a shorter form down to `[cafleet #ID]` alone ([Pane size](concepts/members.md#pane-size)). A preview starts a turn when the Director is idle. A full preview consumes its message, so the Director records it from the pane and runs no poll. On every shorter form the Director runs its poll once:

```bash
cafleet message poll 2 --json
```

The Director records each message's sender, required action and artifact pointers before running another command. A confirmed full preview or a poll consumes the message. Polling after an earlier poll consumed the preview's message can return `[]`. Keep deferred questions and approvals in host-owned task state. For a missing wake or text left in the editor, follow [generated input recovery](concepts/members.md#deliver-generated-input). The [Director consumption](https://github.com/himkt/cafleet/blob/main/SPEC.md#director-consumption-and-continuation) contract owns the full procedure.

Keep the Director's composer clear between turns. Delivery waits for a verified empty composer with no blocking interaction, and the oldest held message blocks newer ones. [Director requirements](concepts/coding-agents.md#director-requirements) explains how each backend takes a preview during a running turn.

Previews need at least one live member runner; messages sent while none is live stay pending until a runner starts. The Director therefore polls by hand at these points:

| Point | Reason |
|---|---|
| After the last active ordinary member exits or is deleted | The member's last report has no runner to deliver it |
| Before `fleet delete` | Final inbox consumption |
| At each wake's overdue-assignment check | An unexpected exit of the last member surfaces at the next Director turn |
| After a Director session restart or context loss | Previews typed before the restart may be missing from the new context |

On a backend whose Director screen pane delivery does not recognize, nothing is typed into the Director's pane, and the Director reads by manual `message poll` within host permissions. Each member's runner retries that member's undelivered previews on its own, so no Director command is needed for them.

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

Run a final `message poll`, complete approval gates, then delete the fleet; [teardown](concepts/members.md#teardown) describes how it ends each remaining member:

```bash
cafleet fleet delete 1
```

```bash
cafleet fleet list
```

Fleet deletion retains history, and pending messages stay available for later reads. When `cafleet fleet delete` exits 1, resolve the reported cause and rerun it. Limit cleanup to the team you own.

## Backend variations

Create a mixed team with explicit member backend/model flags, resolving role defaults and models through [model choice](concepts/coding-agents.md#model-choice). OpenCode members work through their selected provider/model, workspace tools, broker and native shell path. Give each member an absolute role path, the exact heading, the installed skill root, shared BASE and host prerequisites.
