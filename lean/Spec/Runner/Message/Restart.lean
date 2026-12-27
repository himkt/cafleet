import Spec.Runner.MessagingProjection

namespace Runner

private theorem retirementRows (snapshot : Queue.Snapshot rows recipient) {retiredId : Option Int}
    (retired : Queue.retire rows recipient attempt = .ok (after, retiredId)) :
    (∀ row ∈ Messaging.sqlQueue recipient after, row.previewReservedAt = none) ∧
    (retiredId = none → after = rows) ∧
    (∀ messageId, retiredId = some messageId → after ≠ rows) := by
  let eligible := fun row : Storage.MessageRow => Messaging.queuedFor recipient row && row.previewReservedAt.isSome
  cases found : rows.find? eligible with
  | none =>
    simp only [Queue.retire, eligible, found] at retired
    have same : (rows, none) = (after, retiredId) := Except.ok.inj retired
    obtain ⟨sameRows, sameId⟩ := Prod.mk.inj same
    subst after
    subst retiredId
    refine ⟨?_, fun _ => rfl, ?_⟩
    · intro row member
      have facts := List.mem_filter.mp member
      have absent := List.find?_eq_none.mp found row facts.1
      simpa [eligible, facts.2] using absent
    · intro messageId incompatible
      cases incompatible
  | some selected =>
    have chosen := List.mem_of_find?_eq_some found
    have facts : Messaging.queuedFor recipient selected = true ∧ selected.previewReservedAt.isSome := by
      simpa [eligible] using List.find?_some found
    have selectedQueued : selected ∈ Messaging.sqlQueue recipient rows :=
      List.mem_filter.mpr ⟨chosen, facts.1⟩
    cases stamp : selected.previewReservedAt with
    | none => simp [Queue.retire, eligible, found, stamp] at retired
    | some original =>
      let attempted := ((attempt.filter (fun a => Queue.matchesReservation a.reservation selected)).map
        (·.attemptedAt)).getD original
      let replacement := Queue.settle selected .uncertain attempted
      simp only [Queue.retire, eligible, found, stamp] at retired
      have same : (Queue.replace rows replacement, some selected.id) = (after, retiredId) := Except.ok.inj retired
      obtain ⟨sameRows, sameId⟩ := Prod.mk.inj same
      subst after
      subst retiredId
      let update (row : Storage.MessageRow) := if row.id == selected.id then replacement else row
      change (∀ row ∈ Messaging.sqlQueue recipient (rows.map update), row.previewReservedAt = none) ∧ _
      have clean : ∀ row ∈ Messaging.sqlQueue recipient (rows.map update), row.previewReservedAt = none := by
        intro row member
        obtain ⟨mapped, queued⟩ := List.mem_filter.mp member
        obtain ⟨old, oldMember, rfl⟩ := List.mem_map.mp mapped
        by_cases sameId : old.id = selected.id
        · simp [update, sameId, replacement, Queue.settle, Queue.clear, Messaging.queuedFor,
            Storage.Status.asText] at queued
        · have oldQueued : old ∈ Messaging.sqlQueue recipient rows :=
            List.mem_filter.mpr ⟨oldMember, by simpa [update, sameId] using queued⟩
          cases marker : old.previewReservedAt with
          | some stamp =>
            have positive : old.previewReservedAt.isSome := by simp [marker]
            have sameRow := snapshot.uniqueReservation old oldQueued selected selectedQueued positive facts.2
            exact False.elim (sameId (congrArg Storage.MessageRow.id sameRow))
          | none => simp [update, sameId, marker]
      refine ⟨clean, ?_, ?_⟩
      · intro incompatible
        cases incompatible
      · intro _ _ unchanged
        change rows.map update = rows at unchanged
        rw [unchanged] at clean
        simp [clean selected selectedQueued] at facts

