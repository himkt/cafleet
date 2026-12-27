import Spec.Runner.Message.Requests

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

private theorem abandonStepFrontier (safe : Frontier state) :
    Frontier (abandonOutstandingStep turn state entry) := by
  rcases entry with ⟨id, operation⟩
  have preserved : (abandonOutstandingStep turn state (id, operation)).requestAuthorities = state.requestAuthorities ∧
      (abandonOutstandingStep turn state (id, operation)).requestChannel = state.requestChannel ∧
      (abandonOutstandingStep turn state (id, operation)).occurrence = state.occurrence ∧
      (abandonOutstandingStep turn state (id, operation)).scenario.invocation = state.scenario.invocation := by
    unfold abandonOutstandingStep
    split
    · rename_i write
      cases write.target <;> exact ⟨rfl, rfl, rfl, rfl⟩
    · exact ⟨rfl, rfl, rfl, rfl⟩
  exact safe.same preserved.1 preserved.2.1 preserved.2.2.1 (Nat.le_of_eq preserved.2.2.2.symm)

private theorem Frontier.created (created : create scenario = .ok state) : Frontier state := by
  by_cases invalid : scenario.recipient ≤ 0
  · simp [create, invalid] at created
    contradiction
  cases frame : Terminal.initial scenario.rows scenario.cols with
  | error cause =>
    simp [create, invalid, frame] at created
    contradiction
  | ok terminal =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause =>
      simp [create, invalid, frame, outer] at created
      contradiction
    | ok initial =>
      simp [create, invalid, frame, outer] at created
      cases created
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
    refine ⟨authorityFrontier_transport safe.fresh rfl ?_, safe.channel⟩
    let count := effects.countP (fun effect => match effect with | .request .. => true | _ => false)
    change state.nextId = ⟨state.requestChannel, state.occurrence + count⟩ ∨
      state.nextId.precedes ⟨state.requestChannel, state.occurrence + count⟩
    by_cases empty : count = 0
    · exact .inl (by simp [State.nextId, empty])
    · exact .inr (.inr ⟨rfl, by
        change state.occurrence < state.occurrence + count
        omega⟩)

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
    Frontier (completeNotification state turn active part).1 := by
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
  by_cases written :
      (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left written]
    exact safe.same rfl rfl rfl (Nat.le_refl _)
  rw [ite_eq_right written]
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
        | .message part => { next with occupied := some {part}, enter := none }
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact valid.same rfl rfl rfl (Nat.le_refl _)
    · exact valid
  have finish (next : State) (effects : List Effect) (valid : Frontier next) :
      Frontier (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({next with closing}, sent.effect :: effects)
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
  have choose {guard : Prop} [Decidable guard] {left right : State}
      (accepted : Frontier left) (rejected : Frontier right) : Frontier (if guard then left else right) := by
    split
    · exact accepted
    · exact rejected
  unfold advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe.same rfl rfl rfl (Nat.le_refl _)
    | exact stopFrontier safe
    | (refine Frontier.request (turn := turn) (operation := .ptyWrite _) (preview := some _) ?_
       exact safe.same rfl rfl rfl (Nat.le_refl _))
    | (refine abandonStepFrontier ?_
       refine Frontier.request (turn := turn) (operation := .ptyWrite _) (preview := some _) ?_
       exact safe.same rfl rfl rfl (Nat.le_refl _))
    | (apply resolvedFrontier
       refine Frontier.request (turn := turn) (operation := .ptyWrite _) (preview := some _) ?_
       exact safe.same rfl rfl rfl (Nat.le_refl _))
    | split
  all_goals
    rw [apply_ite Prod.fst]
    apply choose
    · dsimp only
      apply abandonStepFrontier
      apply Frontier.request
      exact safe.same rfl rfl rfl (Nat.le_refl _)
    · split
      · dsimp only
        apply resolvedFrontier
        apply Frontier.request
        exact safe.same rfl rfl rfl (Nat.le_refl _)
      · dsimp only
        apply Frontier.request
        exact safe.same rfl rfl rfl (Nat.le_refl _)

private theorem partFrontier {insertion : String} (safe : Frontier state) :
    Frontier (startPart state turn frozen insertion).1 := by
  unfold startPart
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
    | exact partFrontier safe
    | exact reserved _ rfl rfl rfl rfl
    | (apply partFrontier; exact reserved _ rfl rfl rfl rfl)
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

private def FrontierFields (before after : State) : Prop :=
  after.requestAuthorities = before.requestAuthorities ∧
    after.requestChannel = before.requestChannel ∧
    after.occurrence = before.occurrence ∧
    after.scenario.invocation = before.scenario.invocation

private theorem abandonFields (state : State) (turn : Turn) :
    FrontierFields state (abandonOutstanding state turn) := by
  have preserves (current : State) (entry : RequestId × Request) :
      FrontierFields current (abandonOutstandingStep turn current entry) := by
    obtain ⟨id, operation⟩ := entry
    unfold abandonOutstandingStep
    split
    · rename_i write
      cases write.target <;> exact ⟨rfl, rfl, rfl, rfl⟩
    · exact ⟨rfl, rfl, rfl, rfl⟩
  have fold (entries : List (RequestId × Request)) (current : State) :
      FrontierFields current (entries.foldl (abandonOutstandingStep turn) current) := by
    induction entries generalizing current with
    | nil => exact ⟨rfl, rfl, rfl, rfl⟩
    | cons entry rest ih =>
      obtain ⟨authority₁, channel₁, occurrence₁, invocation₁⟩ := preserves current entry
      obtain ⟨authority₂, channel₂, occurrence₂, invocation₂⟩ :=
        ih (abandonOutstandingStep turn current entry)
      exact ⟨authority₂.trans authority₁, channel₂.trans channel₁,
        occurrence₂.trans occurrence₁, invocation₂.trans invocation₁⟩
  exact fold state.awaiting { state with awaiting := [] }

private theorem abandonFrontier (safe : Frontier state) : Frontier (abandonOutstanding state turn) := by
  obtain ⟨authority, channel, occurrence, invocation⟩ := abandonFields state turn
  exact safe.same authority channel occurrence (Nat.le_of_eq invocation.symm)

private theorem finishLossFrontier (safe : Frontier state) : Frontier (finishProcessLoss state turn) := by
  unfold finishProcessLoss
  exact (abandonFrontier (turn := turn) safe).same rfl rfl rfl (Nat.le_refl _)

private theorem reopenInvocation (admitted : entryAdmissible state turn = true)
    (opened : turn.reopen = some scenario) : state.scenario.invocation < scenario.invocation := by
  have allowed : canReopen state scenario turn = true := by
    simp only [entryAdmissible, opened, Bool.and_eq_true] at admitted
    exact admitted.1.1.1.1.1.1.1
  simp only [canReopen, Bool.and_eq_true, decide_eq_true_eq] at allowed
  exact allowed.1.2

private theorem reopenFrontier (safe : Frontier state) (admitted : entryAdmissible state turn = true) :
    Frontier (reopen state turn).1 := by
  cases opened : turn.reopen with
  | none => simpa only [reopen, opened, Id.run, Pure.pure] using safe
  | some scenario =>
    have later := reopenInvocation admitted opened
    have abandoned := abandonFrontier (turn := turn) safe
    have fields := abandonFields state turn
    have replacement : state.nextId.precedes ⟨scenario.invocation, 0⟩ :=
      .inl (Nat.lt_of_le_of_lt safe.channel later)
    simp only [reopen, opened, Id.run, Pure.pure]
    split
    · split
      · exact safe.same rfl rfl rfl (Nat.le_of_lt later)
      · have future : (abandonOutstanding state turn).scenario.invocation ≤ scenario.invocation :=
          Nat.le_trans (Nat.le_of_eq fields.2.2.2) (Nat.le_of_lt later)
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
  have advanced : retired.nextId = next.nextId ∨ retired.nextId.precedes next.nextId := by
    rcases Nat.eq_or_lt_of_le monotone with same | later
    · exact .inl (congrArg (RequestId.mk retired.requestChannel) same)
    · exact .inr (.inr ⟨rfl, later⟩)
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

private theorem foldFrontier {α : Type} (perform : State → α → State × List Effect)
    (stepSafe : ∀ state item, Frontier state → Frontier (perform state item).1)
    (items : List α) (before : State × List Effect) (safe : Frontier before.1) :
    Frontier (items.foldl (fun acc item =>
      let emitted := perform acc.1 item
      (emitted.1, acc.2 ++ emitted.2)) before).1 := by
  induction items generalizing before with
  | nil => exact safe
  | cons item rest ih => exact ih _ (stepSafe before.1 item safe)

private theorem transportFrontier (safe : Frontier state) (admitted : entryAdmissible state turn = true) :
    Frontier (prepareTransport state turn).1 := by
  have opened := reopenFrontier safe admitted
  by_cases lost : (reopen state turn).1.processLost = true
  · simpa only [prepareTransport, lost, ite_true] using opened
  simp [prepareTransport, lost]
  apply foldFrontier (fun state reply => lateReply state turn reply _) (fun _ _ => lateFrontier)
  apply foldFrontier (fun state row => insertMessage state turn row) (fun _ _ => insertFrontier)
  have prepared := housekeepingFrontier (turn := turn) opened
  split <;> exact prepared.same rfl rfl rfl (Nat.le_refl _)

private theorem drainFrontier (safe : Frontier state) : Frontier (drainInbox state turn).1 := by
  unfold drainInbox
  split
  · exact safe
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

private theorem prepareFrontier (safe : Frontier state) : Frontier (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := serviceClosing state turn
  let human := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost
    then forwardHuman closed.1 turn else (closed.1, [])
  have closedSafe := closingFrontier (turn := turn) safe
  have humanSafe : Frontier human.1 := by
    unfold human
    split
    · exact forwardFrontier closedSafe
    · exact closedSafe
  let drained := drainInbox human.1 turn
  have drainedSafe : Frontier drained.1 := drainFrontier humanSafe
  have begun : Frontier (beginInboxStatus drained.1 turn).1 := by
    unfold beginInboxStatus
    split
    · exact drainedSafe
    · exact beginStatusFrontier drainedSafe
  let status := (beginInboxStatus drained.1 turn).1
  let scheduled := schedule status.deadlines (status.occupied.map (·.part)) turn.now turn.service
  let prepared := { status with deadlines := scheduled.2 }
  let editor := inspectEditor prepared
  let inspected := inspectOccupied prepared scheduled.1 editor
  have inspectedSafe : Frontier inspected := inspectFrontier (begun.same rfl rfl rfl (Nat.le_refl _))
  change Frontier (if ordinaryBarrierCleared inspected editor
    then { inspected with ordinaryBarrier := none } else inspected)
  split <;> exact inspectedSafe.same rfl rfl rfl (Nat.le_refl _)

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
    Frontier (serviceInbox prepared turn).1 := by
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [serviceInbox, Id.run, Pure.pure]
  split
  · exact safe
  split
  · exact ordinaryFrontier (pendingFrontier safe)
  split
  · split
    · exact ordinaryFrontier safe
    · exact safe
  split
  · exact ordinaryFrontier safe
  have entered := enterFrontier (turn := turn) (due := due) (editor := editor) safe
  split
  · exact entered
  have served := ordinaryFrontier (turn := turn) (editor := editor)
    (notificationOwns := (serviceEnter state turn due editor).1.notification.isSome ||
      (serviceEnter state turn due editor).1.occupied.isSome ||
      (serviceEnter state turn due editor).1.frozen.isSome) entered
  split
  · exact served
  split
  · exact advanceFrontier served
  split
  · exact startFrontier served
  · exact served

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
    by_cases allowed : admissible before turn = true
    · have stepped : (Except.ok (service before turn) : Except String (State × List Effect)) =
          .ok (after, emitted) := by
        simpa only [step, evaluate, allowed, ite_true] using advanced
      have admitted : entryAdmissible before turn = true := by
        simp only [admissible, Bool.and_eq_true] at allowed
        exact allowed.1
      have target : (service before turn).1 = after := congrArg Prod.fst (Except.ok.inj stepped)
      exact target ▸ serviceFrontier ih admitted
    · simp [step, evaluate, allowed] at advanced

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

attribute [guide_entry] Runner.reachable_authorityFrontier
