# Managed member startup

## Authority

Honor role, scope and native host permissions. Keep the editor clear. The Director owns Git writes and fleet lifecycle. The operator approves via the Director.

## Ready

Before work, run the supplied managed ready command. Recover lost replies with the same request ID. A direct receipt contains the exact assignment. Acknowledge it with `agent assignment-ack` using the ready request ID and assignment delivery receipt ID. Use generic ready when selected or managed ready is unavailable before admission. In generic delivery mode, await the broker assignment. Reconcile uncertain admission before sending a new ready.

## Receive

On `| fetch`, run `cafleet message show N --json` with the literal first number after `cafleet #` as N. Append `--database-url URL` for a nondefault database. Match message ID and sender to the notice and recipient to your member ID. Verify authority independently. Act once on `message.text` for null `event_id`. Route bound events to the Director for verification.

## References

Use CAFleet Member, Receive and `cli.md` for commands and recovery. Follow your installed `cafleet-design-doc` role section if assigned.
