# Documentation Maintenance

Rules for keeping the project's documentation in sync with its code. These apply
to every change that touches a user- or contract-facing surface; the design-doc
numbering/format rules live in the shared [design-document guidelines](../../assets/skills/cafleet-design-doc/reference/guidelines.md#file-layout).

## Documentation owners and update triggers

Update each affected owner in the same design cycle. For implementation, edit `SPEC.md` first, then site pages, README, bundled skills and project rules. Begin code changes once those surfaces agree.

| Reader and owner | Content and update trigger |
|---|---|
| Reimplementers — `SPEC.md` | Update every changed observable contract, including CLI validation and output, errors, environment, storage, wire formats, runtime, multiplexer and backend behavior. §6.7 owns role requirements and eligibility, Director extensions, spawn argv, model and effort validation, permission posture, presets and host evidence. |
| Users — `docs/` | Update features, concepts and the setup, configuration or decisions users perform. Give a new architectural axis its own Concepts page and keep recommended user permission profiles and backend differences in the site. |
| New users — `README.md` | Use the `update-readme` skill when the pitch, installation steps, release assets, first-fleet guide, site landing page or specification destination changes. |
| Agents — `assets/skills/` | Update the CLI reference when a command fact an agent acts on changes, including invocations, flags, required arguments, environment, output, errors and next commands. Role files own procedures and link the CLI reference for command behavior. |
| Backend-specific agent instructions — `assets/skills/cafleet/reference/coding-agents.md` | Update the [runtime overlay](#coding-agent-overlay) when a backend-specific binding or capability changes. |
| Contributors — `docs/docs/contributing.md` and `.claude/rules/` | Update the contributor guide for implementation, build, test and release changes, and the owning project rule for a changed convention. |

Use the `update-readme` skill to reconcile SPEC with the shipped CLI. SPEC stands alone for reimplementation and conformance testing. Specify external contracts such as SQLite tables, embedded asset paths, multiplexer and backend programs, and extension host APIs in implementation-neutral terms. Restate behavior that a library defines incidentally. Keep deployed skills self-contained within the installed skill tree and SPEC independent of the site.

`SPEC.md` edits preserve its section numbering (an empty numbered section is removed without renumbering the others) and contract-level detail, and stay descriptive — specification only, no recommendations or implementation advice. Paths that are part of a specified contract (the embedded `assets/` tree, embedded preset paths and their install targets) are `SPEC.md` content.

Each `SPEC.md` fact class has one owning section. Every other section keeps only its own interaction with the fact plus a `§` pointer to the owner.

| Fact class | Owning section | Other sections |
|---|---|---|
| CLI surface: synopsis, flags, validation order, output fields | §6.3 CLI | Module, runtime and multiplexer sections keep their behavior plus `§6.3 <heading>` |
| Broker, multiplexer, runtime and backend behavior | Its module section (§6.1–§6.9) | §6.3 keeps the command-level outcome plus a `§` pointer |
| Verbatim error strings | §6.3 `#### Error Messages`; backend contract errors in §6.7 `#### Contract error strings` | Action prose cites the row |
| Table columns, enums, nullability, CHECKs, indexes | §8 exact DDL | §6.9 states runtime semantics only: identity, retention, transactional checks, privacy, claim release, audit immutability |
| Cross-cutting policy | Its §6 owner | §7 keeps a `§` pointer and states only the policy no §6 section owns |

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
  path, or link the owning `SPEC.md` section for an exact contract.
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
a restatement of the owned attributes. `SPEC.md` applies the same rule between its
sections, with a `§` reference as the link.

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

### Where backend specifics live

`assets/skills/cafleet/reference/coding-agents.md` is the canonical backend reference. Each self-contained backend section contains these five subsections in order:

1. **Runtime bindings**: the five runtime placeholders for decision surface, permission flags, pane title, skill loader, and effort levels.
2. **Role defaults**: the concrete model and effort assignments for reviewers and other members; models come from the backend catalog (or are `—` when the backend has no maintained catalog) and effort matches its runtime capability.
3. **Model catalog**: exact spawn tokens, aliases, reviewed capability classes/order, prices, context notes, and official provenance.
4. **Note → applies at**: constraints bound to their tokens and consuming instructions.
5. **Role eligibility**: a `Role | Eligible | Basis` table with a Director row and a Member row. Basis carries each requirement's source and checked native version plus the runtime caveats an agent acts on, while the evidence prose lives in `SPEC.md` § Role eligibility.

Backend-specific `####` subsections, such as a Director launch and goal recipe, may follow Note → applies at and precede Role eligibility. Add a backend by copying the Template in this rule and supplying all five subsections. Keep each section complete for its own backend, with shared policy and supervision linked to their authoritative homes. Model selection belongs to `assets/skills/cafleet/roles/director.md` § Model selection, whose resolution procedures live in `assets/skills/cafleet/reference/model-selection.md`. The `cafleet-model-list-refresh` skill exclusively maintains model catalogs, provenance/context notes, canonical Role defaults and shared freshness metadata from official sources, refreshing model data at least every 30 days. Runtime documentation maintenance owns Runtime bindings, bound runtime notes, Role eligibility and worked resolutions, and re-checks eligibility whenever a bundled profile or `Evidence:` line changes; structural reorganization preserves the model freshness date.

### How the base and overlay connect

Each reader entry point places its runtime overlay first in its Required-reading block — as the first table row or the first prose reference — gated before action. Link `coding-agents.md#<name>`, substituting the reader's concrete backend anchor when used. The reader resolves the overlay with the procedure in `assets/skills/cafleet/SKILL.md` § Resolve your overlay, which owns the subject selection, materialization, note application, emission self-check and documented neutral defaults. Report a missing required supported-backend section, malformed table, or broken reference as a documentation defect.

State shared operational facts in each home for its audience.

### Director verdict changes

To change a backend's Director verdict, a maintainer re-runs the Director requirements in `SPEC.md` §6.7 Role requirements for an installed native version. The goal requirement needs native goal lifecycle controls from official documentation or installed help, or a CAFleet extension verified live against the extension-goal minimum bar. The pane delivery requirement needs the bundled profile's `director_delivery` capability on tmux and herdr and a passing Director delivery probe on both for the shipped build, recorded with the native and multiplexer versions and the check date. Record each requirement row's source, version and date in `SPEC.md` § Role eligibility and derive its `verdict` row, then update the backend's skill Role eligibility Eligible and Basis cells.

### Template

Add a `## <name>` backend with every subsection below. Fill every value, keep runtime bindings as short noun phrases, and bind each caveat to its token and consuming instruction. Shared selection and supervision policy stays at its linked owner.

#### Runtime bindings

Supply all five tokens: `{decision_surface}` (recorded user-reaction surface; members relay), `{permission_flags}` (omitted launch-policy flags, the default mode and its `auto`/`manual` class, and explicit-selection behavior), `{pane_title}` (title mechanism or no analog), `{skill_loader}` (supported loader or complete absolute-path reads), and `{effort_levels}` (accepted values/flag or unsupported).

#### Role defaults

Set `{reviewer_model}` and `{other_model}` to catalog tokens or aliases. A backend without a maintained catalog sets them to `—`, meaning omit `--model` so the operator's configured default applies. Set their matching effort placeholders to a supported level, or to `—` when the backend does not support effort or has no maintained catalog.

#### Model catalog

List exact spawn tokens, valid aliases, reviewed most-to-least capability ordering, classes, and standard provider USD/MTok input/output prices. Include relevant context windows and availability constraints, required prefixes and official pricing/availability/configuration sources. Follow the freshness contract and [Director policy](../../assets/skills/cafleet/roles/director.md#model-selection). A backend without a maintained catalog states "No maintained catalog", its `--model` pass-through rule and the source of the operator's configured default instead.

#### Note → applies at

Use a `Note | Applies at` table, one caveat per row. Every Applies-at cell names the token and affected `<skill>/<file>` section. Bind a `{permission_flags}` row stating the posture's denial semantics — what a member runs unprompted, what the harness denies, and when the member routes — and classifying every launch mode `auto` or `manual`, to the member command-execution, member-routing, Director-dispatch and supervision instructions that point at it.

#### Role eligibility

Use a `Role | Eligible | Basis` table with one Director row and one Member row. The Director row is `yes` only when [Role requirements](../../SPEC.md#role-requirements) establishes both `goal` and `pane delivery`. Its Basis names the `goal` source (`native` or `extension`), each checked native version and every runtime caveat an agent acts on; a `no` names each unmet requirement with "not established" or the observed failure. The Member row's Basis names its bundled profile and runtime caveats instead of listing its capabilities. `SPEC.md` § Role eligibility carries the per-requirement rows with their mechanism, native version and check date.
