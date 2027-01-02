import Spec.Runner.MessagingProjection

namespace Runner

theorem firstMessageEffect_none_of_seen (key : RecipientKey) (records : List WriteRecord)
    (record : WriteRecord) (notificationDestination : MessageTarget) (target : record.request.target = .message notificationDestination)
    (seen : messageAttemptSeen notificationDestination records record = true) :
    firstMessageEffect key records record = none := by
  simp [firstMessageEffect, target, seen]

private theorem keyJournal_advance (projection : MessageProjection) (before after : State)
    (turn : Turn) (record : WriteRecord) (notLiteral : record.request.stage ≠ .literal)
    (sameScenario : after.scenario = before.scenario) (sameQueue : after.queued = before.queued)
    (samePhase : after.messagePhase = before.messagePhase) (sameMessages : after.messages = before.messages)
    (appended : after.writes = before.writes ++ [record])
    (first : firstMessageEffect projection.key before.writes record = none) :
    projection.Advance before (journal before after turn (.write record)
      (sameQueue.symm ▸ MessageRows.unchanged)) := by
  let rowsEffect : MessageRows before.queued (.write record) after.queued :=
    sameQueue.symm ▸ MessageRows.unchanged
  apply journal_advance projection before after turn (.write record) rowsEffect sameMessages
  have noEvent : projection.eventsAt (messageMicrostep before after turn (.write record) rowsEffect) = none := by
    by_cases database : before.scenario.owner.database = projection.key.database
    · by_cases recipient : before.scenario.recipient = projection.key.recipient
      · cases phase : before.messagePhase <;>
          simp [MessageProjection.eventsAt, messageMicrostep, database, recipient, guard, first, phase, notLiteral]
      · simp [MessageProjection.eventsAt, messageMicrostep, recipient, guard]
    · simp [MessageProjection.eventsAt, messageMicrostep, database, guard]
  rw [noEvent, appended]
  unfold MessageProjection.view
  rw [sameScenario, sameQueue, samePhase]
  exact .idleRecord first

