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

After registration, a Director running an exact native version supported by the bundled profile checks its inbox every 250 ms. It continues receiving messages after the last member exits. Each recipient's own runner stages the oldest pending preview that is due, waiting for a verified empty editor and fitting the [preview form](members.md#pane-size) to the pane.

**Reserve `[cafleet #` at the start of a draft.** In a bound Director or a member with a verified composer, CAFleet can press Enter on the entire marked draft, including pasted text and your edits. To quote a preview, put `> ` or ordinary text before the marker.

| Active draft | Result |
|---|---|
| `[cafleet #42]` | Can submit even if a poll already consumed message 42 |
| `[cafleet #example` | Can submit even if typed by hand |
| `> [cafleet #42]` | Stays in the editor |

CAFleet first needs to see the empty editor. It then checks for the exact case-sensitive prefix in the fully visible chat draft. It waits for one second of stable text, cursor and geometry. Keystrokes, mouse input, resizing, a dialog or incomplete rendering interrupt that check. It ignores transcript lines, suggestions and tool output. Treat the prefix only as a submission trigger. Check the underlying message and permissions before acting.

A manual Enter or an automatic Enter that may have reached the agent suppresses another automatic submit for that draft. CAFleet retries Enter once after another quiet second only if the first attempt wrote zero bytes. Inspect and submit or clear any retained draft. An uncertain preview stays available for polling.

## Manual polling

Run `cafleet doctor` to check the active fleet's Director delivery and geometry. Use manual polling in a direct session, on a version without automatic previews or whenever delivery is held or uncertain. With Director ID 42 and the example database, run the following command.

```bash
cafleet message poll 42 --json --database-url sqlite:////tmp/director-example.db
```

A poll consumes all pending messages and leaves any visible draft in place. Match previews and poll results by message ID. Use `cafleet message show MESSAGE_ID --json` to recover a known body. See [Receive results](../mixed-backend-team.md#receive-results) for the Director's review procedure.

Exiting the Director leaves members and the inbox intact. Keep the original IDs for polling, member commands and [teardown](members.md#teardown). A fresh launch receives automatic previews only for a fleet it creates. If forced termination leaves the outer shell in raw mode, run `stty sane` there.
