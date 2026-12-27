import Spec.Runner.Message.Supported

namespace Runner

private theorem reserve_result {rows stored : List Storage.MessageRow} {reservation : Queue.Reservation}
    (before : Queue.Snapshot rows reservation.recipient)
    (written : Queue.reserve rows reservation = .ok stored) :
    Queue.validate stored reservation = .ok () ∧
      ∀ row ∈ Messaging.sqlQueue reservation.recipient stored,
        ∃ original ∈ Messaging.sqlQueue reservation.recipient rows, row.createdAt = original.createdAt := by
  obtain ⟨original, head, identity, _, replaced⟩ := Queue.reserve_result written
  have selected := Messaging.sqlHead_agrees reservation.recipient rows
  rw [head] at selected
  have queued : original ∈ rows ∧ original.recipient = reservation.recipient ∧ original.status = "queued" := by
    simpa [Messaging.sqlQueue, Messaging.queuedFor] using selected.1
  let reserved := { original with previewReservedAt := some reservation.reservedAt }
  have membership : reserved ∈ Messaging.sqlQueue reservation.recipient stored := by
    rw [replaced]
    exact List.mem_filter.mpr
      ⟨List.mem_map.mpr ⟨original, queued.1, by simp [reserved]⟩, (List.mem_filter.mp selected.1).2⟩
  refine ⟨Queue.validate_of_reserved_row (Queue.reserve_preserves_snapshot reservation before written)
    membership (by simp [Queue.matchesReservation, reserved, identity, queued.2.1]), ?_⟩
  intro row member
  rw [replaced] at member
  obtain ⟨rowIn, rowQueued⟩ := List.mem_filter.mp member
  obtain ⟨old, oldIn, rfl⟩ := List.mem_map.mp rowIn
  by_cases same : old.id = original.id
  · exact ⟨original, selected.1, by simp [same]⟩
  · exact ⟨old, List.mem_filter.mpr ⟨oldIn, by simpa [same, reserved] using rowQueued⟩,
      by simp [same]⟩

private theorem requestReserve_messageLineage (state : State) (turn : Turn) (reservation : Queue.Reservation)
    (lineage : MessageLineage state) :
    MessageLineage (request state turn (.reserve state.scenario.owner reservation)).state := by
  let operation := Request.reserve state.scenario.owner reservation
  let exchange := request state turn operation
  have existing (id : RequestId) (write : WriteRequest)
      (found : (id, Request.ptyWrite write) ∈ exchange.state.awaiting) :
      (id, Request.ptyWrite write) ∈ state.awaiting := by
    change (id, Request.ptyWrite write) ∈
      (if exchange.response == .outstanding then state.awaiting ++ [(state.nextId, operation)]
        else state.awaiting) at found
    split at found
    · simpa [operation] using found
    · exact found
  exact {
    frozenValid := lineage.frozenValid
    pendingOwner := lineage.pendingOwner
    activeTarget := lineage.activeTarget
    activeEffect := lineage.activeEffect
    activeProgress := lineage.activeProgress
    awaitingLiteral := fun id write startLiteralLineage found => lineage.awaitingLiteral id write startLiteralLineage (existing id write found)
    awaitingKey := fun id write startLiteralLineage found => lineage.awaitingKey id write startLiteralLineage (existing id write found)
    closingSeen := lineage.closingSeen
    enterSeen := lineage.enterSeen
    awaitingOrder := by
      intro id write startLiteralLineage found target
      obtain ⟨attempt, channel, occurrence⟩ := lineage.awaitingOrder id write startLiteralLineage (existing id write found) target
      exact ⟨attempt, channel, Nat.lt_succ_of_lt occurrence⟩
    awaitingStage := fun id write startLiteralLineage found => lineage.awaitingStage id write startLiteralLineage (existing id write found)
    singleLiteral := fun id first otherId other firstDestination otherDestination found also =>
      lineage.singleLiteral id first otherId other firstDestination otherDestination (existing id first found) (existing otherId other also)
    messageWriteOrder := by
      intro record found startLiteralLineage target
      obtain ⟨attempt, older | ⟨channel, occurrence⟩⟩ := lineage.messageWriteOrder record found startLiteralLineage target
      · exact ⟨attempt, .inl older⟩
      · exact ⟨attempt, .inr ⟨channel, Nat.lt_succ_of_lt occurrence⟩⟩ }

