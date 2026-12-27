import Spec.Runner.MessagingProjection

namespace Runner

private theorem stop_stutter (projection : MessageProjection) (before after : State)
    (scenario : after.scenario = before.scenario) (phase : after.messagePhase = before.messagePhase)
    (rows : after.queued = before.queued) (writes : after.writes = before.writes)
    (messages : after.messages = before.messages) : projection.Advance before after := by
  refine ⟨[], by simp [MessageProjection.events, messages], ?_⟩
  unfold MessageProjection.view
  rw [scenario, phase, rows, writes]
  exact .empty

private def stopAction (r : Queue.Reservation) (stamp : Option String)
    (result : TransactionResult) : MessageAction :=
  match stamp with
  | some atTime => .interrupt r atTime result
  | none => .release r result

private def stopQueue (rows : List Storage.MessageRow) (r : Queue.Reservation)
    (stamp : Option String) : Except Queue.Error (List Storage.MessageRow) :=
  stamp.elim (Queue.release rows r) (Queue.uncertain rows r)

private def stopSource (r : Queue.Reservation) (stamp : Option String) : MessagePhase :=
  stamp.elim (.reserved r) (fun _ => .writing r)

private def stopFailure (stamp : Option String) : Messaging.Failure :=
  stamp.elim .failedRelease (fun _ => .ambiguousCommit)

private theorem stop_rows_changed (projection : MessageProjection) (before : State)
    (r : Queue.Reservation) (stamp : Option String) {after : List Storage.MessageRow}
    (stored : stopQueue before.queued r stamp = .ok after) : before.queued ≠ after := by
  obtain ⟨time, reserved, _, changed⟩ := Queue.stop_projects projection.creationTimestamps
    projection.creationShift projection.reservationTime (projection.owner before.scenario.owner)
    r stamp (before.queueSnapshot r.recipient) stored
  intro same
  rw [← same] at changed
  have atId := congrFun changed ((r.plan (projection.owner before.scenario.owner) projection.reservationTime).id)
  rw [reserved] at atId
  simp [Messaging.put] at atId

private theorem stop_failed_move (projection : MessageProjection) (before after : State) (turn : Turn)
    (action : MessageAction) (effect : MessageRows before.queued action after.queued)
    (reason : Messaging.Failure)
    (database : projection.key.database = before.scenario.owner.database)
    (selected : projection.key.recipient = before.scenario.recipient)
    (sameScenario : after.scenario = before.scenario) (sameRows : after.queued = before.queued)
    (sameWrites : after.writes = before.writes) (fenced : after.messagePhase = .fenced)
    (event : projection.eventsAt (messageMicrostep before after turn action effect) = some (.fence reason)) :
    MessageMove projection.key (projection.view before) before.writes
      (projection.eventsAt (messageMicrostep before after turn action effect))
      (projection.view after) after.writes := by
  rw [event]
  unfold MessageProjection.view
  rw [sameScenario, sameRows, sameWrites, fenced]
  simp only [database, selected, ite_true, MessageProjection.phase]
  exact .quiet .fence (by intro id part impossible; nomatch impossible)

theorem stop_fence_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (database : state.scenario.owner.database = projection.key.database)
    (recipient : state.scenario.recipient = projection.key.recipient)
    (running : state.status = .running) :
    projection.Advance state (journal state (fence state state.scenario.owner).1 turn .fence) := by
  let after := (fence state state.scenario.owner).1
  have fenced : after.messagePhase = .fenced := by simp [after, fence, State.messagePhase, running]
  apply journal_advance projection state after turn .fence .unchanged rfl
  apply stop_failed_move projection state after turn .fence .unchanged .ownerMismatch
    database.symm recipient.symm rfl rfl rfl fenced
  simp [MessageProjection.eventsAt, messageMicrostep, guard, database, recipient, fenced]

private theorem stop_failed_advance (projection : MessageProjection) (before after : State)
    (turn : Turn) (r : Queue.Reservation) (stamp : Option String) (result : TransactionResult)
    (effect : MessageRows before.queued (stopAction r stamp result) after.queued)
    (database : before.scenario.owner.database = projection.key.database)
    (recipient : before.scenario.recipient = projection.key.recipient)
    (sameScenario : after.scenario = before.scenario) (sameRows : after.queued = before.queued)
    (sameWrites : after.writes = before.writes) (sameMessages : after.messages = before.messages)
    (fenced : after.messagePhase = .fenced) :
    projection.Advance before (journal before after turn (stopAction r stamp result) effect) := by
  apply journal_advance projection before after turn _ effect sameMessages
  apply stop_failed_move projection before after turn _ effect (stopFailure stamp) database.symm recipient.symm
    sameScenario sameRows sameWrites fenced
  cases stamp <;> simp [MessageProjection.eventsAt, messageMicrostep, guard, database, recipient,
    sameRows, fenced, stopAction, stopFailure]

