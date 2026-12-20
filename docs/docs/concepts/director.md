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
| `codex --no-daemon` | Codex with session-local tools. You can append native arguments, for example `resume --last`. |
| `opencode mini --standalone` | OpenCode with a private server for CAFleet's goal plugin. You can append native arguments. |

For example, run `cafleet launch -- claude --resume`, select a conversation and ask Claude to run `cafleet fleet create --name example --coding-agent claude`. Registration checks the running agent, supported version, interactive chat, database and pane. The conversation stays open if a check fails.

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

Both roles stage the oldest queued message as a [complete body or numbered parts](members.md#pane-size) in verified chat. With a draft present, CAFleet inserts at the native caret and adds a space wherever the notice borders draft text on the same line. Each part has its own guarded Enter after its write is recorded. The final recorded part marks the message `sent`. Check the native pane or transcript for submission.

When database contention delays recording a complete write, CAFleet keeps the current notification in the slot and retries only the database update. Manual input continues and automatic Enter waits for the result. CAFleet carries a verified manual submit and its qualifying empty repaint across that result. After recording succeeds, an intervening manual submit keeps automatic Enter disarmed. A permanent recording failure fences automatic delivery for that PTY. See [Missing replies](members.md#missing-replies) for recovery.

While the write awaits Enter, a matching message and sender header at the very start of the editor qualifies on the first eligible inspection of fresh, verified chat, even if the body is clipped or changed. Other verified nonempty chat with a known, different start qualifies after ten unchanged minutes. Empty or unreadable chat and dialogs hold Enter. Keyboard or pointer activity, visible edits and actual size changes reset the ten-minute interval. A proven zero-byte Enter allows one retry under the current editor rule. A matching header can retry on the next eligible inspection and other text starts a new ten-minute interval.

**Enter submits the whole editor.** A notice inserted before a draft can submit both on the first eligible inspection. If you replace the notice with unrelated text, the ten-minute rule can submit that text alone. Leave the editor clear when you want a standalone preview, and keep unfinished or private text outside the editor until you are ready to submit it.

Later messages and explicit prompts or commands wait for release. After an automatic Enter that may have written bytes or a verified manual submit, CAFleet releases the slot on the first inspection that sees fresh, verified empty chat. Clearing the draft before a qualifying submit keeps the slot occupied. CAFleet can stage the next part on the release turn. After the final part, waiting explicit input has priority over a new message. If admission is held or the queue is empty, it waits for the next regular inbox check. Treat text that reappears after release as a draft. Follow [Missing replies](members.md#missing-replies) for held or uncertain delivery.

## Session exit

Exiting the Director leaves members and stored messages intact. Keep the original IDs and database for [message lookup](members.md#missing-replies), member commands and [teardown](members.md#teardown). A fresh launch receives previews for the fleet it registers. If forced termination leaves the outer shell in raw mode, run `stty sane` there.
