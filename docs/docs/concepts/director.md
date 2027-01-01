# Director sessions

`cafleet launch` runs a command in a pseudo-terminal (PTY) and forwards your input, terminal size changes and the command's output. From a tmux or herdr pane, use `cafleet launch -- bash` to start a shell or `cafleet launch -- codex resume` to open Codex's session picker. The command receives your arguments as supplied and owns their interpretation.

Launch checks `TMUX` and `HERDR_ENV` before starting the command. Exactly one must be nonempty. If both are set, keep only the variable for your current session. If neither is set, open a tmux or herdr pane and retry there.

## Launch and register

1. Open an interactive shell in tmux or herdr in your project directory.
2. Run `cafleet launch [--database-url URL] -- COMMAND [ARG...]` with one of the Director frontends below. Use the same [database](storage.md#backend) for setup and registration.
3. Ask the launched agent to run `cafleet fleet create --name example --coding-agent AGENT` with its actual backend. Record the returned fleet and Director IDs.

| Example after `--` | Director frontend |
|---|---|
| `claude` | Claude Code. Use `claude --resume` to select an existing conversation. |
| `codex --no-daemon` | Codex with session-local tools. Plain `codex` and other option orders are also eligible when the process tree verifies a local session. |
| `opencode mini --standalone` | OpenCode with a private server for CAFleet's goal plugin. You can append native arguments. |

For example, run `cafleet launch -- claude --resume`, select a conversation and ask Claude to run `cafleet fleet create --name example --coding-agent claude`. Registration checks the running agent, minimum version, interactive chat, database and pane. The conversation stays open if a check fails. For a sandbox denial during process or pane inspection, request host approval for that command in the same session. Check `cafleet fleet list --json` before retrying after an uncertain result.

For a separate database, run these commands in your shell.

```bash
cafleet setup --database-url sqlite:////tmp/director-example.db
cafleet launch --database-url sqlite:////tmp/director-example.db -- codex --no-daemon
```

Then ask Codex to run the following command with its shell tool.

```bash
cafleet fleet create --name example --coding-agent codex --database-url sqlite:////tmp/director-example.db
```

Each launch can host one active fleet at a time. If registration fails, check the executable, database, backend and [pane](members.md#director-pane-verification) against the launch and check `cafleet fleet list` before retrying. Deleting the fleet releases the session for another registration.

## Automatic submission

The Director and each live member reconcile delivery on a regular 250 ms cadence. They inspect a newly occupied slot on the next turn, then every 50 ms. The Director continues receiving messages after the last member exits.

Both roles stage a [short message or fetch reference](members.md#pane-size) when the editor is empty and readable. The reserved queued message takes priority. Otherwise the smallest queued message ID for the recipient wins. CAFleet marks the message `sent` when it records the complete write. Automatic Enter then requires a fresh match. Check the native transcript to confirm submission.

When database contention delays recording a complete write, CAFleet keeps the current notification in the slot and retries only the database update. Manual input continues and automatic Enter waits for the result. If you submit manually and CAFleet verifies that the editor has cleared, it saves that observation. A successful retry then releases the slot without another Enter. A permanent recording failure fences automatic delivery for that PTY. See [Missing replies](members.md#missing-replies) for recovery.

Automatic Enter requires a fresh view of the staged text and its message and sender IDs. CAFleet waits for a complete repaint after a resize. If Enter wrote zero bytes, one retry can run under the same checks.

**Editing takes over submission.** Typing, pasting, an editing pointer action or a confirmed change to the text disarms automatic Enter for this notification, even if the original text returns. Review the entire editor before submitting manually. To discard an edited notice, follow [Missing replies](members.md#missing-replies).

Later messages and explicit prompts or commands wait until CAFleet has recorded the write and verified a fresh, empty editor after submission. A verified manual submit or an automatic Enter that may have written bytes qualifies. Clearing the draft before a qualifying submit keeps the slot occupied. Waiting explicit input has priority over a new message on the release turn. If admission is held or the queue is empty, it waits for the next regular inbox check. Treat text that reappears after release as a draft. Follow [Missing replies](members.md#missing-replies) for held or uncertain delivery.

## Session exit

Exiting the Director leaves members and stored messages intact. Keep the original IDs and database for [message lookup](members.md#missing-replies), member commands and [teardown](members.md#teardown). A fresh launch receives previews for the fleet it registers. If forced termination leaves the outer shell in raw mode, run `stty sane` there.