private theorem stop_committed_advance (projection : MessageProjection) (before after : State)
    (turn : Turn) (r : Queue.Reservation) (stamp : Option String) (result : TransactionResult)
    (effect : MessageRows before.queued (stopAction r stamp result) after.queued)
    (database : before.scenario.owner.database = projection.key.database)
    (recipient : before.scenario.recipient = projection.key.recipient)
    (target : r.recipient = projection.key.recipient)
    (sameScenario : after.scenario = before.scenario) (sameWrites : after.writes = before.writes)
    (sameMessages : after.messages = before.messages) (source : before.messagePhase = stopSource r stamp)
    (destination : after.messagePhase = if result = .committed then .idle else .fenced)
    (verified : turn.owner = .verified before.scenario.owner)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient before.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (validated : Queue.validate before.queued r = .ok ())
    (stored : stopQueue before.queued r stamp = .ok after.queued)
    (persisted : result.didCommit = true) :
    projection.Advance before (journal before after turn (stopAction r stamp result) effect) := by
  have changed := stop_rows_changed projection before r stamp stored
  let owner := projection.owner before.scenario.owner
  let observation : Messaging.Observation :=
    ⟨owner, turn.owner == .verified before.scenario.owner,
      turn.owner == .verified before.scenario.owner, stamp.isNone, false⟩
  have owns : observation.owns owner := by simp [observation, verified, Messaging.Observation.owns]
  have kind : result = .committed ∨ result = .lostReply true := by
    cases result with
    | lostReply commit => cases commit <;> simp_all [TransactionResult.didCommit]
    | _ => simp_all [TransactionResult.didCommit]
  apply journal_advance projection before after turn _ effect sameMessages
  unfold MessageProjection.view
  rw [sameScenario, sameWrites, source, destination]
  simp only [database.symm, recipient.symm, ite_true]
  rcases kind with confirmed | lost <;> subst result <;> cases stamp with
  | none =>
    have zero : observation.zeroBytes = true := rfl
    simp [MessageProjection.eventsAt, messageMicrostep, guard, database, recipient, changed,
      stopAction, stopSource, MessageProjection.phase]
    let moved := fun ack => MessageMove.release projection.key projection.creationTimestamps
        projection.creationShift projection.reservationTime owner r observation ack
        (records := before.writes) target owns zero (before.queueSnapshot _) covered validated stored
    first | exact moved .confirmed | exact moved .lost
  | some atTime =>
    simp [MessageProjection.eventsAt, messageMicrostep, guard, database, recipient, changed,
      stopAction, stopSource, MessageProjection.phase]
    let moved := fun ack => MessageMove.interrupt projection.key projection.creationTimestamps
        projection.creationShift projection.reservationTime owner r observation atTime ack
        (records := before.writes) target owns (before.queueSnapshot _) covered validated stored
    first | exact moved .confirmed | exact moved .lost

