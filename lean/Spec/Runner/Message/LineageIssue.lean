import Spec.Runner.Message.Lineage

namespace Runner

theorem MessageLineage.activeReservationValid (lineage : MessageLineage state)
    (live : state.notification = some active) :
    active.reservation.recipient = state.scenario.recipient ∧
      Queue.validate state.queued active.reservation = .ok () := by
  exact lineage.frozenValid ⟨active.reservation, active.plan⟩ (by
    simp [State.frozen, State.delivery_eq_writing live, DeliveryState.frozen])

theorem literalRequest_membership (state : State) (turn : Turn) (write : WriteRequest)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked))
    (entry : RequestId × Request)
    (member : entry ∈ (request state turn (.ptyWrite write) preview).state.awaiting) :
    entry ∈ state.awaiting ∨ entry = (state.nextId, .ptyWrite write) := by
  change entry ∈ (if (request state turn (.ptyWrite write) preview).response == .outstanding then
    state.awaiting ++ [(state.nextId, .ptyWrite write)] else state.awaiting) at member
  split at member
  · simpa only [List.mem_append, List.mem_singleton] using member
  · exact .inl member

@[spec_entry] theorem issuedLiteral_messageLineage (state : State) (turn : Turn)
    (active : Notification) (write : WriteRequest)
    (checked : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)
    (lineage : MessageLineage state) (frontier : state.authorityFrontier)
    (live : state.notification = some active)
    (reservation : checked.reservation = active.reservation) (rows : checked.rows = state.queued)
    (issued : active.write.request turn.now = some write) (order : active.write.attempt ≤ state.occurrence)
    (clear : state.awaiting.any (fun entry => match entry.2 with
      | .ptyWrite prior => prior.target == active.write.target
      | _ => false) = false) :
    MessageLineage (request state turn (.ptyWrite write) (some checked)).state := by
  let sent := request state turn (.ptyWrite write) (some checked)
  change MessageLineage sent.state
  obtain ⟨address, stage, attempt, offset, bytes⟩ := ActiveWrite.request_matches issued
  have noOlderLiteral (id : RequestId) (prior : WriteRequest) (notificationDestination : MessageTarget)
      (member : (id, Request.ptyWrite prior) ∈ state.awaiting)
      (target : prior.target = .message notificationDestination) (isLiteral : prior.stage = .literal) : False := by
    obtain ⟨pinned, current, _, _, pin⟩ := lineage.awaitingLiteral id prior notificationDestination member target isLiteral
    have same := Option.some.inj (current.symm.trans live)
    have blocked : state.awaiting.any (fun entry => match entry.2 with
        | .ptyWrite prior => prior.target == active.write.target
        | _ => false) = true := by
      apply List.any_eq_true.mpr
      refine ⟨(id, .ptyWrite prior), member, ?_⟩
      simpa only [same, beq_iff_eq] using pin.target
    exact Bool.noConfusion (clear.symm.trans blocked)
  have awaiting (id : RequestId) (prior : WriteRequest)
      (member : (id, Request.ptyWrite prior) ∈ sent.state.awaiting) :
      (id, Request.ptyWrite prior) ∈ state.awaiting ∨ id = state.nextId ∧ prior = write := by
    rcases literalRequest_membership state turn write (some checked) _ member with older | exactPair
    · exact .inl older
    · exact .inr ⟨congrArg Prod.fst exactPair, Request.ptyWrite.inj (congrArg Prod.snd exactPair)⟩
  refine ⟨lineage.frozenValid, lineage.pendingOwner, lineage.activeTarget, lineage.activeEffect,
    lineage.activeProgress, ?_, ?_, lineage.closingSeen, lineage.enterSeen, ?_, ?_, ?_, ?_⟩
  · intro id prior notificationDestination member target isLiteral
    rcases awaiting id prior member with older | ⟨sameId, sameWrite⟩
    · exact False.elim (noOlderLiteral id prior notificationDestination older target isLiteral)
    · subst id prior
      exact ⟨active, live, request_literalAuthority state turn write active checked frontier reservation rows,
        rfl, ⟨address, stage, attempt, offset, bytes⟩⟩
  · intro id prior notificationDestination member target nonliteral
    rcases awaiting id prior member with older | ⟨_, sameWrite⟩
    · exact lineage.awaitingKey id prior notificationDestination older target nonliteral
    · subst prior
      simp [stage] at nonliteral
  · intro id prior notificationDestination member target
    rcases awaiting id prior member with older | ⟨sameId, sameWrite⟩
    · obtain ⟨attemptOrder, channel, occurrence⟩ := lineage.awaitingOrder id prior notificationDestination older target
      exact ⟨attemptOrder, channel, Nat.lt_succ_of_lt occurrence⟩
    · subst id prior
      exact ⟨attempt.symm ▸ order, rfl, Nat.lt_succ_self _⟩
  · intro id prior notificationDestination member target
    rcases awaiting id prior member with older | ⟨_, sameWrite⟩
    · exact lineage.awaitingStage id prior notificationDestination older target
    · subst prior
      exact .inl stage
  · intro id first otherId other firstDestination otherDestination firstMember otherMember firstTarget otherTarget firstStage otherStage
    rcases awaiting id first firstMember with older | ⟨firstId, firstWrite⟩
    · exact False.elim (noOlderLiteral id first firstDestination older firstTarget firstStage)
    rcases awaiting otherId other otherMember with older | ⟨secondId, secondWrite⟩
    · exact False.elim (noOlderLiteral otherId other otherDestination older otherTarget otherStage)
    · exact ⟨firstId.trans secondId.symm, firstWrite.trans secondWrite.symm⟩
  · intro record member notificationDestination target
    obtain ⟨previousAttempt, previousOrder⟩ := lineage.messageWriteOrder record member notificationDestination target
    refine ⟨previousAttempt, ?_⟩
    rcases previousOrder with invocation | ⟨same, occurrence⟩
    · exact .inl invocation
    · exact .inr ⟨same, Nat.lt_succ_of_lt occurrence⟩

