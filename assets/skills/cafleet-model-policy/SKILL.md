---
name: cafleet-model-policy
description: >-
  Rank models for a CAFleet Director when the original request includes
  "cost efficiency mode" or the operator explicitly requests ranked replacement.
---

# CAFleet model policy

Use the [Director's routing rules](../cafleet/director.md#model-selection) and [backend catalogs](../cafleet/coding-agents.md). The Director owns selection, operator decisions and member lifecycle. Invoke each policy independently. A request for replacement alone preserves normal initial selection.

## Initial selection

Only the exact phrase `cost efficiency mode` in the originating user request enables cost ranking. A specific model, version or alias pins the model and backend. A family or backend alone pins only the backend. Keep reviewers on their role defaults and honor explicit model and effort pins. For ordinary members without a pinned model, use the selected backend's catalog reviewed within 30 days. Restrict candidates to models capable of the work at its expected context length.

For native models choose the candidate with the lowest applicable input and output rates. When rates cross, compare estimated totals using expected token counts for each direction. For OpenCode use the provider selection below. Route stale data, ties, missing workload evidence or no suitable choice through [model routing failures](../cafleet/director.md#model-routing-failures).

## OpenCode ranking

Use the [configured provider listing](../cafleet/director.md#opencode-token-selection) for this spawn. Select the cheapest reliable eligible Go entry at catalog rates. If none qualifies, select the cheapest reliable eligible Console entry, including free rows. Use the chosen token verbatim.

## Ranked replacement

Require an explicit operator request for ranked replacement and evidence of insufficient capability. Accept a self-report of inability, repeated task failures after correction, a Reviewer `[INCORRECT]` naming the capability gap, or a materially incorrect or incomplete result confirmed by the Director. Keep the member through delays, pending user input and transient infrastructure failures.

1. Freeze the task and collect progress, paths, checks, blockers and next steps. Use `member capture` if the member cannot respond.
2. Keep the backend fixed. Use a catalog reviewed within 30 days. Apply the context and rate checks above to models ranked above the failed model that meet the demonstrated need. For OpenCode require a higher rank in every table listing the failed ID and apply [OpenCode ranking](#opencode-ranking).
3. Allow at most two replacements per task. Exclude every model already tried on this task, comparing bare OpenCode IDs across providers. Before deletion, ask the operator to override, rescope or stop for a pinned model or effort, a stale catalog, an unlisted model, an empty candidate set, ambiguous evidence or an exhausted limit.
4. Record the trigger, evidence pointers, models and attempt number without secrets or prompt contents. [Delete the original member](../cafleet/director.md#member-delete) before [spawning](../cafleet/director.md#spawn-protocol) its successor. Preserve the assignment, handoff, paths, task pointer and review point.
