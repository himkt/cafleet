---
name: skill-author
description: >-
  Integrate a CAFleet Director/member team into a skill, with scoped roles,
  durable broker coordination, Director wake and explicit review gates.
---

# Authoring a CAFleet team skill

Use CAFleet when independent investigation, implementation or review calls for subagents or agent teams. A direct local transformation can stay in the current session. A team has a Director and the members selected for its assignment; the host owns continuation.

## Phase prerequisites

| Before | Read | Local responsibility |
|---|---|---|
| Designing the workflow | [Core](../../../assets/skills/cafleet/SKILL.md) and [backend bindings](../../../assets/skills/cafleet/coding-agents.md) | Define outcome, role authority, file ownership, artifacts and user gates |
| Resolving outputs | [Task-scope resolution](../../../assets/skills/cafleet-design-doc/guidelines.md#task-scope-resolution), [Director write protocol](../../../assets/skills/cafleet/director.md#base-directory-resolution) and [member BASE](../../../assets/skills/cafleet/SKILL.md#base) | Normalize the task folder and inherit supplied BASE in members |
| Spawning | [Spawn Protocol](../../../assets/skills/cafleet/director.md#spawn-protocol), [model selection](../../../assets/skills/cafleet/director.md#model-selection) and [Member Create](../../../assets/skills/cafleet/director.md#member-create) | Choose eligible members and dispatch each assignment after ready and its own prerequisites |
| Rendering prompts | [Canonical skeleton](../../../assets/skills/cafleet/director.md#canonical-spawn-prompt-skeleton) and [audit convention](../../../assets/skills/cafleet/director.md#member-create--scratch-and-audit-files) | Verify the installed absolute role path and exact heading. Supply core and backend paths, identity, BASE, host prerequisites and verbatim role constraints |
| For workflows using design-document coordination | [Coordination](../../../assets/skills/cafleet-design-doc/SKILL.md#coordination-protocol) | Adopt this protocol explicitly for workflows that need artifact pointers and paired issue markers. Other teams use ordinary text. |
| Receiving | [Director wake](../../../assets/skills/cafleet/director.md#director-wake) and [backend notes](../../../assets/skills/cafleet/coding-agents.md) | Record inline bodies and fetch exact text by message ID. Keep the editor clear for delivery. |
| Recovery / finish | [Recovery](../../../assets/skills/cafleet/director.md#recovery) / [Director Shutdown](../../../assets/skills/cafleet/director.md#shutdown) | Preserve context on replacement. After approvals and reports, follow Shutdown for the task's authorized fleet. |

## Integration decisions

Use [Member](../../../assets/skills/cafleet/SKILL.md#member) for role-first startup and the ready handshake. Supply session equivalents for absent optional host rules. Apply the [audit convention](../../../assets/skills/cafleet/director.md#member-create--scratch-and-audit-files) to every prompt, including positional transport when BASE is `<unset>`.

Send individually to selected recipients. Ordinary members receive pane previews; the Director follows [Director wake](../../../assets/skills/cafleet/director.md#director-wake). Native shell dispatch returns submission metadata; inspect output and explicitly continue after completion evidence if the host has not resumed the member.

## Worked example: summarize-pr

Follow [Phase prerequisites](#phase-prerequisites) for bootstrap, launch and teardown. Adopt [design coordination](../../../assets/skills/cafleet-design-doc/SKILL.md#coordination-protocol) for the summary.

1. Fetch PR 1234’s diff through the authorized GitHub workflow. Resolve the task folder, for example `/repo/researches/pr-1234`. Register the calling Director with fleet name `summarize-pr-1234` through the [Spawn Protocol](../../../assets/skills/cafleet/director.md#spawn-protocol).
2. Render the canonical skeleton for `summarizer` with the verified `Summarizer` heading. Give the member read-only access to the diff and one deliverable, `/repo/researches/pr-1234/summary.md`, limited to 200 words including three risks. Reserve Git writes and user communication for the Director.
3. Launch with the selected backend’s other-member model and effort policy. Dispatch after ready and diff availability. Record the report under [Director wake](../../../assets/skills/cafleet/director.md#director-wake), inspect the summary and present it.
4. For revisions, put actionable markers at the summary’s `doc` pointer and send `ready (doc)`. The member revises, removes resolved markers and sends `addressed (doc)`. Handle wakes throughout review.
5. After the authorized outcome, follow [Director Shutdown](../../../assets/skills/cafleet/director.md#shutdown). Preserve artifacts and immutable prompt inputs.