theorem notificationEdit_messageLineage (state : State) (active edited : Notification)
    (evidence : Option Queue.Attempt)
    (lineage : MessageLineage state) (live : state.notification = some active)
    (reservation : edited.reservation = active.reservation) (write : edited.write = active.write)
    (effective : edited.effective = active.effective) :
    MessageLineage { state with delivery := .writing edited, attemptEvidence := evidence } := by
  refine ⟨?_, (by intro _ impossible; cases impossible), ?_, ?_, ?_, ?_, lineage.awaitingKey,
    (by intro _ _ impossible; cases impossible), lineage.enterSeen, lineage.awaitingOrder, lineage.awaitingStage,
    lineage.singleLiteral, lineage.messageWriteOrder⟩
  · intro frozen selected
    have same : (⟨edited.reservation, edited.plan⟩ : FrozenNotification) = frozen := Option.some.inj selected
    subst frozen
    exact reservation.symm ▸ lineage.activeReservationValid live
  · intro current selected
    have same : edited = current := Option.some.inj selected
    subst current
    change edited.write.target = .message (state.previewTarget edited.reservation)
    simpa only [write, reservation] using lineage.activeTarget active live
  · intro current selected
    have same : edited = current := Option.some.inj selected
    subst current
    change edited.effective =
      state.previewSeen (state.previewTarget edited.reservation) state.requestChannel edited.write.attempt
    simpa only [effective, write, reservation] using lineage.activeEffect active live
  · intro current selected progress
    have same : edited = current := Option.some.inj selected
    subst current
    rw [effective]
    exact lineage.activeProgress active live (write ▸ progress)
  · intro id prior notificationDestination member target stage
    obtain ⟨initial, selected, certified, channel, pin⟩ := lineage.awaitingLiteral id prior notificationDestination member target stage
    have same := Option.some.inj (selected.symm.trans live)
    subst initial
    obtain ⟨address, literal, attempt, offset, bytes⟩ := pin
    refine ⟨edited, rfl, ?_, channel, ?_⟩
    · obtain ⟨authority, checked, found, preview, previousReservation, owner, rows⟩ := certified
      exact ⟨authority, checked, found, preview, previousReservation.trans reservation.symm, owner, rows⟩
    · exact ⟨address.trans (congrArg ActiveWrite.target write).symm, literal,
        attempt.trans (congrArg ActiveWrite.attempt write).symm,
        offset.trans (congrArg ActiveWrite.offset write).symm,
        bytes.trans (congrArg (fun active => active.literal.bytes.drop active.offset) write).symm⟩

@[spec_entry] theorem startLiteral_messageLineage (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) (lineage : MessageLineage state) (idle : state.notification = none)
    (reserved : state.frozen = some frozen) :
    let reservation := frozen.reservation
    let frame := snapshot state
    let active : Notification := ⟨reservation,
      { target := .message (state.previewTarget reservation)
        attempt := state.occurrence
        literal := Literal.pin frame (state.scenario.backend == .codex) insertion
        deadline := turn.now + 200 },
      frame, insertion, state.outer.editorGeneration, 0, false, none, frozen.plan⟩
    let started := { state with delivery := .writing active }
    startLiteral state turn frozen insertion = advanceNotification started turn active true ∧
      MessageLineage started ∧ active.write.attempt = started.occurrence := by
  intro reservation frame active started
  refine ⟨rfl, ?_, rfl⟩
  refine ⟨?_, (by intro _ impossible; cases impossible), ?_, ?_, ?_, ?_, lineage.awaitingKey,
    (by intro _ _ impossible; cases impossible), lineage.enterSeen, lineage.awaitingOrder, lineage.awaitingStage,
    lineage.singleLiteral, lineage.messageWriteOrder⟩
  · intro current selected
    have same : frozen = current := Option.some.inj selected
    subst current
    exact lineage.frozenValid frozen reserved
  · intro current selected
    have eq : active = current := Option.some.inj selected
    subst current
    rfl
  · intro current selected
    have eq : active = current := Option.some.inj selected
    subst current
    change false = state.previewSeen (state.previewTarget reservation) state.requestChannel state.occurrence
    exact (lineage.messageWriteOrder.freshPreview (state.previewTarget reservation)).symm
  · intro current selected progress
    have eq : active = current := Option.some.inj selected
    subst current
    exact False.elim (Nat.lt_irrefl 0 progress)
  · intro id write notificationDestination member target stage
    obtain ⟨_, current, _⟩ := lineage.awaitingLiteral id write notificationDestination member target stage
    rw [idle] at current
    contradiction

end Runner
