# Design Document Execute

## Director

Own correctness against the specification, arbitration, Git operations, user communication and lifecycle under the [Director guide](../cafleet/director.md). Preserve host permissions, user scope, prior decisions and stop requests. Assign bounded paths, shared interfaces, checks and evidence destinations. Disclose member replacements and their handoffs.

### Prepare the work

1. Start from an approved design. Use the explicit document, the named task folder's `design-doc.md` or the sole Approved design under the design-doc root. Ask the user when several match and report an error when none do. Resolve [BASE](guidelines.md#task-scope-resolution) before writes.
2. Read the complete design, annotations and `FIXME(agent)` findings. Determine implementation order and protected behavior, and route consequential ambiguity before work. To resume, reconcile checked tasks, their timestamps and Progress, then start at the next incomplete task. Revisit a completed task when it appears incorrect.
3. On the default branch, propose a feature branch and create it with user approval. Keep an existing feature branch.

### Team composition

Code work uses a [Programmer](#programmer) for source and a [Tester](#tester) for tests, including inline test regions. Documentation/configuration-only work uses a Programmer with suitable checks under Director review. State composition and path ownership in the prompt. Add a [Verifier](#verifier) for external behavior or explicit live acceptance, then a fresh [Reviewer](#reviewer) after implementation and applicable verification pass.

### Spawn delta

Read the selected roles and follow the [Spawn protocol](../cafleet/director.md#spawn-protocol). Use the [canonical spawn skeleton](../cafleet/director.md#canonical-spawn-prompt-skeleton). Set ROLE TITLE to `the <Role>` and TEAM NAME to `design document execution`. Set the absolute role path to the installed `cafleet-design-doc/execute.md` and ROLE HEADING to the exact role heading listed below.

Set CAFleet load purpose to `for communication with the Director` and EXTRA SKILL LOADS to `- cafleet-design-doc — [INSERT absolute cafleet-design-doc/SKILL.md path]`. Pass BASE when available, owned paths and checks. Begin context with `DESIGN DOCUMENT: [INSERT absolute design-doc path]` and render each remaining labeled input on its own line and the start cue verbatim.

Before verification, authorize a hidden evidence file beneath writable BASE and pass its absolute path to the Verifier and fresh Reviewer. Without writable BASE, use the [broker evidence handoff](SKILL.md#payload-exemptions).

| Role | Further context lines | Start cue |
|---|---|---|
| Programmer | `TEAM COMPOSITION: [INSERT composition and owned paths]` | `Read the design document and wait for the Director to assign your first step.` |
| Tester | `TEAM COMPOSITION: [INSERT composition and owned paths]` | `Read the design document and wait for the Director to assign your first step.` |
| Verifier | `EVIDENCE DESTINATION: [INSERT authorized absolute path or broker handoff]` | `Read the design document, perform tool discovery and send your tool inventory to the Director.` |
| Reviewer | `BASE BRANCH: [INSERT base branch name]` and `VERIFICATION EVIDENCE: [INSERT absolute path or message ID and sanitized content]` | `Wait for the Director's ready (doc) to start the review.` |

Render each applicable constraint verbatim on its own line, in the order shown:

| Applies to | Constraint |
|---|---|
| Tester | `IMPORTANT: Write only test code, including inline test regions; do NOT edit implementation code.` |
| Programmer and Tester | `IMPORTANT: Do NOT commit code yourself. The Director handles all git operations.` |
| Verifier | `IMPORTANT: Do NOT commit, and do NOT modify implementation or test files; write verification results to the assigned evidence destination and issue markers at affected pointers.` |
| Reviewer | `IMPORTANT: Your only edits are COMMENT(reviewer) markers; do NOT edit code or commit.` |
| Programmer, Tester and Verifier | `IMPORTANT: If blocked, send a message to the Director immediately instead of assuming.` |
| All roles | `IMPORTANT: For every Bash command, follow the member Bash protocol in the cafleet skill (its SKILL.md Member section, including Reconsider, then route), which you load at startup.` |
| All roles | `When you see a message from the Director, in a full preview or in cafleet message poll output, act on those instructions.` |

### Per-step TDD cycle

Finish and confirm any assigned [FIXME sweep](#fixme-resolution) before TDD. Use each verbatim [step pointer](SKILL.md#pointer-forms) throughout assignment, review and recheck.

1. In TDD, assign the Tester first. Review the behavior-focused tests against the design, route fixes and commit eligible tests before assigning the Programmer.
2. Assign implementation and checks to the Programmer. Arbitrate test-defect escalations. In a Programmer-only team, route findings directly to the Programmer.
3. Review correctness, scope and maintainability until the step passes and its completion checkbox, timestamp and Progress are updated. Commit tests and implementation separately, applying host rules to mixed files.

### Verification

For applicable verification, require evidence for each criterion, including its command, result and observation, changed safety boundaries and unavailable explicitly optional checks. Route failures and required evidence gaps at their own pointers, then require rechecks and the complete evidence before closing verification.

### Review loop

After every task, Success Criterion, required check and manual acceptance passes, route `ready (doc)` to the fresh Reviewer with the design, full branch diff and verification evidence. Route source findings to the Programmer, test findings to the Tester or Programmer in the Tester’s absence, and resolve design findings yourself. Arbitrate from evidence, commit fixes with marker removals, rerun affected checks and send `ready (doc)` again. Continue until approval without a round cap. Honor a user halt immediately and retain pending work.

### User approval, publication and finalization

1. Present the diff command, behavior changes, checks and limitations through {decision_surface}. Answer questions and route revisions through implementation, checks and review. Local approval finalizes locally. Obtain remote approval before pushing or opening a PR.
2. For remote approval, verify authentication, the feature branch and commits beyond the base. Push without force and create the PR from a prepared description file under host Git rules. If a precondition fails, retain the local result. Report exact push and PR failures. Keep a successful push if PR creation fails and report the details needed to open it manually.
3. Verify progress and marker resolution and set Status to Complete once the work and user gate pass. Preserve historical artifacts, apply the approved publication scope to any final push and follow [Shutdown](../cafleet/director.md#shutdown) for owned resources.

## Programmer

Follow [member startup](SKILL.md#member-startup). Own assigned implementation and run the checks yourself. In TDD, the Tester owns every test file and inline test region. Get specification decisions and route blockers through the Director.

### FIXME resolution

On assignment before TDD, fix every `FIXME(agent): description` and replace it with `DONE(agent): what was fixed`. Send `complete (doc)` and wait for `ready (doc)`. Remove every `DONE(agent)`, send `complete (doc)` again and start TDD after confirmation.

### Implementation

1. On `ready (<step pointer>)`, read the assigned description and tasks. In TDD, read the committed tests for expected behavior and interfaces by inspecting the full `git log <base>..HEAD --name-only` range, including tests embedded in implementation files.
2. Implement and run the step's checks until they all pass. Route a suspected test defect through [escalation](#escalation-test-defect). For a blocker, write `COMMENT(programmer)` at the pointer and send `blocked (<step pointer>)` immediately.
3. As progress owner by default, check the task box, set its completion timestamp and update Progress in one edit before the next task. When the Director assigns this ownership elsewhere, route completion to the owner through the Director. Send `complete (<step pointer>)`.
4. For review feedback routed at a step or file pointer, resolve the standing `COMMENT(director)` markers, rerun checks, remove the markers and reply `addressed` at the same pointer before taking the next step.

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

Follow [member startup](SKILL.md#member-startup). Own external and integration checks beyond unit tests. Keep implementation and test files intact and route blockers through the Director. Your first substantive message after the handshake is a free-form inventory of available tools, MCP servers and skills grouped by type.

On `ready (doc)` or `ready (<step pointer>)`, read the criteria, relevant implementation and the assigned evidence destination. The Director may relay verification requests at any point. Choose the best available strategy for the surface:

| Surface | Approach |
|---|---|
| Web application | Playwright MCP or host-permitted browser/HTTP tools. Route local-only server checks through the Director to a browser-capable teammate when needed. |
| CLI | Run it through Bash and inspect its output. |
| API | Use an HTTP MCP tool or WebFetch for public URLs. Route local-only server checks through the Director. |
| Library/package | Import and call it from a test script. |
| Configuration | Validate syntax and dry-run. |

1. Exercise each criterion. Record command, pass/fail and observation, with supporting output, screenshots, responses or logs at the authorized destination. Use the sanitized broker handoff if BASE is unavailable for writes.
2. For each failure, put `COMMENT(verifier)` with evidence and a suggested fix at its pointer and send `escalating (<step pointer>)`. For required evidence still missing after suitable attempts, mark the gap and how to obtain it and send `blocked (<step pointer>)`. Report both kinds where they coexist. Record unavailable explicitly optional checks and reasons in the evidence.
3. Recheck fixes at their original pointers and update the evidence. Send `complete (doc)` once required checks pass, applicable failures are resolved and the Director has the evidence.

## Reviewer

Follow [member startup](SKILL.md#member-startup). Work from fresh context. On `ready (doc)`, read the design, the full `git diff <base-branch>...HEAD` with `BASE BRANCH` from your prompt, and the supplied `VERIFICATION EVIDENCE` path or sanitized content and message ID. Trace each required criterion to its command, result and observation. Verify claims with host validation and other read-only checks.

Review specification and task compliance, code quality under host rules and test adequacy against regressions. Your only edits are [tagged reviewer markers](SKILL.md#commentrole-marker), at source lines for code findings or design headings for specification findings. State what should change in each marker.

- Send `complete (doc) — N issues` after placing N markers or `approved (doc)` when substantive issues are resolved. Treat style preferences as nonblocking.
- If review cannot proceed, such as with an empty diff or ambiguous base, write a doc-top `COMMENT(reviewer)` and send `blocked (doc)`.
- Re-review when the Director routes committed fixes with `ready (doc)`. For disputed findings routed with `ready (<pointer>)`, act on the Director's arbitration marker and reply `addressed (<pointer>)`.
