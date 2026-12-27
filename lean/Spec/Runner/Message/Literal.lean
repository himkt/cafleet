import Spec.Runner.MessagingProjection

namespace Runner

theorem literalJournal_advance (projection : MessageProjection) (before after : State) (turn : Turn)
    (record : WriteRecord) (authority : RequestAuthority)
    (checked : ValidatedPreview authority.owner authority.observedOwner authority.paneLocked)
    (sameScenario : after.scenario = before.scenario) (sameMessages : after.messages = before.messages)
    (sameRows : after.queued = before.queued) (appended : after.writes = before.writes ++ [record])
    (database : projection.key.database = before.scenario.owner.database)
    (recipient : projection.key.recipient = before.scenario.recipient)
    (owner : authority.owner = before.scenario.owner)
    (target : checked.reservation.recipient = projection.key.recipient) (positive : 0 < checked.reservation.id)
    (previousRows : ∃ inserted, before.queued = checked.rows ++ inserted)
    (covered : ∀ row ∈ Messaging.sqlQueue checked.reservation.recipient before.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (stage : record.request.stage = .literal)
    (addressed : record.request.target = .message ⟨projection.key, checked.reservation.id,
      (checked.reservation.plan (projection.owner before.scenario.owner) projection.reservationTime).part⟩)
    (beforePhase : before.messagePhase =
      if messageAttemptSeen ⟨projection.key, checked.reservation.id,
        (checked.reservation.plan (projection.owner before.scenario.owner) projection.reservationTime).part⟩
        before.writes record then .writing checked.reservation else .reserved checked.reservation)
    (afterPhase : after.messagePhase =
      if messageAttemptSeen ⟨projection.key, checked.reservation.id,
        (checked.reservation.plan (projection.owner before.scenario.owner) projection.reservationTime).part⟩
        before.writes record || record.possiblyEffective then .writing checked.reservation else .reserved checked.reservation) :
    projection.Advance before (journal before after turn (.write record) (sameRows.symm ▸ MessageRows.unchanged)) := by
  let part : MessagePart := ⟨projection.key, checked.reservation.id,
    (checked.reservation.plan (projection.owner before.scenario.owner) projection.reservationTime).part⟩
  let backing : MessageRows before.queued (.write record) after.queued := sameRows.symm ▸ MessageRows.unchanged
  let entry := messageMicrostep before after turn (.write record) backing
  have firstEffect := firstMessageEffect_of_target part before.writes record addressed
  have activeDatabase := database.trans (congrArg (·.owner.database) sameScenario).symm
  apply journal_advance projection before after turn (.write record) backing sameMessages
  change MessageMove projection.key (projection.view before) before.writes (projection.eventsAt entry)
    (projection.view after) after.writes
  rw [projection.view_local before database, projection.view_local after activeDatabase, sameScenario,
    sameRows, appended]
  simp only [ite_eq_left recipient]
  change before.messagePhase = (if messageAttemptSeen part before.writes record then .writing checked.reservation
    else .reserved checked.reservation) at beforePhase
  change after.messagePhase = (if messageAttemptSeen part before.writes record || record.possiblyEffective
    then .writing checked.reservation else .reserved checked.reservation) at afterPhase
  obtain ⟨_, matched⟩ := authority.matches_after_inserts projection checked (move := entry) previousRows target covered
  rw [congrArg projection.owner owner] at matched
  by_cases seen : messageAttemptSeen part before.writes record = true
  · have first : firstMessageEffect projection.key before.writes record = none := by
      simpa [seen] using firstEffect
    by_cases effective : record.possiblyEffective = true
    · have event : projection.eventsAt entry = some .suffix := by
        simp [entry, MessageProjection.eventsAt, messageMicrostep, database, recipient, first, guard,
          beforePhase, seen, stage, effective]
      simp only [beforePhase, afterPhase, seen, Bool.true_or, ite_true, MessageProjection.phase,
        event, MessageView.ofRows]
      exact .laterWrite first (.suffix matched)
    · have event : projection.eventsAt entry = none := by
        simp [entry, MessageProjection.eventsAt, messageMicrostep, database, recipient, first, guard,
          beforePhase, seen, stage, effective]
      simp only [beforePhase, afterPhase, seen, Bool.true_or, ite_true, event]
      exact .idleRecord first
  · by_cases effective : record.possiblyEffective = true
    · have first : firstMessageEffect projection.key before.writes record = some (part.message, part.part) := by
        simpa [seen, effective] using firstEffect
      have event : projection.eventsAt entry = some (.write part.message.toNat part.part) := by
        simp [entry, MessageProjection.eventsAt, messageMicrostep, database, recipient, first, guard]
      have unseen : messageAttemptSeen part before.writes record = false := Bool.eq_false_iff.mpr seen
      simp only [beforePhase, afterPhase, unseen, effective, Bool.false_or, Bool.false_eq_true, ite_false,
        ite_true, MessageProjection.phase, event, MessageView.ofRows]
      exact .firstWrite positive first (.write matched)
    · have first : firstMessageEffect projection.key before.writes record = none := by
        simpa [effective] using firstEffect
      have event : projection.eventsAt entry = none := by
        simp [entry, MessageProjection.eventsAt, messageMicrostep, database, recipient, first, guard,
          beforePhase, seen]
      have unseen : messageAttemptSeen part before.writes record = false := Bool.eq_false_iff.mpr seen
      have noEffect : record.possiblyEffective = false := Bool.eq_false_iff.mpr effective
      simp only [beforePhase, afterPhase, unseen, noEffect, Bool.false_or, Bool.false_eq_true, ite_false, event]
      exact .idleRecord first

theorem activeWrite_complete_has_effect (active : ActiveWrite) (write : WriteRequest)
    (result : WriteResult) (next : ActiveWrite) (id : RequestId)
    (accepted : active.advance write result = .ok (.complete next)) :
    (⟨id, write, result⟩ : WriteRecord).possiblyEffective = true := by
  cases result with
  | possibleIO => rfl
  | accepted count =>
    by_cases empty : count = 0
    · simp only [ActiveWrite.advance, empty, ite_true] at accepted
      split at accepted <;> (first | contradiction | cases accepted)
    · simp [WriteRecord.possiblyEffective, Nat.pos_of_ne_zero empty]
  | failed =>
    simp only [ActiveWrite.advance] at accepted
    split at accepted <;> (first | contradiction | cases accepted)
  | noIO =>
    cases target : active.target <;> simp [ActiveWrite.advance, target] at accepted <;>
      split at accepted <;> cases accepted

def notificationRecord (state : State) (turn : Turn) (id : RequestId) (write : WriteRequest)
    (result : WriteResult) (next : Notification) : State :=
  let logged := recordWrite state id write result
  journal state { logged.1 with notification := some next } turn (.write logged.2)

theorem notificationRecord_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (id : RequestId) (write : WriteRequest) (result : WriteResult) (active next : Notification)
    (running : state.status = .running) (unfenced : state.fenced = false) (idleAccounting : state.pending = none)
    (inProgress : state.notification = some active) (sameReservation : next.reservation = active.reservation)
    (effective : next.effective = (active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective))
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (authority : RequestAuthority) (checked : ValidatedPreview authority.owner authority.observedOwner authority.paneLocked)
    (owner : authority.owner = state.scenario.owner) (authorized : checked.reservation = active.reservation)
    (target : active.reservation.recipient = projection.key.recipient) (positive : 0 < active.reservation.id)
    (priorRows : ∃ appended, state.queued = checked.rows ++ appended)
    (covered : ∀ row ∈ Messaging.sqlQueue active.reservation.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (stage : write.stage = .literal)
    (addressed : write.target = .message ⟨projection.key, active.reservation.id,
      (active.reservation.plan (projection.owner state.scenario.owner) projection.reservationTime).part⟩)
    (effectHistory : active.effective = messageAttemptSeen ⟨projection.key, active.reservation.id,
      (active.reservation.plan (projection.owner state.scenario.owner) projection.reservationTime).part⟩
      state.writes ⟨id, write, result⟩) :
    projection.Advance state (notificationRecord state turn id write result next) := by
  let after := { (recordWrite state id write result).1 with notification := some next }
  unfold notificationRecord
  apply literalJournal_advance projection state after turn ⟨id, write, result⟩ authority checked
    rfl rfl rfl rfl database recipient owner (by simpa [authorized] using target)
    (by simpa [authorized] using positive) priorRows
    (by simpa [authorized] using covered) stage (by simpa [authorized] using addressed)
  · simp [State.messagePhase, running, unfenced, idleAccounting, inProgress, authorized, effectHistory]
  · simp [after, State.messagePhase, recordWrite, running, unfenced, idleAccounting, authorized, sameReservation,
      effective, effectHistory]

theorem activeWrite_advance_valid (active : ActiveWrite) (write : WriteRequest) (result : WriteResult)
    (target : write.target = active.target) (stage : write.stage = .literal) (attempt : write.attempt = active.attempt)
    (offset : write.offset = active.offset) (bytes : write.bytes = active.literal.bytes.drop active.offset)
    (valid : Response.matches (.ptyWrite write) (.write result) = true) :
    ∃ advanced, active.advance write result = .ok advanced := by
  cases result with
  | noIO | failed | possibleIO => simp [ActiveWrite.advance, target, stage, attempt, offset, bytes] <;> exact ⟨_, rfl⟩
  | accepted count =>
    have fits : count ≤ write.bytes.length := by simpa [Response.matches] using valid
    have within : ¬active.literal.bytes.length - active.offset < count := by
      simpa only [bytes, List.length_drop] using Nat.not_lt.mpr fits
    by_cases zero : count = 0
    · simp [ActiveWrite.advance, target, stage, attempt, offset, bytes, zero] <;> exact ⟨_, rfl⟩
    · simp [ActiveWrite.advance, target, stage, attempt, offset, bytes, zero, within] <;> exact ⟨_, rfl⟩

theorem request_response_matches (state : State) (turn : Turn) (operation : Request)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked))
    (valid : turn.validReplySupply = true) :
    Response.matches operation (request state turn operation preview).response = true := by
  unfold Turn.validReplySupply at valid
  have all := (Bool.and_eq_true_iff.mp valid).2
  cases found : turn.replies.find? (fun entry => entry.id == state.nextId && entry.request == operation) with
  | none => cases operation <;> simp [request, found, Response.matches]
  | some entry =>
    have member := List.mem_of_find?_eq_some found
    have selected : (entry.id == state.nextId && entry.request == operation) = true :=
      List.find?_some (p := fun candidate : Reply => candidate.id == state.nextId && candidate.request == operation) found
    have operationMatches := (Bool.and_eq_true_iff.mp selected).2
    have same : entry.request = operation := beq_iff_eq.mp operationMatches
    simpa [request, found, same] using List.all_eq_true.mp all entry member

