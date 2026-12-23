import Lean
import Layout
import Messaging
import Input

open Lean

private def required : List Name := [
  `Layout.admission,
  `Messaging.reservation_unique,
  `Messaging.reserved_progress,
  `Messaging.reserved_head,
  `Messaging.selection_unique,
  `Messaging.insert_preserves_head,
  `Messaging.terminal_excluded,
  `Messaging.at_most_one_attempt,
  `Messaging.sent_delivered,
  `Messaging.multipart_crash_retirement,
  `Input.atMostOneAttempt,
  `Input.settledContinuation,
  `Input.lostImmediateAck,
  `Input.lostBeginBeforeExpiry,
  `Input.lostBeginAtExpiry,
  `Input.zeroByteRetry,
  `Input.interruptedWrite
]

run_cmd do
  let allowed := [`propext, `Classical.choice, `Quot.sound]
  for name in required do
    unless (← getConstInfo name).isTheorem do
      throwError "expected a theorem at {name}"
    for dependency in ← collectAxioms name do
      unless allowed.contains dependency do
        throwError "{name} depends on forbidden axiom {dependency}"
