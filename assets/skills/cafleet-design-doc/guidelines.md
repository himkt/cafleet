# Design Document Guidelines

## Document template

```markdown
# [Title]

**Status**: Draft | Approved | In Progress | Complete
**Progress**: 0/N tasks complete
**Last Updated**: YYYY-MM-DD

## Overview

[What and why in 1–3 sentences.]

## Success Criteria

- [ ] [Measurable outcome]

---

## Specification

[Decisions, constraints, interfaces and failure behavior.]

---

## Implementation

### Step 1: [Name]

- [ ] [Task] <!-- completed: -->
```

Include Overview, measurable and verifiable Success Criteria, and named Implementation steps with checkbox tasks. Include Specification for design decisions, Background when context is needed, and an optional dated Changelog for specification revisions. For each completed task check its box, write `<!-- completed: YYYY-MM-DDTHH:MM -->` and update Progress in the same edit.

## Writing standard

Write a scannable document an agent can implement independently. State each fact once and prioritize completeness. Specify decision rationale, data field names, types and constraints, exact integration interfaces and request/response shapes, and error cases. Use tables for enumerations, numbered steps for sequences, bullets for requirements, code blocks for schemas and brief prose for rationale. Fold testing and error handling into Specification or Implementation when practical. Include future considerations when they constrain the current design.

## File layout

Store designs at `design-docs/NNNNNNN-<slug>/design-doc.md` with a short kebab-case slug. To normalize a design argument to a task folder, strip a trailing `/design-doc.md`. For relative arguments strip a leading `design-docs/` and prepend it once. Preserve an absolute folder directly. The workflow owns document discovery and explicit output targets.

### Task-scope resolution

Resolve BASE without writing. Members inherit the supplied absolute BASE or [disabled-audit state](../cafleet/SKILL.md#base). The [Director's scratch procedure](../cafleet/director.md#member-create--scratch-and-audit-files) owns guarded writes.

1. Run `git rev-parse --show-toplevel` from CWD. On failure or empty output, stop and tell the user to change to the repository root and retry. Normalize the task folder using the consumer's layout.
2. Resolve a relative folder against the repository root. Reject the root with `the repo root is not a task folder` and an escaping path with `refusing to create a task folder outside the repo`. For an absolute folder at or outside the root, return `<unset>` and create nothing.
3. Return a folder strictly below the root as absolute BASE. Create it and any audit folders on the first authorized consumer write.

### Numbering

Use the highest numeric prefix of the existing `design-docs/` directories plus one, padded to seven digits, starting at `0000001`. Every existing numbered directory reserves its number. Resolve the numbered folder through BASE before writing, recheck availability before creation and take the next free number if occupied. Preserve existing directory and document arguments. An explicit user output path overrides numbering.

## Completeness check

Before implementation, confirm required sections, check that every step is executable as written, verify unchecked tasks use `- [ ] Task <!-- completed: -->` and the header has `**Progress**: 0/N tasks complete` for a fresh design. Resolve all `[TBD]` placeholders and `COMMENT(` markers.