theorem writeResult_matches (write : WriteRequest) (response : Response) (result : WriteResult)
    (valid : Response.matches (.ptyWrite write) response = true) (resolved : writeResult response = some result) :
    Response.matches (.ptyWrite write) (.write result) = true := by
  cases response <;> simp [writeResult] at resolved
  all_goals (subst result; first | exact valid | rfl)

theorem resolveNotificationWrite_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (active : Notification) (id : RequestId) (write : WriteRequest) (result : WriteResult) (part : MessagePart)
    (target : write.target = .message part)
    (valid : ∃ next, active.write.advance write result = .ok next)
    (recorded : ∀ next : Notification, next.reservation = active.reservation →
      next.effective = (active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective) →
      projection.Advance state (notificationRecord state turn id write result next))
    (completion : ∀ next, active.write.advance write result = .ok (.complete next) →
      let completed := { active with write := next, effective := true }
      projection.Advance (notificationRecord state turn id write result completed)
        (completeNotification (notificationRecord state turn id write result completed) turn completed part).1)
    (stop : ∀ unknown, active.write.advance write result = .ok (.stopped unknown) →
      let stopped := { active with effective := active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective }
      projection.Advance (notificationRecord state turn id write result stopped)
        (stopNotification (notificationRecord state turn id write result stopped) turn stopped unknown).1) :
    projection.Advance state (resolveNotificationWrite state turn active id write result).1 := by
  obtain ⟨advanced, observed⟩ := valid
  cases advanced with
  | pending next =>
    simp only [resolveNotificationWrite, observed]
    let updated := { active with
      write := next
      effective := active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective }
    exact recorded updated rfl rfl
  | complete next =>
    simp only [resolveNotificationWrite, observed, target]
    have effective := activeWrite_complete_has_effect active.write write result next id observed
    exact (recorded { active with write := next, effective := true } rfl
      (by simp only [effective, Bool.or_true])).trans (completion next observed)
  | stopped unknown =>
    simp only [resolveNotificationWrite, observed]
    let updated := { active with effective := active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective }
    exact (recorded updated rfl rfl).trans (stop unknown observed)

attribute [spec_entry] literalJournal_advance notificationRecord_advance activeWrite_advance_valid
  resolveNotificationWrite_advance

end Runner