private theorem retiredJournal_advance (projection : MessageProjection) (before after : State) (turn : Turn)
    (rowEffect : MessageRows before.queued .retire after.queued)
    (database : before.scenario.owner.database = projection.key.database)
    (sameScenario : after.scenario = before.scenario) (sameMessages : after.messages = before.messages)
    (sameWrites : after.writes = before.writes) (down : after.messagePhase = .down)
    (outcome : after.queued = before.queued ∨
      (∃ attempt id, Queue.retire before.queued before.scenario.recipient attempt = .ok (after.queued, id) ∧
        (turn.owner = .verified before.scenario.owner ∨
          Lifecycle.verifiedTerminated before.scenario.owner.process turn.priorOwner = true))) :
    projection.Advance before (journal before after turn .retire rowEffect) := by
  let entry := messageMicrostep before after turn .retire rowEffect
  apply journal_advance projection before after turn .retire rowEffect sameMessages
  have source : projection.microstepView entry false = projection.view before := by
    rw [projection.view_local before database.symm]
    simp [entry, messageMicrostep, MessageProjection.microstepView, beq_iff_eq]
  have destination : projection.microstepView entry true = projection.view after := by
    rw [projection.view_local after (by rw [sameScenario, database])]
    simp [entry, messageMicrostep, MessageProjection.microstepView, sameScenario, beq_iff_eq]
  rw [← source, ← destination, sameWrites]
  rcases outcome with sameQueue | ⟨attempt, id, retired, authorized⟩
  · by_cases recipient : before.scenario.recipient = projection.key.recipient
    · simpa [entry, messageMicrostep, MessageProjection.microstepView, MessageProjection.eventsAt,
        sameQueue, database, recipient, down, MessageProjection.phase, guard] using
        (MessageMove.quiet (.crash : Messaging.Step _ _ _ .crash _ .down)
          (by intro id impossible; nomatch impossible) (records := before.writes))
    · have inverse := Ne.symm recipient
      simp only [entry, messageMicrostep, MessageProjection.microstepView, MessageProjection.eventsAt,
        database, recipient, inverse, sameQueue, guard, beq_iff_eq, Bool.false_eq_true, ↓reduceIte]
      exact .stutter
  · have retiredProperties := retirementRows (before.queueSnapshot before.scenario.recipient) retired
    cases id with
    | none =>
      have sameQueue := retiredProperties.2.1 rfl
      by_cases recipient : before.scenario.recipient = projection.key.recipient
      · simpa [entry, messageMicrostep, MessageProjection.microstepView, MessageProjection.eventsAt,
          sameQueue, database, recipient, down, MessageProjection.phase, guard] using
          (MessageMove.quiet (.crash : Messaging.Step _ _ _ .crash _ .down)
            (by intro id impossible; nomatch impossible) (records := before.writes))
      · have inverse := Ne.symm recipient
        simp only [entry, messageMicrostep, MessageProjection.microstepView, MessageProjection.eventsAt,
          database, recipient, inverse, sameQueue, guard, beq_iff_eq, Bool.false_eq_true, ↓reduceIte]
        exact .stutter
    | some id =>
      by_cases recipient : before.scenario.recipient = projection.key.recipient
      · exact projection.retire_move entry before.writes rfl database recipient down authorized retired
          (Ne.symm (retiredProperties.2.2 id rfl))
      · have inverse := Ne.symm recipient
        have rows := Queue.ranked_same_recipient_rows projection.creationTimestamps projection.creationShift
          projection.reservationTime projection.key.recipient
          (Queue.retire_preserves_other attempt (before.queueSnapshot _) recipient retired)
        simp only [entry, messageMicrostep, MessageProjection.microstepView, MessageProjection.eventsAt,
          database, recipient, inverse, guard, beq_iff_eq, Bool.false_eq_true, ↓reduceIte, MessageView.ofRows]
        rw [rows]
        exact .stutter

