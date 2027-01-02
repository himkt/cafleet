import Spec.Runner.Message.Supported

namespace Runner

private theorem reserve_result {rows stored : List Storage.MessageRow} {reservation : Queue.Reservation}
    (before : Queue.Snapshot rows reservation.recipient)
    (written : Queue.reserve rows reservation = .ok stored) :
    Queue.validate stored reservation = .ok () := by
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
  exact Queue.validate_of_reserved_row (Queue.reserve_preserves_snapshot reservation before written)
    membership (by simp [Queue.matchesReservation, reserved, identity, queued.2.1])

private theorem installedReserve_messageLineage {state : State} {frozen : FrozenNotification}
    {stored : List Storage.MessageRow} {snapshot : ∀ key, Queue.Snapshot stored key}
    (lineage : MessageLineage state) (inactive : state.notification = none)
    (recipient : frozen.reservation.recipient = state.scenario.recipient)
    (validated : Queue.validate stored frozen.reservation = .ok ()) :
    MessageLineage { state with queued := stored, queueSnapshot := snapshot, delivery := .reserved frozen } where
  frozenValid := by
    intro other present
    have same : frozen = other := Option.some.inj present
    subst other
    exact ⟨recipient, validated⟩
  pendingOwner := by intro _ installed; cases installed
  activeTarget := by intro _ installed; cases installed
  activeEffect := by intro _ installed; cases installed
  activeProgress := by intro _ installed; cases installed
  awaitingLiteral id write startLiteralLineage found target stage :=
    (lineage.noAwaitingLiteral inactive id write startLiteralLineage found target stage).elim
  awaitingKey := lineage.awaitingKey
  closingSeen := by intro _ _ installed; cases installed
  enterSeen := lineage.enterSeen
  awaitingOrder := lineage.awaitingOrder
  awaitingStage := lineage.awaitingStage
  singleLiteral := lineage.singleLiteral
  messageWriteOrder := lineage.messageWriteOrder

@[spec_entry] theorem startNotification_supported (projection : MessageProjection) (state : State)
    (turn : Turn) (editor : Editor.Inspection) (lineage : MessageLineage state)
    (frontier : state.authorityFrontier) (idleAccounting : state.pending = none) (idle : state.notification = none)
    (running : state.status = .running) (valid : turn.validReplySupply = true)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient) :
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
              ⟨lineage.requestNonMessage turn (.reserve state.scenario.owner reservation) (by simp),
                .frame projection rfl rfl rfl rfl rfl⟩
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
                    delivery := .reserved frozen }
                  have validated := reserve_result (state.queueSnapshot reservation.recipient) committed
                  have secured : MessageLineage next := installedReserve_messageLineage issued.1 idle rowRecipient validated
                  have storedEffect : Queue.reserve sent.state.queued reservation = .ok next.queued := committed
                  split
                  · rename_i confirmed
                    have resultCommitted : outcome = .committed := beq_iff_eq.mp confirmed
                    have phase : next.messagePhase =
                        (if outcome = .committed then .reserved reservation else .fenced) := by
                      simp [next, sent, request, State.messagePhase, running, live, resultCommitted, frozen, State.pending,
                        State.notification, State.frozen, DeliveryState.pending, DeliveryState.notification,
                        DeliveryState.frozen]
                    have recorded := reserveJournal_advance projection sent.state next turn reservation outcome
                      rfl rfl rfl database.symm recipient.symm rowRecipient idlePhase phase owner locked
                      storedEffect persisted
                    have nextFrontier : next.authorityFrontier :=
                      request_authorityFrontier state turn (.reserve state.scenario.owner reservation) none frontier
                    obtain ⟨finished, advanced⟩ := startLiteral_supported projection _ turn frozen insertion
                      secured.journal nextFrontier rfl rfl rfl running live valid database recipient
                    exact ⟨finished, issued.2.trans (recorded.trans advanced)⟩
                  · rename_i lost
                    have resultLost : outcome ≠ .committed := by simpa using lost
                    have phase : (fence next state.scenario.owner).1.messagePhase =
                        (if outcome = .committed then .reserved reservation else .fenced) := by
                      simp [fence, next, sent, request, State.messagePhase, running, resultLost]
                    have recorded := reserveJournal_advance projection sent.state (fence next state.scenario.owner).1
                      turn reservation outcome rfl rfl rfl database.symm recipient.symm rowRecipient idlePhase phase owner locked
                      storedEffect persisted
                    exact ⟨(fence_messageLineage secured (secured.noAwaitingLiteral rfl)).journal,
                      issued.2.trans recorded⟩
                · exact issued
              · exact issued
          · exact unchanged
        · exact unchanged
      · exact unchanged
    · exact unchanged

end Runner
