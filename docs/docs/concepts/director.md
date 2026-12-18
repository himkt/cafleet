# Director sessions

Use `cafleet launch` for a Director that can receive automatic message previews. It opens your native agent in a pseudo-terminal (PTY), preserving its current directory, configuration and permissions. CAFleet forwards your keystrokes, mouse input and terminal resizes. The same process watches the chat editor and sends previews through that PTY. The multiplexer provides the pane and the layout for the fleet.

If your native agent is already open, it can register a fleet directly and read replies with [manual polling](#manual-polling).

## Launch and register

1. Open an interactive shell in tmux or herdr in your project directory.
2. Run `cafleet launch [--database-url URL] -- AGENT [ARGS...]`. Use the same [database](storage.md#backend) for setup and every command in this session.
3. When you want a fleet, ask the launched agent to run `cafleet fleet create --name example --coding-agent AGENT` with its actual backend. Record the returned fleet and Director IDs.

| Arguments after `--` | Native session |
|---|---|
| `claude [--model MODEL] [--continue \| --resume SESSION_ID]` | Interactive Claude Code |
| `codex [resume (--last \| SESSION_ID)] [--model MODEL]` | Codex with `--no-daemon` |
| `opencode [--model PROVIDER/MODEL] [--continue \| --session SESSION_ID]` | OpenCode `mini --standalone` with the default agent |

Use separate tokens and specify each option at most once. For example, `cafleet launch -- codex resume --last` resumes the last native session. Enter prompts in the native editor after startup.

For a separate database, run these commands in your shell.

```bash
cafleet setup --database-url sqlite:////tmp/director-example.db
cafleet launch --database-url sqlite:////tmp/director-example.db -- codex
```

Then ask Codex to run the following command with its shell tool.

```bash
cafleet fleet create --name example --coding-agent codex --database-url sqlite:////tmp/director-example.db
```

Each launch can host one active fleet at a time. If registration fails, check the executable, database, backend and [pane](members.md#director-pane-verification) against the launch and check `cafleet fleet list` before retrying. Deleting the fleet releases the session for another registration.

## Automatic submission

After registration, a Director running an exact native version supported by the bundled profile checks its inbox every 250 ms. It continues receiving messages after the last member exits. CAFleet writes the oldest pending preview as soon as it verifies an empty chat editor.

**Your draft can be sent with a preview.** Keep private notes outside the Director's chat editor. When the same preview waits behind an unchanged, fully visible chat draft for 10 minutes with the cursor at the end, CAFleet appends a space and the longest eligible [preview form](members.md#pane-size) that fits. A change to the draft, a resize, a dialog or moving the cursor away from the end restarts the wait. Shell input and slash commands stay under manual control.

CAFleet presses Enter only when it can verify the whole expected text. In an empty editor that is the preview CAFleet wrote. After an append it is the original draft plus the space and preview. Editing the result prevents submission while the text differs. A manually typed `[cafleet #` prefix alone cannot trigger Enter in the Director. [Member editors](members.md#deliver-generated-input) have their own reserved prefix.

The text, cursor and geometry must stay stable for one second. Mouse movement restarts that second even if the agent leaves the screen unchanged. After a keystroke, click, drag or scroll, CAFleet waits for fresh output before checking the editor again. A poll leaves an already visible preview eligible for submission. Check the underlying message and permissions before acting.

A manual Enter or an automatic Enter that may have reached the agent suppresses another automatic submit for that draft. CAFleet retries Enter once after another quiet second only if the first attempt wrote zero bytes. Inspect and submit or clear any retained draft. An uncertain preview stays available for polling.

## Manual polling

Run `cafleet doctor` to check the active fleet's Director delivery and geometry. Use manual polling in a direct session, on a version without automatic previews or whenever delivery is held or uncertain. With Director ID 42 and the example database, run the following command.

```bash
cafleet message poll 42 --json --database-url sqlite:////tmp/director-example.db
```

A poll consumes all pending messages and leaves any visible draft in place. Match previews and poll results by message ID. Use `cafleet message show MESSAGE_ID --json` to recover a known body. See [Receive results](../mixed-backend-team.md#receive-results) for the Director's review procedure.

Exiting the Director leaves members and the inbox intact. Keep the original IDs for polling, member commands and [teardown](members.md#teardown). A fresh launch receives automatic previews only for a fleet it creates. If forced termination leaves the outer shell in raw mode, run `stty sane` there.