private theorem restartJournal_advance (projection : MessageProjection) (before after : State) (turn : Turn)
    (sameQueue : after.queued = before.queued) (sameMessages : after.messages = before.messages)
    (sameWrites : after.writes = before.writes) (database : before.scenario.owner.database = projection.key.database)
    (sameDatabase : after.scenario.owner.database = before.scenario.owner.database)
    (sameRecipient : after.scenario.recipient = before.scenario.recipient)
    (down : before.messagePhase = .down) (idle : after.messagePhase = .idle)
    (authorized : turn.owner = .verified after.scenario.owner)
    (clean : ∀ row ∈ Messaging.sqlQueue before.scenario.recipient before.queued, row.previewReservedAt = none) :
    projection.Advance before (journal before after turn .restart
      (sameQueue.symm ▸ MessageRows.unchanged)) := by
  apply journal_advance _ _ _ _ _ _ sameMessages
  rw [sameWrites, projection.view_local before database.symm,
    projection.view_local after (by rw [sameDatabase, database])]
  by_cases recipient : before.scenario.recipient = projection.key.recipient
  · let observation : Messaging.Observation := ⟨projection.owner after.scenario.owner,
      turn.owner == .verified after.scenario.owner, true, false, false⟩
    have owned : observation.owns (projection.owner after.scenario.owner) := by
      simp [observation, authorized, Messaging.Observation.owns]
    exact (by
      simpa [MessageProjection.eventsAt, messageMicrostep, sameQueue, sameRecipient,
        database, recipient, down, idle, guard, MessageProjection.phase] using
        MessageMove.restart projection.key projection.creationTimestamps projection.creationShift
          projection.reservationTime (projection.owner after.scenario.owner) observation before.queued
          before.writes owned (recipient ▸ clean))
  · have inverse := Ne.symm recipient
    simp [MessageProjection.eventsAt, messageMicrostep, sameQueue, sameRecipient,
      database, recipient, inverse, guard]
    exact .stutter

private theorem abandon_identity (state : State) (turn : Turn) :
    (abandonOutstanding state turn).scenario = state.scenario ∧
    (abandonOutstanding state turn).status = state.status := by
  have invariant (entries : List (RequestId × Request)) (start : State) :
      (entries.foldl (abandonOutstandingStep turn) start).scenario = start.scenario ∧
      (entries.foldl (abandonOutstandingStep turn) start).status = start.status := by
    induction entries generalizing start with
    | nil => exact ⟨rfl, rfl⟩
    | cons entry rest induction =>
      obtain ⟨id, operation⟩ := entry
      have next := induction (abandonOutstandingStep turn start (id, operation))
      cases operation <;> try exact next
      next write =>
        cases target : write.target <;> simpa [abandonOutstandingStep, target, recordWrite, journal] using next
  exact invariant state.awaiting { state with awaiting := [] }

private theorem ownerTerminates (state : State) (turn : Turn)
    (authorization : (turn.owner == .verified state.scenario.owner ||
      Lifecycle.verifiedTerminated state.scenario.owner.process turn.priorOwner) = true) :
    turn.owner = .verified state.scenario.owner ∨
      Lifecycle.verifiedTerminated state.scenario.owner.process turn.priorOwner = true := by
  simpa using authorization

@[spec_entry] theorem finishProcessLoss_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (database : state.scenario.owner.database = projection.key.database)
    (abandoned : projection.Advance state (abandonOutstanding state turn)) :
    projection.Advance state (finishProcessLoss state turn) := by
  have localDatabase : projection.key.database = (abandonOutstanding state turn).scenario.owner.database := by
    rw [(abandon_identity state turn).1]
    exact database.symm
  apply abandoned.trans
  unfold finishProcessLoss
  apply crashJournal_advance projection _ _ turn localDatabase <;> rfl

private theorem abandonEmpty {state : State} (turn : Turn) (awaiting : state.awaiting = []) :
    abandonOutstanding state turn = state := by
  cases state
  simp_all [abandonOutstanding]

