import Spec.Runner.FrameEffects

namespace Runner.Frame

private structure Quiet (state : State) (result : State × List Effect) : Prop where
  stable : Stable state result.1
  writes : ordinaryWrites result.1.writes = ordinaryWrites state.writes
  requests : ordinaryRequests result.2 = []

private theorem Quiet.same {state after : State} {effects : List Effect}
    (messages : after.messages = state.messages) (writes : after.writes = state.writes)
    (input : after.input = state.input) (requests : ordinaryRequests effects = []) :
    Quiet state (after, effects) :=
  ⟨.same messages writes input, congrArg ordinaryWrites writes, requests⟩

private theorem Quiet.append {state middle after : State} {beforeEffects afterEffects : List Effect}
    (before : Quiet state (middle, beforeEffects)) (following : Quiet middle (after, afterEffects)) :
    Quiet state (after, beforeEffects ++ afterEffects) :=
  ⟨before.stable.trans following.stable, following.writes.trans before.writes,
    by rw [ordinaryRequests_append]; simp [before.requests, following.requests]⟩

private theorem Quiet.journal {state after source : State} {effects : List Effect}
    (quiet : Quiet state (after, effects)) (turn : Turn) (action : MessageAction)
    {rowEffect : MessageRows source.queued action after.queued} :
    Quiet state (Runner.journal source after turn action rowEffect, effects) :=
  ⟨quiet.stable.journal source turn action, quiet.writes, quiet.requests⟩

private theorem Quiet.request (state : State) (turn : Turn) (operation : Request)
    (legal : NonordinaryRequest operation)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked) := none) :
    let sent := Runner.request state turn operation preview
    Quiet state (sent.state, [sent.effect]) :=
  ⟨Stable.same rfl rfl rfl, rfl, request_ordinary_empty (state := state) (turn := turn) legal⟩

private theorem Quiet.fence (state : State) (turn : Turn) (owner : Lifecycle.Ownership) :
    let fenced := Runner.fence state owner
    Quiet state (Runner.journal state fenced.1 turn .fence, fenced.2) := by
  apply Quiet.journal
  exact Quiet.same rfl rfl rfl rfl

private theorem Quiet.reframe {state after next : State} {effects : List Effect}
    (quiet : Quiet state (after, effects)) (messages : next.messages = after.messages)
    (writes : next.writes = after.writes) (input : next.input = after.input) :
    Quiet state (next, effects) :=
  ⟨quiet.stable.reframe messages writes input, (congrArg ordinaryWrites writes).trans quiet.writes,
    quiet.requests⟩

private theorem accounting_quiet (state : State) (pending : Accounting) (response : Response) :
    Quiet state (applyAccounting state pending response) := by
  refine ⟨applyAccounting_stable state pending response, ?_, ?_⟩
  all_goals unfold applyAccounting
  all_goals repeat' first | rfl | split

private theorem accountingRequest_legal
    (supplied : accountingRequest state turn due = some operation) :
    NonordinaryRequest operation := by
  cases pending : state.pending with
  | none => simp [accountingRequest, pending, Bind.bind, Option.bind] at supplied
  | some item =>
    simp only [accountingRequest, pending, Bind.bind, Option.bind] at supplied
    split at supplied
    · cases supplied
      trivial
    · contradiction

private theorem pending_quiet (state : State) (turn : Turn) (due : Due) :
    Quiet state (servicePending state turn due) := by
  unfold servicePending
  rw [Id.run]
  split
  · split
    · exact Quiet.fence _ _ _
    · split
      · rename_i operation supplied
        exact ((Quiet.request state turn operation (accountingRequest_legal supplied)).append
          (accounting_quiet _ _ _)).journal turn _
      · exact Quiet.same rfl rfl rfl rfl
  · exact Quiet.same rfl rfl rfl rfl

private theorem complete_quiet (state : State) (turn : Turn) (active : Notification)
    (part : MessagePart) : Quiet state (completeNotification state turn active part) := by
  refine ⟨completeNotification_stable state turn active part, ?_, ?_⟩
  all_goals simp only [completeNotification]
  all_goals split
  · exact (accounting_quiet _ _ _).writes
  · rfl
  · exact (accounting_quiet _ _ _).requests
  · rfl

