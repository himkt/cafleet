import Spec.Runner.MessagingProjection

namespace Runner

private theorem complete_exists {rows : List Storage.MessageRow} {reservation : Queue.Reservation}
    (validated : Queue.validate rows reservation = .ok ()) (stamp : String) :
    ∃ after, Queue.complete rows reservation stamp = .ok after := by
  cases progress : Queue.checkProgress reservation false with
  | error cause =>
    simp only [Queue.validate, progress] at validated
    nomatch validated
  | ok done =>
    cases done
    cases found : Queue.expected rows reservation with
    | error cause =>
      simp only [Queue.validate, progress, found] at validated
      nomatch validated
    | ok row =>
      simp only [Queue.complete, progress, found]
      exact ⟨_, rfl⟩

private theorem complete_changes {rows after : List Storage.MessageRow}
    {reservation : Queue.Reservation} {stamp : String}
    (snapshot : Queue.Snapshot rows reservation.recipient)
    (completed : Queue.complete rows reservation stamp = .ok after) : rows ≠ after := by
  intro same
  obtain ⟨timestamp, previous, changed⟩ :=
    Queue.complete_projects [] 0 (fun _ => 0) 0 reservation stamp snapshot completed
  rcases changed with ⟨_, replaced⟩ | ⟨_, replaced⟩
  · rw [← same] at replaced
    have atId := congrFun replaced (reservation.plan 0 (fun _ => 0)).id
    simp [Messaging.put, previous] at atId
  · rw [← same] at replaced
    have atId := congrFun replaced (reservation.plan 0 (fun _ => 0)).id
    simp only [Messaging.put, ite_true, previous] at atId
    have progress := congrArg Messaging.Reservation.written
      (Option.some.inj (congrArg Messaging.Row.reservation (Option.some.inj atId)))
    simp only [Messaging.Plan.next, Messaging.Plan.part] at progress
    omega

private def responseForAck : Messaging.Ack → Response
  | .confirmed => .storage .committed
  | .lost => .storage (.lostReply true)