theorem resolveClosing_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (closing : Closing) (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (database : projection.key.database = state.scenario.owner.database) (stage : write.stage = .closePaste)
    (installed : state.closing = some closing)
    (first : firstMessageEffect projection.key state.writes ⟨id, write, result⟩ = none) :
    projection.Advance state (resolveClosing state turn closing id write result).1 := by
  let logged := recordWrite state id write result
  let observed := journal state logged.1 turn (.write logged.2)
  let failed := { observed with delivery := .unreserved none, status := .completed 1 }
  have recorded : projection.Advance state observed :=
    keyJournal_advance projection state logged.1 turn logged.2 (by simp [logged, recordWrite, stage])
      rfl rfl rfl rfl rfl first
  have crashed : projection.Advance observed (journalCrash observed failed turn) :=
    crashJournal_advance projection observed failed turn database rfl rfl rfl rfl rfl
  have phase (cleanup : Option Closing) :
      ({ observed with delivery := .unreserved cleanup } : State).messagePhase = observed.messagePhase := by
    have present : observed.closing = some closing := installed
    cases h : observed.delivery <;> simp [State.closing, h, DeliveryState.closing] at present
    simp [State.messagePhase, State.pending, State.notification, State.frozen, h,
      DeliveryState.pending, DeliveryState.notification, DeliveryState.frozen]
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  apply recorded.trans
  split
  · exact MessageProjection.Advance.frame (projection := projection) rfl rfl (phase _) rfl rfl
  · exact MessageProjection.Advance.frame (projection := projection) rfl rfl (phase _) rfl rfl
  all_goals exact crashed

theorem resolveEnter_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (id : RequestId) (write : WriteRequest) (result : WriteResult) (stage : write.stage = .submit)
    (first : firstMessageEffect projection.key state.writes ⟨id, write, result⟩ = none) :
    projection.Advance state (resolveEnter state turn id write result) := by
  unfold resolveEnter
  dsimp only
  apply keyJournal_advance
  · simp [recordWrite, stage]
  · split <;> rfl
  · split <;> rfl
  · split <;> rfl
  · split <;> rfl
  · split <;> rfl
  · exact first

private theorem request_advance (projection : MessageProjection) (state : State)
    (turn : Turn) (operation : Request) (due : Due := ⟨false, false⟩) :
    projection.Advance state (request state turn operation (due := due)).state := by
  exact MessageProjection.Advance.frame (projection := projection) rfl rfl rfl rfl rfl

theorem abandonOutstandingStep_message_key (turn : Turn) (state : State) (id : RequestId)
    (write : WriteRequest) (target : write.target = .message notificationDestination) (notLiteral : write.stage ≠ .literal) :
    let logged := recordWrite state id write .possibleIO
    abandonOutstandingStep turn state (id, .ptyWrite write) = journal state logged.1 turn (.write logged.2) := by
  have unchanged : state.delivery.abandon write = state.delivery := by
    cases state.delivery <;> simp [DeliveryState.abandon, notLiteral]
  simp only [abandonOutstandingStep, target, recordWrite, unchanged]

theorem abandonKey_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (id : RequestId) (write : WriteRequest) (notLiteral : write.stage ≠ .literal)
    (first : firstMessageEffect projection.key state.writes ⟨id, write, .possibleIO⟩ = none) :
    projection.Advance state (abandonOutstandingStep turn state (id, .ptyWrite write)) := by
  let logged := recordWrite state id write .possibleIO
  have recorded : projection.Advance state logged.1 := by
    refine ⟨[], by simp [MessageProjection.events, logged, recordWrite], ?_⟩
    exact MessageSegment.empty.next (recordWrite_stutter projection state id write .possibleIO first)
  have journaled : projection.Advance state (journal state logged.1 turn (.write logged.2)) :=
    keyJournal_advance projection state logged.1 turn logged.2 notLiteral rfl rfl rfl rfl rfl first
  cases target : write.target with
  | message notificationDestination =>
    rw [abandonOutstandingStep_message_key turn state id write target notLiteral]
    exact journaled
  | ordinary | human | permission => simpa only [abandonOutstandingStep, target] using recorded

theorem serviceClosing_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (database : projection.key.database = state.scenario.owner.database)
    (first : ∀ closing, state.closing = some closing → ∀ write, closing.request turn.now = some write →
      ∀ result, writeResult (request state turn (.ptyWrite write)).response = some result →
        firstMessageEffect projection.key state.writes
          ⟨(request state turn (.ptyWrite write)).id, write, result⟩ = none) :
    projection.Advance state (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i closing present
    split
    · exact .refl ..
    split
    · exact .refl ..
    split
    · rename_i write authorized
      have stage : write.stage = .closePaste := by
        unfold Closing.request at authorized
        split at authorized
        · exact congrArg WriteRequest.stage (Option.some.inj authorized).symm
        · contradiction
      split
      · rename_i lost
        have response : writeResult (request state turn (.ptyWrite write)).response = some .possibleIO := by
          rw [beq_iff_eq.mp lost]
          rfl
        apply (request_advance projection state turn _).trans
        exact abandonKey_advance projection _ turn _ write (by simp [stage])
          (first closing present write authorized .possibleIO response)
      split
      · rename_i result completed
        apply (request_advance projection state turn _).trans
        apply resolveClosing_advance
        · exact database
        · exact stage
        · exact present
        · exact first closing present write authorized result completed
      · exact request_advance projection state turn (.ptyWrite write)
    · exact crashJournal_advance projection state { state with delivery := .unreserved none, status := .completed 1 }
        turn database rfl rfl rfl rfl rfl
  · exact .refl ..

def enterProjectionRequest (state : State) (authority : EnterAuthority) : WriteRequest :=
  let role := if state.scenario.role == .member then Detector.Role.member else .director
  ⟨.message authority.target, .submit, authority.attempt, 0,
    (Detector.submissionPlan state.scenario.backend role .prompt).submit⟩

theorem serviceEnter_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (due : Due) (editor : Editor.Inspection)
    (first : ∀ authority, state.enter = some authority →
      let write := enterProjectionRequest state authority
      let sent := request state turn (.ptyWrite write)
      ∀ result, writeResult sent.response = some result →
        firstMessageEffect projection.key state.writes ⟨sent.id, write, result⟩ = none) :
    projection.Advance state (serviceEnter state turn due editor).1 := by
  have submitted (authority : EnterAuthority) (present : state.enter = some authority) (result : WriteResult)
      (completed : writeResult (request state turn (.ptyWrite (enterProjectionRequest state authority))).response =
        some result) :
      let write := enterProjectionRequest state authority
      let sent := request state turn (.ptyWrite write) (due := due)
      projection.Advance state (resolveEnter sent.state turn sent.id write result) := by
    apply (request_advance projection state turn _ due).trans
    exact resolveEnter_advance projection _ turn _ _ result rfl (first authority present result completed)
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact MessageProjection.Advance.frame (projection := projection) rfl rfl rfl rfl rfl
    | exact request_advance projection state turn _ due
    | (apply submitted <;> assumption)
    | split

attribute [spec_entry] firstMessageEffect_none_of_seen resolveClosing_advance resolveEnter_advance
  abandonKey_advance serviceClosing_advance enterProjectionRequest serviceEnter_advance

end Runner
