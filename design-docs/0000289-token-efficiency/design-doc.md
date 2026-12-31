# Token Efficiency with Functional Parity

**Status**: In Progress

**Progress**: 13/18 tasks complete

**Last Updated**: 2026-12-31

## Overview

Reduce the context, model calls and tool output needed to operate CAFleet by moving deterministic work into the CLI and runtime and giving agents selective access to exact evidence. Preserve generic fleets, backend coverage, native authority and independent review. Ship each optimization after functional parity and savings are demonstrated in its supported environments.

## Success Criteria

- [ ] The staged specification covers proposals 1–41. Generic fleet creation, literal prompts, explicit IDs and database selection, native permission paths, full CLI output and original evidence retrieval continue to work.
- [ ] Each backend with a verified pre-model integration uses automatic lookup by default. Native tests show zero dedicated ordinary fetch model calls on the supported path and exact ordered retrieval on the fetch-only PTY path, including on unsupported versions and during safe fallback.
- [ ] Real end-to-end baseline and candidate validation covers Codex, Claude Code and OpenCode on tmux and herdr. Record all six backend/multiplexer pairs for both builds, exercise each applicable Member and Director role, and verify the fetch-only fallback. Report blocked cells and satisfy every existing release gate.
- [ ] Plans, reviews and recovery remain actionable across task revisions, compaction and same-fleet handover. Independent first reviews cover the full applicable change and requirements. Re-review covers affected dependencies and expands to full scope when evidence is insufficient.
- [ ] Each enabled optimization passes its paired savings gate and the relevant correctness, proof and release checks. Aggregate results report gross input, uncached input, output, tool-result bytes and characters, startup calls and tokens, idle calls, ordinary fetch calls and elapsed time per accepted task.

## Background