private theorem accountCommit_advance (projection : MessageProjection) (state : State)
    (turn : Turn) (pending : Accounting) (ack : Messaging.Ack)
    (database : state.scenario.owner.database = projection.key.database)
    (localRecipient : state.scenario.recipient = projection.key.recipient)
    (recipient : pending.reservation.recipient = projection.key.recipient)
    (owner : pending.owner = state.scenario.owner) (observed : turn.owner = .verified state.scenario.owner)
    (running : state.status = .running) (live : state.fenced = false)
    (waiting : state.pending = some pending) (notification : state.notification = none)
    (frozen : ∃ part, state.frozen = some part ∧ part.reservation = pending.reservation)
    (validated : Queue.validate state.queued pending.reservation = .ok ())
    (covered : ∀ row ∈ Messaging.sqlQueue pending.reservation.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    let reply := responseForAck ack
    let after := (applyAccounting state pending reply).1
    projection.Advance state
      (journal state after turn (.account pending reply) (applyAccounting_rowEffect state pending reply)) := by
  let reply := responseForAck ack
  let after := (applyAccounting state pending reply).1
  let rowEffect := applyAccounting_rowEffect state pending reply
  let move := messageMicrostep state after turn (.account pending reply) rowEffect
  obtain ⟨rows, completed⟩ := complete_exists validated pending.completedAt
  have result := applyAccounting_result state pending reply
  have sameMessages : after.messages = state.messages := result.1
  have sameWrites : after.writes = state.writes := result.2.1
  have sameScenario : after.scenario = state.scenario := result.2.2.1
  have rowsMatch : after.queued = rows := by
    cases ack <;> simp only [after, reply, responseForAck, applyAccounting] <;> split <;> simp_all <;> rfl
  have phaseBefore : state.messagePhase = .pending pending := by
    simp [State.messagePhase, running, live, waiting]
  have phaseAfter : after.messagePhase = match ack with
      | .lost => .fenced
      | .confirmed => if (pending.reservation.written + 1).toNat = pending.reservation.total.toNat then .idle
        else .reserved { pending.reservation with written := pending.reservation.written + 1 } := by
    obtain ⟨part, existsPart, sameReservation⟩ := frozen
    obtain ⟨_, _, _, nonneg, progress⟩ := Queue.validated_reservation validated
    cases ack with
    | lost =>
      simp only [after, reply, responseForAck, applyAccounting]
      split <;> simp_all [fence, State.messagePhase]
    | confirmed =>
      by_cases final : pending.reservation.written + 1 = pending.reservation.total
      · have projected := congrArg Int.toNat final
        simp only [after, reply, responseForAck, applyAccounting]
        split <;> simp_all [State.messagePhase]
      · have more : pending.reservation.written + 1 < pending.reservation.total := by omega
        have projected : (pending.reservation.written + 1).toNat ≠ pending.reservation.total.toNat := by omega
        simp only [after, reply, responseForAck, applyAccounting]
        split <;> simp_all [State.messagePhase]
  have saved : Queue.complete state.queued pending.reservation pending.completedAt = .ok after.queued := by
    rw [rowsMatch]
    exact completed
  have updated : state.queued ≠ after.queued :=
    complete_changes (state.queueSnapshot pending.reservation.recipient) saved
  have moved : MessageMove projection.key (projection.microstepView move false) state.writes
      (projection.eventsAt move) (projection.microstepView move true) state.writes := by
    have authority := observed.trans (congrArg OwnerObservation.verified owner.symm)
    have unchangedOwner := congrArg Scenario.owner sameScenario
    cases ack with
    | confirmed =>
      exact projection.account_move move state.writes pending .confirmed rfl database localRecipient
        recipient owner unchangedOwner phaseBefore phaseAfter authority
        (state.queueSnapshot pending.reservation.recipient) covered validated saved updated
    | lost =>
      exact projection.account_move move state.writes pending .lost rfl database localRecipient
        recipient owner unchangedOwner phaseBefore phaseAfter authority
        (state.queueSnapshot pending.reservation.recipient) covered validated saved updated
  apply journal_advance projection state after turn (.account pending reply) rowEffect sameMessages
  simpa [MessageProjection.view, MessageProjection.microstepView, move, messageMicrostep,
    database, localRecipient, sameScenario, sameWrites] using moved

private theorem accountStable_advance (projection : MessageProjection) (state : State)
    (turn : Turn) (pending : Accounting) (reply : Response) (event : Option Messaging.Event)
    (same : (applyAccounting state pending reply).1 = state)
    (selected : projection.eventsAt
      (messageMicrostep state (applyAccounting state pending reply).1 turn (.account pending reply)
        (applyAccounting_rowEffect state pending reply)) = event)
    (move : MessageMove projection.key (projection.view state) state.writes event
      (projection.view state) state.writes) :
    projection.Advance state
      (journal state (applyAccounting state pending reply).1 turn (.account pending reply)
        (applyAccounting_rowEffect state pending reply)) := by
  apply journal_advance _ _ _ _ _ _ (by rw [same])
  rw [selected]
  simpa only [same] using move

private theorem accountFence_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (pending : Accounting) (reply : Response) (cause : Messaging.Failure)
    (database : state.scenario.owner.database = projection.key.database)
    (localRecipient : state.scenario.recipient = projection.key.recipient)
    (running : state.status = .running)
    (fenced : (applyAccounting state pending reply).1 = (fence state pending.owner).1)
    (selected : projection.eventsAt
      (messageMicrostep state (applyAccounting state pending reply).1 turn (.account pending reply)
        (applyAccounting_rowEffect state pending reply)) = some (.fence cause)) :
    projection.Advance state
      (journal state (applyAccounting state pending reply).1 turn (.account pending reply)
        (applyAccounting_rowEffect state pending reply)) := by
  apply journal_advance _ _ _ _ _ _ (by rw [fenced]; rfl)
  have phase : (fence state pending.owner).1.messagePhase = .fenced := by
    simp [fence, State.messagePhase, running]
  have view : projection.view (fence state pending.owner).1 =
      ⟨(projection.view state).rows, .fenced⟩ := by
    simp only [projection.view_local (fence state pending.owner).1 database.symm,
      projection.view_local state database.symm]
    change MessageView.ofRows _ _ _ _ state.queued
      (if projection.key.recipient = state.scenario.recipient then
        projection.phase state.scenario.owner (fence state pending.owner).1.messagePhase else .idle 0) = _
    rw [ite_eq_left localRecipient.symm, phase]
    rfl
  rw [selected, fenced, view]
  exact .quiet .fence (by intro id part impossible; nomatch impossible)

theorem journalApplyAccounting_advance (projection : MessageProjection) (state : State)
    (turn : Turn) (pending : Accounting) (reply : Response)
    (database : state.scenario.owner.database = projection.key.database)
    (localRecipient : state.scenario.recipient = projection.key.recipient)
    (recipient : pending.reservation.recipient = projection.key.recipient)
    (owner : pending.owner = state.scenario.owner) (observed : turn.owner = .verified state.scenario.owner)
    (running : state.status = .running) (live : state.fenced = false)
    (waiting : state.pending = some pending) (notification : state.notification = none)
    (frozen : ∃ part, state.frozen = some part ∧ part.reservation = pending.reservation)
    (validated : Queue.validate state.queued pending.reservation = .ok ())
    (covered : ∀ row ∈ Messaging.sqlQueue pending.reservation.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance state
      (journal state (applyAccounting state pending reply).1 turn (.account pending reply)
        (applyAccounting_rowEffect state pending reply)) := by
  have committed := accountCommit_advance projection state turn pending .confirmed database localRecipient
    recipient owner observed running live waiting notification frozen validated covered
  have lost := accountCommit_advance projection state turn pending .lost database localRecipient
    recipient owner observed running live waiting notification frozen validated covered
  have contention : MessageMove projection.key (projection.view state) state.writes (some .contention)
      (projection.view state) state.writes := by
    have phase : state.messagePhase = .pending pending := by
      simp [State.messagePhase, running, live, waiting]
    have step := MessageMove.contention projection.key (projection.view state).rows
      (pending.reservation.plan (projection.owner pending.owner) projection.reservationTime)
      (projection.completionTime pending.completedAt) state.writes ⟨0, false, false, false, true⟩ rfl
    simpa [MessageProjection.view, MessageView.ofRows, database, localRecipient, phase,
      MessageProjection.phase] using step
  cases reply with
  | noResponse =>
    refine accountStable_advance projection state turn pending _ none rfl ?_ .stutter
    simp [MessageProjection.eventsAt, messageMicrostep, database, localRecipient, guard]
  | storage outcome =>
    cases outcome with
    | committed => exact committed
    | lostReply persisted =>
      cases persisted
      · refine accountFence_advance projection state turn pending _ .ambiguousCommit database localRecipient running rfl ?_
        simp [MessageProjection.eventsAt, messageMicrostep, database, localRecipient, guard, applyAccounting,
          fence, State.messagePhase, running] <;> rfl
      · exact lost
    | rolledBack | contention =>
      refine accountStable_advance projection state turn pending _ (some .contention) rfl ?_ contention
      all_goals simp [MessageProjection.eventsAt, messageMicrostep, database, localRecipient, guard]
    | failed =>
      refine accountFence_advance projection state turn pending _ .ambiguousCommit database localRecipient running rfl ?_
      simp [MessageProjection.eventsAt, messageMicrostep, database, localRecipient, guard, applyAccounting,
        fence, State.messagePhase, running] <;> rfl
  | write _ | receipt _ | outstanding | processLost =>
    refine accountFence_advance projection state turn pending _ .permanent database localRecipient running rfl ?_
    all_goals simp [MessageProjection.eventsAt, messageMicrostep, database, localRecipient, guard,
      applyAccounting, fence, State.messagePhase, running]

theorem completeNotification_advance (projection : MessageProjection) (state : State)
    (turn : Turn) (active : Notification) (part : MessagePart)
    (database : state.scenario.owner.database = projection.key.database)
    (localRecipient : state.scenario.recipient = projection.key.recipient)
    (recipient : active.reservation.recipient = projection.key.recipient)
    (running : state.status = .running) (live : state.fenced = false)
    (writing : state.messagePhase = .writing active.reservation)
    (frozen : ∃ next, state.frozen = some next ∧ next.reservation = active.reservation)
    (validated : Queue.validate state.queued active.reservation = .ok ())
    (covered : ∀ row ∈ Messaging.sqlQueue active.reservation.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance state (completeNotification state turn active part).1 := by
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.wallStamp⟩
  let occupied : Occupied := { part }
  let sender := (state.queued.find? (·.id == part.message)).map (·.sender)
  let enter := sender.map fun id =>
    { part
      sender := id
      attempt := active.write.attempt
      literalBoundary := (Terminal.snapshot state.terminal).screenSeq
      bracketed := active.write.literal.bracketed : EnterAuthority }
  let next := { state with pending := some pending, notification := none, occupied := some occupied, enter }
  let installed := journal state next turn (.complete pending)
  let owner := projection.owner state.scenario.owner
  let observation : Messaging.Observation := ⟨owner, true, true, false, false⟩
  have owns : observation.owns owner := ⟨rfl, rfl, rfl⟩
  have completed := MessageMove.complete projection.key projection.creationTimestamps projection.creationShift
    projection.reservationTime owner active.reservation observation (projection.completionTime turn.wallStamp)
    (records := state.writes) recipient owns (state.queueSnapshot active.reservation.recipient) covered validated
  have advance : projection.Advance state installed := by
    apply journal_advance projection state next turn (.complete pending) .unchanged rfl
    have phase : next.messagePhase = .pending pending := by simp [next, State.messagePhase, running, live]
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
      database localRecipient recipient rfl observed running live rfl rfl frozen validated covered
    exact advance.trans (requested.trans accounted)
  · exact advance

attribute [spec_entry] journalApplyAccounting_advance completeNotification_advance

end Runner
