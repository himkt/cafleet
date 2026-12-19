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

The Director and each live member check for new messages every 250 ms when the editor is free. While a staged message occupies the editor, they check the draft every 50 ms. The Director continues receiving messages after the last member exits.

Directors and members stage the oldest queued message in a verified empty chat editor as a [body or fetch notice](members.md#pane-size). The message becomes `sent` as soon as the complete text is written, before Enter.

CAFleet presses Enter for the unchanged text it wrote after one second with stable text, cursor and geometry. Dialogs and mouse motion restart the wait. After resizing, the full draft must reappear in the new geometry and stay stable for a fresh second. Editing or manually submitting the draft cancels automatic submission. If the first Enter wrote zero bytes, CAFleet retries once after another quiet second. Follow [Missing replies](members.md#missing-replies) for held, uncertain or unavailable delivery.

## Session exit

Exiting the Director leaves members and stored messages intact. Keep the original IDs and database for [message lookup](members.md#missing-replies), member commands and [teardown](members.md#teardown). A fresh launch receives previews for the fleet it registers. If forced termination leaves the outer shell in raw mode, run `stty sane` there.
