import Spec.Runner.Message.LineageFresh

namespace Runner

private structure Frontier (state : State) : Prop where
  fresh : state.authorityFrontier
  channel : state.requestChannel ≤ state.scenario.invocation

private theorem Frontier.same {before after : State} (safe : Frontier before)
    (authorities : after.requestAuthorities = before.requestAuthorities)
    (channel : after.requestChannel = before.requestChannel)
    (occurrence : after.occurrence = before.occurrence)
    (invocation : before.scenario.invocation ≤ after.scenario.invocation) :
    Frontier after := by
  refine ⟨authorityFrontier_transport safe.fresh authorities (.inl ?_), ?_⟩
  · simp only [State.nextId, channel, occurrence]
  · rw [channel]
    exact Nat.le_trans safe.channel invocation

private theorem Frontier.request (safe : Frontier state) (due : Due := ⟨false, false⟩) :
    Frontier (request state turn operation preview (due := due)).state :=
  ⟨request_authorityFrontier state turn operation preview safe.fresh, safe.channel⟩

private theorem Frontier.journal {before after : State} (safe : Frontier after)
    {rows : MessageRows before.queued action after.queued} :
    Frontier (journal before after turn action rows) := ⟨safe.fresh, safe.channel⟩

private def FrontierFields (before after : State) : Prop :=
  after.requestAuthorities = before.requestAuthorities ∧
    after.nextId = before.nextId ∧
    after.scenario.invocation = before.scenario.invocation

private theorem abandonStepFields (state : State) (turn : Turn) (entry : RequestId × Request) :
    FrontierFields state (abandonOutstandingStep turn state entry) := by
  rcases entry with ⟨id, operation⟩
  unfold abandonOutstandingStep
  split
  · rename_i write
    cases write.target <;> exact ⟨rfl, rfl, rfl⟩
  · exact ⟨rfl, rfl, rfl⟩

private theorem Frontier.ofFields {before after : State} (safe : Frontier before)
    (fields : FrontierFields before after) : Frontier after := by
  have channel : after.requestChannel = before.requestChannel := congrArg RequestId.invocation fields.2.1
  refine ⟨authorityFrontier_transport safe.fresh fields.1 (.inl fields.2.1.symm), ?_⟩
  rw [channel, fields.2.2]
  exact safe.channel

private theorem abandonStepFrontier (safe : Frontier state) :
    Frontier (abandonOutstandingStep turn state entry) :=
  safe.ofFields (abandonStepFields state turn entry)

private theorem Frontier.created (created : create scenario = .ok state) : Frontier state := by
  obtain ⟨_, _, rfl⟩ := create_eq created
  exact ⟨by simp [State.authorityFrontier], Nat.le_refl _⟩

private theorem accountingFrontier (safe : Frontier state) :
    Frontier (applyAccounting state pending response).1 := by
  unfold applyAccounting
  repeat' first | exact safe.same rfl rfl rfl (Nat.le_refl _) | split

private theorem ordinaryFrontier (safe : Frontier state) :
    Frontier (serviceOrdinary state turn editor notificationOwns).1 := by
  by_cases blocked :
      (state.scenario.role != .member || !turn.service || state.transportStopped || state.processLost) = true
  · rw [serviceOrdinary, ite_eq_left blocked]
    exact safe
  let context := ordinaryContext state turn editor notificationOwns
  cases serviced : InputService.service state.input context (ordinaryRequestTurn context turn) with
  | error cause =>
    rw [serviceOrdinary, ite_eq_right blocked, serviced]
    exact safe
  | ok result =>
    rcases result with ⟨input, effects, writes⟩
    rw [serviceOrdinary, ite_eq_right blocked, serviced]
    exact ⟨authorityFrontier_transport safe.fresh rfl (nextId_progress rfl (Nat.le_add_right _ _)),
      safe.channel⟩