private theorem installedReserve_messageLineage {state : State} {frozen : FrozenNotification}
    {stored : List Storage.MessageRow} {snapshot : ∀ key, Queue.Snapshot stored key}
    (lineage : MessageLineage state) (inactive : state.notification = none)
    (recipient : frozen.reservation.recipient = state.scenario.recipient)
    (validated : Queue.validate stored frozen.reservation = .ok ()) :
    MessageLineage { state with queued := stored, queueSnapshot := snapshot, frozen := some frozen } where
  frozenValid := by
    intro other present
    have same : frozen = other := Option.some.inj present
    subst other
    exact ⟨recipient, validated⟩
  pendingOwner := lineage.pendingOwner
  activeTarget := lineage.activeTarget
  activeEffect := lineage.activeEffect
  activeProgress := lineage.activeProgress
  awaitingLiteral id write startLiteralLineage found target stage :=
    (lineage.noAwaitingLiteral inactive id write startLiteralLineage found target stage).elim
  awaitingKey := lineage.awaitingKey
  closingSeen := lineage.closingSeen
  enterSeen := lineage.enterSeen
  awaitingOrder := lineage.awaitingOrder
  awaitingStage := lineage.awaitingStage
  singleLiteral := lineage.singleLiteral
  messageWriteOrder := lineage.messageWriteOrder

@[spec_entry] theorem startNotification_messageLineage (state : State) (turn : Turn) (editor : Editor.Inspection)
    (lineage : MessageLineage state) (idleAccounting : state.pending = none) (idle : state.notification = none)
    (startLiteralLineage : ∀ (ready : State) (frozen : FrozenNotification) (insertion : String),
      MessageLineage ready → ready.frozen = some frozen → ready.pending = none → ready.notification = none →
      MessageLineage (startLiteral ready turn frozen insertion).1) :
    MessageLineage (startNotification state turn editor).1 := by
  unfold startNotification
  simp only [Id.run, Pure.pure]
  split
  · exact lineage
  split
  · exact lineage
  split
  · exact lineage
  · split
    · rename_i id selected
      split
      · rename_i row found
        have matchesRow := List.find?_some found
        have recipient : row.recipient = state.scenario.recipient :=
          beq_iff_eq.mp (Bool.and_eq_true_iff.mp matchesRow).2
        split
        · rename_i plan planned
          split
          · rename_i insertion inserted
            let reservation : Queue.Reservation := ⟨row.recipient, row.id, turn.previewReservationStamp⟩
            let sent := request state turn (.reserve state.scenario.owner reservation)
            have issued := requestReserve_messageLineage state turn reservation lineage
            split
            · exact lineage
            · rename_i stored committed
              split
              · rename_i outcome responded
                split
                · rename_i persisted
                  let frozen : FrozenNotification := ⟨reservation, plan⟩
                  let next := { sent.state with
                    queued := stored
                    queueSnapshot := fun key =>
                      Queue.reserve_preserves_snapshot reservation (state.queueSnapshot key) committed
                    frozen := some frozen }
                  have validated := (reserve_result (state.queueSnapshot reservation.recipient) committed).1
                  have secured : MessageLineage next := installedReserve_messageLineage issued idle recipient validated
                  split
                  · exact startLiteralLineage _ frozen insertion secured.journal rfl idleAccounting idle
                  · exact (fence_messageLineage secured (secured.noAwaitingLiteral idle)).journal
                · exact issued
              · exact issued
          · exact lineage
        · exact lineage
      · exact lineage
    · exact lineage