private theorem stop_quiet (state : State) (turn : Turn) (active : Notification)
    (unknown : Bool) : Quiet state (stopNotification state turn active unknown) := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases retired : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left retired]
    exact Quiet.fence _ _ _
  rw [ite_eq_right retired]
  by_cases written :
      (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left written]
    exact Quiet.same rfl rfl rfl rfl
  rw [ite_eq_right written]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    apply Quiet.journal
    exact Quiet.same rfl rfl rfl rfl
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  have legal : NonordinaryRequest planned.1 := by
    unfold planned
    cases attempt <;> trivial
  let sent := request state turn planned.1
  change Quiet state (if sent.response == .processLost then (_ : State × List Effect) else _)
  split
  · apply Quiet.journal
    exact (Quiet.request state turn planned.1 legal).reframe rfl rfl rfl
  have retained (next : State) (recorded : List Effect) (quiet : Quiet state (next, sent.effect :: recorded)) :
      Quiet state ((if unknown || active.effective then
        match active.write.target with
        | .message part => { next with occupied := some {part}, enter := none }
        | _ => next
        else next), sent.effect :: recorded) := by
    split
    · cases active.write.target <;> exact quiet.reframe rfl rfl rfl
    · exact quiet
  have finish (next : State) (recorded : List Effect) (quiet : Quiet state (next, sent.effect :: recorded)) :
      Quiet state (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with closing }, sent.effect :: recorded)
        | .error cause => (journalCrash next { next with status := .completed 1 } turn,
            sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])) := by
    split
    · exact quiet.reframe rfl rfl rfl
    · apply Quiet.journal
      apply Quiet.append quiet
      exact Quiet.same rfl rfl rfl rfl
  apply finish
  apply retained
  apply Quiet.journal
  repeat' first
    | (apply Quiet.append (Quiet.request state turn planned.1 legal)
       exact Quiet.same rfl rfl rfl rfl)
    | split

