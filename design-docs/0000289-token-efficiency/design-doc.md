# Automatic lookup of ordinary messages

**Status**: Implemented

**Last Updated**: 2027-01-01

## Goal

Let a recipient read an ordinary message in the first model request after a notification. Keep the existing fetch reference, broker history, command syntax and permission checks.

## Delivery

The runner uses the original database and recipient binding. After automatic Enter completes for the verified reference, it checks the sent message and its event association. For an ordinary message it offers a single JSON envelope containing the message ID, endpoints and exact body through a private, per-launch Unix socket. The socket name binds the backend and complete notification. The runtime checks the connecting process against the launched child. The hook checks the runtime's executable and ancestry.

The offer expires after two seconds. Editor input, replacement and shutdown discard it. A failed or partial response leaves the reference available for explicit lookup. The broker remains the sole durable copy. The attachment carries sender data and confers no authority.

## Integration

Setup supplies a UserPromptSubmit hook for Claude Code and Codex. It preserves existing configuration and provides a fragment for manual merging. OpenCode uses its context hook. Enable lookup for tested versions by default. Operators can set `CAFLEET_LOOKUP=0` before launch.

Limit bodies to 16 KiB and encoded context strings on the command hooks to 8 KiB. For bound events, missing hooks, unknown versions, oversized bodies or ambiguous input, retrieve the exact message with `cafleet message show MESSAGE_ID --json` on the original database. Verify linked events and permissions independently.

## Verification

The isolated loopback provider received exact messages from Codex 0.178.0, Claude Code 2.1.350 and OpenCode 2.5.1 on tmux and herdr. Check exact Unicode, whitespace and escaped markup in Member and Director requests, manual replay, edited prompts and explicit retrieval beyond the limits. Run the workspace checks and verify that setup preserves existing hook files byte for byte.