theorem shutdown_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (database : state.scenario.owner.database = projection.key.database)
    (abandoned : projection.Advance state (abandonOutstanding state turn)) :
    projection.Advance state (shutdown state turn).1 := by
  have original := (abandon_identity state turn).1
  apply abandoned.trans
  let base := abandonOutstanding state turn
  have baseDatabase : base.scenario.owner.database = projection.key.database := by
    change (abandonOutstanding state turn).scenario.owner.database = _
    rw [original, database]
  let stopped := shutdownOrdinary base turn
  let adjusted := { base with input := stopped.input, occurrence := stopped.occurrence }
  have ordinary : projection.Advance base adjusted := .frame projection rfl rfl rfl rfl rfl
  apply ordinary.trans
  by_cases lost : (shutdownOrdinary (abandonOutstanding state turn) turn).lost = true
  · simp only [shutdown, lost, ↓reduceIte]
    have awaiting : adjusted.awaiting = [] := abandonOutstanding_awaiting state turn
    exact finishProcessLoss_advance projection adjusted turn baseDatabase
      (by rw [abandonEmpty turn awaiting]; exact MessageProjection.Advance.refl projection adjusted)
  · by_cases authorized : (turn.owner == .verified (abandonOutstanding state turn).scenario.owner ||
        Lifecycle.verifiedTerminated (abandonOutstanding state turn).scenario.owner.process turn.priorOwner) = true
    · cases committed : Queue.retire (abandonOutstanding state turn).queued
          (abandonOutstanding state turn).scenario.recipient (abandonOutstanding state turn).attemptEvidence with
      | ok outcome =>
        obtain ⟨queued, id⟩ := outcome
        simp only [shutdown, lost, authorized, ↓reduceIte]
        refine retiredJournal_advance projection adjusted _ turn _ baseDatabase ?_ ?_ ?_ ?_ ?_
        · rfl
        · rfl
        · rfl
        · simp [State.messagePhase]
        · refine Or.inr ⟨base.attemptEvidence, id, ?_, ownerTerminates base turn authorized⟩
          refine committed.trans (congrArg (fun rows => Except.ok (rows, id)) ?_)
          dsimp only
          split
          · rename_i stored retiredId actual
            exact (Prod.mk.inj (Except.ok.inj (committed.symm.trans actual))).1
          · rename_i cause actual
            rw [committed] at actual
            cases actual
      | error cause =>
        simp only [shutdown, lost, authorized, ↓reduceIte]
        refine retiredJournal_advance projection adjusted _ turn _ baseDatabase ?_ ?_ ?_ ?_ ?_
        · rfl
        · rfl
        · rfl
        · simp [State.messagePhase]
        · apply Or.inl
          dsimp only
          split
          · rename_i stored retiredId actual
            rw [committed] at actual
            cases actual
          · rfl
    · simp only [shutdown, lost, authorized]
      refine retiredJournal_advance projection adjusted _ turn _ baseDatabase ?_ ?_ ?_ ?_ ?_
      · rfl
      · rfl
      · rfl
      · simp [State.messagePhase]
      · exact Or.inl rfl


private theorem noReservations {rows : List Storage.MessageRow} {recipient : Int}
    (noReserved : ¬(Messaging.sqlQueue recipient rows).any (fun row => row.previewReservedAt.isSome) = true) :
    ∀ row ∈ Messaging.sqlQueue recipient rows, row.previewReservedAt = none := by
  intro row member
  cases marker : row.previewReservedAt with
  | none => rfl
  | some stamp =>
    exact False.elim (noReserved (List.any_eq_true.mpr ⟨row, member, by simp [marker]⟩))

private theorem admissible_reopen {state : State} {turn : Turn} {scenario : Scenario}
    (requested : turn.reopen = some scenario) (allowed : Admissible state turn) :
    turn.owner = .verified scenario.owner ∧
    state.scenario.owner.database = scenario.owner.database ∧
    state.scenario.recipient = scenario.recipient ∧
    (state.scenario.owner = scenario.owner ∨
      Lifecycle.verifiedTerminated state.scenario.owner.process turn.priorOwner = true) := by
  have verified : canReopen state scenario turn = true := by
    have entry : entryAdmissible state turn = true := by
      have both : (entryAdmissible state turn && correlatedResponses state (service state turn).2 turn) = true := allowed
      cases h : entryAdmissible state turn with
      | true => rfl
      | false => simp [h] at both
    cases reopened : canReopen state scenario turn with
    | true => rfl
    | false =>
      delta entryAdmissible at entry
      simp [requested, reopened] at entry
  have facts : turn.owner = .verified scenario.owner ∧
      state.scenario.owner.database = scenario.owner.database ∧
      state.scenario.recipient = scenario.recipient ∧
      state.scenario.invocation < scenario.invocation ∧
      ((state.processLost = false ∧ state.scenario.owner = scenario.owner) ∨
        (state.scenario.owner.epoch < scenario.owner.epoch ∧
          Lifecycle.verifiedTerminated state.scenario.owner.process turn.priorOwner = true)) := by
    delta canReopen at verified
    simpa [and_assoc] using verified
  exact ⟨facts.1, facts.2.1, facts.2.2.1, facts.2.2.2.2.imp And.right And.right⟩