theorem stopNotification_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (active : Notification) (unknown : Bool)
    (database : state.scenario.owner.database = projection.key.database)
    (recipient : state.scenario.recipient = projection.key.recipient)
    (target : active.reservation.recipient = projection.key.recipient)
    (running : state.status = .running) (unfenced : state.fenced = false)
    (noPending : state.pending = none)
    (notification : state.notification.map (fun n => (n.reservation, n.effective)) =
      some (active.reservation, active.effective))
    (frozen : state.frozen.map (·.reservation) = some active.reservation)
    (validated : Queue.validate state.queued active.reservation = .ok ())
    (covered : ∀ row ∈ Messaging.sqlQueue active.reservation.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (knownWrite : unknown = true → active.attemptedAt.isSome = true → active.effective = true) :
    projection.Advance state (stopNotification state turn active unknown).1 := by
  have source : state.messagePhase = if active.effective then .writing active.reservation
      else .reserved active.reservation := by
    cases present : state.notification with
    | none => simp [present] at notification
    | some actual =>
      have aligned : actual.reservation = active.reservation ∧ actual.effective = active.effective := by
        simpa [present] using notification
      simp [State.messagePhase, running, unfenced, noPending, present, aligned.1, aligned.2]
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases blocked : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left blocked]
    exact stop_fence_advance projection state turn database recipient running
  rw [ite_eq_right blocked]
  have verified : turn.owner = .verified state.scenario.owner := by
    by_cases different : turn.owner = .verified state.scenario.owner
    · exact different
    · exact False.elim (blocked (by simp [State.owns, different]))
  by_cases reuse : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left reuse]
    have zero : active.effective = false := by
      cases effective : active.effective with
      | false => rfl
      | true => simp [effective] at reuse
    have phase : ({ state with notification := none } : State).messagePhase = state.messagePhase := by
      cases installed : state.frozen with
      | none => simp [installed] at frozen
      | some value =>
        have pinned : value.reservation = active.reservation := by simpa [installed] using frozen
        rw [source]
        simp [State.messagePhase, running, unfenced, noPending, pinned, zero]
    exact stop_stutter projection state _ rfl phase rfl rfl rfl
  rw [ite_eq_right reuse]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact stop_fence_advance projection state turn database recipient running
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := request state turn planned.1
  have exchange : projection.Advance state sent.state := stop_stutter projection state _ rfl rfl rfl rfl rfl
  let crashed := sent.response == Response.processLost
  change projection.Advance state (if crashed then (_ : State × List Effect) else _).1
  split
  · exact exchange.trans (stop_fence_advance projection sent.state turn database recipient running)
  let result := match sent.response with
    | .storage result => result
    | _ => .failed
  let action := stopAction active.reservation attempt result
  have storedAs : planned.2 = stopQueue state.queued active.reservation attempt := by
    unfold planned stopQueue
    cases attempt <;> rfl
  have selected : sent.state.messagePhase = stopSource active.reservation attempt := by
    change state.messagePhase = _
    rw [source]
    by_cases possible : (unknown || active.effective) = true
    · have stamped : active.attemptedAt.isSome = true := by
        cases stamp : active.attemptedAt <;> simp [possible, stamp] at missing ⊢
      have effective : active.effective = true := by
        cases unsure : unknown
        · simpa [unsure] using possible
        · exact knownWrite unsure stamped
      cases timestamp : active.attemptedAt with
      | none => simp [timestamp] at stamped
      | some stamp =>
        have time : attempt = some stamp := by rw [show attempt = if unknown || active.effective then
          active.attemptedAt else none from rfl, ite_eq_left possible, timestamp]
        simp [effective, time, stopSource]
    · have effective : active.effective = false := by
        cases e : active.effective with
        | false => rfl
        | true => simp [e] at possible
      have time : attempt = none := by
        exact ite_eq_right possible
      simp [effective, time, stopSource]
  have finish (next : State) (recorded : List Effect)
      (step : projection.Advance state next ∧ next.scenario = state.scenario) :
      projection.Advance state (match closeInterrupted active.write turn.now unknown with
       | .ok closing => ({ next with closing }, sent.effect :: recorded)
       | .error cause => (journalCrash next { next with status := .completed 1 } turn,
           sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    apply step.1.trans
    split
    · exact stop_stutter projection next _ rfl rfl rfl rfl rfl
    · exact crashJournal_advance projection next { next with status := .completed 1 } turn
        (step.2 ▸ database.symm) rfl rfl rfl rfl (by simp [State.messagePhase])
  have occupied (next : State) (step : projection.Advance state next ∧ next.scenario = state.scenario) :
      let after := if unknown || active.effective then
        match active.write.target with
        | .message part => { next with occupied := some { part }, enter := none }
        | _ => next
        else next
      projection.Advance state after ∧ after.scenario = state.scenario := by
    dsimp only
    split
    · cases active.write.target <;> exact ⟨step.1.trans
        (stop_stutter projection next _ rfl rfl rfl rfl rfl), step.2⟩
    · exact step
  let supported (updated : { after : State // MessageRows sent.state.queued action after.queued } × List Effect) :=
    projection.Advance sent.state (journal sent.state updated.1.val turn action updated.1.property) ∧
      updated.1.val.scenario = sent.state.scenario
  have log (updated : { after : State // MessageRows sent.state.queued action after.queued } × List Effect)
      (step : supported updated) :
      projection.Advance state (journal sent.state updated.1.val turn action updated.1.property) ∧
        (journal sent.state updated.1.val turn action updated.1.property).scenario = state.scenario :=
    ⟨exchange.trans step.1, step.2⟩
  have failed (after : State) (effect : MessageRows sent.state.queued action after.queued)
      (sameRows : after.queued = sent.state.queued) (sameScenario : after.scenario = sent.state.scenario)
      (sameWrites : after.writes = sent.state.writes) (sameMessages : after.messages = sent.state.messages)
      (fenced : after.messagePhase = .fenced) :
      projection.Advance sent.state (journal sent.state after turn action effect) ∧
        after.scenario = sent.state.scenario := by
    exact ⟨stop_failed_advance projection sent.state after turn active.reservation attempt result effect
      database recipient sameScenario sameRows sameWrites sameMessages fenced, sameScenario⟩
  have committed (after : State) (effect : MessageRows sent.state.queued action after.queued)
      (stored : planned.2 = .ok after.queued) (sameScenario : after.scenario = sent.state.scenario)
      (sameWrites : after.writes = sent.state.writes) (sameMessages : after.messages = sent.state.messages)
      (phase : after.messagePhase = if result = .committed then .idle else .fenced)
      (persisted : result.didCommit = true) :
      projection.Advance sent.state (journal sent.state after turn action effect) ∧
        after.scenario = sent.state.scenario := by
    exact ⟨stop_committed_advance projection sent.state after turn active.reservation attempt result effect
      database recipient target sameScenario sameWrites sameMessages selected phase verified covered validated
      (storedAs.symm.trans stored) persisted, sameScenario⟩
  apply finish
  apply occupied
  refine log _ ?_
  split
  · rename_i rows stored
    by_cases confirmed : result = .committed
    · have branch := confirmed
      dsimp only [result, sent, planned, attempt] at branch
      erw [dite_eq_left branch]
      refine committed _ _ stored rfl rfl rfl ?_ ?_
      · rw [ite_eq_left confirmed]
        change (if state.status != .running then MessagePhase.down else if state.fenced then .fenced
          else if let some pending := state.pending then .pending pending else .idle) = .idle
        simp [running, unfenced, noPending]
      · simp [confirmed, TransactionResult.didCommit]
    · have branch := confirmed
      dsimp only [result, sent, planned, attempt] at branch
      erw [dite_eq_right branch]
      by_cases persisted : result.didCommit = true
      · have branch := persisted
        dsimp only [result, sent, planned, attempt] at branch
        erw [dite_eq_left branch]
        refine committed _ _ stored rfl rfl rfl ?_ persisted
        rw [ite_eq_right confirmed]
        change (if state.status != .running then MessagePhase.down else .fenced) = .fenced
        simp [running]
      · have branch := persisted
        dsimp only [result, sent, planned, attempt] at branch
        erw [dite_eq_right branch]
        refine failed _ _ rfl rfl rfl rfl ?_
        change (if state.status != .running then MessagePhase.down else .fenced) = .fenced
        simp [running]
  · refine failed _ _ rfl rfl rfl rfl ?_
    change (if state.status != .running then MessagePhase.down else .fenced) = .fenced
    simp [running]

theorem stopNotification_fields (state : State) (turn : Turn) (active : Notification) (unknown : Bool) :
    let next := (stopNotification state turn active unknown).1
    next.scenario = state.scenario ∧ next.writes = state.writes := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases blocked : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left blocked]
    exact ⟨rfl, rfl⟩
  rw [ite_eq_right blocked]
  by_cases reuse : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left reuse]
    exact ⟨rfl, rfl⟩
  rw [ite_eq_right reuse]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  by_cases missing : ((unknown || active.effective) && attempt.isNone) = true
  · rw [ite_eq_left missing]
    exact ⟨rfl, rfl⟩
  rw [ite_eq_right missing]
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := request state turn planned.1
  let fields := fun next : State => next.scenario = state.scenario ∧ next.writes = state.writes
  let crashed := sent.response == Response.processLost
  change fields (if crashed then (_ : State × List Effect) else _).1
  split
  · exact ⟨rfl, rfl⟩
  have finish (next : State) (effects : List Effect) (stable : fields next) :
      fields (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with closing }, effects)
        | .error cause => (journalCrash next { next with status := .completed 1 } turn,
            effects ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split <;> exact stable
  have occupy (next : State) (stable : fields next) :
      fields (if unknown || active.effective then
        match active.write.target with
        | .message part => { next with occupied := some { part }, enter := none }
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact stable
    · exact stable
  have logged (before after : State) (action : MessageAction)
      (proof : MessageRows before.queued action after.queued) (stable : fields after) :
      fields (journal before after turn action proof) := stable
  apply finish
  apply occupy
  apply logged
  repeat' first | exact ⟨rfl, rfl⟩ | split

attribute [spec_entry] stopNotification_advance stopNotification_fields stop_fence_advance

end Runner
