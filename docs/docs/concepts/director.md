# Director sessions

Use `cafleet launch` for a Director that can receive automatic message previews. It opens your native agent in a pseudo-terminal (PTY), preserving its current directory, configuration and permissions. CAFleet forwards your keystrokes, mouse input and terminal resizes. The same process watches the chat editor and sends previews through that PTY. The multiplexer provides the pane and the layout for the fleet.

If your native agent is already open, it can register a fleet directly and read replies with [manual polling](#manual-polling).

## Launch and register

1. Open an interactive shell in tmux or herdr in your project directory.
2. Run `cafleet launch [--database-url URL] -- AGENT [ARGS...]`. Use the same [database](storage.md#backend) for setup and every command in this session.
3. When you want a fleet, ask the launched agent to run `cafleet fleet create --name example --coding-agent AGENT` with its actual backend. Record the returned fleet and Director IDs.

| Arguments after `--` | Native session |
|---|---|
| <code>claude [--model MODEL] [--continue &#124; --resume SESSION_ID]</code> | Interactive Claude Code |
| <code>codex [resume (--last &#124; SESSION_ID)] [--model MODEL]</code> | Codex with `--no-daemon` |
| <code>opencode [--model PROVIDER/MODEL] [--continue &#124; --session SESSION_ID]</code> | OpenCode 2.2.0 or later in `mini --standalone` with the default agent |

Use standalone OpenCode because its shared background service passes no client environment to plugins.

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

After registration, a Director matching the bundled profile's frontend and exact version checks its inbox every 250 ms, even after the last member exits.

Directors and members stage the oldest queued message in a verified empty chat editor as a [body or fetch notice](members.md#pane-size). The message becomes `sent` as soon as the complete text is written, before Enter.

CAFleet presses Enter only for the unchanged text it wrote after one second with stable text, cursor and geometry. Dialogs, resizing and mouse motion restart the wait. Editing or manually submitting the draft cancels automatic submission. If the first Enter wrote zero bytes, CAFleet retries once after another quiet second. Inspect and submit or clear any retained draft before the next message can arrive.

## Manual polling

Run `cafleet doctor` to check the active fleet's Director delivery and geometry. Use manual polling in a direct session, on a version without automatic previews or whenever delivery is held or uncertain. With Director ID 42 and the example database, run the following command.

```bash
cafleet message poll 42 --json --database-url sqlite:////tmp/director-example.db
```

Poll while the recipient is active. It consumes `queued` and `manual_only` messages newest first. Recover a `sent` message with `cafleet message show MESSAGE_ID --json` on the same database. See [Receive results](../mixed-backend-team.md#receive-results) for the Director's review procedure.

Exiting the Director leaves members and the inbox intact. Keep the original IDs for polling, member commands and [teardown](members.md#teardown). A fresh launch receives automatic previews only for a fleet it creates. If forced termination leaves the outer shell in raw mode, run `stty sane` there.