private theorem restartCompleted_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (scenario : Scenario) (database : state.scenario.owner.database = projection.key.database)
    (sameDatabase : scenario.owner.database = state.scenario.owner.database)
    (sameRecipient : scenario.recipient = state.scenario.recipient)
    (down : state.messagePhase = .down) (verified : turn.owner = .verified scenario.owner)
    (clean : ∀ row ∈ Messaging.sqlQueue state.scenario.recipient state.queued, row.previewReservedAt = none) :
    projection.Advance state (journal state (restartCompleted state scenario) turn .restart) := by
  exact restartJournal_advance projection state (restartCompleted state scenario) turn rfl rfl rfl
    database sameDatabase sameRecipient down (by simp [restartCompleted, State.messagePhase]) verified clean

theorem reopen_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (database : state.scenario.owner.database = projection.key.database)
    (allowed : Admissible state turn)
    (abandoned : projection.Advance state (abandonOutstanding state turn)) :
    projection.Advance state (reopen state turn).1 := by
  delta reopen
  cases requested : turn.reopen with
  | none => simpa [requested] using MessageProjection.Advance.refl projection state
  | some scenario =>
    obtain ⟨verified, sameDatabase, sameRecipient, owner⟩ := admissible_reopen requested allowed
    let base := abandonOutstanding state turn
    have baseScenario : base.scenario = state.scenario := (abandon_identity state turn).1
    have sameStatus : base.status = state.status := (abandon_identity state turn).2
    have baseDatabase : base.scenario.owner.database = projection.key.database := by rw [baseScenario, database]
    have nextDatabase : scenario.owner.database = base.scenario.owner.database := by rw [baseScenario, sameDatabase]
    have nextRecipient : scenario.recipient = base.scenario.recipient := by rw [baseScenario, sameRecipient]
    by_cases sameOwner : scenario.owner = state.scenario.owner
    · by_cases running : state.status = .running
      · have harmless : projection.Advance state { state with scenario } := by
          apply MessageProjection.Advance.unrelated (writes := [])
          · simp [MessageProjection.view, sameOwner, ← sameRecipient, State.messagePhase]
          · rfl
          · simp
          · simp
        simpa [requested, sameOwner, running] using harmless
      · have down : base.messagePhase = .down := by simp [State.messagePhase, sameStatus, running]
        have authorized : turn.owner = .verified base.scenario.owner := by rwa [sameOwner, ← baseScenario] at verified
        by_cases occupied : (Messaging.sqlQueue base.scenario.recipient base.queued).any
            (fun row => row.previewReservedAt.isSome) = true
        · simp [sameOwner, running, base, occupied, Id.run]
          split
          · exact abandoned
          · rename_i queued id committed
            let next := { base with
              queued := queued
              queueSnapshot := fun key => Queue.retire_preserves_snapshot base.attemptEvidence (base.queueSnapshot key) committed }
            let retired := journal base next turn .retire (.retired committed)
            have nextDown : next.messagePhase = .down := by simp [next, State.messagePhase, sameStatus, running]
            have advanced : projection.Advance base retired :=
              retiredJournal_advance projection base next turn (.retired committed) baseDatabase rfl rfl rfl
                nextDown (Or.inr ⟨base.attemptEvidence, id, committed, Or.inl authorized⟩)
            have clean := (retirementRows (base.queueSnapshot base.scenario.recipient) committed).1
            have restarted := restartCompleted_advance projection retired turn scenario baseDatabase
              nextDatabase nextRecipient nextDown verified clean
            exact abandoned.trans (advanced.trans restarted)
        · have restarted := restartCompleted_advance projection base turn scenario baseDatabase
            nextDatabase nextRecipient down verified (noReservations occupied)
          simpa [requested, sameOwner, running, base, occupied] using abandoned.trans restarted
    · have gone : Lifecycle.verifiedTerminated base.scenario.owner.process turn.priorOwner = true := by
        rw [baseScenario]
        exact owner.resolve_left (Ne.symm sameOwner)
      simp [sameOwner, Id.run]
      split
      · rename_i queued id fresh committed created
        have stored : Queue.retire base.queued base.scenario.recipient none = .ok (queued, id) := by
          simpa [base, abandonOutstanding_queued, baseScenario] using committed
        let old := { base with
          queued := queued
          queueSnapshot := fun recipient => Queue.retire_preserves_snapshot none
            (state.queueSnapshot recipient) committed
          status := .completed 1
          notification := none
          closing := none
          frozen := none
          pending := none }
        let retired := journal base old turn .retire (.retired stored)
        have down : old.messagePhase = .down := rfl
        have advanced : projection.Advance base retired :=
          retiredJournal_advance projection base old turn (.retired stored) baseDatabase rfl rfl rfl
            down (Or.inr ⟨none, id, stored, Or.inr gone⟩)
        let next := { retired with
          scenario
          terminal := fresh.terminal
          ptySize := fresh.ptySize
          resizeSeq := fresh.resizeSeq
          status := .running
          processLost := false
          fenced := false
          occupied := none
          enter := none
          deadlines := {}
          outer := fresh.outer
          childOutputWatermark := 0
          drainState := none
          drainProof := none
          fatalDrain := none
          interactionEpisodes := {}
          awaiting := []
          attemptEvidence := none
          ordinaryBarrier := none
          input := InputService.retire retired.input
          housekeeping := {}
          directorRelay := none
          requestChannel := scenario.invocation
          occurrence := 0 }
        have clean := (retirementRows (base.queueSnapshot base.scenario.recipient) stored).1
        have restarted := restartJournal_advance projection retired next turn rfl rfl rfl baseDatabase
          nextDatabase nextRecipient down (by simp [next, retired, journal, old, State.messagePhase]) verified clean
        exact abandoned.trans (advanced.trans restarted)
      · exact MessageProjection.Advance.refl projection state
      · exact MessageProjection.Advance.refl projection state

