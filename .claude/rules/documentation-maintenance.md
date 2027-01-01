# Documentation Maintenance

Rules for keeping the project's documentation in sync with its code. These apply
to every change that touches a user- or contract-facing surface; the design-doc
numbering/format rules live in the shared [design-document guidelines](../../assets/skills/cafleet-design-doc/guidelines.md#file-layout).

## Documentation owners and update triggers

Update each affected owner in the same design cycle. Define the changed contract and expected behavior first, then update the guide, site pages, README, bundled skills and project rules that help readers apply it. Begin implementation once those surfaces agree.

| Reader and owner | Content and update trigger |
|---|---|
| Reimplementers — `SPEC.md` and `lean/` | Update changed observable contracts in the owning Lean declarations and link public entry points from the guide. Keep specification checks independent of the implementation. |
| Users — `docs/` | Update features, concepts and the setup, configuration or decisions users perform. Give a new architectural axis its own Concepts page and keep recommended user permission profiles and backend differences in the site. |
| New users — `README.md` | Use the `update-readme` skill when the pitch, installation steps, release assets, first-fleet guide, site landing page or specification destination changes. |
| Agents — `assets/skills/` | Update the CLI reference when a command fact an agent acts on changes, including invocations, flags, required arguments, environment, output, errors and next commands. Role sections own procedures and link the CLI reference for command behavior. |
| Backend-specific agent instructions — `assets/skills/cafleet/coding-agents.md` | Update the [runtime overlay](#coding-agent-overlay) when a backend-specific binding or capability changes. |
| Contributors — `docs/docs/contributing.md` and `.claude/rules/` | Update the contributor guide for implementation, build, test and release changes, and the owning project rule for a changed convention. |

Use the `update-readme` skill to reconcile the specification with the shipped CLI. The specification and matching release inputs suffice for reimplementation and conformance testing. Express observable decisions in Lean, including behavior that an implementation library supplies. Keep deployed skills self-contained within the installed skill tree and the specification independent of the site.

| Artifact | Owns |
|---|---|
| [`SPEC.md`](../../SPEC.md) | Host requirements, actors and operations. Organize headings around the task map and update inbound links when headings change. Link representative contracts by module. |
| `lean/Spec/` | Observable decisions and proofs, including exact CLI streams and diagnostics, transport, storage decisions and use of release inputs. Connect each decision to a public conformance entry point. |
| [Database schema](../../SPEC.md#database-schema) | Tables, column types, keys and constraints. Keep executable SQL in the implementation. |
| [Backend terminal behavior](../../SPEC.md#backend-terminal-behavior) | Observable native detection and editor behavior. The contributing guide owns recording and replay requirements. |

Apply `[spec_entry]` to checked declarations in their defining modules. Point to the defining modules for representative public contracts and mention declaration names in prose where they help navigation. When a sentence would change which executions conform, express the constraint in its Lean owner and connect it to the public entry. Follow the [proof and runtime checks](../../docs/docs/contributing.md#proofs-and-runtime-tests) before completing a contract change.

## Audiences and paths

`docs/` is the user- and operator-facing documentation site. Its pages explain
what the tool does and how to use it — in terms of behavior, concepts, and
user-visible artifacts, never in terms of where the implementation lives.

### Describe behavior, not code locations

- Name components by concept ("the broker", "Director delivery", "the
  runner"), anchored to the Core terms table in the concepts
  overview — not by source file or module path.
- When a page needs to say where a protocol or catalog is defined, attribute
  it to the shipping artifact the reader has ("part of the cafleet skill",
  "bundled with every deployed skill replica") without the repo-internal file
  path, or link the specification guide topic that indexes the exact contract.
- When removing a path mention, replace it with a self-contained explanation
  of the behavior or a link to the page that owns the fact — never a bare
  deletion that leaves the sentence emptier.

### Exemptions — where a concrete path is the content

| Surface | Why paths are legitimate there |
|---|---|
| `docs/docs/contributing.md` | Contributor instructions: paths stay where the path IS the instruction (project-structure table, dependency-edit recipes, design-doc layout). Incidental implementation pointers are still rewritten. |
| User-machine paths | `~/...` install and runtime locations describe the reader's own machine. |
| Deliverable locations in the user's repo | e.g. `design-docs/NNNNNNN-<slug>/design-doc.md` as a workflow output layout. |

## Table conventions

### Choosing a form

Apply these rules to site pages and user-facing enumerations.

| Content | Form |
|---|---|
| Sequential actions or rules where an earlier match preempts a later one | Numbered list. Add an outcome table alongside when readers need a lookup. |
| At least three parallel items with two or more shared attributes and incidental order | Table for lookup or comparison. Count items on either axis, including the behaviors compared across two subjects. |
| Requirements without a shared attribute axis | Bulleted list |
| One item, or rationale and caveats for a decision | Prose beside the material it qualifies |

Use at least two data rows in every table and at most two sentences per cell. Move overflow into nearby prose. A verbatim contract quotation, including a multi-sentence error or output line, counts as one unit.

### One owner per enumeration

An enumeration that would otherwise appear on more than one page gets exactly
one **owning page** carrying the table. Every other mention is a **link plus a
one-clause summary** — enough for the reader to know whether to follow it, never
a restatement of the owned attributes. In the specification, link from the guide
to the declaration or input that owns the enumeration.

Two rules keep the non-owning mentions honest:

- **Echo rule.** A non-owning page may describe an owned enumeration in
  qualitative magnitude terms ("the stalled-delivery event arrives several minutes later"); it states no exact values.
- **Term tie-break.** When copies have drifted on what to call something, the
  term in the Core terms table of the concepts overview governs. The owning
  table and every linking mention adopt it.

### Rendering conventions

| Element | Convention |
|---|---|
| Literals — flags, values, env vars, error strings, field and column names | Code span |
| A cell with no applicable value | Em-dash (`—`), never an empty cell or "N/A" |
| Column alignment | Default left alignment; no alignment colons unless an adjacent existing table already uses them |
| Header wording | Noun phrase, sentence case, no trailing punctuation |
| Boolean-ish columns | `yes` / `no`, not `✓` / `✗` |
| A literal `\|` inside a cell | A raw `<code>` element using `&#124;` (plus `&lt;` / `&gt;` when the string also carries angle brackets) |

Use the raw `<code>` entity form above for literal pipes, as established by rendered site evidence. When changing a piped cell, inspect its rendered HTML: a successful build alone does not establish an intact cell.

## Coding-agent overlay

Write CAFleet base instructions so they read the same on every backend: family `SKILL.md` files, workflow bodies, roles, and shared reference pages prescribe neutral behavior and point to the relevant runtime overlay.

Use the [Template](#template) for each backend in [coding-agents.md](../../assets/skills/cafleet/coding-agents.md). Link shared supervision and [model selection](../../assets/skills/cafleet/director.md#model-selection) to their owners. Keep [cost ranking](../../assets/skills/cafleet/director.md#cost-ranking) and [ranked replacement](../../assets/skills/cafleet/director.md#ranked-replacement) in the Director guide.

Only [cafleet-model-list-refresh](../skills/cafleet-model-list-refresh/SKILL.md) updates catalogs, provenance and context notes, canonical Role defaults and the shared freshness date. Refresh model data from official sources at least every 30 days. Preserve that date during structural edits.

Runtime documentation owns bindings, bound notes, worked resolutions and role eligibility. Whenever backend terminal behavior or supporting evidence changes, recheck both roles through the [contributor procedure](../../docs/docs/contributing.md#extend-a-coding-agent-backend), including Director delivery probes on both multiplexers. Verify extension goals live against the [goal requirement](../../SPEC.md#role-requirements). Keep dated evidence in the candidate design, publish verdicts and goal mechanisms in the [backend bindings](../../assets/skills/cafleet/coding-agents.md) and declare the frontend and minimum version in the shipped `director_pty` capability and give installed agents actionable caveats in the Template’s Role eligibility Basis cells.

### How the base and overlay connect

Members open their assigned role section first. Each reader resolves the executing backend before applying its bindings. Reuse sections loaded earlier in the same workflow. Link `coding-agents.md#<name>`, substituting the reader's concrete backend anchor when used. The reader resolves the overlay with the procedure in `assets/skills/cafleet/SKILL.md` § Resolve your overlay, which owns the subject selection, materialization, note application, emission self-check and documented neutral defaults. Report a missing required supported-backend section, malformed table, or broken reference as a documentation defect.

### Template

Add a self-contained `## <name>` section with the following subsections in order. Put optional backend-specific `####` recipes between Note → applies at and Role eligibility.

#### Runtime bindings

Use short noun phrases for `{decision_surface}` (recorded user-reaction surface; members relay), `{permission_flags}` (omitted launch-policy flags, the default mode and its `auto`/`manual` class, and explicit-selection behavior), `{pane_title}` (title mechanism or no analog), `{skill_loader}` (supported loader or complete absolute-path reads), and `{effort_levels}` (accepted values/flag or unsupported).

#### Role defaults

Set `{reviewer_model}` and `{other_model}` to catalog tokens or aliases. A backend without a maintained catalog sets them to `—`, meaning omit `--model` so the operator's configured default applies. Set their matching effort placeholders to a supported level, or to `—` when the backend does not support effort or has no maintained catalog.

#### Model catalog

List exact spawn tokens, valid aliases, reviewed most-to-least capability ordering, classes, and standard provider USD/MTok input/output prices. Include relevant context windows and availability constraints, required prefixes and official pricing/availability/configuration sources. Follow the [refresh policy](#coding-agent-overlay) and [ranking policy](../../assets/skills/cafleet/director.md#cost-ranking). A backend without a maintained catalog states "No maintained catalog", its `--model` pass-through rule and the source of the operator's configured default instead.

#### Note → applies at

Use a `Note | Applies at` table, one caveat per row. Every Applies-at cell names the token and affected `<skill>/<file>` section. Bind a `{permission_flags}` row stating the posture's denial semantics — what a member runs unprompted, what the harness denies, and when the member routes — and classifying every launch mode `auto` or `manual`, to the member command-execution, member-routing, Director-dispatch and supervision instructions that point at it.

#### Role eligibility

Use a `Role | Eligible | Basis` table with one Director row and one Member row. Set Eligible to `yes` only when all [role requirements](../../SPEC.md#role-requirements) hold. For `no`, name each unmet requirement and its observed failure or mark it "not established". Give the Director’s goal source (`native` or `extension`) and minimum PTY version, and the Member’s measured approval coverage. Include runtime caveats that affect agent actions for each role.
