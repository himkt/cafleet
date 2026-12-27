import Spec.Runner.Frame
import Spec.Runner.MessagingProjection
import Spec.Runner.Message.Accounting

namespace Runner

theorem request_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (operation : Request) (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked) := none) :
    projection.Advance state (request state turn operation preview).state :=
  .frame projection rfl rfl rfl rfl rfl

theorem humanWrite_advance (projection : MessageProjection) {state next : State} {count : Nat}
    (wrote : humanWrite state count = .ok next) : projection.Advance state next := by
  cases outer : OuterInput.forward state.outer count (snapshot state).screenSeq (inspectEditor state).verifiedChat <;>
    unfold humanWrite at wrote <;> dsimp only at wrote <;> rw [outer] at wrote <;> cases wrote
  exact .frame projection rfl rfl rfl rfl rfl

theorem humanRecord_advance (projection : MessageProjection) (state : State) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) (target : write.target = .human) :
    projection.Advance state (recordWrite state id write result).1 := by
  apply MessageProjection.Advance.unrelated (before := state) (after := (recordWrite state id write result).1)
    rfl rfl [⟨id, write, result⟩] rfl
  intro record member notificationDestination
  rw [List.mem_singleton.mp member]
  simp [target]

theorem forwardHuman_advance (projection : MessageProjection) (state : State) (turn : Turn) :
    projection.Advance state (forwardHuman state turn).1 := by
  let write : WriteRequest := ⟨.human, .forward, state.occurrence, 0, state.outer.retained⟩
  let sent := request state turn (.ptyWrite write)
  have issued : projection.Advance state sent.state := request_advance projection state turn _
  have recorded (result : WriteResult) :
      projection.Advance state (recordWrite sent.state sent.id write result).1 := by
    exact issued.trans (humanRecord_advance projection sent.state sent.id write result rfl)
  unfold forwardHuman
  dsimp only [Id.run, Pure.pure, Bind.bind, Id.instMonad]
  repeat' first
    | exact .refl projection state
    | exact issued
    | exact recorded _
    | exact (recorded _).trans (.frame projection rfl rfl rfl rfl rfl)
    | (rename_i succeeded; exact (recorded _).trans (humanWrite_advance projection succeeded))
    | (dsimp only)
    | split