private theorem humanFrontier (safe : Frontier state) (written : humanWrite state count = .ok next) :
    Frontier next := by
  cases forwarded : OuterInput.forward state.outer count (snapshot state).screenSeq
    (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, forwarded, Bind.bind, Except.bind] at written
  | ok outer =>
    simp only [humanWrite, forwarded, Bind.bind, Except.bind, Pure.pure, Except.pure] at written
    cases written
    exact safe.same rfl rfl rfl (Nat.le_refl _)

private theorem forwardFrontier (safe : Frontier state) : Frontier (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  let write : WriteRequest := ⟨.human, .forward, state.occurrence, 0, state.outer.retained⟩
  let sent := request state turn (.ptyWrite write)
  have sentSafe : Frontier sent.state := safe.request
  dsimp only [recordWrite, Prod.fst, Prod.snd]
  repeat' first
    | exact sentSafe.same rfl rfl rfl (Nat.le_refl _)
    | (apply humanFrontier _ (by assumption)
       exact sentSafe.same rfl rfl rfl (Nat.le_refl _))
    | split

private theorem closingResultFrontier {id : RequestId} (safe : Frontier state) :
    Frontier (resolveClosing state turn closing id write result).1 := by
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact safe.same rfl rfl rfl (Nat.le_refl _) | split

private theorem closingFrontier (safe : Frontier state) : Frontier (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe.same rfl rfl rfl (Nat.le_refl _)
    | exact Frontier.request (turn := turn) (operation := .ptyWrite _) (preview := none) safe
    | (apply abandonStepFrontier; exact safe.request)
    | exact closingResultFrontier safe.request
    | (dsimp only [Prod.fst, Prod.snd])
    | split

private theorem enterResultFrontier {id : RequestId} (safe : Frontier state) :
    Frontier (resolveEnter state turn id write result) := by
  unfold resolveEnter
  dsimp only
  repeat' first | exact safe.same rfl rfl rfl (Nat.le_refl _) | split

private theorem enterFrontier (safe : Frontier state) : Frontier (serviceEnter state turn due editor).1 := by
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe.same rfl rfl rfl (Nat.le_refl _)
    | exact Frontier.request (turn := turn) (operation := .ptyWrite _) (preview := none) safe due
    | exact enterResultFrontier (safe.request (due := due))
    | split

private theorem completeFrontier (safe : Frontier state) :
    Frontier (completeNotification state turn active notificationDestination).1 := by
  unfold completeNotification
  dsimp only
  split
  · apply Frontier.journal
    apply accountingFrontier
    apply Frontier.request
    exact safe.same rfl rfl rfl (Nat.le_refl _)
  · exact safe.same rfl rfl rfl (Nat.le_refl _)

private theorem stopFrontier (safe : Frontier state) :
    Frontier (stopNotification state turn active unknown).1 := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases retired : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left retired]
    exact safe.same rfl rfl rfl (Nat.le_refl _)
  rw [ite_eq_right retired]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact safe.same rfl rfl rfl (Nat.le_refl _)
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := request state turn planned.1
  have sentSafe : Frontier sent.state := safe.request
  by_cases lost : (sent.response == .processLost) = true
  · dsimp only [sent, planned, attempt] at lost
    erw [ite_eq_left lost]
    exact sentSafe.same rfl rfl rfl (Nat.le_refl _)
  dsimp only [sent, planned, attempt] at lost
  erw [ite_eq_right lost]
  have occupied (next : State) (valid : Frontier next) :
      Frontier (if unknown || active.effective then
        match active.write.target with
        | .message notificationDestination => { next with occupied := some { target := notificationDestination }, enter := none }
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact valid.same rfl rfl rfl (Nat.le_refl _)
    · exact valid
  have finish (next : State) (effects : List Effect) (valid : Frontier next) :
      Frontier (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({next with delivery := .unreserved closing }, sent.effect :: effects)
        | .error cause => (journalCrash next {next with status := .completed 1} turn,
            sent.effect :: effects ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split <;> exact valid.same rfl rfl rfl (Nat.le_refl _)
  apply finish
  apply occupied
  apply Frontier.journal
  repeat' first
    | exact sentSafe.same rfl rfl rfl (Nat.le_refl _)
    | (have changed := sentSafe
       simp only [sent, planned, attempt, *] at changed
       exact changed.same rfl rfl rfl (Nat.le_refl _))
    | split

private theorem resolvedFrontier {id : RequestId} (safe : Frontier state) :
    Frontier (resolveNotificationWrite state turn active id write result).1 := by
  unfold resolveNotificationWrite
  dsimp only
  repeat' first
    | exact safe.same rfl rfl rfl (Nat.le_refl _)
    | (apply completeFrontier; exact safe.same rfl rfl rfl (Nat.le_refl _))
    | (apply stopFrontier; exact safe.same rfl rfl rfl (Nat.le_refl _))
    | split

private theorem advanceFrontier (safe : Frontier state) :
    Frontier (advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_preserves state turn active echoChecked Frontier safe
  · exact safe.same rfl rfl rfl (Nat.le_refl _)
  · exact stopFrontier safe
  · intro stamped write preview _ _ _ evidence sent
    have next : Frontier sent.state := by
      apply Frontier.request
      exact safe.same rfl rfl rfl (Nat.le_refl _)
    exact ⟨next, abandonStepFrontier next, fun _ => resolvedFrontier next⟩

private theorem literalFrontier {insertion : String} (safe : Frontier state) :
    Frontier (startLiteral state turn frozen insertion).1 := by
  unfold startLiteral
  apply advanceFrontier
  exact safe.same rfl rfl rfl (Nat.le_refl _)

private theorem startFrontier (safe : Frontier state) :
    Frontier (startNotification state turn editor).1 := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have reserved (next : State) (authorities : next.requestAuthorities = state.requestAuthorities)
      (channel : next.requestChannel = state.requestChannel)
      (occurrence : next.occurrence = state.occurrence + 1)
      (invocation : next.scenario.invocation = state.scenario.invocation) : Frontier next := by
    refine ⟨authorityFrontier_transport safe.fresh authorities (.inr (.inr ⟨channel.symm, ?_⟩)), ?_⟩
    · change state.occurrence < next.occurrence
      omega
    · rw [channel, invocation]
      exact safe.channel
  repeat' first
    | exact safe.same rfl rfl rfl (Nat.le_refl _)
    | exact literalFrontier safe
    | exact reserved _ rfl rfl rfl rfl
    | (apply literalFrontier; exact reserved _ rfl rfl rfl rfl)
    | split

private theorem lateFrontier (safe : Frontier state) :
    Frontier (lateReply state turn reply allowLiteralCompletion).1 := by
  have lost : Frontier (abandonOutstandingStep turn
      { state with processLost := true, awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
      (reply.id, reply.request)) :=
    abandonStepFrontier (safe.same rfl rfl rfl (Nat.le_refl _))
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  dsimp only [recordWrite, Prod.fst, Prod.snd]
  repeat' first
    | exact safe.same rfl rfl rfl (Nat.le_refl _)
    | exact lost
    | (apply enterResultFrontier; exact safe.same rfl rfl rfl (Nat.le_refl _))
    | (apply resolvedFrontier; exact safe.same rfl rfl rfl (Nat.le_refl _))
    | (apply closingResultFrontier; exact safe.same rfl rfl rfl (Nat.le_refl _))
    | (apply humanFrontier _ (by assumption); exact safe.same rfl rfl rfl (Nat.le_refl _))
    | split

private theorem abandonFields (state : State) (turn : Turn) :
    FrontierFields state (abandonOutstanding state turn) := by
  unfold abandonOutstanding
  apply List.foldlRecOn (motive := FrontierFields state)
  · exact ⟨rfl, rfl, rfl⟩
  · intro current prior entry _
    obtain ⟨authorities, nextId, invocation⟩ := abandonStepFields current turn entry
    exact ⟨authorities.trans prior.1, nextId.trans prior.2.1, invocation.trans prior.2.2⟩

private theorem abandonFrontier (safe : Frontier state) : Frontier (abandonOutstanding state turn) :=
  safe.ofFields (abandonFields state turn)

private theorem finishLossFrontier (safe : Frontier state) : Frontier (finishProcessLoss state turn) := by
  unfold finishProcessLoss
  exact (abandonFrontier (turn := turn) safe).same rfl rfl rfl (Nat.le_refl _)

private theorem reopenFrontier (safe : Frontier state) (admitted : entryAdmissible state turn = true) :
    Frontier (reopen state turn).1 := by
  cases opened : turn.reopen with
  | none => simpa only [reopen, opened, Id.run, Pure.pure] using safe
  | some scenario =>
    have later := entryAdmissible_reopenInvocation admitted opened
    have abandoned := abandonFrontier (turn := turn) safe
    have fields := abandonFields state turn
    have replacement : state.nextId.precedes ⟨scenario.invocation, 0⟩ :=
      .inl (Nat.lt_of_le_of_lt safe.channel later)
    simp only [reopen, opened, Id.run, Pure.pure]
    split
    · split
      · exact safe.same rfl rfl rfl (Nat.le_of_lt later)
      · have future : (abandonOutstanding state turn).scenario.invocation ≤ scenario.invocation :=
          Nat.le_trans (Nat.le_of_eq fields.2.2) (Nat.le_of_lt later)
        repeat' first
          | exact abandoned.same rfl rfl rfl (Nat.le_refl _)
          | exact abandoned.same rfl rfl rfl future
          | split
    · split
      · exact ⟨authorityFrontier_transport safe.fresh fields.1 (.inr replacement), Nat.le_refl _⟩
      · exact safe
      · exact safe

private theorem shutdownFrontier (safe : Frontier state) : Frontier (shutdown state turn).1 := by
  let retired := abandonOutstanding state turn
  let settled := shutdownOrdinary retired turn
  let next := { retired with input := settled.input, occurrence := settled.occurrence }
  have abandoned := abandonFrontier (turn := turn) safe
  have monotone : retired.occurrence ≤ settled.occurrence := shutdownOrdinary_occurrence retired turn
  have advanced : retired.nextId = next.nextId ∨ retired.nextId.precedes next.nextId :=
    nextId_progress rfl monotone
  have nextSafe : Frontier next := ⟨authorityFrontier_transport abandoned.fresh rfl advanced, abandoned.channel⟩
  unfold shutdown
  dsimp only
  split
  · exact finishLossFrontier nextSafe
  repeat' first | exact nextSafe.same rfl rfl rfl (Nat.le_refl _) | split

private theorem housekeepingFrontier (safe : Frontier state) :
    Frontier (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact safe.same rfl rfl rfl (Nat.le_refl _) | split

private theorem insertFrontier (safe : Frontier state) : Frontier (insertMessage state turn row).1 := by
  unfold insertMessage
  split <;> exact safe.same rfl rfl rfl (Nat.le_refl _)

private theorem transportFrontier (safe : Frontier state) (admitted : entryAdmissible state turn = true) :
    Frontier (prepareTransport state turn).1 :=
  prepareTransport_preserves Frontier (reopenFrontier safe admitted)
    (fun _ => housekeepingFrontier) (fun _ valid => valid.same rfl rfl rfl (Nat.le_refl _))
    (fun _ valid => valid.same rfl rfl rfl (Nat.le_refl _))
    (fun _ _ => insertFrontier) (fun _ _ => lateFrontier)

private theorem drainFrontier (safe : Frontier state) : Frontier (drainTransport state turn).1 := by
  unfold drainTransport
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact safe.same rfl rfl rfl (Nat.le_refl _) | split

private theorem beginStatusFrontier (safe : Frontier state) : Frontier (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact safe.same rfl rfl rfl (Nat.le_refl _) | split

private theorem finishFrontier (safe : Frontier state) :
    Frontier (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishLossFrontier safe
  split
  · exact (beginStatusFrontier (turn := { turn with shutdown := true }) safe).same rfl rfl rfl (Nat.le_refl _)
  unfold finishDirectorStatus
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact safe.same rfl rfl rfl (Nat.le_refl _) | split

private theorem inspectFrontier (safe : Frontier state) : Frontier (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | exact safe.same rfl rfl rfl (Nat.le_refl _) | split

private theorem prepareFrontier (safe : Frontier state) : Frontier (prepareInbox state turn).state :=
  prepareInbox_preserves Frontier safe (fun _ => closingFrontier) (fun _ => forwardFrontier)
    (fun _ => drainFrontier) (fun _ => beginStatusFrontier) (fun _ _ valid => valid.same rfl rfl rfl (Nat.le_refl _))
    (fun _ _ _ => inspectFrontier) (fun _ valid => valid.same rfl rfl rfl (Nat.le_refl _))

private theorem pendingFrontier (safe : Frontier state) : Frontier (servicePending state turn due).1 := by
  unfold servicePending
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe.same rfl rfl rfl (Nat.le_refl _)
    | exact (accountingFrontier safe.request).same rfl rfl rfl (Nat.le_refl _)
    | split

private theorem mandatoryFrontier {prepared : PreparedInbox} (safe : Frontier prepared.state) :
    Frontier (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  exact ordinaryFrontier (accountingFrontier safe.request).journal

private theorem inboxFrontier {prepared : PreparedInbox} (safe : Frontier prepared.state) :
    Frontier (serviceInbox prepared turn).1 :=
  serviceInbox_preserves Frontier (fun _ _ => pendingFrontier) (fun _ _ _ => ordinaryFrontier)
    (fun _ _ _ => enterFrontier) (fun _ _ _ => advanceFrontier) (fun _ _ => startFrontier) safe

private theorem serviceFrontier (safe : Frontier state) (admitted : entryAdmissible state turn = true) :
    Frontier (service state turn).1 := by
  have transported := transportFrontier safe admitted
  by_cases lost : (prepareTransport state turn).1.processLost = true
  · simpa only [service, lost, ite_true] using finishLossFrontier (turn := turn) transported
  by_cases shutdown : turn.shutdown = true
  · simpa [service, lost, shutdown] using shutdownFrontier (turn := turn) (beginStatusFrontier (turn := turn) transported)
  simp [service, lost, shutdown]
  have prepared := prepareFrontier (turn := turn) transported
  apply finishFrontier
  by_cases preparedLost : (prepareInbox (prepareTransport state turn).1 turn).state.processLost = true
  · simpa [preparedLost] using inboxFrontier (turn := turn) prepared
  simp [preparedLost]
  split
  · exact mandatoryFrontier prepared
  · exact inboxFrontier prepared

private theorem reachableFrontier (reached : Reachable turns effects state) : Frontier state := by
  induction reached with
  | initial created => exact Frontier.created created
  | @extend previousTurns previousEffects before turn emitted after prior advanced ih =>
    obtain ⟨admitted, result⟩ := step_service_eq advanced
    have target : (service before turn).1 = after := congrArg Prod.fst result
    exact target ▸ serviceFrontier ih (Bool.and_eq_true_iff.mp admitted).1

theorem reachable_authorityFrontier (reached : Reachable turns effects state) : state.authorityFrontier :=
  (reachableFrontier reached).fresh

theorem reachable_prepared_frontier (reached : Reachable turns effects state)
    (admitted : entryAdmissible state turn = true) :
    (prepareInbox (prepareTransport state turn).1 turn).state.authorityFrontier :=
  (prepareFrontier (turn := turn) (transportFrontier (reachableFrontier reached) admitted)).fresh

theorem serviceEnter_authorityFrontier (fresh : state.authorityFrontier)
    (channel : state.requestChannel ≤ state.scenario.invocation) :
    (serviceEnter state turn due editor).1.authorityFrontier :=
  (enterFrontier ⟨fresh, channel⟩).fresh

theorem serviceOrdinary_authorityFrontier (fresh : state.authorityFrontier)
    (channel : state.requestChannel ≤ state.scenario.invocation) :
    (serviceOrdinary state turn editor notificationOwns).1.authorityFrontier :=
  (ordinaryFrontier ⟨fresh, channel⟩).fresh

attribute [spec_entry] reachable_authorityFrontier reachable_prepared_frontier

end Runner
