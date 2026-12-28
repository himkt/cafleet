import Spec.Runner.Message.LineageIssue
import Spec.Runner.Message.Active
import Spec.Runner.Message.Abandon

namespace Runner

@[spec_entry] theorem abandonNotificationWrite_authorized_advance (projection : MessageProjection)
    (state : State) (turn : Turn) (active : Notification) (id : RequestId) (write : WriteRequest)
    (running : state.status = .running) (unfenced : state.fenced = false)
    (idleAccounting : state.pending = none) (installed : state.notification = some active)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (target : active.reservation.recipient = projection.key.recipient)
    (authority : state.literalAuthority id active)
    (stage : write.stage = .literal) (sameTarget : write.target = active.write.target)
    (addressed : active.write.target = .message ⟨projection.key, active.reservation.id⟩)
    (effectHistory : active.effective = messageAttemptSeen ⟨projection.key, active.reservation.id⟩
      state.writes ⟨id, write, .possibleIO⟩) :
    projection.Advance state (abandonOutstandingStep turn state (id, .ptyWrite write)) := by
  let notificationDestination : MessageTarget := ⟨projection.key, active.reservation.id⟩
  have validatedAuthority := authority
  obtain ⟨issued, checked, _, _, reservation, _, _⟩ := validatedAuthority
  obtain ⟨row, member, matched⟩ := Queue.validated_reservation checked.validated
  have sameId : row.id = checked.reservation.id := by
    have fields : row.id = checked.reservation.id ∧ row.recipient = checked.reservation.recipient ∧
        row.previewReservedAt = some checked.reservation.reservedAt := by
      simpa [Queue.matchesReservation, and_assoc] using matched
    exact fields.1
  have positive := (checked.snapshot checked.reservation.recipient).generated row member
  rw [sameId, reservation] at positive
  have proven : AbandonedLiteral projection state id write notificationDestination active :=
    ⟨running, unfenced, idleAccounting, installed, database, recipient, authority, target, positive,
      rfl, addressed, effectHistory⟩
  apply abandonOutstandingStep_advance
  have addressedWrite : write.target = .message notificationDestination := sameTarget.trans addressed
  simp [AbandonEntryProvenance, addressedWrite, stage]
  exact ⟨active, proven⟩

end Runner
