# Director sessions

`cafleet launch` runs a command in a pseudo-terminal (PTY) and forwards your input, terminal size changes and the command's output. The command receives your arguments as supplied and owns their interpretation. The relay opens a fleet database, queries the multiplexer and probes the native version only when registration requests those checks.

## Launch and register

1. Open an interactive shell in tmux or herdr in your project directory.
2. Run `cafleet launch [--database-url URL] -- COMMAND [ARG...]` with the native frontend you use. Select the same [database](storage.md#backend) for setup, launch and fleet creation. With an explicit URL, use an absolute path so both processes resolve the same file.
3. Enter the interactive conversation. Ask the launched agent to run `cafleet fleet create --name example --coding-agent AGENT` with its actual backend. Record the returned fleet and Director IDs.

| Native launch example | Director frontend |
|---|---|
| `cafleet launch -- claude` or `cafleet launch -- claude --resume` | Claude Code. With `--resume`, choose the conversation, then ask Claude to register from that conversation. |
| `cafleet launch -- codex --no-daemon` | Codex with session-local tools. Append native arguments such as `resume --last` to resume in that frontend. |
| `cafleet launch -- opencode mini --standalone` | OpenCode Mini with a private server for CAFleet's goal plugin. Append native arguments as needed. |

Fleet creation verifies the running native executable and the exact frontend and version covered by the installed release. It checks the [pane](members.md#director-pane-verification), the database and positive evidence of interactive chat. A supported busy tool-call frame can qualify for registration. Automatic previews and Enter wait for the committed binding and fresh verified chat.

For a separate database, run these commands in your shell.

```bash
cafleet setup --database-url sqlite:////tmp/director-example.db
cafleet launch --database-url sqlite:////tmp/director-example.db -- codex --no-daemon
```

Then ask Codex to run the following command with its shell tool.

```bash
cafleet fleet create --name example --coding-agent codex --database-url sqlite:////tmp/director-example.db
```

### Recover registration

Each launch can host one active fleet at a time. If registration is refused, use its diagnostic to fix the reported condition while the conversation stays open. For example, finish selecting a conversation, correct `--coding-agent` or initialize the selected database with `cafleet setup`. Retry from the same live conversation once the condition is resolved. If the relay started in the wrong pane or with the wrong database selector, start it with the intended pane or selector and resume the conversation there.

If a request timed out or disconnected before the outcome arrived, run `cafleet fleet list` with the selected database before retrying. A repeat request against an active binding reports its fleet and Director IDs. After a naming failure the window or tab may already show the attempted name. Use the reported inspection command to check it. Deleting the fleet releases the relay for another registration in the same conversation.

## Automatic submission

The Director and each live member check for new messages every 250 ms while their notification slot is free. They inspect an occupied slot every 50 ms. The Director continues receiving messages after the last member exits.

Both roles stage the oldest queued message as a [body or fetch notice](members.md#pane-size) in verified chat. With a draft present, CAFleet inserts at the native caret and adds a space wherever the notice borders draft text on the same line. The complete, committed write marks the message `sent` before Enter.

While the write awaits Enter, a matching message and sender header at the very start of the editor qualifies after one quiet second, even if the body is clipped or changed. Other verified nonempty chat with a known, different start qualifies after ten unchanged minutes. Empty or unreadable chat and dialogs hold Enter. Keyboard or pointer activity, visible edits and actual size changes restart timing. A proven zero-byte Enter allows one retry after another full interval.

**Enter submits the whole editor.** A notice inserted before a draft can submit both after one quiet second. If you replace the notice with unrelated text, the ten-minute rule can submit that text alone. Leave the editor clear when you want a standalone preview, and keep unfinished or private text outside the editor until you are ready to submit it.

Later messages and explicit prompts or commands wait for release. After an automatic Enter that may have written bytes or a verified manual submit, CAFleet releases the slot once fresh, verified empty chat stays stable for one second. Follow [Missing replies](members.md#missing-replies) for held or uncertain delivery.

## Session exit

Exiting the Director leaves members and stored messages intact. Keep the original IDs and database for [message lookup](members.md#missing-replies), member commands and [teardown](members.md#teardown). A fresh launch receives previews for the fleet it registers. If forced termination leaves the outer shell in raw mode, run `stty sane` there.