@[spec_entry] theorem startNotification_supported (projection : MessageProjection) (state : State)
    (turn : Turn) (editor : Editor.Inspection) (lineage : MessageLineage state)
    (frontier : state.authorityFrontier) (idleAccounting : state.pending = none) (idle : state.notification = none)
    (running : state.status = .running) (valid : turn.validReplySupply = true)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue state.scenario.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    MessageLineage (startNotification state turn editor).1 ∧
      projection.Advance state (startNotification state turn editor).1 := by
  have unchanged : MessageLineage state ∧ projection.Advance state state := ⟨lineage, .refl projection state⟩
  unfold startNotification
  simp only [Id.run, Pure.pure]
  split
  · exact unchanged
  rename_i blocked
  have owns : state.owns turn = true := by
    cases held : state.owns turn <;> simp [held] at blocked ⊢
  have locked : turn.paneLocked = true := by
    cases held : turn.paneLocked <;> simp [held] at blocked ⊢
  have owner : turn.owner = .verified state.scenario.owner := by
    simpa [State.owns] using (Bool.and_eq_true_iff.mp (show
      (turn.owner == .verified state.scenario.owner && !state.fenced) = true from owns)).1
  have live : state.fenced = false := by
    simpa using (Bool.and_eq_true_iff.mp (show
      (turn.owner == .verified state.scenario.owner && !state.fenced) = true from owns)).2
  split
  · exact unchanged
  split
  · exact unchanged
  · rename_i frozenGuard
    have unfrozen : state.frozen = none := by
      cases present : state.frozen <;> simp_all
    have idlePhase : state.messagePhase = .idle := by
      simp [State.messagePhase, running, live, idleAccounting, idle, unfrozen]
    split
    · rename_i id selected
      split
      · rename_i row found
        have matchesRow := List.find?_some found
        have rowRecipient : row.recipient = state.scenario.recipient :=
          beq_iff_eq.mp (Bool.and_eq_true_iff.mp matchesRow).2
        split
        · rename_i plan planned
          split
          · rename_i insertion inserted
            let reservation : Queue.Reservation := ⟨row.recipient, row.id, turn.previewReservationStamp⟩
            let sent := request state turn (.reserve state.scenario.owner reservation)
            have issued : MessageLineage sent.state ∧ projection.Advance state sent.state :=
              ⟨requestReserve_messageLineage state turn reservation lineage, .frame projection rfl rfl rfl rfl rfl⟩
            have priorCoverage : ∀ row ∈ Messaging.sqlQueue reservation.recipient state.queued,
                row.createdAt ∈ projection.creationTimestamps := by
              simpa [reservation, rowRecipient] using covered
            split
            · exact unchanged
            · rename_i stored committed
              split
              · rename_i outcome responded
                split
                · rename_i persisted
                  let frozen : FrozenNotification := ⟨reservation, plan⟩
                  let next := { sent.state with
                    queued := stored
                    queueSnapshot := fun key =>
                      Queue.reserve_preserves_snapshot reservation (state.queueSnapshot key) committed
                    frozen := some frozen }
                  obtain ⟨validated, carried⟩ := reserve_result (state.queueSnapshot reservation.recipient) committed
                  have secured : MessageLineage next := installedReserve_messageLineage issued.1 idle rowRecipient validated
                  have storedEffect : Queue.reserve sent.state.queued reservation = .ok next.queued := committed
                  split
                  · rename_i confirmed
                    have resultCommitted : outcome = .committed := beq_iff_eq.mp confirmed
                    have phase : next.messagePhase =
                        (if outcome = .committed then .reserved reservation else .fenced) := by
                      simp [next, sent, request, State.messagePhase, running, live, idleAccounting, idle,
                        resultCommitted, frozen]
                    have recorded := reserveJournal_advance projection sent.state next turn reservation outcome
                      rfl rfl rfl database.symm recipient.symm rowRecipient idlePhase phase owner locked
                      priorCoverage storedEffect persisted
                    have nextFrontier : next.authorityFrontier :=
                      request_authorityFrontier state turn (.reserve state.scenario.owner reservation) none frontier
                    have nextCoverage (row) (queued : row ∈ Messaging.sqlQueue reservation.recipient stored) :
                        row.createdAt ∈ projection.creationTimestamps := by
                      obtain ⟨original, member, stamp⟩ := carried row queued
                      rw [stamp]
                      exact priorCoverage original member
                    obtain ⟨finished, advanced⟩ := startLiteral_supported projection _ turn frozen insertion
                      secured.journal nextFrontier rfl idleAccounting idle running live valid database recipient
                      (by
                        intro queuedRow member
                        apply nextCoverage queuedRow
                        change queuedRow ∈ Messaging.sqlQueue state.scenario.recipient stored at member
                        simpa only [reservation, rowRecipient] using member)
                    exact ⟨finished, issued.2.trans (recorded.trans advanced)⟩
                  · rename_i lost
                    have resultLost : outcome ≠ .committed := by simpa using lost
                    have phase : (fence next state.scenario.owner).1.messagePhase =
                        (if outcome = .committed then .reserved reservation else .fenced) := by
                      simp [fence, next, sent, request, State.messagePhase, running, resultLost]
                    have recorded := reserveJournal_advance projection sent.state (fence next state.scenario.owner).1
                      turn reservation outcome rfl rfl rfl database.symm recipient.symm rowRecipient idlePhase phase owner locked
                      priorCoverage storedEffect persisted
                    exact ⟨(fence_messageLineage secured (secured.noAwaitingLiteral idle)).journal,
                      issued.2.trans recorded⟩
                · exact issued
              · exact issued
          · exact unchanged
        · exact unchanged
      · exact unchanged
    · exact unchanged

end Runner

attribute [guide_entry] Runner.startNotification_messageLineage
