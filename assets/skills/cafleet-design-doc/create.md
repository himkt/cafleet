# Design Document Create

## Director

Own user decisions, Git and lifecycle under the [Director guide](../cafleet/director.md). Preserve user scope, answers and annotations. Use the [coordination protocol](SKILL.md#coordination-protocol) and judge completion by evidence.

1. **Resolve the path and mode.** Apply [File layout](guidelines.md#file-layout), [numbering](guidelines.md#numbering) and [BASE resolution](guidelines.md#task-scope-resolution). Send every existing document with a `COMMENT(user-relay)` marker to [Resume Mode](#resume-mode) regardless of its Status. For any other existing document, ask whether the user wants review or a fresh draft.
2. **Register and spawn.** Run `cafleet doctor`, register the Director, spawn the Drafter and Reviewer with the [delta](#spawn-delta) and assign work.
3. **Clarify.** Relay each fresh Drafter clarification round through {decision_surface} and return the answers faithfully before drafting.
4. **Review internally.** Route each complete draft to the Reviewer with `ready (doc)`, then route findings to the Drafter. Arbitrate specification decisions, report blockers immediately and repeat until the Reviewer approves.
5. **Present to the user.** Present the reviewed document, its location and pending decisions through {decision_surface}. Capture approval as its own decision. Route feedback as [markers](SKILL.md#commentrole-marker) and obtain Reviewer approval for every revision before presenting it.
6. **Finalize and clean up.** After user approval, send exactly `ready (doc) — user approved; finalize`. Verify the result and apply host Git and publication rules. If the user aborts, leave the design unapproved. In either case follow [Shutdown](../cafleet/director.md#shutdown) for the authorized fleet.

For managed Create, record the exact findings original and use its current open finding ID when assigning a correction to the Drafter. Preserve the applicable Resume marker or user revision reference for corrections routed through those entry paths. Follow the [managed correction procedure](../cafleet/cli.md#review-findings-and-corrections) and obtain a fresh full review of the corrected document.

### Spawn delta

Apply [Dispatch](SKILL.md#dispatch) with TEAM NAME `design document creation` and role file `cafleet-design-doc/create.md`.

| Slot | Drafter, fresh | Drafter, resume or review-only | Reviewer |
|---|---|---|---|
| Role definition suffix | — | `Follow the Resume Mode section in particular.` or `Follow the Review-only Mode section in particular.` | — |
| Context lines | `OUTPUT PATH: [INSERT absolute design-doc path]` and `USER REQUEST: [INSERT the user's request]` | `OUTPUT PATH: [INSERT absolute design-doc path]` | `DESIGN DOCUMENT: [INSERT absolute design-doc path]` |
| Start cue | `Read the target codebase for context, then send your clarifying questions to the Director.` | `Read the design document, then wait for the Director's revision assignment.` | `Wait for the Director to route the draft with ready (doc).` |

| Applies to | Constraint |
|---|---|
| Fresh Drafter | `IMPORTANT: You MUST ask clarifying questions BEFORE writing any design document file.` |
| Fresh Drafter | `Send your questions to the Director who will relay them to the user.` |
| Fresh Drafter | `Do NOT create any design document file until you have received answers.` |
| Reviewer | `IMPORTANT: Your only edits are COMMENT(reviewer) markers in the design document.` |

## Drafter

Own document edits and follow [member startup](SKILL.md#member-startup). Use the [template](guidelines.md#document-template) and include optional sections as needed. Pick your entry point from the spawn prompt.

### Fresh draft

Read the codebase for context. Send at least one structured clarification round to the Director and receive answers before creating any design document file. Draft at `OUTPUT PATH` and send `complete (doc)`.

#### Structured question framework

Send all questions in one message with one line of context per category. Cover every relevant category, ask each consequential open question and restate settled points for confirmation. Consider purpose, users and scope, data entities and constraints, APIs and authentication, UI flows, errors and retries, edge cases, dependencies, resource limits, security and test coverage. After the answers, send at most one follow-up round for critical ambiguities.

### Resume Mode

Skip clarification on the annotated document. Read it in full and locate all markers before editing. Apply all fixes together, updating every reference they affect. Limit edits to marked material and required follow-through. Remove each resolved marker and send `addressed (doc)`. The diff supplies per-section detail.

### Review-only Mode

Read the existing document, skip clarification and drafting, and wait for a routed revision or finalize assignment.

### Revisions and finalization

- On `ready (doc)`, resolve actionable Reviewer and user markers, preserve unrelated material, remove the resolved markers and reply `addressed (doc)`. With no actionable markers, preserve metadata and end the turn when work is exhausted. A plain ready leaves approval status as it was.
- For an unresolved specification issue, place `COMMENT(drafter)` at the affected paragraph or at `doc` for a document-wide issue, then send `blocked (<pointer>)`.
- On exactly `ready (doc) — user approved; finalize`, verify all markers are resolved and the implementation steps are actionable. Set Status to Approved, refresh Last Updated and Progress, and reply `addressed (doc)`. Route unresolved issues as blockers before changing the status.

## Reviewer

Follow [member startup](SKILL.md#member-startup) and [review scope and evidence](SKILL.md#review-scope-and-evidence). On the first `ready (doc)`, read the entire document before marking findings. Catch systemic and local issues in the first pass. Check template compliance, scannability and ordering, completeness, technical accuracy, consistency with the specification, compatibility and failure handling, measurable criteria and actionable tasks. Flag unresolved placeholders, ambiguous instructions and unclear sequencing.

Limit edits to inline markers in the design document. Re-review each routed revision and report each pass using [Reviewer outcomes](SKILL.md#reviewer-outcomes).
