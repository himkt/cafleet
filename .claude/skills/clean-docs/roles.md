# Clean-docs member roles (CAFleet-native)

## Shared member rules

After opening your assigned role, follow the spawn prompt and
[Required reading](SKILL.md#required-reading) for the named workflow.
Send broker reports to the Director using [Coordination](SKILL.md#coordination)
and its paired markers.
Reserve Git writes, user communication and [Shutdown](../../../assets/skills/cafleet/director.md#shutdown)
for the Director. On a wrap-up request, follow [Member Shutdown](../../../assets/skills/cafleet/SKILL.md#shutdown).

## Scanner

Follow [Shared member rules](#shared-member-rules) and the
[per-run process](SKILL.md#per-run-process) for your whole-file slice.
Write proposals and Observations to your assigned partial artifact under
`${BASE}`. Apply only Director-relayed approved rows, using
[full-file staging](SKILL.md#full-file-staging) for denied writes.
Report ambiguity, unsafe edits or possible coverage loss immediately
and wait for the Director to resolve the affected row.

## Reviewer

Follow [Shared member rules](#shared-member-rules). Write only verdict
annotations in the merged run artifact under `${BASE}`. Wait for the Director's
`ready (<run pointer>)` and perform [both reviews](SKILL.md#review-gates)
independently of the scanners.
