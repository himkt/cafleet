import Spec.Runner.MessagingProjection

namespace Runner

private theorem complete_exists {rows : List Storage.MessageRow} {reservation : Queue.Reservation}
    (validated : Queue.validate rows reservation = .ok ()) (stamp : String) :
    ∃ after, Queue.complete rows reservation stamp = .ok after := by
  cases found : Queue.expected rows reservation with
  | error cause =>
    simp only [Queue.validate, found] at validated
    nomatch validated
  | ok row =>
    simp only [Queue.complete, found]
    exact ⟨_, rfl⟩

private theorem complete_changes {rows after : List Storage.MessageRow}
    {reservation : Queue.Reservation} {stamp : String}
    (snapshot : Queue.Snapshot rows reservation.recipient)
    (completed : Queue.complete rows reservation stamp = .ok after) : rows ≠ after := by
  intro same
  obtain ⟨timestamp, previous, changed⟩ :=
    Queue.complete_projects 0 reservation stamp snapshot completed
  rw [← same] at changed
  have atId := congrFun changed (reservation.plan 0).id
  simp [Messaging.put, previous] at atId

private theorem accountCommit_advance (projection : MessageProjection) (state : State)
    (turn : Turn) (pending : Accounting) (ack : Messaging.Ack) (reply : Response)
    (decision : reply.accountingDecision = match ack with
      | .confirmed => .committed | .lost => .committedWithoutReply)
    (database : state.scenario.owner.database = projection.key.database)
    (localRecipient : state.scenario.recipient = projection.key.recipient)
    (recipient : pending.reservation.recipient = projection.key.recipient)
    (owner : pending.owner = state.scenario.owner) (observed : turn.owner = .verified state.scenario.owner)
    (running : state.status = .running) (live : state.fenced = false)
    (waiting : state.pending = some pending)
    (validated : Queue.validate state.queued pending.reservation = .ok ()) :
    let after := (applyAccounting state pending reply).1
    projection.Advance state
      (journal state after turn (.account pending reply) (applyAccounting_rowEffect state pending reply)) := by
  let after := (applyAccounting state pending reply).1
  let rowEffect := applyAccounting_rowEffect state pending reply
  obtain ⟨rows, completed⟩ := complete_exists validated pending.completedAt
  have result := applyAccounting_result state pending reply
  have sameMessages : after.messages = state.messages := result.1
  have sameWrites : after.writes = state.writes := result.2.1
  have sameScenario : after.scenario = state.scenario := result.2.2.1
  have rowsMatch : after.queued = rows := by
    cases ack <;> simp only [after, applyAccounting, decision] <;> split <;> simp_all <;> rfl
  have phaseBefore : state.messagePhase = .pending pending := by
    simp [State.messagePhase, running, live, waiting]
  have phaseAfter : after.messagePhase = match ack with
      | .lost => .fenced
      | .confirmed => .idle := by
    cases ack <;>
      simp only [after, applyAccounting, decision] <;>
      split <;> simp_all [fence, State.messagePhase] <;> rfl
  have saved : Queue.complete state.queued pending.reservation pending.completedAt = .ok after.queued := by
    rw [rowsMatch]
    exact completed
  have updated : state.queued ≠ after.queued :=
    complete_changes (state.queueSnapshot pending.reservation.recipient) saved
  let projectedOwner := projection.owner state.scenario.owner
  let verified := turn.owner == .verified pending.owner
  let observation : Messaging.Observation := ⟨projectedOwner, verified, verified, false, false⟩
  have owns : observation.owns projectedOwner := by
    simp [Messaging.Observation.owns, observation, verified, owner, observed]
  have accounted := MessageMove.account projection.key projectedOwner pending.reservation observation
    pending.completedAt ack (records := state.writes) recipient owns
    (state.queueSnapshot pending.reservation.recipient) validated saved
  apply journal_advance projection state after turn (.account pending reply) rowEffect sameMessages
  cases ack <;>
    simpa [MessageProjection.view, MessageProjection.phase, MessageProjection.eventsAt, messageMicrostep,
      guard, database, localRecipient, owner, sameScenario, sameWrites, phaseBefore, phaseAfter, updated,
      decision, Messaging.Ack.resume, projectedOwner] using accounted

