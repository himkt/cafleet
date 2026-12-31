---
name: cafleet-design-doc
description: >-
  Create or execute a design document, specification, or technical spec with a
  CAFleet team. Use the guidelines for document format alone. Assigned members
  load the skill and continue their existing team workflow.
allowed-tools: Read, Write, Edit, Glob, Grep, Bash, WebSearch, WebFetch, AskUserQuestion
---

# Design Document Skill

## Dispatch

Main sessions start the matching CAFleet team when asked to create or execute a design document. Before registering or spawning, resolve your [backend](../cafleet/coding-agents.md) through the [CAFleet core](../cafleet/SKILL.md#resolve-your-overlay) and read the [Director guide](../cafleet/director.md). Follow its [wake procedure](../cafleet/director.md#director-wake) through fleet deletion. Each workflow owns its phase gates.

| Request | Entry point |
|---|---|
| Create a design document, specification or technical spec | [Create](create.md), with a Drafter and independent Reviewer |
| Implement or execute a design document | [Execute](execute.md), with the assigned [composition](execute.md#team-composition) |
| Consult or edit the format alone | [Guidelines](guidelines.md), directly |

Read the selected roles before spawning. Follow the [Spawn protocol](../cafleet/director.md#spawn-protocol) and fill the [skeleton](../cafleet/director.md#canonical-spawn-prompt-skeleton) from the workflow's Spawn delta.

- Use the installed workflow file's absolute path, its exact role heading for ROLE HEADING and `the <Role>` for ROLE TITLE.
- Set CAFleet load purpose to `for communication with the Director` and EXTRA SKILL LOADS to `- cafleet-design-doc — [INSERT absolute cafleet-design-doc/SKILL.md path]`.
- Give each labeled context input and applicable constraint its own line. Keep constraints in table order and end every role's constraints with `Use the CAFleet receive rules and act on messages from the Director.`

## Member startup

Continue in your assigned session. Open your named role first and revisit it when unsure. Follow [Required reading](../cafleet/SKILL.md#required-reading) for both installed skills and [Member](../cafleet/SKILL.md#member) for startup and commands. Read the coordination protocol before your first substantive payload. Consult [guidelines](guidelines.md) for format, numbering, task-scope resolution and completeness checks.

Only the Director may spawn subagents, launch another coding-agent session (by backend binary or `cafleet member create`), write Git state or communicate with the user on the team's behalf. Members use role-authorized read-only Git checks and route requests and blockers through the Director using their own member broker commands.

## Coordination protocol

This protocol applies to design-document teams and workflows that explicitly adopt it. Send one line as `<verb> (<pointer>)`, optionally followed by ` — <one-line summary>` (aim for ≤ 80 codepoints and at most three items). Put substantive feedback, reports and reasoning in markers at the pointer. Keep test inventories and file lists in artifacts except for paths in [TDD assignments](execute.md#per-step-tdd-cycle).

| Verb | Direction | Use |
|---|---|---|
| `ready` | Director ↔ member | Assign work, route markers or nudge a stalled member at the same pointer with the same expected action |
| `complete` | Member → Director | Report a fresh deliverable, such as a draft, tests, implementation or FIXME sweep |
| `addressed` | Member → Director | Confirm resolution of markers already present when the turn began or completion of a finalize assignment |
| `blocked` | Member → Director | Report a dependency, environment or specification blocker with a marker |
| `escalating` | Member → Director | Escalate a suspected defect or disagreement with a marker |
| `approved` | Reviewer → Director | Confirm that all review criteria pass, typically at `doc` |

On each `ready (...)`, act on markers addressed to your role or relevant to your phase.

### Pointer forms

Use the tightest pointer. Place each paired marker at the same pointer as the message, including Director arbitration and reviewer findings. Copy the full step heading verbatim for assignments, escalations and rechecks.

| Form | Marker location |
|---|---|
| `paragraph-<HeadingPath>` | Within the heading's section. Join the verbatim headings with ` > `, as in `paragraph-Implementation > Step 2: Retry on timeout`. |
| `<file>:<line>` or `<file>:<start>-<end>` | At or above the target line in the file's comment syntax |
| `doc` | Under the document metadata, before the first section heading |

### COMMENT(role) marker

Write one `COMMENT(<role>): <substantive content>` per issue with the change it needs. Writers use their role name, with `user-relay` reserved for the Director relaying ordinary-language user feedback faithfully. The Director places relayed feedback at the affected pointer, asks about ambiguous meaning or scope, and routes it to the workflow's owner. User-written markers follow the same rules.

Verifier markers include evidence and the fix category (implementation bug, test gap or specification issue). Send status in messages. The resolver removes the marker with the fix, including source review markers in their fix commits.

### Reviewer outcomes

In Create and Execute, treat style preferences as nonblocking. Tag each substantive `COMMENT(reviewer)` with `[COMPLIANCE]` (requirement or template violation), `[GAP]` (missing or incomplete coverage), `[UNCLEAR]` (ambiguity), `[INCORRECT]` (error or inconsistency) or `[IMPROVEMENT]` (meaningful improvement).

For a pass with findings, place one marker per issue and send `complete (doc) — N issues` with the marker count. Send `approved (doc)` when all review criteria pass and all markers are resolved. Final completion also requires a marker-free document.

### Review scope and evidence

Start with an independent full review of the applicable document or cumulative implementation change. In a managed workflow, bind the review to the exact snapshot and base, record requirement and path coverage, dependencies and exclusions, and carry forward every open finding.

For managed Execute re-review, the same reviewer may use a delta only from a recorded full pass with complete coverage. Inspect changed paths and symbols, their transitive dependencies in both snapshots, affected callers and tests, shared policy, newly covered or skipped scope, and every unresolved finding. Expand summaries to exact sources when needed. Run a fresh full pass when the reviewer, document revision, requirements or global assumptions change, or when coverage or dependency relationships are uncertain. Create and generic workflows use a full read on each routed pass.

Use check summaries to locate the command, scope, exit or signal, failed and skipped checks, and original output. Verify that evidence covers the current revision and matching inputs, configuration and toolchain before reusing it. Run a fresh check for unknown inputs or unproven coverage and follow any proof or release rule that requires a new run. Issue findings or approval for the revision actually reviewed.

### Payload exemptions

Send full payloads for these exchanges using the [CAFleet send and receive rules](../cafleet/SKILL.md#send-unicast), with `--file` for long bodies and `--json` for full reads:

- **Create clarification**: the Drafter's questions and Director's faithful answer relay before the fresh draft. The Drafter may keep clarification artifacts under hidden BASE paths.
- **Execute tool discovery**: the Verifier's initial tool, MCP and skill inventory after the startup handshake.
- **Execute evidence without writable BASE**: the Verifier sends the Director a sanitized record identifying the task and each criterion, command, result and observation for [verification](execute.md#verification).

### Anchorless status

Use a short parenthesis-free phrase without a marker for a status without a target, such as `ack`, `restarted` or `still working`. Send bare `ready` for startup. Follow the [member procedure](../cafleet/SKILL.md#member) for a missing role or BASE. Frequent anchorless reports trigger the [Director's stall response](../cafleet/director.md#stall-response).
