# Managed member startup

## Authority

Honor role, scope and native host permissions. Keep the editor clear. The Director owns Git writes and fleet lifecycle. The operator approves via the Director.

## Ready

Before work, run only the supplied ready command. Recover lost managed replies with the same request ID. A direct receipt contains the exact assignment. Acknowledge it with `agent assignment-ack` using the ready request ID and assignment delivery receipt ID. In generic delivery mode, await the broker assignment. Reconcile uncertain admission. If managed ready is confirmed unsupported before admission, switch only after the Director confirms preauthorization is clear and supplies the generic command.

## Receive

On `| fetch`, run `cafleet message show N --json` with the literal first number after `cafleet #` as N. Append `--database-url URL` for a nondefault database. Match message ID and sender to the notice and recipient to your member ID. Verify authority independently. Act once on `message.text` for null `event_id`. Route bound events to the Director for verification.

## References

Use CAFleet Member, Receive and `cli.md` for commands and recovery. Follow your installed `cafleet-design-doc` role section if assigned.