theorem journalApplyAccounting_advance (projection : MessageProjection) (state : State)
    (turn : Turn) (pending : Accounting) (reply : Response)
    (database : state.scenario.owner.database = projection.key.database)
    (localRecipient : state.scenario.recipient = projection.key.recipient)
    (recipient : pending.reservation.recipient = projection.key.recipient)
    (owner : pending.owner = state.scenario.owner) (observed : turn.owner = .verified state.scenario.owner)
    (running : state.status = .running) (live : state.fenced = false)
    (waiting : state.pending = some pending)
    (validated : Queue.validate state.queued pending.reservation = .ok ()) :
    projection.Advance state
      (journal state (applyAccounting state pending reply).1 turn (.account pending reply)
        (applyAccounting_rowEffect state pending reply)) := by
  cases decision : reply.accountingDecision with
  | committed =>
    exact accountCommit_advance projection state turn pending .confirmed reply decision database localRecipient
      recipient owner observed running live waiting validated
  | committedWithoutReply =>
    exact accountCommit_advance projection state turn pending .lost reply decision database localRecipient
      recipient owner observed running live waiting validated
  | retry =>
    apply journal_advance _ _ _ _ _ _ (by simp [applyAccounting, decision])
    have phase : state.messagePhase = .pending pending := by
      simp [State.messagePhase, running, live, waiting]
    have step := MessageMove.contention projection.key (projection.view state).rows
      (pending.reservation.plan (projection.owner pending.owner))
      pending.completedAt state.writes ⟨0, false, false, false, true⟩ rfl
    simpa [MessageProjection.view, MessageView.ofRows, database, localRecipient, phase,
      MessageProjection.phase, MessageProjection.eventsAt, messageMicrostep, guard, applyAccounting,
      decision] using step
  | fenced discard why =>
    apply journal_advance _ _ _ _ _ _ (by simp [applyAccounting, decision, fence])
    simp [applyAccounting, decision, fence, MessageProjection.view, MessageProjection.eventsAt,
      messageMicrostep, guard, database, localRecipient, State.messagePhase, running, MessageProjection.phase]
    exact .quiet .fence (by intro id impossible; nomatch impossible)

theorem completeNotification_advance (projection : MessageProjection) (state : State)
    (turn : Turn) (active : Notification) (notificationDestination : MessageTarget)
    (database : state.scenario.owner.database = projection.key.database)
    (localRecipient : state.scenario.recipient = projection.key.recipient)
    (recipient : active.reservation.recipient = projection.key.recipient)
    (running : state.status = .running) (live : state.fenced = false)
    (writing : state.messagePhase = .writing active.reservation)
    (validated : Queue.validate state.queued active.reservation = .ok ()) :
    projection.Advance state (completeNotification state turn active notificationDestination).1 := by
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
  let occupied : Occupied := { target := notificationDestination }
  let enter := notificationEnterAuthority state active notificationDestination
  let next := { state with delivery := .accounting pending active.plan, occupied := some occupied, enter }
  let installed := journal state next turn (.complete pending)
  let owner := projection.owner state.scenario.owner
  let observation : Messaging.Observation := ⟨owner, true, true, false, false⟩
  have owns : observation.owns owner := ⟨rfl, rfl, rfl⟩
  have completed := MessageMove.complete projection.key owner active.reservation observation turn.previewCompletionStamp
    (records := state.writes) recipient owns (state.queueSnapshot active.reservation.recipient) validated
  have advance : projection.Advance state installed := by
    apply journal_advance projection state next turn (.complete pending) .unchanged rfl
    have phase : next.messagePhase = .pending pending := by
      simp [next, State.messagePhase, running, live, State.pending, DeliveryState.pending]
    simpa [MessageProjection.view, MessageView.ofRows, MessageProjection.phase, writing, phase, localRecipient,
      MessageProjection.eventsAt, messageMicrostep, guard, database, pending, next, owner,
      Queue.Reservation.plan] using completed
  unfold completeNotification
  change projection.Advance state
    (if installed.owns turn && !turn.shutdown then _ else (installed, [])).1
  split
  · rename_i authorized
    have observed : turn.owner = .verified state.scenario.owner :=
      beq_iff_eq.mp (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp authorized).1).1
    let sent := request installed turn (.account pending 0)
    have requested : projection.Advance installed sent.state := by
      apply MessageProjection.Advance.unrelated (writes := [])
      · rfl
      · rfl
      · simp [sent, request]
      · simp
    have accounted := journalApplyAccounting_advance projection sent.state turn pending sent.response
      database localRecipient recipient rfl observed running live rfl validated
    exact advance.trans (requested.trans accounted)
  · exact advance

attribute [spec_entry] journalApplyAccounting_advance completeNotification_advance

end Runner