private theorem resolved_quiet (state : State) (turn : Turn) (active : Notification)
    (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (legal : NonordinaryTarget write.target) :
    Quiet state (resolveNotificationWrite state turn active id write result) := by
  have recorded := record_ordinary_unchanged (state := state) (id := id) (result := result) legal
  refine ⟨resolveNotificationWrite_stable state turn active id write result, ?_, ?_⟩
  · simp only [resolveNotificationWrite]
    split
    · exact recorded
    · split
      · exact (complete_quiet _ _ _ _).writes.trans recorded
      · exact recorded
    · exact (stop_quiet _ _ _ _).writes.trans recorded
    · exact (stop_quiet _ _ _ _).writes
  · simp only [resolveNotificationWrite]
    split
    · rfl
    · split
      · exact (complete_quiet _ _ _ _).requests
      · rfl
    · exact (stop_quiet _ _ _ _).requests
    · exact (stop_quiet _ _ _ _).requests

private theorem activeRequest_target (supplied : ActiveWrite.request active now = some write) :
    write.target = active.target := by
  let cutoff := match active.target with
    | .ordinary .. => literalCutoff active.deadline
    | _ => active.deadline
  change (if now < cutoff && active.offset < active.literal.bytes.length then
    some ⟨active.target, .literal, active.attempt, active.offset, active.literal.bytes.drop active.offset⟩
    else none) = some write at supplied
  split at supplied
  · cases supplied
    rfl
  · contradiction

private theorem Quiet.rebase {state middle : State} {result : State × List Effect}
    (following : Quiet middle result)
    (messages : middle.messages = state.messages) (writes : middle.writes = state.writes)
    (input : middle.input = state.input) : Quiet state result := by
  exact ⟨(Stable.same messages writes input).trans following.stable,
    following.writes.trans (congrArg ordinaryWrites writes), following.requests⟩

private theorem abandoned_quiet (state : State) (turn : Turn) (id : RequestId) (write : WriteRequest)
    (legal : NonordinaryTarget write.target) :
    Quiet state (abandonOutstandingStep turn state (id, .ptyWrite write), []) := by
  refine ⟨abandonOutstandingStep_stable _ _ _, ?_, rfl⟩
  have unchanged := record_ordinary_unchanged (state := state) (id := id) (result := .possibleIO) legal
  cases target : write.target <;> simpa only [abandonOutstandingStep, target, journal] using unchanged

private theorem Quiet.choose {condition : Prop} [Decidable condition]
    (selected : Quiet state before) (fallback : Quiet state after) :
    Quiet state (if condition then before else after) := by
  split <;> assumption

private theorem advance_quiet (state : State) (turn : Turn) (active : Notification)
    (echoChecked : Bool) (legal : NonordinaryTarget active.write.target) :
    Quiet state (advanceNotification state turn active echoChecked) := by
  unfold advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact Quiet.same rfl rfl rfl rfl
  split
  · split
    · exact Quiet.fence _ _ _
    · exact Quiet.same rfl rfl rfl rfl
  split
  · split
    · exact stop_quiet _ _ _ _
    · exact Quiet.same rfl rfl rfl rfl
  split
  · apply Quiet.journal
    exact Quiet.same rfl rfl rfl rfl
  · let echoed := (Editor.inspect state.scenario.backend state.scenario.role
        active.initialFrame).continuationPrefix (inspectEditor state) active.insertion active.echoed
        (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
    have echoedWrite {next : Notification} (observed :
        echoed.bind (fun count => some { active with echoed := count }) = some next) :
        next.write = active.write := by
      cases echo : echoed with
      | none => simp [echo] at observed
      | some count =>
        simp [echo] at observed
        subst next
        rfl
    have permitted {next : Notification} {write : WriteRequest}
        (same : next.write = active.write) (issued : next.write.request turn.now = some write) :
        NonordinaryTarget write.target := by
      rwa [activeRequest_target issued, same]
    repeat' first
      | exact stop_quiet _ _ _ _
      | (apply Quiet.rebase (Quiet.request _ _ (.ptyWrite _) (by
           first | exact permitted rfl (by assumption)
                 | exact permitted (echoedWrite (by assumption)) (by assumption)) _) <;> rfl)
      | (apply Quiet.rebase ((Quiet.request _ _ (.ptyWrite _) (by
           first | exact permitted rfl (by assumption)
                 | exact permitted (echoedWrite (by assumption)) (by assumption)) _).append
           (abandoned_quiet _ _ _ _ (by
             first | exact permitted rfl (by assumption)
                   | exact permitted (echoedWrite (by assumption)) (by assumption)))) <;> rfl)
      | (apply Quiet.rebase ((Quiet.request _ _ (.ptyWrite _) (by
           first | exact permitted rfl (by assumption)
                 | exact permitted (echoedWrite (by assumption)) (by assumption)) _).append
           (resolved_quiet _ _ _ _ _ _ (by
             first | exact permitted rfl (by assumption)
                   | exact permitted (echoedWrite (by assumption)) (by assumption)))) <;> rfl)
      | apply Quiet.choose
      | split

private theorem startPart_quiet (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) : Quiet state (startPart state turn frozen insertion) := by
  unfold startPart
  apply Quiet.rebase (advance_quiet _ _ _ _ (by trivial)) <;> rfl

private theorem startReserved_quiet (state next : State) (turn : Turn)
    (reservation : Queue.Reservation) (outcome : TransactionResult)
    (frozen : FrozenNotification) (insertion : String)
    (messages : next.messages = state.messages) (writes : next.writes = state.writes)
    (input : next.input = state.input)
    {rowEffect : MessageRows state.queued (.reserve reservation outcome) next.queued} :
    let sent := request state turn (.reserve state.scenario.owner reservation)
    let reserved := journal sent.state next turn (.reserve reservation outcome) rowEffect
    let staged := startPart reserved turn frozen insertion
    Quiet state (staged.1, sent.effect :: staged.2) := by
  let sent := request state turn (.reserve state.scenario.owner reservation)
  have retained : Quiet sent.state (next, []) := Quiet.same messages writes input rfl
  have staged := startPart_quiet (journal sent.state next turn (.reserve reservation outcome) rowEffect)
    turn frozen insertion
  exact ((Quiet.request state turn (.reserve state.scenario.owner reservation) trivial).append
    (retained.journal turn (.reserve reservation outcome) (rowEffect := rowEffect))).append staged

private theorem start_quiet (state : State) (turn : Turn) (editor : Editor.Inspection) :
    Quiet state (startNotification state turn editor) := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact Quiet.same rfl rfl rfl rfl
    | exact startPart_quiet _ _ _ _
    | exact Quiet.request _ _ (.reserve _ _) trivial
    | (apply startReserved_quiet <;> rfl)
    | (apply Quiet.journal
       apply Quiet.append (Quiet.request _ _ (.reserve _ _) trivial)
       exact Quiet.same rfl rfl rfl rfl)
    | split

private theorem enterResult_quiet (state : State) (turn : Turn) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) (legal : NonordinaryTarget write.target) :
    Quiet state (resolveEnter state turn id write result, []) := by
  unfold resolveEnter
  apply Quiet.journal
  split <;> exact ⟨⟨LogExtends.recordWrite state id write result, rfl⟩,
    record_ordinary_unchanged legal, rfl⟩

private theorem enter_quiet (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    let result := serviceEnter state turn due editor
    Quiet state (result.1, result.2.1) := by
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact Quiet.same rfl rfl rfl rfl
    | exact Quiet.request _ _ (.ptyWrite ⟨.message _, _, _, _, _⟩) trivial
    | exact (Quiet.request _ _ (.ptyWrite ⟨.message _, _, _, _, _⟩) trivial).append
        (enterResult_quiet _ _ _ _ _ trivial)
    | split

def InputFactor (input : InputService.State) (writes : List WriteRecord) (turn : Turn)
    (result : State × List Effect) : Prop :=
  ∃ added, ordinaryWrites result.1.writes = ordinaryWrites writes ++ added ∧
    ordinaryRequests result.2 = added.map (fun record => (record.requestId, record.request)) ∧
    ((result.1.input = input ∧ added = []) ∨
      ∃ context effects,
        InputService.service input context (ordinaryRequestTurn context turn) =
          .ok (result.1.input, effects, added) ∧
        ordinaryRequests result.2 = ordinaryRequests effects)

def EndFactor (before : State) (turn : Turn) (result : State × List Effect) : Prop :=
  LogExtends before result.1 ∧ InputFactor before.input before.writes turn result

private theorem Quiet.factor {before : State} {result : State × List Effect}
    (quiet : Quiet before result) (turn : Turn) : EndFactor before turn result :=
  ⟨quiet.stable.1, [], by simpa using quiet.writes, quiet.requests, .inl ⟨quiet.stable.2, rfl⟩⟩

private theorem EndFactor.prepend {before middle after : State} {turn : Turn}
    {left right : List Effect} (quiet : Quiet before (middle, left))
    (factor : EndFactor middle turn (after, right)) :
    EndFactor before turn (after, left ++ right) := by
  obtain ⟨logs, added, writes, requests, ordinary⟩ := factor
  exact ⟨quiet.stable.1.trans logs, added, by rw [writes, quiet.writes],
    by rw [ordinaryRequests_append, quiet.requests, List.nil_append, requests], by
      rw [ordinaryRequests_append, quiet.requests, List.nil_append, ← quiet.stable.2]
      exact ordinary⟩

private theorem EndFactor.append {before middle after : State} {turn : Turn}
    {left right : List Effect} (factor : EndFactor before turn (middle, left))
    (quiet : Quiet middle (after, right)) :
    EndFactor before turn (after, left ++ right) := by
  obtain ⟨logs, added, writes, requests, ordinary⟩ := factor
  exact ⟨logs.trans quiet.stable.1, added, quiet.writes.trans writes,
    by rw [ordinaryRequests_append, quiet.requests, List.append_nil, requests], by
      rw [ordinaryRequests_append, quiet.requests, List.append_nil, quiet.stable.2]
      exact ordinary⟩

private theorem ordinary_factor (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) :
    EndFactor state turn (serviceOrdinary state turn editor notificationOwns) := by
  refine ⟨serviceOrdinary_logs state turn editor notificationOwns, ?_⟩
  obtain unchanged | ⟨writes, serviced, appended⟩ :=
    serviceOrdinary_factor state turn editor notificationOwns
  · exact ⟨[], by rw [unchanged.2.1, List.append_nil], unchanged.2.2, .inl ⟨unchanged.1, rfl⟩⟩
  · obtain ⟨allOrdinary, requests⟩ := service_write_projection serviced
    exact ⟨writes, by rw [appended, ordinaryWrites_append, allOrdinary], requests,
      .inr ⟨_, _, serviced, rfl⟩⟩

theorem serviceMandatory_factor (prepared : PreparedInbox) (turn : Turn) (pending : Accounting) :
    EndFactor prepared.state turn (serviceMandatory prepared turn pending) := by
  unfold serviceMandatory
  let sent := request prepared.state turn (.account pending 0)
  let accounted := applyAccounting sent.state pending sent.response
  let staged := journal sent.state accounted.1 turn (.account pending sent.response)
    (applyAccounting_rowEffect sent.state pending sent.response)
  have prefixReady := ((Quiet.request prepared.state turn (.account pending 0) trivial).append
    (accounting_quiet sent.state pending sent.response)).journal turn (.account pending sent.response)
      (rowEffect := applyAccounting_rowEffect sent.state pending sent.response)
  exact EndFactor.prepend (left := sent.effect :: accounted.2) prefixReady
    (ordinary_factor staged turn prepared.editor true)

theorem serviceInbox_factor (prepared : PreparedInbox) (turn : Turn)
    (safe : Nonordinary prepared.state) :
    EndFactor prepared.state turn (serviceInbox prepared turn) := by
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [serviceInbox, Id.run, Pure.pure]
  split
  · exact (Quiet.same rfl rfl rfl (by rfl)).factor turn
  split
  · exact EndFactor.prepend (pending_quiet _ _ _) (ordinary_factor _ _ _ _)
  split
  · split
    · exact ordinary_factor _ _ _ _
    · exact (Quiet.same rfl rfl rfl (by rfl)).factor turn
  split
  · exact ordinary_factor _ _ _ _
  let entered := serviceEnter state turn due editor
  have entering := enter_quiet state turn due editor
  split
  · exact entering.factor turn
  let ordinary := serviceOrdinary entered.1 turn editor
    (entered.1.notification.isSome || entered.1.occupied.isSome || entered.1.frozen.isSome)
  have served : EndFactor state turn (ordinary.1, entered.2.1 ++ ordinary.2) :=
    EndFactor.prepend entering (ordinary_factor _ _ _ _)
  split
  · exact served
  split
  · rename_i active present
    have nextSafe := serviceOrdinaryNonordinary (turn := turn) (editor := editor)
      (notificationOwns := entered.1.notification.isSome || entered.1.occupied.isSome ||
        entered.1.frozen.isSome) (enterNonordinary (turn := turn) (due := due) (editor := editor) safe)
    exact served.append (advance_quiet _ _ _ _ (nextSafe.notification active present))
  split
  · exact served.append (start_quiet _ _ _)
  · exact served

def evaluationInput (state : State) (turn : Turn) : InputService.State :=
  let transported := (prepareTransport state turn).1
  if transported.processLost then transported.input
  else if turn.shutdown then shutdownPreparedInput (beginDirectorStatus transported turn).1 turn
  else (prepareInbox transported turn).state.input

private theorem begin_nonordinary (safe : Nonordinary state) :
    Nonordinary (beginDirectorStatus state turn).1 := by
  simp only [beginDirectorStatus, Id.run, Pure.pure]
  repeat' first | exact ⟨safe.awaiting, safe.closing, safe.notification⟩ | split

private theorem begin_writes (state : State) (turn : Turn) :
    (beginDirectorStatus state turn).1.writes = state.writes := by
  simp only [beginDirectorStatus, Id.run, Pure.pure]
  repeat' first | rfl | split

private theorem finish_writes (before state : State) (turn : Turn) (ready : Bool) :
    (finishDirectorStatus before state turn ready).1.writes = state.writes := by
  simp only [finishDirectorStatus, Id.run, Pure.pure]
  repeat' first | rfl | split

def EvaluationFactor (state : State) (turn : Turn) (result : State × List Effect) : Prop :=
  ∃ (serviced : InputService.State) (retired : Bool),
    (if retired then InputService.retire serviced else serviced) = result.1.input ∧
    InputFactor (evaluationInput state turn) state.writes turn ({ result.1 with input := serviced }, result.2)

private theorem publication (before state : State) (turn : Turn) (ready : Bool)
    (safe : Nonordinary state) :
    let result := finishPrepared before state turn ready
    LogExtends state result.1 ∧ ordinaryWrites result.1.writes = ordinaryWrites state.writes ∧
      ordinaryRequests result.2 = [] ∧
      (if state.processLost || state.transportStopped then InputService.retire state.input
        else state.input) = result.1.input := by
  by_cases lost : state.processLost = true
  · simp only [finishPrepared, lost, ite_true, Bool.true_or]
    exact ⟨finishProcessLoss_logs state turn, (finishProcessLoss_ordinary state turn safe).1,
      rfl, (finishProcessLoss_input state turn).symm⟩
  simp only [finishPrepared, lost, Bool.false_eq_true, ite_false, Bool.false_or]
  by_cases stopped : state.transportStopped = true
  · simp only [ite_eq_left stopped]
    let director := beginDirectorStatus state { turn with shutdown := true }
    let ended := { director.1 with
      status := .completed 1
      transportStopped := false
      input := InputService.retire director.1.input }
    have stable := beginDirectorStatus_stable state { turn with shutdown := true }
    have quiet := beginDirectorStatus_ordinary state { turn with shutdown := true }
    exact ⟨LogExtends.journal (after := ended) (stable.1.trans (.same rfl rfl)) director.1 turn .crash,
      congrArg ordinaryWrites (begin_writes _ _),
      by rw [ordinaryRequests_append, quiet]; rfl, congrArg InputService.retire stable.2.symm⟩
  · simp only [ite_eq_right stopped]
    have stable := finishDirectorStatus_stable before state turn ready
    exact ⟨stable.1, congrArg ordinaryWrites (finish_writes _ _ _ _),
      finishDirectorStatus_ordinary _ _ _ _, stable.2.symm⟩

theorem service_factor (state : State) (turn : Turn) (safe : Nonordinary state) :
    let result := service state turn
    LogExtends state result.1 ∧ EvaluationFactor state turn result := by
  let transported := prepareTransport state turn
  have transportedSafe := prepareTransportNonordinary (turn := turn) safe
  have transportLogs := prepareTransport_logs state turn
  obtain ⟨transportWrites, transportRequests⟩ := prepareTransport_ordinary state turn safe
  by_cases lost : transported.1.processLost = true
  · change (prepareTransport state turn).1.processLost = true at lost
    simp only [service, ite_eq_left lost]
    obtain ⟨lossWrites, _⟩ := finishProcessLoss_ordinary transported.1 turn transportedSafe
    refine ⟨transportLogs.trans (finishProcessLoss_logs _ _), transported.1.input, true,
      (finishProcessLoss_input _ _).symm, [], ?_, transportRequests, .inl ⟨?_, rfl⟩⟩
    · rw [List.append_nil]
      exact lossWrites.trans transportWrites
    · rw [evaluationInput, ite_eq_left lost]
  change ¬(prepareTransport state turn).1.processLost = true at lost
  by_cases closing : turn.shutdown = true
  · simp only [service, ite_eq_right lost, ite_eq_left closing]
    let director := beginDirectorStatus transported.1 turn
    let ended := shutdown director.1 turn
    have directorStable := beginDirectorStatus_stable transported.1 turn
    have directorRequests := beginDirectorStatus_ordinary transported.1 turn
    obtain ⟨shutdownWrites, shutdownRequests⟩ :=
      shutdown_ordinary director.1 turn (begin_nonordinary (turn := turn) transportedSafe)
    refine ⟨(transportLogs.trans directorStable.1).trans (shutdown_logs _ _),
      shutdownPreparedInput director.1 turn, true, (shutdown_input _ _).symm, [],
      ?_, ?_, .inl ⟨?_, rfl⟩⟩
    · rw [List.append_nil, shutdownWrites, begin_writes, transportWrites]
    · change ordinaryRequests (transported.2 ++ director.2 ++ ended.2) = []
      rw [ordinaryRequests_append, ordinaryRequests_append, transportRequests, directorRequests,
        shutdownRequests]
      rfl
    · change shutdownPreparedInput director.1 turn = evaluationInput state turn
      rw [evaluationInput, ite_eq_right lost, ite_eq_left closing]
  · simp only [service, ite_eq_right lost, ite_eq_right closing]
    let prepared := prepareInbox transported.1 turn
    have preparedSafe := prepareInboxNonordinary (turn := turn) transportedSafe
    obtain ⟨preparedWrites, preparedRequests⟩ := prepareInbox_ordinary transported.1 turn transportedSafe
    let worked := match if prepared.state.processLost then none
        else accountingRequest state turn (entryDue state turn) with
      | some (.account pending _) => serviceMandatory prepared turn pending
      | _ => serviceInbox prepared turn
    have workedFactor : EndFactor prepared.state turn worked := by
      dsimp only [worked]
      split
      · exact serviceMandatory_factor _ _ _
      · exact serviceInbox_factor _ _ preparedSafe
    have workedSafe : Nonordinary worked.1 := by
      dsimp only [worked]
      split
      · exact mandatoryNonordinary preparedSafe
      · exact serviceInboxNonordinary preparedSafe
    obtain ⟨publishedLogs, publishedWrites, publishedRequests, publishedInput⟩ :=
      publication state worked.1 turn prepared.drainReady workedSafe
    obtain ⟨logs, added, writes, requests, called⟩ := workedFactor
    have allRequests : ordinaryRequests
        (transported.2 ++ prepared.effects ++ worked.2 ++
          (finishPrepared state worked.1 turn prepared.drainReady).2) = ordinaryRequests worked.2 := by
      rw [ordinaryRequests_append, ordinaryRequests_append, ordinaryRequests_append,
        transportRequests, preparedRequests, publishedRequests]
      simp only [List.nil_append, List.append_nil]
    refine ⟨(transportLogs.trans (prepareInbox_logs transported.1 turn)).trans (logs.trans publishedLogs),
      worked.1.input, worked.1.processLost || worked.1.transportStopped, publishedInput, added, ?_, ?_, ?_⟩
    · change ordinaryWrites (finishPrepared state worked.1 turn prepared.drainReady).1.writes =
        ordinaryWrites state.writes ++ added
      rw [publishedWrites, writes, preparedWrites, transportWrites]
    · exact allRequests.trans requests
    · have inputAtService : evaluationInput state turn = prepared.state.input := by
        rw [evaluationInput, ite_eq_right lost, ite_eq_right closing]
      rw [inputAtService]
      change (worked.1.input = prepared.state.input ∧ added = []) ∨
        ∃ context effects, InputService.service prepared.state.input context (ordinaryRequestTurn context turn) =
          .ok (worked.1.input, effects, added) ∧ ordinaryRequests
            (transported.2 ++ prepared.effects ++ worked.2 ++
              (finishPrepared state worked.1 turn prepared.drainReady).2) = ordinaryRequests effects
      rcases called with unchanged | ⟨context, effects, called, matched⟩
      · exact .inl unchanged
      · exact .inr ⟨context, effects, called, allRequests.trans matched⟩

theorem evaluate_factor {state next : State} {turn : Turn} {effects : List Effect}
    (safe : Nonordinary state) (stepped : evaluate state turn = .ok (next, effects)) :
    LogExtends state next ∧ EvaluationFactor state turn (next, effects) := by
  unfold evaluate at stepped
  split at stepped
  · have factored := service_factor state turn safe
    rw [Except.ok.inj stepped] at factored
    exact factored
  · contradiction

attribute [spec_entry] InputFactor EndFactor serviceMandatory_factor serviceInbox_factor
  evaluationInput EvaluationFactor service_factor evaluate_factor

end Runner.Frame
