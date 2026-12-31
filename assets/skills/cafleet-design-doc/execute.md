# Design Document Execute

## Director

Own correctness against the specification, arbitration, Git operations, user communication and lifecycle under the [Director guide](../cafleet/director.md). Preserve host permissions, user scope, prior decisions and stop requests. Assign bounded paths, shared interfaces, checks and evidence destinations. Disclose member replacements and their handoffs.

### Prepare the work

1. Start from an approved design. Use the explicit document, the named task folder's `design-doc.md` or the sole Approved design under the design-doc root. Ask the user when several match and report an error when none do. Resolve [BASE](guidelines.md#task-scope-resolution) before writes.
2. Read the complete design, annotations and `FIXME(agent)` findings. Determine implementation order and protected behavior, and route consequential ambiguity before work. To resume, reconcile checked tasks, their timestamps and Progress, then start at the next incomplete task. Revisit a completed task when it appears incorrect.
3. On the default branch, propose a feature branch and create it with user approval. Keep an existing feature branch.

In managed Execute, keep each stable task ID with its checkbox when editing its title or position. When a missing or duplicate ID makes ownership ambiguous, the Director reads the complete document and [maps the existing tasks](../cafleet/cli.md#checkbox-task-mapping) to the intended checkboxes against the observed document revision. Recover the projection before advancing dependent work. Verify the resulting task view before assigning or accepting a task.

### Team composition

Assign source to a [Programmer](#programmer) and tests, including inline regions, to a [Tester](#tester). Documentation/configuration-only work needs a Programmer and Director-reviewed checks. Add a [Verifier](#verifier) for external behavior or explicit live acceptance and a fresh [Reviewer](#reviewer) after implementation and applicable verification pass.

### Spawn delta

Apply [Dispatch](SKILL.md#dispatch) with TEAM NAME `design document execution` and role file `cafleet-design-doc/execute.md`. Pass available BASE, owned paths, checks and applicable [verification](#verification) details. Begin context with `DESIGN DOCUMENT: [INSERT absolute design-doc path]`.

| Role | Further context lines | Start cue |
|---|---|---|
| Programmer or Tester | `TEAM COMPOSITION: [INSERT composition and owned paths]` | `Read the design document and wait for the Director to assign your first step.` |
| Verifier | `EVIDENCE DESTINATION: [INSERT authorized absolute path or broker handoff]` | `Read the design document, perform tool discovery and send your tool inventory to the Director.` |
| Reviewer | `BASE BRANCH: [INSERT base branch name]` and `VERIFICATION EVIDENCE: [INSERT absolute path or authorized message IDs paired with expected Verifier IDs]` | `Wait for the Director's ready (doc) to start the review.` |

| Applies to | Constraint |
|---|---|
| Tester | `IMPORTANT: Write only test code, including inline test regions; do NOT edit implementation code.` |
| Programmer and Tester | `IMPORTANT: Do NOT commit code yourself. The Director handles all git operations.` |
| Verifier | `IMPORTANT: Do NOT commit, and do NOT modify implementation or test files; write verification results to the assigned evidence destination and issue markers at affected pointers.` |
| Reviewer | `IMPORTANT: Your only edits are COMMENT(reviewer) markers; do NOT edit code or commit.` |
| Programmer, Tester and Verifier | `IMPORTANT: If blocked, send a message to the Director immediately instead of assuming.` |
| All roles | `IMPORTANT: For every Bash command, follow the member Bash protocol in the cafleet skill (its SKILL.md Member section, including Reconsider, then route), which you load at startup.` |

### Per-step TDD cycle

Confirm any assigned [FIXME sweep](#fixme-resolution) before TDD. Use the verbatim [step pointer](SKILL.md#pointer-forms) throughout. On resume, incomplete context or uncertain ancestry, reconstruct cumulative changes with `git log <base>..HEAD --name-only` and `git diff <base>..HEAD` before continuing.

1. Record HEAD at step start. Before each commit inspect worktree and untracked files (`git status -uall`, `git diff`), staged scope (`git diff --cached`) and step changes (`git diff <step-start>`), including inline tests. Apply host rules to mixed files.
2. In TDD, assign the Tester first, review behavior against the design, route fixes and commit approved tests. Include that commit ID and paths in the Programmer's `ready (<step pointer>)`.
3. Assign implementation and checks to the Programmer. Arbitrate test defects. Review correctness, scope and maintainability until the step passes and its checkbox, timestamp and Progress are updated. Commit implementation separately.

### Verification

With writable BASE, authorize a hidden evidence file and give its absolute path to the Verifier and Reviewer. Otherwise use the [broker handoff](SKILL.md#payload-exemptions). For broker evidence only, the Director and Reviewer fetch each authorized ID with `cafleet message show ID --json` on the [original database](../cafleet/SKILL.md#ids) and block on any [message](../cafleet/cli.md#output-shapes) ID, Verifier sender, Director recipient or task mismatch.

The Director and Reviewer read the file or fetched records and block on unreadable evidence or any missing required criterion, command, result or observation. Check changed safety boundaries and reasons for unavailable explicitly optional checks. The Director routes failures and gaps at their pointers and requires rechecks and complete evidence before closing verification.

### Review loop

After all tasks, Success Criteria, required checks and manual acceptance pass, send the fresh Reviewer `ready (doc)` with [review inputs](#reviewer). Resolve design findings yourself. Route source findings to the Programmer and test findings to the Tester or, if absent, the Programmer. Arbitrate from evidence, commit fixes with marker removals, rerun affected checks and repeat until approval without a round cap. Honor user halts immediately and retain pending work.

In managed Execute, [bind each routed correction](../cafleet/cli.md#review-findings-and-corrections) to its original open finding, current implementation revision and assigned owner. The assignee resolves the marker and submits the exact fix evidence for that correction. The Director verifies the changed scope and reruns required checks. Send revised evidence for independent re-review and obtain fresh user approval for the current revision before finalization.

### User approval, publication and finalization

1. Present the diff command, behavior changes, checks and limitations through {decision_surface}. Answer questions and route revisions through implementation, checks and review. Local approval finalizes locally. Obtain remote approval before pushing or opening a PR.
2. For remote approval, verify authentication, the feature branch and commits beyond the base. Push without force and create the PR from a prepared description file under host Git rules. If a precondition fails, retain the local result. Report exact push and PR failures. Keep a successful push if PR creation fails and report the details needed to open it manually.
3. Verify progress and marker resolution and set Status to Complete once the work and user gate pass. Preserve historical artifacts, apply the approved publication scope to any final push and follow [Shutdown](../cafleet/director.md#shutdown) for owned resources.

## Programmer

Follow [member startup](SKILL.md#member-startup) and [team ownership](#team-composition). Run assigned checks yourself and get specification decisions through the Director.

### FIXME resolution

On assignment before TDD, fix every `FIXME(agent): description` and replace it with `DONE(agent): what was fixed`. Send `complete (doc)` and wait for `ready (doc)`. Remove every `DONE(agent)`, send `complete (doc)` again and start TDD after confirmation.

### Implementation

1. On `ready (<step pointer>)`, read the step and tasks. In TDD, confirm the approved test commit is in HEAD's history and inspect `git show <commit> -- <paths>` for behavior and interfaces, including inline tests. Follow [history recovery](#per-step-tdd-cycle) if needed.
2. Implement and run the step's checks until they all pass. Route a suspected test defect through [escalation](#escalation-test-defect). For a blocker, write `COMMENT(programmer)` at the pointer and send `blocked (<step pointer>)` immediately.
3. Before advancing, update the completed task's checkbox, completion timestamp and Progress in one edit unless reassigned. In that case notify the new owner through the Director. Send `complete (<step pointer>)`.
4. Before advancing, resolve standing `COMMENT(director)` markers, rerun checks, remove the markers and reply `addressed` at the same step or file pointer.

### Escalation (test defect)

At the assigned step, write `COMMENT(programmer): test <test-name> expects X but design doc says Y; please arbitrate`, including the failure and supporting specification heading. Send `escalating (<step pointer>)` and stop. The Director records the decision and rationale in a `COMMENT(director)` there and sends `ready (<step pointer>)` to the Programmer or Tester. Act on it and reply `addressed (<step pointer>)`.

## Tester

Follow [member startup](SKILL.md#member-startup). Own only tests, including inline regions, and match project naming, layout and assertion style.

### Framework selection

Once per project, determine the framework from existing tests, configuration, dependencies and host instructions. Proceed directly when the choice is clear. Otherwise place `COMMENT(tester): framework selection ambiguous — found <evidence>; need user arbitration` at doc-top and send `blocked (doc)`. The Director relays the question, writes `COMMENT(user-relay): <choice>` there and sends `ready (doc)`.

### Per-step tests

On `ready (<step pointer>)`, read the step's requirements, interfaces and edge cases. Write tests before implementation for the public behavior and specified edge and error cases. Each test names one behavior and uses setup and teardown for isolation as needed. Tests for missing behavior fail until implementation lands.

Send `complete (<step pointer>) — <count> tests`. For an unclear or untestable requirement, put `COMMENT(tester)` at the step and send `blocked (<step pointer>)`. On a later `ready (<step pointer>)`, resolve and remove standing Director markers and reply `addressed (<step pointer>)`. Repeat until the Director approves.

### Test defect resolution

On a routed escalation, read the Programmer's failure report and Director's arbitration at that step. Fix a wrong expectation, remove standing markers and reply `addressed (<step pointer>)`. If the test matches the specification, explain why in `COMMENT(tester)`, send `escalating (<step pointer>)` and act on the Director's updated marker.

## Verifier

Follow [member startup](SKILL.md#member-startup). Own external and integration checks. Your first substantive message after the handshake is the free-form [tool inventory](SKILL.md#payload-exemptions), grouped by type.

On `ready (doc)` or `ready (<step pointer>)`, read the criteria, relevant implementation and the assigned evidence destination. The Director may relay verification requests at any point. Choose the best available strategy for the surface:

| Surface | Approach |
|---|---|
| Web application | Playwright MCP or host-permitted browser/HTTP tools. Route local-only server checks through the Director to a browser-capable teammate when needed. |
| CLI | Run it through Bash and inspect its output. |
| API | Use an HTTP MCP tool or WebFetch for public URLs. Route local-only server checks through the Director. |
| Library/package | Import and call it from a test script. |
| Configuration | Validate syntax and dry-run. |

1. Exercise each criterion. Record command, pass/fail and observation with supporting output, screenshots, responses or logs at the authorized [destination](#verification).
2. For each failure, put `COMMENT(verifier)` with evidence and a suggested fix at its pointer and send `escalating (<step pointer>)`. For required evidence still missing after suitable attempts, mark the gap and how to obtain it and send `blocked (<step pointer>)`. Report both kinds where they coexist. Record unavailable explicitly optional checks and reasons in the evidence.
3. Recheck fixes at their original pointers and update the evidence. Send `complete (doc)` once required checks pass, applicable failures are resolved and the Director has the evidence.

## Reviewer

Follow [member startup](SKILL.md#member-startup) and [review scope and evidence](SKILL.md#review-scope-and-evidence). Start independently from fresh context. On the first `ready (doc)`, read the design and the full `git diff <base-branch>...HEAD` using `BASE BRANCH` from your prompt. In a managed workflow, use the bound cumulative snapshot and inspect exact Git evidence where needed. Apply [Verification](#verification) to `VERIFICATION EVIDENCE` and verify claims with host validation and other read-only checks.

Review specification and task compliance, code quality under host rules and test adequacy against regressions. Limit edits to markers at source lines for code findings or design headings for specification findings. Report each pass using [Reviewer outcomes](SKILL.md#reviewer-outcomes).

- If review cannot proceed, such as with an empty diff or ambiguous base, write a doc-top `COMMENT(reviewer)` and send `blocked (doc)`.
- Re-review when the Director routes committed fixes with `ready (doc)`. For disputed findings routed with `ready (<pointer>)`, act on the Director's arbitration marker and reply `addressed (<pointer>)`.