attribute [spec_entry] shutdown_advance reopen_advance

private theorem journal_other_events (projection : MessageProjection) (before after : State)
    (turn : Turn) (action : MessageAction) (effect : MessageRows before.queued action after.queued)
    (kind : action = .retire ∨ action = .restart ∨ action = .crash)
    (different : before.scenario.recipient ≠ projection.key.recipient)
    (messages : after.messages = before.messages) :
    projection.events (journal before after turn action effect) = projection.events before := by
  rw [projection.events_append before _ [messageMicrostep before after turn action effect]
    (by simp [journal, messages])]
  rcases kind with rfl | rfl | rfl <;>
    simp [MessageProjection.eventsAt, messageMicrostep, guard, different]

private theorem segment_same_view {key : RecipientKey} {before after : MessageView}
    {writes writes' : List WriteRecord} {events : List Messaging.Event}
    (segment : MessageSegment key before writes events after writes') (empty : events = []) :
    after = before := by
  induction segment with
  | empty => rfl
  | @next _ _ _ _ _ event earlier move ih =>
    cases event with
    | none => cases move <;> exact ih empty
    | some event => simp at empty

private theorem stableView {projection : MessageProjection} {before after : State}
    (advance : projection.Advance before after) (events : projection.events after = projection.events before) :
    projection.view after = projection.view before := by
  obtain ⟨suffix, appended, segment⟩ := advance.advanceSegment
  rw [events] at appended
  have empty : suffix = [] := by
    have lengths := congrArg List.length appended
    simp at lengths
    simpa using lengths
  exact segment_same_view segment empty

@[spec_entry] theorem shutdown_other (projection : MessageProjection) (state : State) (turn : Turn)
    (database : state.scenario.owner.database = projection.key.database)
    (different : state.scenario.recipient ≠ projection.key.recipient)
    (abandoned : projection.Advance state (abandonOutstanding state turn))
    (abandonedEvents : projection.events (abandonOutstanding state turn) = projection.events state) :
    projection.view (shutdown state turn).1 = projection.view state ∧
      projection.events (shutdown state turn).1 = projection.events state := by
  let base := abandonOutstanding state turn
  let stopped := shutdownOrdinary base turn
  let adjusted := { base with input := stopped.input, occurrence := stopped.occurrence }
  have baseDifferent : base.scenario.recipient ≠ projection.key.recipient := by
    rw [(abandon_identity state turn).1]
    exact different
  have events : projection.events (shutdown state turn).1 = projection.events state := by
    rw [← abandonedEvents]
    unfold shutdown
    dsimp only
    split
    · have awaiting : adjusted.awaiting = [] := abandonOutstanding_awaiting state turn
      have observedDifferent : (abandonOutstanding adjusted turn).scenario.recipient ≠ projection.key.recipient := by
        rw [(abandon_identity adjusted turn).1]
        exact baseDifferent
      have noEvent : projection.events (finishProcessLoss adjusted turn) =
          projection.events (abandonOutstanding adjusted turn) := by
        unfold finishProcessLoss journalCrash
        exact journal_other_events projection (abandonOutstanding adjusted turn) _ turn .crash _
          (Or.inr (Or.inr rfl)) observedDifferent rfl
      change projection.events (finishProcessLoss adjusted turn) = projection.events adjusted
      exact noEvent.trans (congrArg projection.events (abandonEmpty turn awaiting))
    · by_cases authorized : (turn.owner == .verified (abandonOutstanding state turn).scenario.owner ||
          Lifecycle.verifiedTerminated (abandonOutstanding state turn).scenario.owner.process turn.priorOwner) = true
      · simp only [authorized, ↓reduceIte]
        split <;> exact journal_other_events projection adjusted _ turn .retire _ (Or.inl rfl) baseDifferent rfl
      · simp only [authorized]
        exact journal_other_events projection adjusted _ turn .retire _ (Or.inl rfl) baseDifferent rfl
  exact ⟨stableView (shutdown_advance projection state turn database abandoned) events, events⟩

@[spec_entry] theorem reopen_other (projection : MessageProjection) (state : State) (turn : Turn)
    (database : state.scenario.owner.database = projection.key.database)
    (different : state.scenario.recipient ≠ projection.key.recipient)
    (allowed : Admissible state turn)
    (abandoned : projection.Advance state (abandonOutstanding state turn))
    (abandonedEvents : projection.events (abandonOutstanding state turn) = projection.events state) :
    projection.view (reopen state turn).1 = projection.view state ∧
      projection.events (reopen state turn).1 = projection.events state := by
  have events : projection.events (reopen state turn).1 = projection.events state := by
    delta reopen
    cases requested : turn.reopen with
    | none => simp
    | some scenario =>
      let base := abandonOutstanding state turn
      have baseDifferent : base.scenario.recipient ≠ projection.key.recipient := by
        rw [(abandon_identity state turn).1]
        exact different
      by_cases sameOwner : scenario.owner = state.scenario.owner
      · by_cases running : state.status = .running
        · simp [sameOwner, running, MessageProjection.events]
        · rw [← abandonedEvents]
          by_cases occupied : (Messaging.sqlQueue base.scenario.recipient base.queued).any
              (fun row => row.previewReservedAt.isSome) = true
          · simp [sameOwner, running, base, occupied, Id.run]
            split
            · rfl
            · apply Eq.trans
              · exact journal_other_events projection _ _ turn .restart _
                  (Or.inr (Or.inl rfl)) (by exact baseDifferent) rfl
              · exact journal_other_events projection base _ turn .retire _ (Or.inl rfl) baseDifferent rfl
          · simpa [requested, sameOwner, running, base, occupied] using
              journal_other_events projection base (restartCompleted base scenario) turn .restart
                .unchanged (Or.inr (Or.inl rfl)) baseDifferent rfl
      · simp [sameOwner, Id.run]
        split
        · apply Eq.trans
          · exact journal_other_events projection _ _ turn .restart _
              (Or.inr (Or.inl rfl)) (by exact baseDifferent) rfl
          · apply Eq.trans
            · exact journal_other_events projection base _ turn .retire _ (Or.inl rfl) baseDifferent rfl
            · exact abandonedEvents
        · rfl
        · rfl
  exact ⟨stableView (reopen_advance projection state turn database allowed abandoned) events, events⟩

end Runner