theorem lateReply_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (reply : Reply) (allowLiteralCompletion : Bool)
    (running : state.processLost = false) (surviving : reply.response ≠ .processLost)
    (stagePath :
      let filtered := { state with awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
      ∀ write result, reply.request = .ptyWrite write → writeResult reply.response = some result →
        ∀ notificationDestination, write.target = .message notificationDestination →
        (∀ active, write.stage = .literal → allowLiteralCompletion = true → filtered.notification = some active →
          projection.Advance filtered (resolveNotificationWrite filtered turn active reply.id write result).1) ∧
        (∀ closing, write.stage = .closePaste → filtered.closing = some closing →
          projection.Advance filtered (resolveClosing filtered turn closing reply.id write result).1) ∧
        (write.stage = .submit → projection.Advance filtered (resolveEnter filtered turn reply.id write result))) :
    projection.Advance state (lateReply state turn reply allowLiteralCompletion).1 := by
  rcases reply with ⟨id, operation, response⟩
  have notLost : (response == .processLost) = false := by
    cases response <;> first | rfl | exact False.elim (surviving rfl)
  simp only [running] at stagePath
  let filtered := { state with processLost := false, awaiting := state.awaiting.filter (· != (id, operation)) }
  have removed : projection.Advance state filtered := .frame projection rfl rfl rfl rfl rfl
  by_cases outstanding : (id, operation) ∈ state.awaiting
  · cases operation <;>
      try (simpa [lateReply, running, outstanding, notLost] using MessageProjection.Advance.refl projection state)
    next write =>
      cases resolved : writeResult response with
      | none =>
        simpa [lateReply, running, outstanding, notLost, resolved] using MessageProjection.Advance.refl projection state
      | some result =>
        cases target : write.target <;> cases stage : write.stage <;>
          simp [lateReply, running, outstanding, notLost, resolved, target, stage, Id.run, Pure.pure]
        all_goals try exact removed
        case message.literal notificationDestination =>
          cases allow : allowLiteralCompletion with
          | false => simpa [allow] using removed
          | true =>
            cases active : state.notification with
            | none => simpa [allow, active, filtered] using removed
            | some current =>
              simpa [allow, active] using removed.trans ((stagePath write result rfl resolved notificationDestination target).1 current stage allow active)
        case message.submit notificationDestination => exact removed.trans ((stagePath write result rfl resolved notificationDestination target).2.2 stage)
        case message.closePaste notificationDestination =>
          cases closing : state.closing with
          | none => simpa [closing, filtered] using removed
          | some current =>
            simpa [closing] using removed.trans ((stagePath write result rfl resolved notificationDestination target).2.1 current stage closing)
        case human.forward =>
          have recorded := removed.trans (humanRecord_advance projection filtered id write result target)
          cases result with
          | noIO => exact recorded
          | failed | possibleIO => exact recorded.trans (.frame projection rfl rfl rfl rfl rfl)
          | accepted n =>
            cases forwarded : humanWrite (recordWrite filtered id write (.accepted n)).1 n with
            | ok next => simpa [filtered, forwarded] using recorded.trans (humanWrite_advance projection forwarded)
            | error cause => simpa [filtered, forwarded] using recorded
  · simpa [lateReply, running, outstanding] using MessageProjection.Advance.refl projection state

theorem drainInbox_advance (projection : MessageProjection) (state : State) (turn : Turn) :
    projection.Advance state (drainInbox state turn).1 := by
  unfold drainInbox drainTransport
  dsimp only [Id.run, Pure.pure, Bind.bind, Id.instMonad]
  repeat' first | exact .frame projection rfl rfl rfl rfl rfl | (dsimp only) | split

theorem inspectOccupied_advance (projection : MessageProjection) (state : State) (due : Due)
    (editor : Editor.Inspection) : projection.Advance state (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | exact .frame projection rfl rfl rfl rfl rfl | split

theorem serviceOrdinary_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (editor : Editor.Inspection) (notificationOwns : Bool) :
    projection.Advance state (serviceOrdinary state turn editor notificationOwns).1 := by
  obtain ⟨messages, queued, scenario, phase⟩ := Frame.serviceOrdinary_message_fields state turn editor notificationOwns
  obtain ⟨writes, appended, ordinary⟩ := Frame.serviceOrdinary_ordinary_suffix state turn editor notificationOwns
  apply MessageProjection.Advance.unrelated (messages := messages) (writes := writes) (previousPrefix := appended)
  · unfold MessageProjection.view
    rw [scenario, phase, queued]
  · intro record belongs notificationDestination addressed
    have kind := ordinary record belongs
    simp [Frame.isOrdinary, addressed] at kind

theorem serviceMandatory_advance (projection : MessageProjection) (prepared : PreparedInbox)
    (turn : Turn) (pending : Accounting)
    (database : prepared.state.scenario.owner.database = projection.key.database)
    (localRecipient : prepared.state.scenario.recipient = projection.key.recipient)
    (recipient : pending.reservation.recipient = projection.key.recipient)
    (owner : pending.owner = prepared.state.scenario.owner) (observed : turn.owner = .verified prepared.state.scenario.owner)
    (running : prepared.state.status = .running) (live : prepared.state.fenced = false)
    (waiting : prepared.state.pending = some pending) (notification : prepared.state.notification = none)
    (validated : Queue.validate prepared.state.queued pending.reservation = .ok ())
    (covered : ∀ row ∈ Messaging.sqlQueue pending.reservation.recipient prepared.state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance prepared.state (serviceMandatory prepared turn pending).1 := by
  let sent := request prepared.state turn (.account pending 0)
  let accounted := applyAccounting sent.state pending sent.response
  let installed := journal sent.state accounted.1 turn (.account pending sent.response)
    (applyAccounting_rowEffect sent.state pending sent.response)
  have recorded : projection.Advance sent.state installed :=
    journalApplyAccounting_advance projection sent.state turn pending sent.response database localRecipient recipient
      owner observed running live waiting notification validated covered
  exact (request_advance projection prepared.state turn (.account pending 0)).trans
    (recorded.trans (serviceOrdinary_advance projection installed turn prepared.editor true))

theorem serviceInbox_advance (projection : MessageProjection) (prepared : PreparedInbox) (turn : Turn)
    (pendingPath : prepared.state.pending.isSome = true →
      projection.Advance prepared.state (servicePending prepared.state turn { prepared.due with regular := false }).1)
    (enterPath : projection.Advance prepared.state (serviceEnter prepared.state turn prepared.due prepared.editor).1)
    (notificationPath :
      let entered := (serviceEnter prepared.state turn prepared.due prepared.editor).1
      let notificationOwns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
      let ordinary := (serviceOrdinary entered turn prepared.editor notificationOwns).1
      ∀ active, ordinary.notification = some active →
        projection.Advance ordinary (advanceNotification ordinary turn active false).1)
    (reservePath :
      let entered := (serviceEnter prepared.state turn prepared.due prepared.editor).1
      let notificationOwns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
      let ordinary := (serviceOrdinary entered turn prepared.editor notificationOwns).1
      ordinary.notification = none → projection.Advance ordinary (startNotification ordinary turn prepared.editor).1) :
    projection.Advance prepared.state (serviceInbox prepared turn).1 := by
  unfold serviceInbox
  dsimp only [Id.run, Pure.pure, Bind.bind, Id.instMonad]
  split
  · exact .refl projection _
  · split
    · rename_i pending
      exact (pendingPath pending).trans (serviceOrdinary_advance projection _ turn prepared.editor true)
    · split
      · split
        · exact serviceOrdinary_advance projection _ turn prepared.editor _
        · exact .refl projection _
      · split
        · exact serviceOrdinary_advance projection _ turn prepared.editor _
        · let entered := (serviceEnter prepared.state turn prepared.due prepared.editor).1
          let notificationOwns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
          have ordinaryPath := enterPath.trans (serviceOrdinary_advance projection entered turn prepared.editor notificationOwns)
          split
          · exact enterPath
          · split
            · exact ordinaryPath
            · split
              next active present => exact ordinaryPath.trans (notificationPath active present)
              next absent =>
                split
                · exact ordinaryPath.trans (reservePath (Option.eq_none_iff_forall_ne_some.mpr absent))
                · exact ordinaryPath

theorem beginDirectorStatus_advance (projection : MessageProjection) (state : State) (turn : Turn) :
    projection.Advance state (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  repeat' first | exact .frame projection rfl rfl rfl rfl rfl | (dsimp only) | split

theorem prepareInbox_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (closing : projection.Advance state (serviceClosing state turn).1) :
    projection.Advance state (prepareInbox state turn).state := by
  let closed := (serviceClosing state turn).1
  let forwarded := (if closed.status == .running && !closed.transportStopped && !closed.processLost then forwardHuman closed turn
    else (closed, [])).1
  have human : projection.Advance closed forwarded := by
    unfold forwarded
    split
    · exact forwardHuman_advance projection closed turn
    · exact .refl projection closed
  let drained := (drainInbox forwarded turn).1
  let ready := (beginInboxStatus drained turn).1
  have begun : projection.Advance drained ready := by
    unfold ready beginInboxStatus
    split
    · exact .refl projection drained
    · exact beginDirectorStatus_advance projection drained turn
  let scheduleResult := schedule ready.deadlines (ready.occupied.map (·.target)) turn.now turn.service
  let scheduled := { ready with deadlines := scheduleResult.2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled scheduleResult.1 editor
  have adjusted : projection.Advance ready scheduled := .frame projection rfl rfl rfl rfl rfl
  have viewed := inspectOccupied_advance projection scheduled scheduleResult.1 editor
  have finished : projection.Advance inspected (prepareInbox state turn).state := by
    unfold prepareInbox
    change projection.Advance inspected (if ordinaryBarrierCleared inspected editor
      then { inspected with ordinaryBarrier := none } else inspected)
    split <;> exact .frame projection rfl rfl rfl rfl rfl
  exact closing.trans (human.trans ((drainInbox_advance projection forwarded turn).trans
    (begun.trans (adjusted.trans (viewed.trans finished)))))

theorem finishDirectorStatus_advance (projection : MessageProjection) (before state : State) (turn : Turn)
    (drainReady : Bool) : projection.Advance state (finishDirectorStatus before state turn drainReady).1 := by
  unfold finishDirectorStatus
  repeat' first | exact .frame projection rfl rfl rfl rfl rfl | (dsimp only) | split

theorem finishPrepared_advance (projection : MessageProjection) (before state : State) (turn : Turn)
    (drainReady : Bool) (database : projection.key.database = state.scenario.owner.database)
    (lost : state.processLost = true → projection.Advance state (finishProcessLoss state turn)) :
    projection.Advance state (finishPrepared before state turn drainReady).1 := by
  unfold finishPrepared
  split
  · exact lost (by assumption)
  split
  · let stopping := (beginDirectorStatus state { turn with shutdown := true }).1
    let stopped := { stopping with
      status := .completed 1
      transportStopped := false
      input := InputService.retire stopping.input }
    have sameScenario : stopping.scenario = state.scenario := by
      unfold stopping beginDirectorStatus
      repeat' first | rfl | (dsimp only) | split
    have localDatabase : projection.key.database = stopping.scenario.owner.database := by
      rw [sameScenario]
      exact database
    exact (beginDirectorStatus_advance projection state { turn with shutdown := true }).trans
      (crashJournal_advance projection stopping stopped turn localDatabase rfl rfl rfl rfl (by rfl))
  · exact finishDirectorStatus_advance projection before state turn drainReady

theorem ingest_advance (projection : MessageProjection) (state : State) (turn : Turn) :
    projection.Advance state (ingest state turn).1 := .frame projection rfl rfl rfl rfl rfl

theorem serviceHousekeeping_advance (projection : MessageProjection) (state : State) (turn : Turn) :
    projection.Advance state (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact .frame projection rfl rfl rfl rfl rfl | (dsimp only) | split

theorem prepareTransport_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (opening : projection.Advance state (reopen state turn).1)
    (database : projection.key.database = (reopen state turn).1.scenario.owner.database)
    (replyAdvance :
      let opening := (reopen state turn).1
      let housekeeping := (serviceHousekeeping opening turn).1
      let output := (ingest housekeeping turn).1
      let source := if observedLost output turn then { output with input := InputService.retire output.input } else output
      let inserted := turn.inserts.foldl (fun (acc : State × List Effect) row =>
        let emitted := insertMessage acc.1 turn row
        (emitted.1, acc.2 ++ emitted.2)) (source, [])
      let resumed := turn.replies.foldl (fun (acc : State × List Effect) reply =>
        let emitted := lateReply acc.1 turn reply state.pending.isNone
        (emitted.1, acc.2 ++ emitted.2)) (inserted.1, [])
      projection.Advance inserted.1 resumed.1) : projection.Advance state (prepareTransport state turn).1 := by
  let opened := (reopen state turn).1
  let housekeeping := (serviceHousekeeping opened turn).1
  let output := (ingest housekeeping turn).1
  let source := if observedLost output turn then { output with input := InputService.retire output.input } else output
  have housekeepingScenario : housekeeping.scenario = opened.scenario := by
    unfold housekeeping serviceHousekeeping
    repeat' first | rfl | (dsimp only) | split
  have sourceScenario : source.scenario = opened.scenario := by
    unfold source
    split <;> exact housekeepingScenario
  have sourceDatabase : projection.key.database = source.scenario.owner.database := by
    rw [sourceScenario]
    exact database
  have stable : projection.Advance output source := by
    unfold source
    split <;> exact .frame projection rfl rfl rfl rfl rfl
  have inserts := insertMessages_advance projection turn turn.inserts source [] sourceDatabase
  by_cases lost : (reopen state turn).1.processLost = true
  · simpa only [prepareTransport, lost, ite_true] using opening
  · unfold prepareTransport
    dsimp only
    simp only [lost]
    exact opening.trans ((serviceHousekeeping_advance projection opened turn).trans
      ((ingest_advance projection housekeeping turn).trans (stable.trans (inserts.trans replyAdvance))))

theorem step_advance_compose (projection : MessageProjection) {before after : State} {turn : Turn}
    {effects : List Effect} (transition : step before turn effects after)
    (transport : projection.Advance before (prepareTransport before turn).1)
    (transportLoss : (prepareTransport before turn).1.processLost = true →
      projection.Advance (prepareTransport before turn).1 (finishProcessLoss (prepareTransport before turn).1 turn))
    (shutdownPath : turn.shutdown = true →
      let director := beginDirectorStatus (prepareTransport before turn).1 turn
      projection.Advance director.1 (shutdown director.1 turn).1)
    (inboxPath : turn.shutdown = false →
      let transported := (prepareTransport before turn).1
      let prepared := prepareInbox transported turn
      let worked := match if prepared.state.processLost then none else accountingRequest before turn (entryDue before turn) with
        | some (.account pending _) => serviceMandatory prepared turn pending
        | _ => serviceInbox prepared turn
      projection.Advance transported prepared.state ∧ projection.Advance prepared.state worked.1 ∧
        projection.key.database = worked.1.scenario.owner.database ∧
        (worked.1.processLost = true → projection.Advance worked.1 (finishProcessLoss worked.1 turn))) :
    projection.Advance before after := by
  unfold step evaluate at transition
  split at transition
  · have stepped : service before turn = (after, effects) := Except.ok.inj transition
    have result : (service before turn).1 = after := congrArg Prod.fst stepped
    rw [← result]
    by_cases dead : (prepareTransport before turn).1.processLost = true
    · simpa only [service, dead, ite_true] using transport.trans (transportLoss dead)
    · unfold service
      dsimp only
      simp only [dead]
      cases stopping : turn.shutdown with
      | false =>
        obtain ⟨prepare, work, database, lost⟩ := inboxPath stopping
        simp only [Bool.false_eq_true, ite_false]
        exact transport.trans (prepare.trans (work.trans (finishPrepared_advance projection before _ turn _ database lost)))
      | true =>
        simp only [ite_true]
        exact transport.trans ((beginDirectorStatus_advance projection _ turn).trans (shutdownPath stopping))
  · contradiction

theorem Reachable.message_projection_of_step (projection : MessageProjection)
    {turns : List Turn} {effects : List Effect} {state : State} (history : Reachable turns effects state)
    (projectStep : ∀ {previousTurns previousEffects before turn emitted after},
      Reachable previousTurns previousEffects before → step before turn emitted after →
      projection.Valid before → projection.Advance before after) : projection.Valid state := by
  induction history with
  | initial created => exact projection.initial created
  | extend before transition prior => exact (projectStep before transition prior).valid prior

attribute [spec_entry] serviceOrdinary_advance forwardHuman_advance prepareInbox_advance
  serviceMandatory_advance prepareTransport_advance finishPrepared_advance step_advance_compose
  Reachable.message_projection_of_step

end Runner

attribute [guide_entry] Runner.Reachable.message_projection_of_step
