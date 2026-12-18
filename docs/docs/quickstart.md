# Quickstart

Create a fleet, send a message, and close the team from your coding-agent
pane inside tmux or herdr.

## Install

```bash
brew install himkt/tap/cafleet
```

Alternatively, extract the binary for your platform from [GitHub Releases](https://github.com/himkt/cafleet/releases) onto `PATH`.

Install the native coding agents you intend to use, configure their default
provider/model and complete native authentication. Choose any relocated
[configuration directories](concepts/coding-agents.md#config-directories) before
setup and keep those settings when launching members.

Run the shared setup once to install embedded skills, presets and plugins offline:

```bash
cafleet setup
```

Rerun `cafleet setup` after every upgrade, patch releases included: each version starts from a fresh database ([Upgrading cafleet](concepts/storage.md#upgrading-cafleet)).

## Configure

Configure the backends you use below. Before unattended member startup, open
the backend in the intended working directory and approve the folder if its
native trust prompt asks ([Working-directory trust](concepts/coding-agents.md#working-directory-trust)).

### Claude Code

Add this recommended `auto` profile to `~/.claude/settings.json`. Auto mode
must be available for your account and model; [Claude Code configuration](concepts/coding-agents.md#claude-code-configuration)
covers other permission modes.

```json
{
  "permissions": {
    "defaultMode": "auto",
    "allow": [
      "Skill(cafleet)",
      "Skill(cafleet-design-doc)",
      "Read(~/.claude/skills/**)",
      "Edit",
      "Write"
    ],
    "ask": [
      "Bash(cafleet member prompt *)",
      "Bash(cafleet member exec *)",
      "Bash(cafleet member press *)"
    ]
  }
}
```

The optional `ask` entries let you confirm each input the Director sends into
a member's pane; drop them to let it dispatch without a prompt. Add an allow
entry, such as `Bash(npm test *)`, for every project command members run.

### Codex

Restart Codex after setup so it loads `~/.codex/rules/cafleet.rules`.
Keep your own rules in a separate file beside it; setup replaces its installed
file on every run.

If the Director's current policy prevents needed escalation, add these top-level keys to
`~/.codex/config.toml`, before any table headers:

```toml
approval_policy = "on-request"
sandbox_mode = "workspace-write"
```

Keep an existing automatic reviewer that supports the needed escalation.
[Codex configuration](concepts/coding-agents.md#codex-configuration) explains
reviewer selection and conditional sandbox grants.

Direct Codex sessions using a shared server may ask for the Director's pane ID and server
([Director pane verification](concepts/members.md#director-pane-verification)).

### OpenCode

Use OpenCode 2.2.0 or later with the default agent. The Director launch selects
`mini --standalone`.
[OpenCode configuration](concepts/coding-agents.md#opencode-configuration) covers
member permissions and the installed plugin.

## Start the Director

In your project directory inside tmux or herdr, launch the agent that will
coordinate the fleet. For example, run the following command for Codex.

```bash
cafleet launch -- codex
```

See [Director sessions](concepts/director.md#launch-and-register) for other
agents, model selection, resume options and a separate database example.
A direct session can create a fleet and receive replies by manual poll.

Reserve `[cafleet #` at the start of chat input. Automatic delivery can
[submit the whole draft](concepts/director.md#automatic-submission), even
when pasted by hand. Start a quotation with `> ` instead.

## Simple example — invoke from a coding agent

Ask your agent: “Use the cafleet skill to create a team with two members, exchange a message, then shut down the team.” The skill manages the bootstrap and supervision protocol; [Run a fleet](mixed-backend-team.md#manual-lifecycle) has the complete command sequence and backend variations.