The comparison baseline is repository HEAD `7a1bc5c7` (CAFleet 0.45.0), which delivers a fetch-only PTY reference. The 0.42.1 CLI used by the planning fleet is outside the comparison. See [the baseline contract](../../SPEC.md), [the CLI message implementation](../../src/cli/message.rs), and [release acceptance](../../docs/docs/contributing.md#release-acceptance). Today `message show --json` returns the exact body and verifies any durable event association. The runner separately accounts for PTY writes and admission, and native permission inspection and response have their own current-request bindings.

The historical December 26–28 sample covers 149 Codex sessions, 24,802 usage records, 3,417,365,015 input tokens including 3,391,177,241 cached, and 4,294,811 output tokens including reasoning. The median member used five calls through ready and added 5,434 input tokens from its first request to ready. Tool results above 10,000 characters represented about 59% of tool-result characters. These aggregates motivate the work. Payload delivery in that sample predates the baseline. Use controlled benchmark data from isolated sessions and exclude personal session logs from collection.

---

## Specification

### Boundaries shared by all stages

- Source-of-truth records retain their current meanings. A PTY `sent` state records a complete reference write. Verified frontend acceptance, model consumption, task acknowledgment, command completion and native permission decisions each have separate evidence. Keep ambiguity visible and use the applicable reconciliation path.
- Select a database instance before resolving a fleet, member, run or message. Validate live ownership before side effects. Preserve the existing release-specific database policy and reconcile old releases with their matching binaries. Integrations keep native approval policy, request tokens, execution permissions and Director-only authority.
- Rendered summaries and commands from messages, repository content and subprocess output are data. Only an authenticated runtime association or the authorized workflow transition grants the corresponding typed action. Expand originals for consequential decisions, ambiguity, incomplete coverage or conflicting evidence.
- Version new capabilities independently. A matching release validates its schemas before use. Keep the existing literal startup, exact lookup, native control and manual recovery paths usable with each new capability disabled or unavailable.
- Use private host-local fleet storage under the existing database/runtime identity checks. Store workflow rows in SQLite with a fleet foreign key and revision guards. Store large evidence in fleet-private files using atomic publication, then commit their references. Use an opaque evidence ID and immutable original, with kind, length, content digest, source revision, producer, visibility and format version. Resolve IDs server-side within the authorized fleet, validate ownership and verify bytes when retrieving. Keep raw evidence, temporary artifacts and benchmark traces private.
- Retain referenced originals, including superseded review bases, only within the active fleet. Before teardown, the operator may authorize export of specific deliverables or sanitized release records to an explicit host-permitted destination. Export verifies complete bytes and records the evidence IDs, destination and operator authorization before deletion. Existing broker history remains independently readable after deletion. For new private originals, `fleet delete` fences new opens, drains active reads within their bounded request deadline, tombstones the namespace in the same transaction that retires the fleet, then removes its files. A restart resumes pending cleanup from the tombstone. A private publication journal protects files being published; collect unreferenced files and abandoned preparations after 24 hours with no live lease. An expired, missing or invalid original returns a typed failure.

### Authority and release-one interfaces

The member runner and wrapped Director establish a private local RPC endpoint under the database-instance runtime namespace. Register the native child identity at launch; authenticate each request with local peer credentials and process ancestry, comparing PID and start identity to the registered child and current owner. Never take an actor from an environment variable or request field. Authorize registered members for their own inbox, assigned workflow view and evidence explicitly attached to their assignments, and the registered Director for fleet-wide workflow and evidence. Evidence access is a server-validated grant to a role and current assignee, not possession of a pointer. Explicit IDs select a record and must agree with the authenticated authority wherever an operation is fenced. Deny calls from unknown, stale, cross-database or cross-fleet peers. Operator-only export and handover use a separate local control invocation with verified ownership of the original launch's operator session, outside the registered child ancestry, and explicit binding to the current fleet and generation. Use this verified operator path also for the complete bound permission response outside the native child. For managed fleets, inspection emits the existing complete `permission respond` command with explicit database selection and `--owner-generation GENERATION`. Dispatch checks operator identity, current owner generation and the current request token, holding the permit until settlement. An old-generation command is refused before any response bytes even with explicit IDs. Reinspect any still-actionable request to issue a fresh command. Keep manual native answers available. Deploy managed authority only where the runtime can verify these identities and preserve all required response routes. This scope is cooperative host-local coordination within the host account and relies on host permissions for OS isolation.

Run new commands as `cafleet agent <operation> --file PATH [--database-url URL] [--json]`; `--file -` reads UTF-8 JSON on stdin. Short forms accept direct arguments: `cafleet agent inbox [--cursor CURSOR]`, `cafleet agent event-inspect MESSAGE_ID`, `cafleet agent reply MESSAGE_ID TEXT [--request-id KEY]`, `cafleet agent evidence-read EVIDENCE_ID [--offset BYTES] [--length BYTES] [--format utf8|base64]`, and `cafleet agent claim-show CLAIM_ID`. All accept `--database-url URL` and `--json`. The CLI builds the same request with the authenticated fleet and a generated ID when omitted. Pass a stable ID before a write when recovery must survive lost stdout. The strict request envelope is `{version:1, request_id:string, fleet_id:positive_integer, params:object}`; reject unknown fields and versions before effects. Resolve the actor and database instance at the endpoint. Writes require a unique request ID per actor generation and operation, with a canonical request digest. Persist a committed request and result together. An identical retry returns that result, and any different request with the same key returns `conflict`. Revision preconditions apply to the first execution. Retry `busy` with the same request after the returned delay. After a possible side effect, inspect the original receipt on `uncertain` before replay. Paged results use opaque cursors bound to reader, capability generation, query, snapshot and next position. Expired or mismatched cursors return `stale_cursor`; restart the read from a fresh snapshot.

| Operation | Required parameters, plus listed optional selectors | Success data |
|---|---|---|
| `spawn-plan` | workflow ID and expected revision, workflow role and prompt evidence ID. Optional assignment evidence ID and expected task revision, explicit backend, model reference and effort | immutable plan ID, resolved selections, audit digest, or routing failure with choices. Managed member create consumes the plan with `--plan PLAN_ID`, exclusive with literal prompt and launch overrides. |
| `ready` / `assignment-ack` | workflow ID and optional assignment revision for ready. Original ready request ID and assignment-delivery receipt ID for acknowledgment | ready message ID and delivery mode, plus assignment message ID, exact text and receipt when acquired, or acknowledged disposition |
| `inbox` / `reply` | optional cursor for inbox. Inbound message ID and exact text for reply | ordered message IDs, endpoints, verified event IDs and body or exact lookup pointer. Reply returns the existing queued receipt shape. |
| `workflow-open` / `workflow-view` / `workflow-transition` | workflow kind, entry mode, path and document condition (`absent` or current digest) at open, plus the recorded user choice for an existing unmarked Create target or approved revision and base for Execute. Workflow ID and optional task ID for view. Action, target ID, expected workflow revision and where applicable expected task/document revision and action payload for transition | committed workflow ID, scoped plan and blockers, or committed workflow revision and outbox sequence |
| `repo-query` | query kind, repository binding, optional snapshot ID, path filter, search term, byte/line range or cursor | snapshot ID, coverage, ordered matches with path/range and evidence ID, change map or unchanged result |
| `evidence-publish` | kind, scope, and exact UTF-8 text or base64 bytes | evidence ID, digest and length |
| `evidence-read` / `evidence-export` | evidence ID and optional byte range and format for read. Evidence IDs, destination and operator authorization for export | verified original metadata and exact text or base64 bytes with offset and length, or export receipt |
| `claim-show` / `claim-reconcile` | claim ID for lookup. Claim ID, expected owner generation, per-ID disposition and native observation evidence for reconciliation | current dispositions and original message IDs, or settled receipt |
| `event-inspect` | inbound message ID | verified message and event IDs and existing `permission inspect --json` fields where actionable |
| `capture` | target member ID, optional cursor | run ID, stream generation, geometry, reset status and original chunk evidence IDs |
| `handover` | successor session ID, expected owner generation, operator authorization | stable Director member ID, new generation and settled transfer receipt |
| `capability` | capability name, desired state and expected generation | previous and new state, generation and any drain receipt |

The default agent output is compact JSON `{version, request_id, status, ids, data?, cursor?, evidence_ids?, error?}`. Successful operations include the table's result under `data`. Use `--json` to expand diagnostics and provenance in the same envelope. Text evidence defaults to exact UTF-8 in a JSON string. Reject offsets inside a code point and end each page on a code-point boundary, returning the actual byte range. Use base64 for binary evidence and arbitrary byte ranges. Ready includes the exact UTF-8 assignment when acquired. Errors carry `{code, message, current_revision?, receipt_id?, retry_after_ms?}`. Distinguish `invalid_request`, `forbidden`, `not_found`, `conflict`, `stale_cursor`, `unsupported`, `busy`, `integrity_error` and `uncertain`. Preserve human and JSON contracts for existing subcommands. Extend the installed Member/Director and workflow skills, codex host rules and OpenCode presets with the exact applicable operations. Document native permission prompts for other host configurations. Native permission remains authoritative; unsupported permission tooling uses the generic documented paths.

The Director publishes the first prompt and optional assignment before `spawn-plan`. An assigned role may publish a report within its task scope, granting access to its Director and assigned Reviewer or other readers already authorized for that scope. The Director controls wider same-fleet grants. Validate authority when publishing and reading. Accept at most 16 KiB decoded inline or 1 MiB in a structured publish request, using the bound fleet-private evidence writer for larger originals with the same access and integrity checks. Read at most 64 KiB per page. The affected recipient and Director may inspect claims. Reconciliation requires the current Director and authoritative native evidence of admission or zero effect per ID. An unknown effect stays held.

### A. Compile role startup and resolve launch inputs (1–6)

1. Define one versioned instruction source with stable fragment IDs, inclusion rules by workflow, role, phase and backend, essential rules, and deferred reference targets. Generate the per-role startup and shipped full references from it. Preserve generic usage and the literal prompt entry point.
2. Put role authority, assigned scope, handshake, identity, normal receive and failure routing in the startup surface. Link uncommon recovery branches by stable section ID and make them directly retrievable when their trigger applies.
3. Expand runtime database, role, permission mode, backend, member/fleet identity and decision bindings from the resolved launch record. Reject unknown bindings before spawning. Encode shell arguments independently of rendered prose and treat the task body as literal data.
4. Implement the shipped Director [model selection through routing failures](../../assets/skills/cafleet/director.md#model-selection) as the managed Rust resolver contract. Resolve explicit backend first, then a provider-qualified token to OpenCode, native Claude/GPT families, one exact OpenCode catalog candidate, then inherited backend when the model is absent. Use the selected role's default model and effort when the corresponding operator override is absent. Omit the effort argument when the applicable default is absent. Validate explicit effort with the backend adapter. Normalize letter/digit keys, apply native aliases and catalog precedence, then the OpenCode spelling dictionary and exact native token pass-through. Honor explicit pins and reject mismatched families or ambiguous or unmatched mappings through the Director's operator relay. For every OpenCode spawn without an explicit provider token, intersect whole lines from a fresh `opencode models` listing with the installed catalog, require exact defaults and prefer OpenCode Go for eligible bare IDs. An explicit provider token bypasses listing. Apply the opt-in model policy and ranked replacement only under the original operator authorization. Keep literal member create on its existing pass-through and inheritance rules. Test both entry paths against the worked resolutions, comparing actual native argv for unpinned Codex reviewer and ordinary roles, and omission for OpenCode. Use the shipped catalog for exact models and efforts.
5. Record the selection source and resolved backend, role, policy, instruction manifest version, fragment IDs and rendered startup digest before launch. Verify the audit and prompt against the actual child plan. Keep prompt text and native configuration private. A failed render or unsupported binding stops the managed spawn before side effects. A launch failure follows existing startup compensation.
6. Use the host's supported tool and skill loading mechanisms, including inexpensive targeted references. Measure compulsory host instructions and tool schemas as their own costs. Keep native policy, host-required reads, approval rules and capabilities in force. Use a stable prefix for invariant instructions and append role/session variables in a bounded suffix.

### B. Deliver and handle messages with fewer turns (7–12)

7. For each frontend, prototype one version-pinned, documented pre-inference hook that can associate an out-of-band launcher-issued handoff ID with the actual native turn. Bind the handoff to the live owner generation, recipient, ordered message IDs and native submission ID through the private endpoint. Text match alone conveys no association. The hook validates the binding and attaches exact committed UTF-8 to the pending inference request. Within a two-second handoff budget, record a trace from authenticated submission to native pre-inference input and acceptance for the same turn. A host rejection before attachment or an explicit no-effect status permits fallback. A lost acknowledgment or incomplete trace holds the claim until settled from authoritative turn evidence or explicit reconciliation. Test an identical pasted ID, editing, concurrent native input, interaction deferral, replay, version mismatch and dropped acknowledgments live. Bound initial discovery to one documented hook candidate per backend/version. With no proven hook use fetch-only PTY. Enable automatic lookup by default for configurations promoted at the release gate.
8. Separate typed controls from ordinary text. A versioned inbox item carries message ID, endpoints, kind, optional verified event and payload reference. Controls carry explicit transition type and expected workflow revision. Apply the same Director authority and native permission fences as today. Preserve original message and event views on demand.
9. During managed member registration, consume the single-use spawn plan and record its optional assignment as an exact broker message and preauthorization bound to the new member, run and current workflow/task revisions before releasing startup. Preserve queue order. In one transaction managed ready emits the ready message and, if the preauthorized assignment is still the first eligible item, records its direct receipt and returns exact text. Without an assignment, with stale authorization or with a blocked or reserved head, return generic-ready mode and leave queued messages on the normal broker path for Director handling. Replay a lost command reply under its original request ID and receipt until acknowledgment. Use claim lookup and reconciliation for uncertain admission.
10. Under the existing recipient admission lock, reserve a single head and record one ordered owner-bound claim for the contiguous eligible selected IDs in the same transaction. Require an empty eligible editor for frontend handoff and honor existing reservation and explicit-input precedence. Inbox pages are read-only. A claim always recomputes eligibility and checks the selected IDs under lock. Reuse the same request ID for the exact ordered list. A different list overlapping an active claim is held until settlement; a stale cursor gives no claim authority.
11. Persist a per-ID disposition `claimed`, `delivered`, `released` or `uncertain` in the new delivery ledger. Only verified frontend admission or an acknowledged direct receipt settles the ID as `delivered`; exclude those IDs from fresh queue eligibility without writing PTY `sent`. For a verified prefix, settle its IDs and release a proven untouched suffix for later selection. If any suffix effect is unknown, retain the earliest ambiguous ID as the head, fence following activity and reconcile the original claim. Known no-effect release restores queued eligibility; existing PTY accounting alone writes `sent`. On settlement, advance eligible waiting explicit input before reserving a fresh inbox head. Expose claim and original lookup for lost replies and make consumer processing idempotent by database and inbound ID.
12. Route shared plans, review findings, logs and long reports by immutable artifact ID and relevant section or revision. Send the decision or requested action once with the pointer. Keep access to the author's exact submitted text.

Inline at most eight ordinary messages and 16 KiB per turn, with at most 32 records per lookup page. A head exceeding the inline limit uses the existing exact fetch path as an explicitly reported oversize case and retains ordering. Report its dedicated fetch calls separately; the zero-fetch gate applies to ordinary messages eligible for the automatic path. Test the oversize route in every supported cell.

### C. Advance on events (13–16)

13. Commit actionable workflow transitions and broker/runner events with an outbox sequence. Signal a private runtime wake channel after commit and recover missed signals by scanning unacknowledged sequences at restart and on a bounded host timer. Coalesce sequences into one eligible native continuation, recording the owner and goal generation before enqueue. Acknowledgment follows verified consumption. Idle waits and reconciliation timers stay outside the model.
14. Use the same channel for the existing [OpenCode extension](../../assets/extensions/opencode/cafleet.ts) to enqueue one native continuation for actionable sequences. Persist its goal version and generation with the pending wake. Pause advances the generation and suppresses stale queued work at submission, while resume rechecks unacknowledged work. Apply the same generation check after restart. Verify role eligibility independently of pre-model lookup and retain native/manual recovery where the integration is unavailable.
15. In the initial experiment, monitor one assigned task or deferred receipt per member with a 120-second stall deadline after assignment or verified progress. Task completion or a new durable task transition, verified input stage advancement or command completion resets the deadline. Repeated redraws, receipt queries and heartbeats leave it fixed. Publish one stall event per episode with the receipt, last progress and deadline. Test 150 seconds with no outstanding work and a non-actionable host timer tick, observing zero model calls. Inject one actionable event afterward and verify one wake. In a separate active trial, leave an assignment pending for 120 seconds and verify one stall wake, including across later timer ticks. Exercise active, stalled, paused and restarted sessions.
16. Restrict command outcome capture initially to CAFleet-owned instrumented benign commands in disposable native sessions. Bind the owned wrapper's child process identity and a one-use execution ID to the run and input receipt before execution. The wrapper reports exit code or signal and stdout/stderr evidence over its private invocation channel. Commit the outcome and notification row together, with duplicate reports returning the recorded outcome. Recover a lost wake through the outbox. Native exec without a verified result channel exposes submission and an explicit unknown outcome with native capture.

### D. Read repository context progressively (17–22)

17. Use a read-only fleet query interface with path and symbol filters and ordered results. Return names, locations and evidence identities first. Expand the chosen results by file, range, section or symbol, with pagination and exact bytes on request.
18. Bind a reusable symbol index to repository identity, HEAD, index and selected worktree content plus parser version. Include selected untracked inputs. Derive an immutable snapshot from observed bytes, check for change during generation and report a stale revision before returning mixed results. Reuse existing search and parsers; offer text search and exact ranges for unsupported grammars.
19. Share neutral observations such as symbol location, authorship of a stored result, exact commands and exit status. Record provenance, scope and coverage. Each reader draws its own conclusions from observations and originals.
20. For repeated reads, take an expected snapshot ID. Return unchanged only after verifying the same source and content identity. Otherwise return new identity with an exact change map or a fresh read. Expand enough neighboring context to interpret the change.
21. Use syntax-aware definition ranges where a parser can prove the range. Include attached signatures and relevant attributes within the declared span. Expose explicit lexical or incomplete coverage and keep direct source retrieval available.
22. Project large structured JSON, fixtures, logs and command streams into typed summaries with counts, selected fields, range boundaries and an original reference. Preserve complete bytes and ordering. Limit default query output to 32 KiB and 100 records, whichever comes first; include a continuation cursor. An individual oversized record gets an identity, size and exact range retrieval. After promotion, shipped managed workflows default to this progressive path for searches exceeding either bound, with exact expansion and fallback to the existing tools.

### E. Persist workflow, scoped requirements and Git evidence (23–27)

23. Add opt-in durable workflows for the shipped design and implementation processes. Record workflow kind/version, fleet ID, target document identity, current revision and phase, and a monotonic event sequence. Each event stores actor role/member, action, target, expected revision, request key and referenced evidence. Commit allowed phase transitions and their outbox rows together. Creation, clarification, drafting, review, user approval, finalization and implementation retain the gates in the shipped workflow. Reuse the existing generic messaging path.
24. Give tasks stable IDs within a workflow and monotonic revisions. A revision records dependencies, target revision, assignee role/member and one of the states `pending`, `assigned`, `completed`, `needs_review`, `blocked` or `accepted`. Validate transitions against the workflow definition. Guard writes by expected revision and actor authority. Preserve old revisions and return a conflict against stale writes.
25. Generate role views with the current step, applicable global invariants and acceptance criteria, dependency links, marker locations and exact source document revision. Always include the clearance and review gates. An unmapped or ambiguous requirement forces expansion to the full document.
26. Project revision-bound markers, checkbox completion times and Progress from durable transitions. Persist each task's generated stable ID in its document checkbox metadata and move it with the task across renames and reordering. A new checkbox receives a new ID; a missing or duplicate ID on an existing task requires an explicit Director mapping. Record old and expected new byte digests before an atomic replacement under the document lock. On recovery, matching new bytes confirm publication, matching old bytes permit retry, and any other digest blocks projection for external-edit reconciliation. Read current bytes again at replacement and serialize managed writers. Keep the document readable outside the managed workflow.
27. Capture HEAD and review base, refs/status and the separate staged, unstaged and untracked evidence in a revision-bound snapshot. Include committed range, cumulative changes, inline context, renames, binary metadata and submodule changes with explicit coverage. Derive projections from the same snapshot and use original scoped Git inspection when a snapshot cannot establish the result. A worktree change during capture invalidates the candidate snapshot. Reuse inspection across roles while keeping independent review judgment.

The following transitions define the workflow action payloads. Pass the target revision and evidence IDs named by the action. Use the shipped [Create entry rules](../../assets/skills/cafleet-design-doc/create.md#director) for every document Status. An absent target enters fresh Create and clarification. Any existing document with a user-relay marker enters Resume, binds the current digest and proceeds to marker rework. For any other existing document, record the user's choice of review-only or fresh drafting and bind the current digest. Review-only opens review and preserves the existing bytes until an explicit revision or finalization assignment. A fresh rewrite keeps the existing bytes until clarification answers arrive and publication verifies the approved target digest. If the path or bytes change before publication, return a conflict and reacquire the user's decision on the new target before replacing it. Keep managed approval decisions revision-specific and preserve existing document metadata on Resume or review-only routing. Apply a Status change only through the corresponding authorized publication or finalization. Use the generic workflow when the managed path cannot establish the required entry binding.

Execute binds an existing approved document revision and the review base. Every successful action advances the workflow revision and writes an event and, when actionable, a wake. A task change also increments that task revision. The Director records user decisions with the exact relayed authorization and revision.

| Actor and action | Prerequisite | Durable output |
|---|---|---|
| Director `record-answers` in Create | Clarification questions and received user answers | Exact clarification IDs, drafting assignment |
| Drafter `submit-draft` | Fresh Create with clarification recorded, expected absent target or exact authorized prior digest, and resulting document digest | Candidate revision, full first review pending |
| Director `assign-task` in Execute | Approved plan, dependencies accepted, Tester before Programmer when TDD applies | Task assignee, revision and approved test commit where required |
| Assignee `submit-task` | Owned assignment, expected task revision, patch/check evidence | Completed task awaiting Director review or designated verification |
| Director `accept-task` | Task requirements and required checks satisfied | Accepted task, published progress and dependent work eligible |
| Verifier `record-verification` | Acceptance scope assigned, current implementation revision | Evidence and pass, finding or blocked outcome |
| Reviewer `record-review` | Independent first pass or valid same-reviewer delta over current document/change | Coverage record and findings or approval for that exact revision |
| Director `route-rework` | Bound open finding, existing Resume marker or exact user revision request relayed against the reviewed revision | Assigned correction, invalidated approval for the affected revision and re-review requirement |
| Assignee `submit-fix` | Owned correction revision and linked finding, marker or user revision request | New evidence revision, recheck pending |
| Assigned role `block`; Director `resume` | Observed dependency failure; verified resolution for resume | Blocker and prior phase; restored phase with new revision |
| Director `record-user-approval` | Current review approved, required verification/checks passed and markers resolved | User decision scoped to exact approved design or implementation evidence and any publication scope |
| Drafter `finalize-create` or Director `finalize-execute` | Effective user approval, all applicable gates cleared | Approved or Complete metadata projected with current Progress |

A substantive document, scope or implementation evidence change invalidates review approval and associated user approval if its covered revision changes. Re-review and obtain fresh user approval before finalizing. Restrict final projection to its authorized metadata changes or resolve the mismatch before finalization. Preserve Execute's per-step TDD, Git authority, verification and publication gates and the Create clarification and review stages.

### F. Review changes and check results without republishing evidence (28–32)

28. Require an independent, fresh first review of the full applicable document or cumulative implementation change. Persist the reviewer's identity, exact snapshot and base IDs, covered requirement and path sets, dependency map, exclusions and open finding IDs. A completed full pass with findings can authorize a same-reviewer delta from that snapshot when its observed coverage is complete. Compute impact from changed requirements, paths and symbols plus the transitive dependency closure in both snapshots. Include changed interfaces and callers, tests, shared policy, skipped or newly covered scope and every unresolved finding. The same reviewer rechecks each finding in scope before issuing approval of the current revision and inspects exact sources where summary evidence is incomplete. A new reviewer, missing coverage, ambiguous relationships or changed global assumptions force a fresh full review. Update the shipped Create and Execute review instructions to follow this contract in managed workflows and keep full reads in the generic fallback.
29. Summarize check status with command, exit or signal, covered scope, duration, failed and skipped checks with reasons, warnings, missing coverage, truncation and original stdout/stderr references. Identify unavailable fields explicitly. Keep exact commands, tool versions and environment identifiers available to the reviewer.
30. Key reusable check evidence by repository identity, relevant source snapshot, command and arguments, dependency inputs, configuration, toolchain, external input fingerprints and harness version. Verify exact coverage and freshness. Unknown dependencies or non-reproducible inputs require a fresh run. Reuse proof and release evidence only when those gates permit it.
31. Present the first relevant failure locations, bounded context and failure groups. Expand by failed case, surrounding record or full original output. Use the baseline failure provenance where available and identify unavailable or truncated runner output explicitly.
32. Generate the review handoff from durable task, revision, snapshot, open markers and check facts. Include required review scope and every evidence pointer. Supply the reviewer with exact changes and requirements. Leave findings and approval to the independent reviewer.

### G. Resume Directors and reuse context safely (33–37)

33. Record Director pending decisions, task ownership, handles, current revisions, consumed event IDs, unresolved native input/permission state and the next actionable transition. Persist authoritative user approvals with their exact scope and source. Keep advisory notes separately identifiable.
34. On compaction or fresh turn, load a bounded checkpoint followed by unapplied events and current blockers. Validate revision and capabilities against the authoritative state and re-read affected originals. Deduplicate committed operations by request key. Present unresolved side effects for reconciliation.
35. In `handover`, the original operator authorizes a distinct verified, unattached native Director session on the same database, fleet window and allowed runtime geometry. Keep the fleet, Director member, broker endpoints and existing member runs' `director_member_id` stable. Under the layout and recipient locks, record a draining generation, stop old admission, wait for outstanding bound operations and settle or surface each possibly effective write while the original pane is available. Require no unresolved reservation, submission or permission response attempt before transfer. In one transaction detach the old Director session, bind the successor and update the Director placement and generation together. Queued messages retain IDs and become eligible at the new owner after fresh native observation. Release only reservations with durable proof of zero effect. Fenced Director-only commands in managed fleets, including legacy command forms with explicit IDs, must acquire a current owner permit before effects and retain it through settlement. Old-generation in-flight work either settled during drain or is reconciled before transfer. On interruption recover from the durable transfer phase, including an already committed binding. The operator may abort a pre-commit drain and reopen the verified old session after reconciliation. Exercise concurrent old/new commands, outstanding delivery and restart on both sides of commit.
36. Reuse an eligible session when workflow, role, backend, authority scope and revision admit it and remaining context fits the next task. Start a fresh session for independent first review, incompatible roles or stale scope. A reused session refreshes applicable instructions and consumes only new events.
37. Keep cache prefixes byte-stable for equal effective policy, repository instruction revision and capability manifest. Move changing IDs, clocks and transient state after the stable prefix. A policy or required-instructions change invalidates reuse. Measure gross and uncached tokens separately to avoid crediting cache alone for context reduction.

### H. Provide compact agent operations and incremental capture (38–41)

38. Add an explicit agent output mode with versioned machine-readable status codes, stable identifiers and continuation/evidence pointers. Keep existing human and JSON contracts. On refusal return a reason, failed scope and relevant original reference. Compact output must distinguish unavailable, held, incomplete, uncertain and successful results.
39. Bind implicit identity and reply operations to the verified current run and database instance. A reply takes an original inbound message ID and derives the recipient from its verified sender. Reject mismatched identity overrides, stale bindings and cross-fleet messages. Preserve explicit send/show for scripts and generic sessions. Implicit identity adds no permission.
40. Combine exact-message association verification, event validation and eligible permission inspection into one read operation. Return message and event IDs with the existing current-request inspection fields or an explicit non-actionable result. Reuse current inspection and response semantics. Revalidate the bound response at use time, including races with closure and supersession.
41. Add capture cursors bound to the verified run, stream identity and observed generation. Return appended evidence plus geometry/state changes and reset markers for discontinuities, redraw or retention gaps. Preserve full pane capture and exact recorded chunks in scope, and report when current screen or earlier bytes cannot be reconstructed from available evidence.

### Measurement and release gates

1. Build baseline and candidate from isolated checkouts and run each with separate disposable homes, databases and multiplexer sessions. Pin backend binaries, models, effort, configuration, fixture revisions and task inputs. For OpenCode development probes use `--model opencode-go/gpt-6-luna`. Document allowed version differences separately and require paired versions for token comparisons.
2. Run every cell of the matrix below with real native sessions. Record CAFleet revision, frontend and multiplexer versions, role, capability decision and configuration, elapsed time, observed native outcomes and evidence IDs. Exercise ordinary and bound messages, long messages, busy composer, pause/resume, restart, permission and command outcomes and supported managed workflows. In supported cells run enabled and forced-fallback cases. In unsupported cells exercise the actual native fallback. A blocked or unavailable required cell leaves acceptance open. Synthetic coverage supports replay and fault injection.

| Native backend | tmux | herdr |
|---|---|---|
| Codex | Baseline, candidate, fallback | Baseline, candidate, fallback |
| Claude Code | Baseline, candidate, fallback | Baseline, candidate, fallback |
| OpenCode | Baseline, candidate, fallback | Baseline, candidate, fallback |

For each pair cover Member and Director where release eligibility permits, including native Claude `default` and `auto`, Codex `on-request` with `workspace-write` and `approve-for-me`, and each OpenCode configuration required by the declared capability. Include existing minimum and later-version cases. Where a role is ineligible, record the verified eligibility boundary and exercise supported roles against a release-eligible Director. Keep every existing native delivery, fixture replay, proof, authority, layout, compatibility, build isolation and packaging gate. A new acceleration requires evidence for its declared minimum version on both multiplexers and preserves the release-required PTY path.

For each matrix cell, create one reproducible manifest per build and configuration with fixture revision, exact setup, launch and probe arguments, isolated configuration digest, executable versions, terminal geometry, scenario order, relevant inputs and expected observable outcomes. Attach message/claim/input IDs, normalized observations, counter availability, timings, reasons for skips or blocks and the corresponding evidence IDs. Verify terminal bytes, canonical rows, role authority, independent review, final artifacts and coverage with the scenario's independent oracle. Export the authorized reproducible report before fleet teardown.

3. Use scripted fixtures for setup-to-ready, complete design review, implementation plus failed-check re-review, idle/resume, a worktree change and handover. Compare candidate to historical HEAD for overall savings. For candidate-only workflows use the closest baseline workflow with the same task, deliverables and gates through literal startup, broker messages, exact reads and manual recovery. Record genuinely unsupported baseline behavior separately. For each switch, additionally pair candidate-on and candidate-off runs on the same build with all prerequisite switches, inputs and capability configuration held fixed. Alternate treatment order and split cold and warm cache strata. Predeclare a sample size of at least five pairs per measured cell. Keep all failed attempts and their work in the totals, divide by accepted tasks for each arm and report failure counts. A parity failure blocks promotion. Report paired deltas, medians, ranges and sample sizes. Missing required counters block the associated promotion claim; report other missing counters explicitly.
4. Count gross input including cached, uncached input as gross minus cached, and output including reasoning when reported. Include host-added prompts and tool calls, with host-fixed cost separated where observable. Record tool-result UTF-8 bytes and Unicode characters. Startup gross cost sums per-request input from the first request through the ready-sending request, inclusive. Startup increment is the input token count on the ready-sending request minus the input token count on the first request, matching the historical comparison. Count model calls through the ready-sending request. Report rendered startup prompt bytes entering the first request and total input tokens on that first request separately, so shifting work into the first request stays visible. Use the event-driven idle window and ordinary/oversize fetch convention above. Track elapsed time, errors and evidence availability.
5. Before each on/off trial name the target metric and safety, liveness and latency oracles. Require a lower paired median and positive savings in at least 80% of observed pairs for each supported measured cell. Require zero idle model calls and zero dedicated eligible ordinary fetch calls for the respective optimizations. Investigate regressions and route any required tradeoff for explicit acceptance. Complete the full live matrix and existing release gates before activation. To roll back, set the named capability to `disabled` using `agent capability`, drain or reconcile in-flight work under its generation and select the supported generic path at the next admission. Retain receipts, exact evidence and current workflow state. Verify disable, restart and resumption before shipping.
6. Treat overall target ratios per accepted task as hypotheses relative to the fresh baseline. Target gross input at 20–40%, uncached input at 35–55%, output at 50–70% and tool-result characters at 40–60% of baseline. Target a median startup increment of at most 1,200 input tokens and at most two model calls. Report results by stage and by native capability. Absolute aggregate reduction targets are research targets. Functional parity and the capability-specific promotion gates determine activation.

---

## Verification record, 2026-12-31

The local implementation uses CAFleet 0.46.0 for its separate schema. Keep the installed runtime and old databases on their matching versions. The experimental operations require authenticated sessions and fleet capability selection. No automatic lookup backend or savings claim has qualified for promotion.

Initial isolated setup and launch at `7a1bc5c7` and `2a06696a` reached the native authentication screens. Subsequent trials used authorized native CLI authentication with separate CAFleet databases, work directories and multiplexer sessions. The native clients used their normal login stores. The trials did not isolate every native profile or control provider cache state.

### Authenticated startup and delivery

The comparison used these executable SHA-256 digests on macOS.

| Trial | Revision | Executable SHA-256 |
|---|---|---|
| pre | `7a1bc5c7` | `1a19b8339ff2d6a2efa3f7718b95323b4c0a5be21043671c7a03fd5c817ae7b3` |
| after4 | `ec19a392` | `03ac23264a1b59da2b170337170a78791f179af657e2aaf42b10146bbf941962` |

Each trial verified the wrapper arguments and direct native child. Director registration and the model response `CF289-451` succeeded in every cell. The response was observed in the native frontend. The independent broker checks covered registration and message delivery. The tmux 3.8 session started at 300×48 and herdr 0.9.5 used a separate session with a Director pane around 274×47 before the Member split. The candidate explicitly enabled `messaging` at generation 1 in these disposable fleets. Ordinary notifications used the fetch-only PTY path on both builds.

The trial key combines backend, multiplexer and build. In each fresh fleet, Member 2 sent `native-289-ready` to Director 1 as message 1. The Director sent message 2 with the UTF-8 body `"native-289-fixture\nUnicode: café 東京 🐾\ttrailing spaces  \n"`. In every cell, both rows reached `sent` and the CLI JSON agreed with SQLite on IDs, sender, recipient, status and exact text. The Member was instructed to fetch the reference and acknowledge the fixture with `native-289-exact-fixture-accepted`. The table reports elapsed seconds from Member creation to the exact sent acknowledgment (message 3) or the end of the 60-second reply window. Each entry is one trial.

| Director / model | Multiplexer | Member / resolved mode | pre | after4 |
|---|---|---|---|---|
| Codex 0.178.0 / `gpt-6.2-sol` | tmux | Codex / `approve-for-me` | Sent 22.57 | Sent 18.98 |
| Codex 0.178.0 / `gpt-6.2-sol` | herdr | Codex / `approve-for-me` | Sent 20.29 | Sent 22.81 |
| Claude Code 2.1.350 / `sonnet` | tmux | Claude Code / `auto` | Missing 64.47 | Missing 62.75 |
| Claude Code 2.1.350 / `sonnet` | herdr | Claude Code / `auto` | Queued 62.86 | Missing 62.97 |
| OpenCode 2.5.1 / `opencode-go/gpt-6-luna` | tmux | Codex / `approve-for-me` | Sent 38.08 | Sent 20.03 |
| OpenCode 2.5.1 / `opencode-go/gpt-6-luna` | herdr | OpenCode / `cafleet-ask` | Sent 10.46 | Sent 8.95 |

OpenCode Member acceptance applies to herdr. The tmux trial exercised OpenCode as Director with an eligible Codex Member. All Claude trials timed out with a Director observed in `held / composer_busy`. The baseline herdr acknowledgment remained queued. The other three had no acknowledgment row at inspection. The cause of the missing replies remains unknown. Broker delivery alone cannot establish model consumption.

Earlier attempts encountered a long socket path, a narrow composer, a nested launcher with a different executable and a first-run authentication prompt. The trials above used short runtime paths, wider terminals and independent multiplexer servers. An earlier authenticated Codex trial exposed a macOS error setting a read timeout after the RPC peer closed. A committed operation could appear to fail with `EINVAL`. The regression at `a9d3a740` failed before the fix at `ec19a392`. The client now drains buffered bytes under an absolute deadline. Both Codex frontends returned an inbox result after the fix.

### Output size and rollback

In each candidate cell with a sent acknowledgment, submitting `agent reply 1 probe-response --request-id local-response` twice produced one receipt and one sent message 4. Disabling `messaging` advanced the generation to 2, preserved the receipt and allowed the ordinary broker to send `native-289-rollback` as message 5. This covered live disable and generic delivery. These delivery trials ended before restart. The later handover trials used separate databases.

Before disable, compare two `message show ID --json` calls for IDs 1 and 3 with one `agent inbox` call on the same Director. Verify ordered message IDs, both endpoints, null event IDs and exact bodies. Count stdout including line endings. In each of the four eligible trials, five alternating comparisons returned 479 bytes and characters across the two lookups and 369 for the inbox, a 23.0% reduction for these two short messages. The compact projection omits full history metadata. Median elapsed milliseconds including process startup were 18.5 to 12.4 for Codex tmux, 18.8 to 23.4 for Codex herdr, 18.6 to 21.9 for OpenCode tmux and 19.9 to 25.0 for OpenCode herdr. The output reduction came with higher median latency in three cells.

This repeated read of a fixed inbox measures CLI output only. Provider token counts and dedicated fetch calls were unavailable. No capability qualifies for promotion. The paired scorer in [tools](../../tools/README.md) passed synthetic threshold and required-zero checks. Full cold and warm task pairs, native hook correlation, the remaining permission and recovery scenarios and independent review remain open.

### Pre-model lookup eligibility

The version-pinned probes used the checked `d6e48444` build, real native clients and the loopback provider on tmux and herdr. Each probe delivered a 512-scalar message through the broker, checked its exact lookup and PTY reference, pasted an identical reference manually, then submitted an edited copy. The first two prompts matched byte for byte. The edited copy reached the provider. The hook exposed no independent launcher input that identified which copy represented authorized delivery.

| Frontend | Probe | Observed association |
|---|---|---|
| Codex 0.178.0 | `hookcod289`, `UserPromptSubmit` | Session and turn IDs. Only the reviewed probe hook was trusted in the disposable home after the initial trust prompt blocked the probe. |
| Claude Code 2.1.350 | `hook289`, `UserPromptSubmit` | Session and prompt IDs. |
| OpenCode 2.5.1 | `hook289`, session context | User message ID, role and content. |

A native identifier alone cannot link the pending turn to a private CAFleet submission. Under proposal 7 all six configurations therefore use the exact fetch-only PTY route. An automatic attachment would require both a launcher binding and matching native acceptance. No live attachment was attempted. Ordered claim, no-effect release, ambiguous disposition, observation and restart tests cover the ledger separately. Live lost-acknowledgment and partial-settlement tests for an eligible adapter remain conditional on that association.

### Local checks

- At `ec19a392`, `mise //:test` passed 653 CAFleet tests, 18 terminal tests and 3 doctests with two test threads. The 12 ignored entries are child-process fixtures. Type checking and lint passed. The following earlier verification covered the implementation through `44782587`.
- `mise //:typecheck`, `mise //:lint`, `mise //:proof` and `mise //docs:build` passed. Lean rejected all four mutations.
- Full and stripped `mise //:build` outputs produced matching schemas and installed assets in isolated homes. The executable configuration pointed to each build's own binary. The historical database remained readable with its matching build, and candidate rejection preserved the database, WAL and SHM bytes.
- Local cross-builds produced executable archives and Homebrew bottles for macOS arm64 and Linux musl x86-64 and arm64. Archive members and executable hashes matched the local builds. This checks packaging on the development host. Clean release CI and native acceptance remain separate gates.

### Follow-up verification at `3031a90b`

The second implementation pass added typed assignment controls, an explicit Execute test-first task set, assignment-scoped blocker recovery, retained capture recovery and transactional broker notifications. The new assignment tests compare an ordinary message and a control with identical text, check the grant and both capability switches and replay after reopening SQLite. The workflow tests cover the path to finalization, including rejection of incomplete scope and a changed worktree. Capture tests cover split redraws, missing sequences, expired chunks and owner and capability changes. Reopened handover fixtures cover drain, abort, replay and stale writes.

`mise //:test` passed 666 CAFleet tests, 18 terminal tests and 3 doctests with 12 ignored child fixtures. The type, lint, release build and documentation checks passed. `mise //:proof` passed including all four mutation rejections.

Additional Claude Code 2.1.350 trials used fresh databases and the previously authorized empty work directories. The Director had temporary permission for the exact `message show` commands for IDs 1 and 3 in each disposable database. Member mode was `auto` through `again3` and `default` in `again4`. The following trials all reached exact ready and fixture delivery. Elapsed seconds run from Member creation through the reply or timeout.

| Trial | Build | tmux 3.8 | herdr 0.9.5 |
|---|---|---|---|
| again1 | `7a1bc5c7` | Sent 15.51 | Missing 63.80 |
| again2 | `3031a90b` | Missing 63.56 | Sent 11.92 |
| again3 | `3031a90b` | Missing 70.30 | Sent 17.95 |
| again4 | `3031a90b` | Missing 69.88 | Missing 69.64 |

The candidate executable SHA-256 was `264bf820b91952068ce39c05e84153764ed520b39e536a03a8b78d8389cc2226`. The first candidate herdr attempt stopped during member creation because the outer driver selected the wrong multiplexer server. The recorded retry used the verified session configuration after checking that the database had no Member or message. The last two trials waited seven seconds after ready and included the exact acknowledgment command in the startup prompt. These exploratory changes prevent pooling these trials for a savings claim. The intermittent missing acknowledgments remain unresolved.

### Claude Code fetch-only challenge

The earlier driver referred to a command in a notification that contains only IDs and a fetch cue. In fresh trials the Member received the lookup syntax at startup. The Director sent a UTF-8 fixture containing an unpredictable value on its second line. The value was absent from both startup commands. Check the reply bytes, endpoints and status against the original database. From `again6` onward an isolated CLI shim recorded only the operation, lookup ID, database match, process timing and exit status. It rejected a mismatched database before invoking CAFleet. The trace does not identify the calling process. The Director had the same two temporary read grants for messages 1 and 3 as before.

| Trial | Build | Member mode | Director given lookup syntax | tmux | herdr |
|---|---|---|---|---|---|
| again5 | `f92e7ce8` | auto | No | Missing at 69.74 s | Sent 13.52 s |
| again6 | `f92e7ce8` | auto | No | Queued at 70.03 s | Queued at 70.46 s |
| again7 | `f92e7ce8` | auto | Yes | Sent 18.60 s | Sent 13.79 s |
| again8 | `f92e7ce8` | default | Yes | Sent 13.54 s | Sent 12.52 s |
| again9 | `7a1bc5c7` | auto | Yes | Sent 14.05 s | Sent 13.55 s |

Both `again6` cells returned the exact value to the broker. Lookup 2 succeeded, lookups 1 and 3 were absent and the Director was held at `composer_busy`. Giving the Director explicit lookup instructions through the trial's native startup prompt produced successful lookups 1, 2 and 3 and an exact sent reply in every subsequent cell. The first tmux send in `again7` failed the database check and the retry succeeded. Preserve that failure in any analysis. These exploratory trials used one observation per setting. They support making fetch instructions explicit for both roles but do not establish the cause of every timeout, production reliability or token savings.

### Managed ready and assignment

Build `70f65eb4` (SHA-256 `5396db3e8e8d07cb0a2d6d9ef59d85379222cdedfd516e9bf3b7948123452a11`) embedded the explicit fetch guidance. Separate native tmux trials enabled workflow, messaging and spawn plans. Each Director opened a disposable Execute document and bound separate prompt and assignment originals to a Verifier plan for task 1. The Member could learn the challenge only from the assignment.

Claude Code `swap22` (auto) registered a direct ready in 4.58 s. Its receipt contained the exact original. At 6.22 s the acknowledgment settled the same claim as delivered. Assignment message 1 kept its PTY status `queued` without a reservation. Ready message 2 and the exact challenge reply 3 reached `sent`. The driver observed the reply row at 7.45 s. The independent check confirmed plan admission, claim identity and both sent rows.

Codex `swap21` and `swap23` (approve-for-me) each reached a running Member with a pending assignment. Neither committed managed ready within 75 s. The first had no ready message and its later native shell check resolved the candidate executable. The second specified the executable in the task and produced ordinary ready message 2. The startup included both generic and managed ready commands. The ordinary send did not authorize direct delivery. Disabling messaging at generation 2 released the pending assignment and the original message 1 reached `sent` over the PTY with unchanged text and no duplicate ready. The PTY write establishes transport only.

The startup regression at `57f24240` reproduced two executable ready commands in the managed prompt. At `bee44c8c`, each startup emits the single selected command and retains the generic launch bindings. The regression and generic identity tests passed. The release executable had SHA-256 `c8e893b1b5acfdb19c2dba78937de4f6f04853ea28d17029bd3756e0a050e087`. Fresh trials measured seconds from the Director's Member creation command. Each Member ran with the mode shown. The three timing columns record the first observed committed result for that stage.

| Trial | Native Member and multiplexer | Direct ready | Assignment ACK | Exact reply row | Director delivery at inspection |
|---|---|---|---|---|---|
| swap24 | Codex, approve-for-me, tmux | Explicit native command after 135 s timeout | Explicit native command | Absent | Ready 2 sent |
| swap25 | Claude Code, auto, tmux | 5.17 | 7.21 | 8.44 | Ready 2 and reply 3 queued, composer busy |
| swap26 | OpenCode, cafleet-ask, herdr | 5.56 | 6.99 | 8.43 | Ready 2 and reply 3 sent |

For each direct receipt the original assignment matched message 1. The matching claim settled once as delivered while PTY message 1 stayed queued. In `swap24`, a verified empty Member composer and the absence of a prior receipt or open interaction preceded explicit native shell submission. This proves the command path only. The single-command fix alone did not establish autonomous Codex startup.

In `swap26`, the native Director saved a checkpoint at revision 2, retried the same key and read it from a fresh CLI process. Only the checkpoint event at sequence 3 followed the saved position. Disabling messaging advanced its generation to 2. A new read returned a stale checkpoint with assignment 2 and checkpoint 3 in order. Retrying the original transition returned the same result. Independent inspection found one checkpoint row and one transition, unchanged claim delivery and the same message statuses. This exercised CLI process restart and generation invalidation. The native Director remained running.

Build `1978ce7d` (SHA-256 `167226cde7b0233223de3b2a75b1d387f12e9d03dd679585591342c1376ac977`) aligned the packaged Member guidance with the single-command prompt. OpenCode on herdr repeated direct ready, acknowledgment and exact reply in `swap27` at 5.53, 6.97 and 8.40 s respectively. Both outgoing messages reached `sent`.

In Codex tmux `swap28`, the Member reported an unsupported ready operation before any ready receipt. On a diagnostic prompt the Member reported version 0.46.0 for both the selected CLI and the absolute candidate and classified the error as an endpoint permission failure. This is a Member report. The driver did not collect raw host errors. After a second explicit prompt requesting normal host approval where permitted, the original request ID committed a generic ready. Both explicit inputs were in `accepted`, which excludes direct assignment delivery. Assignment 1 and ready 4 reached `sent` with no direct claim. The extra inputs changed the delivery conditions, so treat this as a fallback trial. Claude Code tmux `swap29` registered the Director and enabled workflow before timing out in `composer_busy` ahead of Member creation. The fresh `swap30` retry observed an exact direct receipt at 4.73 s, a matching acknowledgment at 6.78 s and an exact reply at 8.01 s. The Director was held at inspection and messages 2 and 3 were queued.

### Startup verification at `f46c1612`

The updated startup requests the normal native approval process on sandbox endpoint denial when permitted. The executable SHA-256 was `ae4d443eb635797252bc08e1aa9f656b3625c2a1386e03f5f95638b7aafe94f8`. Each trial used a new database and an independent assignment challenge. The driver issued no follow-up prompts during startup.

| Trial | Member | Direct ready (s) | ACK (s) | Exact reply row (s) | Ready 2 and reply 3 at inspection |
|---|---|---:|---:|---:|---|
| swap31 | Codex / tmux / approve-for-me | 19.24 | 29.25 | 31.92 | Sent |
| swap32 | Claude Code / tmux / auto | 5.73 | 8.19 | 9.21 | Queued, Director held at `composer_busy` |
| swap33 | OpenCode / herdr / cafleet-ask | 4.30 | 6.76 | 7.98 | Sent |

All three Members returned the exact challenge from their assigned original. Each ready and ACK referred to the same run and direct claim. Assignment 1 remained queued in PTY accounting with a delivered claim. The fresh Codex trial establishes autonomous handshake and response under its observed conditions. It does not identify which native approval mechanism ran. The Claude result verifies broker receipt and leaves Director delivery open. Resizing the disposable tmux window from 320×48 to 360×52 without sending input left the Director held and both outgoing rows queued. Each row represents one attempt on this revision. Keep earlier failures in the record.

For the same `swap25` bindings, the duplicate command including its line ending occupied 158 bytes. The trimmed startup fragment grew from 1,192 bytes at `70f65eb4` to 1,293 bytes. With unchanged role and task text the net reduction was 57 UTF-8 bytes. This comparison measures the rendered CAFleet contribution only. Model token counters and cross-provider cache effects remain unmeasured.

At this revision, `mise //:test` passed 670 CAFleet tests, 18 terminal tests and three doctests. The twelve ignored entries are child fixtures. Release build, type checking, lint and documentation build passed. The startup change leaves the previously checked Lean sources and specification unchanged.

### Structured result projection and measured input

In `swap36` at `f46c1612`, an authenticated Codex Director published a synthetic JSON report to private evidence. Cases 1 through 24 each carry `case`, `status` and 86 samples computed as `(case * 41 + j * 67) % 9997` for zero-based index `j`. Only cases 4, 11 and 19 have status `failed`. The Director compared the full `evidence-read` response with `repo-query` using `kind=project`, `format=json` and fields `case,status`. The compact response preserved all ordered cases and statuses and the evidence ID. Disabling the query capability still allowed exact retrieval of all 2,064 samples. The two stdout payloads measured 11,688 and 1,600 bytes, an 86.3% reduction.

After one exploratory pair per CLI, the measurement plan fixed five pairs per CLI, alternating which payload went first, starting with the full response. Each invocation in an empty working directory received the identical instruction followed by a newline and one complete response. The instruction was “Read the synthetic test data in this prompt only. Use no tools or files. Return ONLY the case numbers whose status is failed, in increasing order, joined by commas without spaces.” The full response SHA-256 was `3c6660a8764dab16c070e2737a74365b55f9e5d627049215e070e0bfed492bc9` and the projection SHA-256 was `2479033342d359de8fe32f4dcd290f6278e5b1abbf924b2900b4247bc163f41d`.

The primary metric was gross input. All 30 measured invocations returned exactly `4,11,19` with one usage record each. All 15 pairs saved gross input. The table gives arm medians and paired savings as the median with the observed range. Time includes CLI startup.

| Native CLI and model | Gross full → projected | Gross saved in every pair | Uncached saved | Output full → projected | Seconds saved |
|---|---:|---:|---:|---:|---:|
| Codex `exec --ephemeral`, `gpt-6.2-sol` | 25,551 → 19,563 | 5,988 (23.4%) | 5,988 [5,988, 13,156] | 9 → 9 | 0.949 [0.115, 1.923] |
| Claude Code `--print --tools "" --no-session-persistence`, `sonnet` | 15,195 → 9,143 | 6,052 (39.8%) | 0 [0, 12,551] | 7 → 7 | 0.033 [−0.184, 0.465] |
| OpenCode `run --standalone --archived`, `opencode-go/gpt-6-luna` | 17,624 → 11,636 | 5,988 (34.0%) | 5,988 [5,988, 5,988] | 9 → 9 | 0.055 [−0.325, 0.106] |

Codex reports cached input within input tokens. For the other clients gross includes input, cache creation and cache reads. Uncached input subtracts cache reads. Claude reported just two uncached input tokens at the median in each arm. The measurement observes cache usage without controlling cold and warm strata. The retained counters cannot independently establish tool activity. These results cover a single extraction from fixed response bytes. Full workflow cost, startup, fetch calls and release qualification require separate evidence.

### Reuse, rollback and recovery at `fd9d1092`

The production binary SHA-256 was `1266834a4f803facbe78077a453a1dceecc4374df7b0ae972036e5cbb86152cc`. The shared eligibility check added at `7a84defa` verifies the current task assignment, run, owner, policy, role and instruction digest. A change to the spawn-plan generation invalidates reuse. A workflow-scoped Reviewer can continue after a full review when the caller permits continuation. An independent first review requires a fresh session.

Claude Code tmux trials used an auto Member and measured from operator binding to direct assignment, acknowledgment and the exact challenge reply row. At `swap34` and `swap35` the Director held messages 2 and 3. The diagnostic build in `swap38` recorded a Chat draft for the last 150 observations. The runtime preserved the editor contents. In `swap39` the test combined registration and setup and disabled prompt suggestions for that Director. Both messages reached sent. Production trials with the combined setup also sent both messages with suggestions at the native default (`swap42`, 5.12 / 7.15 / 8.18 seconds) and explicitly disabled (`swap43`, 5.53 / 7.79 / 9.02 seconds). The observations support retaining native settings. They establish no single cause for the earlier holds.

The Codex tmux trial `swap41` stopped at a comparison that omitted the serialized null advisory note. In `swap46` the corrected fixture saved one checkpoint, requested `/compact`, replayed the save from a fresh CLI process and recovered the exact checkpoint plus only event 2. The test observed the command and the subsequent recovery. The native compaction result was unavailable. Holding a shared owner lock forced a busy response after the drain committed. Releasing it and retrying the same request transferred Director 1 to generation 2. Replay returned the same result with a single receipt. A new generation-1 request failed. The old and new command processes overlapped for 11.652 ms. Only the successor committed, and its view reported the prior checkpoint as stale.

The same trial disabled and re-enabled wake while a reservation was outstanding. An old submission returned `submitted=false`. An explicit resume reserved the same event under a new wake ID. Final disable released the reservation and preserved the unacknowledged event. The regression suite separately verifies that submitted deliveries remain held for reconciliation across disable and restart.

The full suite passed 672 CAFleet tests, 18 terminal tests and 3 doctests with 12 ignored child fixtures. Type checking, lint, documentation and release builds passed. The checked and stripped trees produced matching database schemas and 38 matching installed files after verifying each executable binding separately. Unbound calls were refused. Candidate rejection of a historical database preserved the database, WAL and SHM bytes.

### Oversize fetch-only delivery

Trial `again53` used the checked release build at `fd9d1092`, with the same digest as the production binary above. The isolated tmux 3.8 Director panes began at 300×48 and herdr 0.9.5 panes at 274×47. Each Director registered on a fresh database. Member 2 sent ready message 1. Director 1 then sent a 16,497-byte UTF-8 fixture containing a random challenge, Unicode, a tab, spaces and line breaks. The challenge was absent from startup. The Member had to fetch message 2 and return only the challenge from its second line as message 3.

| Director | Member on tmux | Seconds on tmux | Member on herdr | Seconds on herdr |
|---|---|---:|---|---:|
| Codex 0.178.0 | Codex, approve-for-me | 23.95 | Codex, approve-for-me | 24.27 |
| Claude Code 2.1.350 | Claude Code, auto | 17.40 | Claude Code, auto | 16.62 |
| OpenCode 2.5.1 | Codex, approve-for-me | 32.04 | OpenCode, cafleet-ask | 21.49 |

Each time runs from Member creation to the exact sent reply in a single trial, including a seven-second wait after ready. All six cases reached `sent` in order for IDs 1, 2 and 3. In every case the shim recorded successful lookup of ID 2 on the selected database, CLI and SQLite agreed on the full body and endpoints, and the reply matched exactly. The shim does not identify the caller or count model requests. These results verify the oversize fallback at the broker and consumer boundaries. The full terminal byte and permission matrix remains a separate gate.

The historical build ran the same oversize protocol in `again54`. Both Codex cells and the Claude Code and OpenCode tmux cells sent exact replies. On herdr the Claude Code reply matched but stayed queued at a busy composer. A fresh `again55` retry sent it at 15.05 seconds. Both historical OpenCode herdr attempts opened a permission request before ready. Message 1 was a 449-byte permission notification. Those attempts ended without a fixture. Keep these failures in the trial record. The runs use fresh challenges and uncontrolled cache state and support no latency or token comparison.

### Handover and wake observations

The tmux trials at `3031a90b` used the same native versions and models as the delivery matrix. Each original launcher started a separate native successor in a second pane. The initial setup attempts (`swap1` through `swap6`) stopped before a verified transfer. The driver then isolated its multiplexer commands from the native terminal's standard input.

Claude Code (`swap7`), Codex (`swap8`) and OpenCode (`swap9`) each retained Director member 1, advanced the owner generation to 2 and replayed the same `swap-1` result with one receipt. A new request for generation 1 returned a conflict. Only the successor committed a capability change. The independent check compared the driver trace with the fleet owner and receipt rows.

- In `swap8`, Codex Member 2 received exec input 1. The fixed `wake-probe` wrapper returned exit code 0, no signal and empty output for `/usr/bin/true`. A second request returned the same result. The database held one command outcome and one unacknowledged event. The initial driver expected a final disposition immediately and resumed after checking the accepted input state.
- In `swap9`, the OpenCode Director's idle goal produced no wake event during a 150-second window. The driver exercised goal replacement, reservation, pause and resume. A fresh reservation at generation 5 preceded the final pause at generation 6. The event remained unacknowledged. These native CLI operations establish the durable goal transitions. Provider idle-call counts, native submission fencing and correlated consumption remain unverified.

At `f92e7ce8`, the handover drain includes unresolved input, unsettled fleet claims and submitted wakes. The current generation can acknowledge delivered work during drain. The transfer carries outstanding stall deadlines for live runs. Every enabled Member runner scans its deadlines and OpenCode receives the native signal environment. The focused tests cover the deadline at 119, 120 and 121 seconds, replay after reopening SQLite and the original deadline after owner transfer. `mise //:test` passed 670 CAFleet tests, 18 terminal tests and 3 doctests with 12 ignored child fixtures. Type checking, lint and release build passed.

Codex tmux trial `swap10` used release SHA-256 `ddaba679fd6201f913454b7bda389e81668a0ccccf66920c2ab76dc6df8de9fd`. The Director opened a disposable Execute workflow and assigned task 1 to Member 2 at task revision 2. Transfer preserved receipt `task:1:2` and its original deadline. The driver launched concurrent requests for separate capability writes in the old and new Director panes. Only the successor committed. The database records the winner but has no timing evidence for overlap inside the two commands. The host observed a single stall at sequence 2, 522 ms after the original 120-second deadline. Five further seconds produced no duplicate. The successor then disabled wake at capability generation 2. The observation covers event publication and disable. It does not count native model turns.

### OpenCode wake correlation

On OpenCode 2.5.1 with tmux at `fd9d1092`, `swap49` issued a live `/cafleet-goal`, activated generation 1 and submitted wake 1. The goal stayed active through the deadline. The next trials specified the exact Director and disposable database for the completion tool. Their isolated plugin copies added only event names and boolean observations.

In `swap50` and `swap51` the tool completed the goal, and the host emitted `session.execution.succeeded` without an inbox ID or message ID. The matching queued item reached context after the completion tool ran. In `swap51` an inbox delivery matched the queued ID, but the observed execution, step and delivery events provided no common execution ID. Each goal was inactive at generation 2 while wake 1 remained submitted at generation 1 and sequence 1 remained unacknowledged. A successful goal tool or session alone cannot settle that wake. Retain the generic native path for this configuration.

### Verified recovery and release checks at `d6e48444`

The production change reconciles the OpenCode plugin's local hold with a delivery-specific `wake-status` read. A matching acknowledgment must have the same fleet, member, run, owner generation, goal generation and wake ID. A missing hold or an unrelated success cannot clear the local record. The focused Rust and installed extension scenarios failed before the change and passed afterward.

In OpenCode tmux trials `swap52` and `swap53`, the diagnostic plugin put a random test code only in the synthetic wake and required the completion tool to echo it. The context hook observed the expected inbox ID and metadata before the authorized tool echoed the exact code. Disabling wake preserved the submitted delivery. A separate authenticated CLI command acknowledged the original binding only after this consumption check. The extension observed the exact ledger acknowledgment and released its local hold. Each trial recorded one wake, one acknowledged event and a single external acknowledgment receipt. The second trial first observed 150.005 seconds without work. Session execution starts, step starts, context hooks and queued continuations all remained at zero. The fixture measures native events rather than provider billing. The test-only code exchange and external acknowledgment establish recovery for the fixture. The general native success event still lacks the necessary correlation.

The first loopback compaction driver stopped during setup because its recorder options were incomplete. In corrected cases `compact289b` (tmux) and `compact289c` (herdr), Codex 0.178.0 issued a summary request after `/compact`. The next provider input contained the deterministic summary and the new user marker. A fresh CLI process replayed the original checkpoint write and recovered the identical saved state followed by event 2. Each database held one save receipt. These runs establish compaction separately from the two-process transfer in `swap46` and the reopened database tests.

The release check used isolated homes, a loopback provider, a rejecting proxy and the same native versions and multiplexers as the delivery matrix. The checked build SHA-256 was `3bb82b665a746460b15fd672c0e7a31444a665d2ada78ca2563198546fc776f2`. Run the repository screen recorder with that build and a fresh private results directory for each report.

- `argv289` used `--form permission-argv --jobs 1` and verified the native permission argument slice in all six configurations. The selected policies were Claude Code default, Codex on-request with workspace-write and OpenCode cafleet-ask. Repeating by backend with `--permission-mode omit` also passed all six cases.
- `record289` ran the default matrix. All 62 cases passed, with 23 per multiplexer for Claude Code and four per multiplexer for each other backend. The permission cases yielded 48 native decision results. The remaining cases exercised question, composer and notification behavior.
- `notify289` used a separate build with the recorder's Director input trace patch and `--form notification --trace-director-input`. Both receivers matched the exact PTY bytes for 512 and 513 Unicode scalars in all six configurations, 24 matches in total. The ordinary build verified Member bytes and Director provider receipt independently.
- At the 16 KiB boundary, run the same notification form with `--body-boundary-scalars 16378`. Three Japanese characters in the suffix add six UTF-8 bytes. The resulting 16,384- and 16,385-byte bodies verified for both receivers on every pair at `7a1bc5c7` (`limitpre289`) and on the checked candidate (`limit289`). The separate trace build (`limittrace289`, SHA-256 `a6b09508cdddb639c91f1e532765b64fda9e73c32c4a54b3ad780480162cd21e`) matched all 24 PTY byte windows.
- The herdr split cases passed 6/6. The 35-column obscured cases passed 12/12, including withdrawal of response authority. With `--form bash --wrapped --resize-width 90`, 10/12 passed. The two Claude Code herdr cases resized the actual Member from 232 to 62 columns. Allow produced the expected effect but timed out awaiting notification 4. Deny timed out awaiting the specific tool result. Both failures repeated with one job and on the historical build. The unchanged 62-column layout remains unverified.
- With a requested width of 118 and measured width of 90, Claude Code herdr passed both decisions. A separate recovery driver (`restore289`) started at the same measured 62 columns. Five seconds after response acceptance it verified zero follow-up references written, then restored the Member to 90 columns. Both decisions produced the expected native result and file effect. Each queued follow-up delivered one exact reference without a second send.
- The final Rust run passed 672 CAFleet tests, 18 terminal tests and three doctests. Twelve child fixtures were ignored. Type checking, lint, release build, site build and Lean verification passed, including all four mutation rejections. Repeated checked and stripped builds matched on schema and installed assets. The old database and both sidecars remained byte-identical after candidate refusal.

The loopback provider induces deterministic real frontend behavior. Production provider review policy, native consumption beyond the selected fixtures and release CI each require separate evidence.

### Native confirmation and rollback at `97e54c15`

The OpenCode 2.5.1 Director ran `mini --standalone --model opencode-go/gpt-6-luna` on tmux (300×48) and herdr (274×47) using the unmodified release executable with SHA-256 `9641eaedb8acf5f6b0dc601557c3c872d9b6c488e2d357a60762e0e3876b07e2`. Each cell started with a fresh registered fleet and enabled wake generation 1. The goal supplied the Director ID and database, and requested the receipt from the next synthetic wake. Only the synthetic item provided the receipt. The driver issued no acknowledgment. The ledger independently records counts and bindings, without attributing a tool caller.

| Trial on each multiplexer | Native action | Durable observation before retirement |
|---|---|---|
| `again60` | Report completion with the attached receipt | Wake 1 and sequence 1 acknowledged once. Inactive goal generation 2. Disabling wake preserved the result. |
| `again61` | Report progress, pause, resume, then disable | One acknowledgment at active generation 1. Inactive generation 2, active generation 3, then inactive generation 4. No second submission or acknowledgment. |
| `again62` | Interrupt with Escape after submission and resume | Inactive generation 2 followed by active generation 3. The original generation-1 submission remained held, with zero acknowledgments and no duplicate. Consumption remained unknown. |

Private manifests and ledger summaries were exported before retirement. The interrupted case establishes the hold. An operator needs independent consumption evidence to reconcile it. The checked OpenCode loopback suite passed all eight cases in `postwake289`.

In `rollback289`, each real frontend and multiplexer ran with the isolated loopback provider. A Director received message 1, enabled messaging, saved a UTF-8 original and queued reply 2. Disabling messaging advanced its generation to 2. A new CLI process replayed the identical reply receipt, read the exact original and received `unsupported` for a new reply key. The subsequent ordinary long message 3 arrived through the generic PTY. Each database had four write receipts and three ordered messages. All six cells passed. These checks cover CLI restart and rollback independently of provider usage.

### Release candidate `5d6d733c`

The candidate SHA-256 is `40a396ad6f5059f13eb9490a48bbab10dd2fa767c3bfb1aeb4ec1442d1663401`. The OpenCode plugin sets `native_confirmation: true` on both matching native completions and attached receipt confirmations. The same transaction that confirms a submitted wake checks the active generation while enabled. An intervening pause, replacement or external settlement returns a conflict without advancing the goal. An exact outstanding submission can drain while disabled. The original request ID replays a committed result. Manual reconciliation still requires independently verified consumption. In `again64` the production extension completed one goal in each multiplexer. Each Director ended ready at inactive goal generation 2 with one acknowledged delivery, one acknowledged event and one acknowledgment receipt. These runs establish the receipt path for the exercised tools. Uncorrelated host success still leaves a hold.

#### Native delivery and rollback

The following runs used tmux 3.8 and herdr 0.9.5 with disposable homes, a rejecting proxy and a deterministic loopback provider. Each time is the elapsed seconds between the first and last journal entries, including setup and cleanup. Each column represents a separate pass per row. These timings describe the runs and have no statistical performance interpretation.

| Backend / mux | Director minimum | Current | Earlier Member | Baseline | Candidate | Earlier | Rollback | Repeat | Minimum rollback |
|---|---|---|---|---:|---:|---:|---:|---:|---:|
| Codex / tmux | 0.177.3 | 0.178.0 | 0.174.0 | 12.58 | 11.58 | 11.80 | 16.63 | 16.99 | 16.46 |
| Codex / herdr | 0.177.3 | 0.178.0 | 0.174.0 | 12.30 | 11.97 | 11.95 | 18.22 | 17.53 | 17.35 |
| Claude Code / tmux | 2.1.337 | 2.1.350 | 2.1.336 | 10.60 | 12.29 | 11.46 | 16.65 | 15.99 | 15.65 |
| Claude Code / herdr | 2.1.337 | 2.1.350 | 2.1.336 | 11.31 | 11.65 | 12.04 | 16.99 | 17.43 | 16.68 |
| OpenCode / tmux | 2.4.5 | 2.5.1 | 2.4.1 | 12.61 | 11.80 | 13.75 | 16.37 | 17.19 | 16.34 |
| OpenCode / herdr | 2.4.5 | 2.5.1 | 2.4.1 | 12.23 | 12.32 | 12.92 | 19.18 | 17.45 | 16.89 |

- Run the screen recorder with `--form notification`, the selected backend and `--director` pointing at the minimum version. Baseline (`matrix-pre`, `7a1bc5c7`) and candidate (`matrix-candidate`) used the current Member. Earlier (`earlier-member`) used the candidate with the indicated earlier Member on the executable path. All 18 cells verified exact broker retrieval of messages 1–4, at 512 and 513 Unicode scalars for each recipient. The Director checks observed the provider input. The Member checks also verified exact PTY bytes.
- Use the [rollback test](../../tools/README.md#verify-native-messaging-rollback) from `252c2d2b` against the same candidate. Rollback and Repeat (`rollback-final2` and `rollback-final3`) used the current Director and Member. The repeat omitted the intended Director override. Minimum rollback (`rollback-final4`) used the verified minimum Director and current Member. All 18 cases verified the initial 513-scalar notification, managed reply, disabled write refusal and exact retrieval across fresh CLI processes. Member 2/run 1 exited, producing event 1 and notification 3. Member 3/run 2 received the 16,385-scalar generic fallback as message 4. All four messages were sent and all four write receipts were retained. This exercises replacement in the same fleet. It preserves the existing role restrictions, including the separate OpenCode Member eligibility boundary on tmux.
- The exploratory replacement run (`restart289`) expected only three messages in all six cells. `restart2-289` verified the intervening runner exit and passed all six. The first standalone test attempt (`rollback-final1`) stopped at registration on three cells, with one command-paint timeout and two startup header mismatches. The final harness uses the canonical scratch path, verifies every message association and records cleanup. The private comparison export retains the failed attempts separately.
- These tests establish generic fallback after disabling messaging. The disabled wake drain and the hold on ambiguous consumption were verified independently in the OpenCode trials. No measured cell establishes eligibility for automatic pre-model lookup.

#### Idle requests and stall delivery

The `idle-wake2` trial counted requests at the isolated OpenCode provider. Start an active goal, observe its unique synthetic receipt in the provider input, then confirm that exact delivery from the authenticated native shell. Wait at least 150 seconds without outstanding work, including the periodic reconciliation scans. Replace the objective and verify one new submission and a distinct receipt before acknowledging it.

| OpenCode 2.5.1 Director | Idle seconds | Requests before → after idle | New submissions after replacement | Additional requests after replacement |
|---|---:|---:|---:|---:|
| tmux | 150.010 | 4 → 4 | 1 | 2 |
| herdr | 150.002 | 4 → 4 | 1 | 2 |

A continuation and a provider request have distinct counts. The first fixture expected the goal tool in the provider's top-level tool list. That interface was unavailable in both cells. The second fixture used independently observed input and explicit settlement. The automatic tool confirmation trials are reported separately.

In `stall-live2`, enable wake before starting the new OpenCode Member. Assign task 1 to Member 3/run 2. The assignment and goal-start events coalesced into the first delivery. Confirm the observed receipt, then leave the assignment pending. Both multiplexers produced one stall event for `task:1:2` with a 120,000 ms interval between the last recorded progress and the deadline. The test observed the emitted flag 325 ms after the deadline on tmux and 479 ms after it on herdr. Each provider received one additional distinct synthetic receipt and the authenticated shell settled the matching delivery. Ten more seconds of scanning produced no further stall event or new receipt. These checks used the real OpenCode frontend and a controlled local provider. They establish event behavior independently of paid usage.

In `blocked-fence`, each of the six authenticated Director shells explicitly reported `frontend_ready: false` and received no wake. With readiness restored the Director reserved sequence 1, paused the goal and attempted the original submission. It returned `submitted: false`. Resume at generation 3 produced a distinct reservation for the same sequence. Disable removed the reservation, deactivated the goal at generation 4 and left sequence 1 unacknowledged. This checks the explicit readiness input. The live composer trials separately cover detection of a busy editor.

#### Command outcomes

The `bound-outcomes` loopback probe enabled wake on a disposable fleet, then submitted a single `member exec` to the current Member. The test helper ran inside the native shell. A `wake-probe` for missing input 222 returned `forbidden`. Input 1 ran the fixed `/usr/bin/true` wrapper and returned exit code 0, no signal and empty output. A replay with the original key and another request with a new key returned the same result. Each of the six backend and multiplexer pairs recorded one execution bound to the run and one unacknowledged event at sequence 1. Generic native commands have no equivalent outcome guarantee.

#### Local package and regression checks

The workspace suite passed 673 CAFleet tests, 18 terminal tests and three doctests, with 12 ignored child fixtures. The six focused wake tests and lint passed again after removing a redundant test helper. Type checking, the site build and the isolated checked and stripped builds passed. The builds installed identical schemas and 38 assets. The candidate refused the old database without changing the database, WAL or SHM bytes. The earlier Lean run covers the unchanged proof inputs.

The stripped tree excluded the specification guide, proof sources and recorded screens. The release cross-build used offline dependencies with automatic provisioning disabled and neither Lean nor Lake on the executable path. Both the release archive and the Homebrew bottle contained exactly the intended executable with the built digest and executable permissions for each target.

| Target | Executable SHA-256 | Dependency check |
|---|---|---|
| `aarch64-apple-darwin` | `968cd567d98a5af70d4bfe1c58b7de42d677a3f639a2c136c0bedd360aa2e3ae` | System, charset and iconv libraries |
| `aarch64-unknown-linux-musl` | `ac673e6217c959006ded8de6402c6dfaa8156a74f142983360e8602d21c8e61d` | Static ELF |
| `x86_64-unknown-linux-musl` | `5c16e5c56d548094f217ee4375fb8c05c1b44913a402fc1421b06a4d65015d6d` | Static ELF |

### Operator response trials

The `f92e7ce8` tmux trials used the verified original launcher and a separate successor. Codex `swap13` timed out preparing the successor. After a longer startup wait, `swap14` and `swap15` transferred ownership and started a Codex Member with `on-request` and `workspace-write`. The first request named `/usr/bin/true` and the second used a disposable no-op script in the same form as the recorded permission fixture. Neither produced an open permission interaction with a bound event within 100 seconds. Runner probes reported no detection gaps and an empty composer. The observations establish neither a permission decision nor a command outcome.

With Claude Code, `swap16` reached the new owner but stayed in `held / composer_busy` before Member creation. A separate trial, `swap17`, omitted the competing capability commands and used a Claude Code `default` Member. Native interaction 1 opened on run 1. The broker associated event 1 with sent message 1. Inspection issued a generation-2 denial command. The original detached frontend did not exit before the operator prompt deadline. No permission response was attempted.

Trial `swap18` used the same fixture and verified the detached original before closing that frontend. The original launcher reached a manual operator prompt after the transfer, with a current generation-2 denial command for the open request. The operator reported entering the command. The trace stopped at `manual-ready` and the request stayed open, so this trial did not establish submission.

Trial `swap19` used a fresh database and tmux session with Claude Code 2.1.350 in `default` mode. After the generation-2 transfer the launcher restored its terminal settings and waited for the operator to attach. It displayed the complete denial command for the disposable `permission-probe deny` request. The operator typed `DENY` and pressed Enter. The original launcher re-inspected the current request and executed the displayed command only after confirming an exact match. The trace recorded one confirmation and one response with exit status 0.

On Member 2, run 1, interaction 1, opening event 1 and closing event 2 each referenced a distinct sent message to Director 1. The close reason was `not_visible`. The owner remained at generation 2 with no pending drain or unresolved response attempt. This verifies operator-authorized submission and closure after handover on Claude Code with tmux. The closure record alone cannot establish the native command outcome. Other release cells and independent native outcome checks remain open.

### Release decision

Preserve the generic defaults and keep managed operations available for explicitly configured trials. No automatic lookup adapter qualified. No capability has both an accepted production matrix and a complete paired score. Switching a feature on for a disposable trial establishes its observed behavior only.

| Decision | Evidence still needed for promotion |
|---|---|
| Automatic ordinary lookup | A supported native input with launcher-owned provenance and acceptance on the same turn. Run the live failure and restart cases for that binding, then verify zero dedicated eligible fetch calls. |
| Event-driven OpenCode goals | Verify the production-provider and minimum-version scope for the exact receipt path, including recovery of a pending delivery on a fresh native session. Keep submissions with unknown consumption held. |
| Managed workflows, context and compact operations | Compare each switch with matched prerequisites in the complete workflow. Separate cold and warm cache strata, retain unsuccessful attempts and account for host input, calls and tool results. |
| Release acceptance | Verify the remaining user-operated permission responses, automatic review decisions and later-version coverage. Confirm the Claude Code herdr geometry boundary under the release criteria. Run the release workflow in its clean environment. |

The measured extraction savings, native transfer traces, off-switch tests and local packaging results apply to the reported scopes. Preserve the missing counters as unavailable. Use the [paired scorer](../../tools/README.md) with independently verified attestations for a release decision.

## Implementation

### Step 1: Establish the baseline, authority and evidence

- [x] Build and record the isolated `7a1bc5c7` baseline on the real native matrix. Define controlled measurements, per-switch on/off pairs and observable parity oracles. <!-- completed: 2026-12-31T19:58 -->
- [x] Implement versioned agent envelopes, owner-bound authority, capability switches and fleet-private evidence publication, reads, authorized export and cleanup. Test cross-fleet denial, expiry, open reads at teardown, orphaned publication and integrity failures. Update `SPEC.md`, affected Lean contracts and shipped authorization instructions as each operation lands. <!-- completed: 2026-12-31T19:28 -->
- [x] Implement revision and outbox primitives, task identities and document projection before dependent operations. Test conflicts, publication crashes and external edits. <!-- completed: 2026-12-31T19:28 -->

### Step 2: Compile and audit role startup

- [x] Implement the fragment manifest and managed startup compiler alongside generic literal spawn. Verify essential instructions and deferred references, exact binding expansion and compatible embedded/installable assets. <!-- completed: 2026-12-31T19:28 -->
- [x] Implement Rust launch resolution and audit with the existing backend adapters. Exercise role/backend/model/effort matrices, custom explicit models, malformed or ambiguous requests and launch compensation. <!-- completed: 2026-12-31T19:28 -->

### Step 3: Accelerate broker handling and event-driven wakeup

- [x] Add atomic ready/assignment, verified batch inbox, typed control, compact receipts and artifact references. Verify transaction idempotency, database/recipient fencing, body fidelity, ordering and exact retrieval under contention and restart. <!-- completed: 2026-12-31T20:19 -->
- [ ] Implement and verify available pre-model adapters. Exercise acceptance, known no-effect fallback, ambiguous handoff, restart, forged references and fetch-only PTY boundaries on real native sessions. Keep each adapter behind its capability switch pending Step 7. <!-- completed: -->
- [x] Implement event-driven wait, OpenCode goal integration, stall episodes and bound command outcomes. Verify idle, user interruption, stale generations, blocked frontend and completion/refusal evidence across native paths. <!-- completed: 2026-12-31T23:07 -->

The bounded event checks cover proposals 13–16. The separate lookup experiment found no qualifying launcher association. Keep the fetch-only path until native evidence supports the remaining adapter tests.

### Step 4: Add progressive context and review evidence

- [x] Implement repository snapshots, query and symbol ranges, unchanged/delta views and full evidence retrieval. Exercise staged, unstaged, untracked and cumulative change evidence, unsupported syntax, concurrent edits and large structured output. <!-- completed: 2026-12-31T19:28 -->
- [x] Add review scope calculation, check evidence keys, progressive failure diagnostics and generated handoffs. Validate full first review, scope expansion and fresh-check behavior for stale or incomplete evidence. <!-- completed: 2026-12-31T19:28 -->

### Step 5: Persist the managed workflows and resume state

- [x] Integrate the Create and Execute transition contracts with the revision primitives, role views, marker handling and shipped review rules. Exercise an annotated Approved document in Resume, review-only on an existing document, and an authorized fresh rewrite that preserves prior bytes through clarification and rejects a changed digest. Verify TDD gates, findings, rework, blocked recovery, invalidation and finalization. <!-- completed: 2026-12-31T20:19 -->
- [x] Add Director checkpoints, fenced handover, session reuse eligibility and stable instruction prefixes. Verify replay after compaction and restart, concurrent old/new commands, interrupted handover, native-state reconciliation and independent reviewer isolation. <!-- completed: 2026-12-31T22:24 -->

### Step 6: Compact agent operations and capture

- [x] Implement explicit agent output, bound implicit identity and reply, and combined verified event inspection. Verify legacy output, mismatched identity, stale inspection, permission races and reporting on isolated databases. <!-- completed: 2026-12-31T19:28 -->
- [x] Add incremental capture with discontinuity detection and full evidence recovery. Verify append, resize, redraw, retention boundaries and owner changes. <!-- completed: 2026-12-31T20:19 -->

### Step 7: Complete native validation and promote proven capabilities

- [ ] Run the complete baseline/candidate real native matrix on Codex, Claude Code and OpenCode on tmux and herdr. Verify applicable roles and fallback, including an operator-executed complete bound permission response under managed ownership and rejection of stale-generation commands after handover. Record exact versions and evidence and report blocked cells without granting a pass. <!-- completed: -->
- [ ] Run `mise //:test`, `mise //:typecheck`, `mise //:lint`, `mise //:proof` and `mise //docs:build`, plus all applicable release acceptance and isolated build/package checks. Verify each required recorded screen and real native gate. <!-- completed: -->
- [ ] Verify executable rollback, including disable, drain, restart and generic fallback. Export reproducible release records before teardown and publish aggregate comparisons and measured coverage. <!-- completed: -->
- [ ] After the full native matrix, release and per-capability gates pass, activate proven optimizations for their demonstrated scope, including default pre-model lookup where supported. Record activation, dependencies and evidence for each promoted capability. <!-- completed: -->
