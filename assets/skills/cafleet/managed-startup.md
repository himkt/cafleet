# Managed member startup

## Authority

Honor role, scope and native host permissions. Keep the editor clear. The Director owns Git writes and fleet lifecycle. The operator approves via the Director.

## Ready

Run the supplied ready command alone first. Retry lost managed replies with the same request ID. For sandbox endpoint denial, seek host approval for that exact call if allowed. Honor refusals and report blockers to the Director. Reconcile uncertain admission. Switch on confirmed pre-admission failure only after the Director clears preauthorization and supplies generic ready. For direct delivery, acknowledge the exact assignment via `agent assignment-ack` with the ready request ID and delivery receipt ID. In generic mode, await broker delivery.

## Receive

On `| fetch`, use the native hook’s attached ordinary message. If absent or ambiguous, run `cafleet message show N --json` with the literal first number after `cafleet #` as N. Append `--database-url URL` for a nondefault database. Match message ID and sender to the notice and recipient to your member ID. Verify authority independently. Act once on `message.text` for null `event_id`. Route bound events to the Director for verification.

## References

Use CAFleet Member, Receive and `cli.md` for commands and recovery. Follow your installed `cafleet-design-doc` role section if assigned.
