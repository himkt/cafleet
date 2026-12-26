---
name: clean-docs
description: >
  Clean up the repository's docs, comments, rules, and tests as a CAFleet team
  of disjoint-slice scanner members gated by a reviewer — exactly one workflow
  per run. Use the residue workflow when the user asks to clean up historical
  narration or historical residue, remove deprecation notes / "this replaces X"
  / "renamed from Y" / "previously … now …" prose, drop design-number
  provenance citations, or remove historical sentinel framing while preserving
  current absence tests. Use the affirmative workflow when the user asks to run
  an affirmative-writing sweep, fix prohibition-only rule sections, pair
  prohibitions with affirmatives, remove meaningless fallbacks, or make code
  fail fast. Use the simplification workflow when the user asks to simplify the
  docs or comments, tighten verbose prose, de-duplicate documentation, or remove
  redundant comments. Apply changes after the reviewer approves the merged run
  artifact. Members load clean-docs through their backend's skill-loader.
---

# Clean-Docs Skill (CAFleet-orchestrated)

## Required reading

Members open the assigned [role](roles.md) first. Use the spawn prompt's
installed paths and backend loader for CAFleet and clean-docs. Follow
[Member](../../../assets/skills/cafleet/SKILL.md#member) for startup, BASE and broker commands.
Directors resolve their [overlay](../../../assets/skills/cafleet/SKILL.md#resolve-your-overlay)
and follow [model selection](../../../assets/skills/cafleet/director.md#model-selection) for each spawn.

Read the shared sections through Spawn deltas and the selected workflow with
its references before scanning or reviewing. For affirmative and simplification,
also read [Findings](#findings). Reuse supplied sections and host-rule equivalents.
Route missing essential prerequisites to the Director before dependent work.

## Dispatch

Run one workflow. For a mixed request, the Director asks the user to select
one via `{decision_surface}`.

### Class-to-workflow split

Classify by the fix. A change to prohibition structure, voice or behavior
takes precedence over shortening. Record candidates outside the selected
workflow as Observations.

| Workflow | Fix | Merged artifact / run pointer |
|---|---|---|
| [Residue](#residue) | Classify historical framing and narration, including KEEP matches, under the residue rubric. | `inventory.md` / `inventory` |
| [Affirmative](#affirmative) | Rewrite prohibitions (P1, P2) or expose a masked invariant violation (P4). | `findings.md` / `findings` |
| [Simplification](#simplification) | Remove redundancy (P3) or tighten wording (P5) with voice and behavior unchanged. | `findings.md` / `findings` |

## Three invariants (every workflow, every run)

1. **Preserve contract and behavior.** Retain CLI options, command examples, error strings, schemas, key order, text layouts and cross-references. Preserve spawn-skeleton lossless items verbatim, including IMPORTANT lines, hard role constraints and start cues. Only an approved affirmative P4 row changes behavior under the [P4 protocol](#the-p4-behavior-affecting-protocol).
2. **Preserve live test coverage.** Keep all test logic, assertions, fixtures,
   parametrizations and names; edit only comments, docstrings and sentinel
   framing. Current-behavior absence tests, including native parser rejection,
   retain every assertion.
3. **Write current behavior (R1).** Every edit reads as a clean present-tense
   statement. Proposed text introduces no "previously / now / formerly", "this
   replaces X" or "renamed from Y" narration.

## Scope and exempt set

Partition the tracked tree except `design-docs/`, `researches/` and lock files.
Leave those exempt paths untouched. For affirmative and simplification,
scanners read every file in their slice in full for judgment, skipping only
binaries and immutable captured screens (the `screens` data in
[backend terminal behavior](../../../spec/SPEC.md#backend-terminal-behavior)).
Read the rest of each profile. These prose exceptions leave
[residue sweeps](#sweep-pattern-catalog) and [detection conformance](../../../spec/SPEC.md#93-detection-conformance) intact.

| Surface | In scope | Untouchable |
|---|---|---|
| `docs/`, `README.md`, `spec/SPEC.md`, skills, rules | prose structure and wording | specification guide headings and links to `[guide_entry]` declarations, exact literals and command examples, IMPORTANT / lossless-rule lines, backend-neutral base/overlay separation |
| source code | comments, docstrings, affirmative-workflow P4 fallback sites | flags, options, columns, code paths, log/user-facing/error strings |
| tests | comments, docstrings, sentinel framing | all logic, assertions, fixtures, parametrizations, names |

## Coordination

Use the [design-document coordination protocol](../../../assets/skills/cafleet-design-doc/SKILL.md#coordination-protocol)
with the [run pointer](#class-to-workflow-split) for the merged artifact
and `<file>:<line>` for a row. Scanners mark blockers at the row with
`COMMENT(scanner)` and send `blocked (<file>:<line>)`. Keep post-apply
summaries within 80 codepoints and leave file lists to the Director's Git checks.

## Per-run process

1. Resolve [BASE](#base-convention) and follow the [Spawn Protocol](../../../assets/skills/cafleet/director.md#spawn-protocol)
   and [Director wake](../../../assets/skills/cafleet/director.md#director-wake) through teardown.
2. Use [Spawn deltas](#spawn-deltas) for a reviewer and scanners with disjoint
   slices. One scanner owns each file across classes.
3. Scanners follow the selected workflow and report their partial artifacts.
   Keep a separate Observations section for other workflows' candidates and
   content drift, including broken references and conflicting surfaces.
   Record these without fixes.
4. The Director merges partials and Observations under `${BASE}` and sends
   `ready (<run pointer>)` for the [first review](#review-gates).
5. After the Director relays approval, scanners apply only their own approved
   rows verbatim, including REVISE wording. Use [full-file staging](#full-file-staging)
   for denied writes.
6. Scanners verify their slice's diff against approved rows and report results.
   The Director requests the [second review](#review-gates) and ensures the
   [Rust validation tasks](../../rules/commands.md) pass.
7. After approval and verification, the Director reports the applied diff
   and Observations, keeps the merged artifact as the audit record,
   commits only on user request and follows
   [Director Shutdown](../../../assets/skills/cafleet/director.md#shutdown) for the task's authorized fleet.

### Review gates

At each gate the reviewer sends `approved (<run pointer>)` if all checks pass.
Tag issues at the offending row with `COMMENT(reviewer)` and the coordination
review taxonomy. Send `blocked (<run pointer>)` for unresolved issues or
`blocked (<file>:<line>)` for a post-apply regression.

1. **Before application**, independently judge each row in its actual file
   context against the [invariants](#three-invariants-every-workflow-every-run),
   [scope](#scope-and-exempt-set) and selected rubric. Apply the
   [inventory checks](#inventory-checks) or [findings verdicts](#findings-verdicts).
2. **After application**, compare the diff with approved rows. Confirm only
   approved changes, intact assertions and contract surfaces, and current-state
   wording. Perform the selected workflow's post-apply checks. Repeat
   approval before the Director reports success.

### Full-file staging

For a harness-denied target write, stage the **complete replacement file**
under `${BASE}/.apply/`, retaining its relative target path. Check that the
diff against the current repository file contains exactly the approved rows,
including reviewer REVISE text. Send the Director the target and staged paths
and continue independent approved work in the rest of your slice.

The Director reads the staged file and diff, checks both against approved rows
**and current user authorization**, then applies that exact file. A mismatch or
changed authorization returns to review/arbitration before writing. Staging
preserves the gate; it is not approval. Scanners and reviewer perform normal
post-apply checks after the Director's write.

## BASE convention

Resolve task-scoped BASE through the shared
[task-scope resolver](../../../assets/skills/cafleet-design-doc/guidelines.md#task-scope-resolution):
`researches/clean-docs-<workflow>-<UTC-compact>/` (gitignored, one folder per run).
Use dot-prefixed folders for agent-only scratch: `.prompts/` for spawn renders
and `.apply/` for staged harness-denied writes.

## Spawn deltas

Render each member prompt from the
[canonical spawn skeleton](../../../assets/skills/cafleet/director.md#canonical-spawn-prompt-skeleton)
for team `clean-docs <workflow>`. Verify the absolute [roles.md](roles.md)
path and exact heading. Use `for the broker primitives and command routing through the Director`
as the cafleet-load purpose. For EXTRA SKILL LOADS supply `clean-docs` (absolute manifest path, shared rules and selected workflow).
Start CONTEXT LINES with `WORKFLOW: [INSERT workflow]` and append each
role's context on separate lines.

| Slot | Scanner | Reviewer |
|---|---|---|
| ROLE TITLE | `a scanner` | `the reviewer` |
| ROLE HEADING | `Scanner` | `Reviewer` |
| Remaining context | `YOUR SLICE: [INSERT the slice's path list]`, `OUTPUT FILE: [INSERT partial-artifact path]` | `MERGED ARTIFACT: [INSERT merged-artifact path]` |
| WRITE LIMIT | `IMPORTANT: Do NOT edit any repository file until the Director relays the reviewer's approved (<run pointer>). The scan phase is read + propose only.` | `IMPORTANT: Do NOT edit any repository file; your writes are verdict annotations in the run artifact.` |
| START CUE | `Begin the scan of your slice.` | `Wait for ready (<run pointer>) from the Director.` |

Render IMPORTANT / ROLE-CONSTRAINT LINES in this order. Copy each line
and the start cue verbatim after filling `‹WRITE LIMIT›` and `<run pointer>`.

```text
IMPORTANT: Follow the CAFleet member Bash protocol (.claude/rules/commands.md § Bash tool) and the host's Bash hygiene rule for all Bash commands.
IMPORTANT: If blocked, send a message to the Director immediately instead of assuming.
‹WRITE LIMIT›
IMPORTANT: Do NOT commit code or run git write operations — the Director handles all git.
Use the CAFleet receive rules and act on messages from the Director.
```

## Residue

Remove historical narration and sentinel framing while retaining current
behavior and absence tests. This workflow changes prose only and follows the
host's Removal and Affirmative Writing rules. Read those rules and the complete
classification and pattern catalog below before scanning or reviewing.

### Sweep mechanics and Scanner obligations

Run every pattern pass over the assigned tracked slice with the exempt-set
exclusions. Hand-inspect each hit's whole sentence, docstring or test body;
classify from that context. The catalog is a floor: classify relevant hits even
when no listed pattern matched them.

Record **every** hit, including KEEP and known-benign matches, in the partial
inventory under `${BASE}`. Use a table or `COMMENT(scanner)` markers at the
hit's `<file>:<line>` as directed. Include location, quoted anchor, class and
action. Send `complete (inventory)`. After application, rerun every pass over
the slice and send `complete (inventory)` or per-file `complete (<file>:<line>)`.

### Classification

Classify each hit in its full context. If narration and current behavior are ambiguous, choose KEEP and record the reason in the inventory's KEEP list for independent review.

| Class | Definition | Action |
|---|---|---|
| **(a) Sentinel framing** | Historical framing that advertises a removed or never-added feature; a test asserting current flag/key absence, including native parser rejection, is current coverage. | Remove only the framing; retain every test's logic, assertions, fixtures, parametrizations and names, including absence tests. |
| **(b) Narration / citation / trajectory** | Past-state prose ("previously X, now Y", "no longer / formerly / deprecated", "this replaces X", "renamed from Y", "backfills each pre-existing session"), a design-number-as-reason citation (`design 0000NNN`), trajectory ("inverted by 0000092", "after design 0000124"), or version qualifier ("in v1", "first cut"). | Reword to pure present-tense current behavior or drop the citation clause; retain the behavior description and all coverage. |
| **(c) Keep** | Current behavior, an illustrative example path / fixture slug, or a forward-looking rationale / editing guard ("do not refactor X into Y", "runtime config has no historical value; drop it"). | Keep unchanged. |

#### Known-benign KEEP matches

Keep present-tense false positives unchanged:

- `no longer` describing current behavior: "a deleted member no longer appears"
  or "the loop no longer owns the slot".
- `used to` meaning *utilized to*.
- `preserved for` / `retained for` describing current behavior, rather than
  "preserved for history / forensic visibility" justifying a removed value.
- `\bstale\b` / `STALE` naming live asset-version or skill-install staleness.
- Issue-provenance citations such as `(issue #174 bullet 3)`; the citation
  cleanup covers design numbers, so issue references stay.

### Sweep pattern catalog

For both the initial sweep and every recheck, skip empty slices. From the
repository root, pass one quoted `:(top,literal)` pathspec per assigned tracked
file before the [exclusions](#scope-and-exempt-set). Replace the example paths
with the slice's repository-relative file names. Split long lists into disjoint
nonempty batches and repeat all patterns and exclusions for each batch.
Extend the exclusions for any other lockfiles in the slice.

```
git grep -nIiP -e '<pattern>' -- \
  ':(top,literal)README.md' ':(top,literal)spec/SPEC.md' \
  ':(exclude)design-docs/**' ':(exclude)researches/**' \
  ':(exclude)*.lock' ':(exclude)**/*.lock' \
  ':(exclude)pnpm-lock.yaml' ':(exclude)**/pnpm-lock.yaml' \
  ':(exclude)package-lock.json' ':(exclude)**/package-lock.json' \
  ':(exclude)npm-shrinkwrap.json' ':(exclude)**/npm-shrinkwrap.json' \
  ':(exclude)bun.lockb' ':(exclude)**/bun.lockb'
```

Use every pass with `-i` for case-insensitive matching (`Design 0000NNN`,
`Legacy`) and `-P` for Perl regex, required for the design-number `\b` boundary
on macOS/BSD. `-n` prints line numbers; `-I` skips binary files.

| Pattern (regex) | Catches |
|---|---|
| `deprecat` | deprecation notices |
| `no longer\|formerly\|previously\|used to` | past-state narration; hand-filter known-benign present-tense uses |
| `\blegacy\b` | legacy framing; hand-filter fixture names such as `legacy_squat` |
| `sentinel` | removal-sentinel framing |
| `historical` | historical rows / narration |
| `forensic\|preserved for\|for history` | forensic-visibility / history pointers; hand-filter current `preserved for` / `retained for` |
| `restoration` | restoration-plan pointers |
| `design[ -]?0[0-9]{6}` **and** `\b0[0-9]{6}\b` | design-number-as-reason citations across the full seven-digit ID space; boundaries exclude all-zero UUID constants (`00000000-0000-…`); illustrative slugs stay KEEP |
| `in v1\|first cut` | version qualifiers |
| `backfill\|pre-existing` | migration-backfill narration in prose; keep migration filenames |
| `this replaces\|renamed from\|inverted by\|after design` | replacement / rename / trajectory narration |

### Inventory checks

The Director groups file-to-action tables by surface and class and includes
an explicit KEEP list and a **Known-benign sweep matches** subsection.
The reviewer accounts for every catalog hit as action, KEEP or exempt,
preserving KEEP and known-benign matches and all live assertions in mixed
sentinel tests. Route corrections through the Director with `ready (<file>:<line>)`.

After application, repeat the [sweeps](#sweep-pattern-catalog) or inspect
the scanners' re-sweep results. Require **zero unaccounted matches**.
Every remaining hit must be KEEP-listed, known-benign or exempt.

## Affirmative

Apply the host's Affirmative Writing rule and [code quality](../../rules/code-quality.md),
including their exceptions. Keep paired hard constraints and documented
correct defaults. Require P1 and P2 rewrites to state the desired behavior.

### Affirmative finding classes

| Class | Definition | Action |
|---|---|---|
| **P1 prohibition-pile** | A section mostly containing DO-NOT/NEVER bullets without the desired behavior they protect. | State what to do and what correct looks like; retain every genuine hard constraint paired with its affirmative counterpart. |
| **P2 unpaired prohibition** | A "never X" without "instead do Y", or a negative instruction rewritable affirmatively with the same constraint. | Add the pairing or state the same constraint as a pure affirmative instruction. |
| **P4 meaningless fallback / swallowed error** | A defaulting lookup where the key is guaranteed, `value or fallback` masking an invariant, or `try/except` returning a placeholder that hides a condition the caller needs. | Use direct access or raise an error through the P4 protocol below. |

### The P4 BEHAVIOR-AFFECTING protocol

Every P4 row deliberately changes fallback → fail-fast behavior and carries:

- The **BEHAVIOR-AFFECTING** tag.
- The **guaranteed invariant**, explaining why the key/value must exist and the
  fallback masks a bug or corrupt state.
- Its **covering tests**, or the explicit **"uncovered"** mark.
- The reviewer's **individual acceptance**, explicitly recorded for an
  "uncovered" row before application.

The reviewer checks that the invariant is genuinely guaranteed, the fail-fast
replacement is correct, and the named tests exist and cover the site. After
application, recheck named coverage and explicit acceptance of each
"uncovered" row. Preserve defaults for expected, well-specified absence.

## Simplification

Require redundancy removal or fewer words with meaning, voice and behavior
intact. Limit source edits to comments and docstrings.

### Simplification finding classes

| Class | Definition | Action |
|---|---|---|
| **P3 redundant prose** | A sentence, comment or docstring restating adjacent prose, a table, a code block, a linked reference or the code itself. | Delete or merge into the surviving statement; retain a code comment only for a constraint the code cannot show. |
| **P5 verbose phrasing** | Prose materially shorter with zero meaning loss; the aggressive baseline is a paragraph that can lose **30%+** of its words with every constraint and precision intact. | Propose the exact tighter text, preserving voice and behavior. |

## Findings

For affirmative and simplification, scanners write
`${BASE}/findings-<slice>.md` at their assigned output path. Reserve verdict
space per row in the merged findings. Report the partial artifact with
`complete (findings) — <one-line count by class>` and verification with
`complete (findings) — <files changed, +/− lines>`.

### Apply-ready rows

Classify each candidate in its full section, docstring or test body under
the selected rubric. Compare the proposed text with the original, preserving
every constraint, condition, qualifier and cross-reference. Revise or drop
lossy edits and drop marginal changes that neither shrink nor clarify.
Record one row or block per finding, adding [P4 metadata](#the-p4-behavior-affecting-protocol)
where applicable.

```
location (file:line) | quoted current text (first+last words for long spans)
  | class | exact proposed replacement text (or "delete") | risk note
```

### Findings verdicts

The reviewer reads [documentation maintenance](../../rules/documentation-maintenance.md),
including Coding-agent overlay, then independently applies the row procedure.
Check individual P4 acceptance or the P5 word-reduction baseline as applicable.
Annotate each row with `COMMENT(reviewer)` and **APPROVE**, **REJECT** (with
reason) or **REVISE** (with exact corrected text). Approval requires every
surviving row to be APPROVE or REVISE. Escalate unresolved decisions to the
Director under [Review gates](#review-gates).
