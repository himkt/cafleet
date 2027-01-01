# Quickstart

Create a fleet, send a message, and close the team from your coding-agent
pane inside tmux or herdr.

## Install

```bash
brew install himkt/tap/cafleet
```

Alternatively, extract the standalone Go executable for your platform from [GitHub Releases](https://github.com/himkt/cafleet/releases) onto `PATH`.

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

Setup installs automatic message lookup for supported native versions. For Codex and Claude Code it creates the prompt hook configuration only when the file is absent. If you already have a configuration, merge the `UserPromptSubmit` entry from `skills/cafleet/lookup-hook.json` under the agent's configuration directory into your existing hooks. Review the executable path before trusting a hook. Sessions without an active hook can still retrieve messages by ID. Set `CAFLEET_LOOKUP=0` before launching a session to use manual lookup.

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

Restart Codex after setup to load the installed broker rules. Keep custom grants in a separate file and apply the [command rules](concepts/coding-agents.md#command-rules-and-sandbox-access).

If the Director's current policy prevents needed escalation, add these top-level keys to
`~/.codex/config.toml`, before any table headers:

```toml
approval_policy = "on-request"
sandbox_mode = "workspace-write"
```

Keep an existing automatic reviewer that supports the needed escalation.
[Codex configuration](concepts/coding-agents.md#codex-configuration) explains
reviewer selection and conditional sandbox grants.

### OpenCode

Start OpenCode with `cafleet launch -- opencode mini --standalone` and its default agent. Check the [minimum Director version](concepts/coding-agents.md#director-requirements).
[OpenCode configuration](concepts/coding-agents.md#opencode-configuration) covers
member permissions and the installed plugin.

## Start the Director

In your project directory inside tmux or herdr, launch the agent that will
coordinate the fleet. For example, run the following command for Codex.

```bash
cafleet launch -- codex --no-daemon
```

See [Director sessions](concepts/director.md#launch-and-register) for other
eligible frontends, native arguments and a separate database example.
Drafts and dialogs hold notifications. Leave the editor empty for [automatic submission](concepts/director.md#automatic-submission).

## Simple example — invoke from a coding agent

Ask your agent: “Use the cafleet skill to create a team with two members, exchange a message, then shut down the team.” The skill manages the bootstrap and supervision protocol; [Run a fleet](mixed-backend-team.md#manual-lifecycle) has the complete command sequence and backend variations.
