# Overview

CAFleet coordinates independent coding-agent sessions in tmux or herdr through durable messages; this page defines its core terms, responsibilities and workflows.

## Core terms

| Term | Definition | Reference |
|---|---|---|
| fleet | A namespace identified by a non-secret integer `fleet_id` | [Fleet isolation](#fleet-isolation) |
| root Director | The current session registered by fleet creation; owns assignments and team lifecycle | [Members](members.md) |
| member | An independent coding-agent session registered in a fleet | [Members](members.md) |
| placement | The association between a member and its multiplexer session, window, column, pane and backend | [Database schema](https://github.com/himkt/cafleet/blob/main/SPEC.md#8-database-schema) |
| window | A tmux window or herdr tab holding fleet panes, named at creation `cafleet-<fleet_id>-<ordinal>` with ordinal `0` for the Director | [Pane layout](members.md#pane-layout) |
| broker | The CLI's synchronous SQLite data-access layer | [Storage](storage.md) |
| message | One point-to-point delivery, consumed through `input_required → completed` | [Output and formatting](https://github.com/himkt/cafleet/blob/main/SPEC.md#64-output--formatting) |
| inline preview | A literal one-line notification submitted through the member’s recorded transport when input is eligible, in the form that fits the pane. A full preview carries and consumes the whole message; every shorter form prompts the recipient to poll its inbox | [Push notifications](https://github.com/himkt/cafleet/blob/main/SPEC.md#push-notifications) |
| Director delivery | The fleet's member runners typing each pending Director message as a `[cafleet #…]` preview into the Director's pane, only into a composer verified empty with no dialog open. A full preview consumes its message, and the `message poll` each shorter preview prompts consumes the rest | [Director delivery sweep](https://github.com/himkt/cafleet/blob/main/SPEC.md#director-delivery-sweep) |
| runner | The owned PTY observer and input arbiter for a member run | [Member permission events](members.md#member-permission-events) |
| runtime event | A durable typed terminal/lifecycle observation linked to the Director’s inbox | [Member runtime](https://github.com/himkt/cafleet/blob/main/SPEC.md#69-member-pty-runtime) |
| coding-agent backend | The selected agent binary recorded in a placement | [Coding agents](coding-agents.md) |

## Fleet isolation

Use the literal IDs returned by the CLI. A fleet partitions routing within the local trust model and supplies no authentication; its members share the selected database URL. Cross-fleet sends fail with `members {from} and {to} are not in the same fleet.`; missing destinations fail with `Destination member not found: {to_id}`.

Fleet creation atomically registers the calling Director and its current pane, after which you can create an ordinary member immediately; the Director owns [teardown](members.md#teardown).

## Responsibilities

| Owner | Responsibility |
|---|---|
| Host | Continue its task and own native shell/background results |
| Director | Assign work, receive replies, inspect evidence, resolve blockers and close the team |
| CLI | Register sessions, persist messages, notify pending messages, preview ordinary-member messages and submit authorized pane input |
| Multiplexer | Create, read, type into and close panes and overflow windows while preserving layout ownership |
| Member | Perform its assignment, report through the broker and route required unavailable commands |

The [subcommand summary](https://github.com/himkt/cafleet/blob/main/SPEC.md#subcommand-summary) owns the command registry. The product ships as a CLI with embedded skills/presets and this documentation site.

## Design document workflow

Develop a feature through a reviewed design and an implementation. The `cafleet` and `cafleet-design-doc` skills coordinate the teams; give your coding agent one prompt per stage. Each prompt is a plain request, and your coding agent loads the `cafleet-design-doc` skill through its own skill mechanism, which [Coding agents](coding-agents.md) lists for each backend. Read durable coordination with `message show` (a poll consumes what it returns, so leave polling to the inbox owner) and inspect the team’s visible panes with `member capture`; the Director receives replies and checks evidence for as long as the fleet exists.

### Prompts {#prompts}

Each prompt triggers one `cafleet-design-doc` workflow:

| Stage | Prompt | Outcome | Team |
|---|---|---|---|
| 1. Draft | `Create a design doc for <one-line feature description>.` | Clarification, drafting and review, followed by your approval | Director + Drafter + Reviewer |
| 2. Implement | `Implement design-docs/NNNNNNN-<slug>.` | Implementation and checks, fresh review, then your approval | Director + Programmer + Tester for code, optional Verifier, then a fresh Reviewer |

These stages invoke create and execute respectively. Documentation/configuration
work may use a Programmer without a Tester. Contributor setup is in
[Contributing](../contributing.md).

### Where output lands

Creation writes `design-docs/NNNNNNN-<slug>/design-doc.md` in your repository. CAFleet assigns a seven-digit, zero-padded number one above the highest existing number in that repository's `design-docs/`, starting at `0000001`; the slug is a short kebab-case description, such as `add-search`, giving `0000001-add-search`. Execution updates the design's task progress while implementing the approved work.
