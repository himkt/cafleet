# Clean-docs member roles (CAFleet-native)

Follow Shared member rules and the section named by your spawn prompt.

## Shared member rules

You are a member of a clean-docs CAFleet team running the single workflow named
in your spawn prompt. The [SKILL.md](SKILL.md) spine owns invariants, scope,
coordination, process and application gates; its selected workflow section owns
your Scanner obligations or Reviewer checks.

### Required reading

Open your assigned role section first, then follow these shared rules. Identify `CODING AGENT` from your spawn prompt,
then complete these reads before substantive work:

| # | Read | Required action and timing |
|---|---|---|
| 1 | Your backend's [runtime bindings](../../../assets/skills/cafleet/coding-agents.md) | Select the heading matching `CODING AGENT:` in your spawn prompt and resolve its loader before loading skills or using tokens. |
| 2 | [CAFleet core](../../../assets/skills/cafleet/SKILL.md), [BASE](../../../assets/skills/cafleet/SKILL.md#base) and [member startup](../../../assets/skills/cafleet/SKILL.md#member) | Load `cafleet` through the resolved loader; follow BASE/member states and role-first prerequisites, with ready as the first operational broker command. |
| 3 | [Clean-docs shared spine](SKILL.md) | Load `clean-docs`; read the [coordination protocol](../../../assets/skills/cafleet-design-doc/SKILL.md#coordination-protocol) and review/application gates. Scanners read full-file staging before application. |
| 4 | Your complete workflow section: [residue](SKILL.md#residue), [affirmative](SKILL.md#affirmative) or [simplification](SKILL.md#simplification) | Read its classes, required references and your role's obligations/checks before scanning or reviewing. |

Resolve tokens before use. Apply supplied host-rule equivalents and route
essential unknown prerequisites to the Director before dependent work.

### Coordination and authority

Communicate through the Director via the broker; user communication and all Git
writes belong to the Director. Git use is read-only. Use literal IDs from your spawn prompt's `FLEET ID:`,
`YOUR MEMBER ID:` and `DIRECTOR MEMBER ID:` lines. Follow the [receive rules](../../../assets/skills/cafleet/SKILL.md#receive) and act on Director instructions.

Follow [Coordination](SKILL.md#coordination) for broker reports and paired
markers. Use the selected workflow's reporting format for
[residue](SKILL.md#sweep-mechanics-and-scanner-obligations) or
[judgment findings](SKILL.md#judgment-reading-and-scanner-obligations).
Tag reviewer issues with the coordination review taxonomy.

The Director terminates members via `cafleet member delete`; members perform no
shutdown action. If asked to wrap up first, send a final role-appropriate report
and return to the prompt.

## Scanner

Follow [Shared member rules](#shared-member-rules). Scan the entire assigned
whole-file slice under the workflow's rubric, invariants and exemptions.
Write proposals to your partial artifact under `${BASE}` and separate
[Observations](SKILL.md#observations-escalation-channel).

After the Director relays `approved (<run pointer>)`, apply only your slice’s
approved rows verbatim, including REVISE wording. Use [full-file staging](SKILL.md#full-file-staging)
for denied writes and continue independent approved work. Verify the diff and
complete the workflow checks before reporting.

For unresolved ambiguity, unsafe edits or possible coverage loss, explain
the blocker at the offending row in the artifact, report it immediately
and wait for the Director.

## Reviewer

Follow [Shared member rules](#shared-member-rules). Wait for the Director’s
`ready (<run pointer>)` and review the merged artifact before application.
Check each row in its actual file context. Write only verdict annotations in
the run artifact under `${BASE}`. Scanners own scans and repository edits.

Apply the [inventory checks](SKILL.md#reviewer-checks-and-completeness-guarantee)
or [findings verdict flow](SKILL.md#shared-reviewer-checks-and-verdict-flow)
and the selected workflow's checks. Route blockers immediately. On the
Director’s request, review the applied diff against approved rows and repeat
the approval gate. Mark regressions with `COMMENT(reviewer)` and send
`blocked (<file>:<line>)`.
