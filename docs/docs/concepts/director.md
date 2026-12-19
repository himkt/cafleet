# Director sessions

`cafleet launch` runs a command in a pseudo-terminal (PTY) and forwards your input, terminal size changes and the command's output. In an interactive terminal, use `cafleet launch -- bash` to start a shell or `cafleet launch -- codex resume` to open Codex's session picker. The command receives your arguments as supplied and owns their interpretation.

## Launch and register

1. Open an interactive shell in tmux or herdr in your project directory.
2. Run `cafleet launch [--database-url URL] -- COMMAND [ARG...]` with one of the Director frontends below. Use the same [database](storage.md#backend) for setup and registration.
3. Ask the launched agent to run `cafleet fleet create --name example --coding-agent AGENT` with its actual backend. Record the returned fleet and Director IDs.

| Command after `--` | Director frontend |
|---|---|
| `claude` | Claude Code with its configured defaults. Use exactly the command shown for a Director. |
| `codex --no-daemon` | Codex with session-local tools. You can append native arguments, for example `resume --last`. |
| `opencode mini --standalone` | OpenCode with a private server for CAFleet's goal plugin. You can append native arguments. |

CAFleet verifies the exact native version declared by the installed release's bundled `director_pty` capability. An invalid pane, unavailable explicit database, failed version probe or unsupported version stops Director startup with a diagnostic.

A command outside the table, such as `claude -p`, a path or a wrapper script, uses the terminal relay alone. This mode opens no fleet database, performs no native version probe and supports no fleet registration or automatic previews. A Director frontend also runs relay-only with a diagnostic when you launch it outside a multiplexer or when the default database is absent.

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

The Director and each live member check for new messages every 250 ms while their notification slot is free. They inspect an occupied slot every 50 ms. The Director continues receiving messages after the last member exits.

Both roles stage the oldest queued message as a [body or fetch notice](members.md#pane-size) in verified chat. With a draft present, CAFleet inserts at the native caret and adds a space wherever the notice borders draft text on the same line. The complete, committed write marks the message `sent` before Enter.

While the write awaits Enter, a matching message and sender header at the very start of the editor qualifies after one quiet second, even if the body is clipped or changed. Other verified nonempty chat with a known, different start qualifies after ten unchanged minutes. Empty or unreadable chat and dialogs hold Enter. Keyboard or pointer activity, visible edits and actual size changes restart timing. A proven zero-byte Enter allows one retry after another full interval.

**Enter submits the whole editor.** A notice inserted before a draft can submit both after one quiet second. If you replace the notice with unrelated text, the ten-minute rule can submit that text alone. Leave the editor clear when you want a standalone preview, and keep unfinished or private text outside the editor until you are ready to submit it.

Later messages and explicit prompts or commands wait for release. After an automatic Enter that may have written bytes or a verified manual submit, CAFleet releases the slot once fresh, verified empty chat stays stable for one second. Follow [Missing replies](members.md#missing-replies) for held or uncertain delivery.

## Session exit

Exiting the Director leaves members and stored messages intact. Keep the original IDs and database for [message lookup](members.md#missing-replies), member commands and [teardown](members.md#teardown). A fresh launch receives previews for the fleet it registers. If forced termination leaves the outer shell in raw mode, run `stty sane` there.
