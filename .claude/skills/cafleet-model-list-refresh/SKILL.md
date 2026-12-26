---
name: cafleet-model-list-refresh
description: >-
  Refresh the CAFleet model list at assets/skills/cafleet/coding-agents.md
  from the approved official pricing and capability sources. Use when a
  maintainer asks to refresh, update, or re-verify the model list, its token
  prices, its context windows, or its freshness, or when a Director reports
  the list was last refreshed more than 30 days ago. Maintainer-invoked only —
  never run automatically during a member spawn.
---

# CAFleet Model List Refresh

Refresh the repository's model catalogs and canonical Role defaults in
`assets/skills/cafleet/coding-agents.md` — from the approved official
sources, under explicit maintainer review. The repository file is the release
source: a running Director reads only its deployed skill replica, so a refresh
reaches Directors exclusively through the release/deployment transaction below.

This skill maintains each backend's Model catalog, its provenance/context notes, its canonical Role defaults table, and the shared freshness metadata. A backend whose Model catalog states "No maintained catalog" is outside the refresh scope: leave its Model catalog and its `—` Role defaults unchanged. Preserve Runtime bindings, bound runtime notes and Role eligibility as runtime documentation, and preserve the Director's worked model selections under its [model-selection policy](../../../assets/skills/cafleet/director.md#model-selection). The [Coding-agent overlay rule](../../rules/documentation-maintenance.md#coding-agent-overlay) owns maintenance responsibilities and backend scaffolding in its [Template](../../rules/documentation-maintenance.md#template). Keep the catalog preamble's last-refreshed date for model data, standard provider USD per MTok as planning estimates, and reviewed capability ordering.

## Approved sources (exhaustive allowlist)

Fetch only the official sources below. Use each source for the facts named in its row.

| Source | What it feeds | URL |
|---|---|---|
| Anthropic pricing | `claude` prices | `https://platform.claude.com/docs/en/about-claude/pricing.md` |
| OpenAI pricing | `codex` prices | `https://developers.openai.com/api/docs/pricing.md` |
| Codex model availability | `codex` availability | `https://learn.chatgpt.com/docs/models.md` |
| OpenCode Console models and pricing | `opencode` prices and availability | `https://opencode.ai/v2/docs/console/models/` |
| OpenCode Go models endpoint (JSON) | `opencode-go` prices and availability | `https://opencode.ai/inference/go/v1/models` |
| OpenCode Go usage limits | `opencode-go` usage-limit and Extra Usage notes | `https://opencode.ai/v2/docs/console/go` |
| Claude Code model configuration | `claude` context windows and `[1m]` applicability | `https://code.claude.com/docs/en/model-config.md` |

## Refresh procedure

1. Fetch and parse every approved source on every refresh. Prepare the complete proposal before editing the catalog. A failed fetch, ambiguous join or invalid price stops the refresh. Report the error and leave the repository file and date unchanged.
2. Assemble the eligible rows using the backend rules below. Each row needs the currently effective standard input and output prices in USD per MTok from its pricing source. Record a published free rate as `0.00` in its column.
3. Give each row a short `Class` and order each table from most to least capable. Preserve the relative order of shared models across tables and reuse the Console class for each shared Go ID. Put unverified stealth or preview models last and label their capability unverified. Classes and ranks are maintainer judgments. Propose new or changed classes and positions for explicit policy approval in the same pull request.
4. Show the maintainer the current and available catalog tokens for reviewer and other-member defaults on each backend. Ask for each role's local entry or alias and, on Claude and Codex, a supported effort. Omit effort for OpenCode. Retain a current default only on the maintainer's explicit choice.
5. Present a concise diff for approval. After validation and explicit maintainer approval, apply the catalogs, provenance and context notes, Role defaults and last-refreshed date together.

### Claude context and Codex availability

Recheck the Claude Code model configuration page's *Extended context* section even when prices are unchanged. Record each Claude row's window in `Context`. Omit `[1m]` when the Anthropic API already provides 1M or the model has no 1M variant. For a plan-dependent opt-in, document the suffix in a note so the Director can select it per spawn. Use the suffix only for Claude Code and only where it changes the window. Single-quote suffixed values in commands because zsh expands unquoted brackets.

Include a Codex model only while the Codex models page lists it in the model picker. Remove absent and legacy-only entries even when OpenAI still prices them. Legacy models available through `codex -m` or `config.toml` remain manual pass-through `--model` values.

### OpenCode Console

1. Join the Console *Pricing* and *Endpoints* tables by display name. Use one row per listed model ID, with the `--model` value `opencode/<console-model-id>` copied from *Endpoints*. Take the Console's base (shortest-prompt) tier and currently billed promotional rates, including models with just one free rate. Update a limited-time free rate when the offer ends.
2. Join *Deprecated models* through the same display name. An unlisted name is already delisted. Multiple IDs for a deprecated name fail the refresh. Remove delisted IDs and models past their published deprecation date even if still priced. Keep a future-dated model and record the date beneath the table.

### OpenCode Go

1. Mirror every `type: chat` entry in the endpoint's `data` array, removing rows no longer eligible. Set `--model` to `opencode-go/<id>` with the ID copied verbatim. Reject duplicate IDs and any chat entry missing a numeric `cost.text.input.price` or `cost.text.output.price`.
2. Use the Console table's columns and record each Go entry's base prices. For every `cost.multipliers` entry, note its model IDs, factor and `when` condition below the table.
3. Keep `#### OpenCode Go` after the Console table and its notes in the same Model catalog. Link it from the Console preamble. Explain in the Go preamble that the table covers the endpoint's chat models, the prefix is part of the model token, and the [Director checks for a configured Go subscription](../../../assets/skills/cafleet/director.md#model-selection) at spawn.
4. Explain beneath the table that prices count against subscription usage limits and Extra Usage bills overages to the pay-as-you-go balance. End with `Sources: [OpenCode Go models endpoint](https://opencode.ai/inference/go/v1/models) and [OpenCode Go usage limits](https://opencode.ai/v2/docs/console/go).`

## Cadence and staleness

Refresh the model list at least every 30 days and whenever the user asks for
a refresh. A stale list suspends [cost ranking](../../../assets/skills/cafleet-model-policy/SKILL.md#initial-selection). The Director requests
an operator choice until a maintainer refreshes the model
list, commits the repository source, and completes the release/deployment
transaction.

## Release-coupled deployment

There is no model-list-only sync path: a committed source file alone does not
refresh a running Director's asset copy. To deploy a refreshed model list, the
maintainer:

1. Bumps the CAFleet release version.
2. Builds the release binary with the repository `assets/skills/` tree embedded,
   including `assets/skills/cafleet/coding-agents.md`, and publishes the
   per-target release archives.
3. Upgrades the installed CLI to that release and runs `cafleet setup`, which
   installs its embedded skill payload for the selected backends, including
   the unified reference. The binary upgrade and setup complete the deployment.

Installing skills directly from a checkout is a separate contributor operation;
it does not replace the embedded-binary build/release → upgrade → setup path.
