import Spec.Runner.MessagingProjection

namespace Runner

@[spec_entry] theorem startNotification_advance (projection : MessageProjection) (state : State)
    (turn : Turn) (editor : Editor.Inspection)
    (database : state.scenario.owner.database = projection.key.database)
    (recipient : state.scenario.recipient = projection.key.recipient)
    (running : state.status = .running) (noPending : state.pending = none)
    (noActive : state.notification = none)
    (frozenRecipient : ∀ frozen, state.frozen = some frozen →
      frozen.reservation.recipient = state.scenario.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue state.scenario.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (part : ∀ (ready : State) (frozen : FrozenNotification) (insertion : String),
      ready.scenario = state.scenario →
      ready.status = .running → ready.fenced = false →
      ready.pending = none → ready.notification = none →
      ready.frozen = some frozen → frozen.reservation.recipient = state.scenario.recipient →
      (ready.queued = state.queued ∨ Queue.reserve state.queued frozen.reservation = .ok ready.queued) →
      projection.Advance ready (startPart ready turn frozen insertion).1) :
    projection.Advance state (startNotification state turn editor).1 := by
  unfold startNotification
  simp only [Id.run, Pure.pure]
  split
  · exact .refl projection state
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
  · exact .refl projection state
  split
  · rename_i frozen frozenEq
    split
    · split
      · exact part state frozen _ rfl running live noPending noActive frozenEq
          (frozenRecipient frozen frozenEq) (.inl rfl)
      · exact .refl projection state
    · exact .refl projection state
  · have idle : state.messagePhase = .idle := by
      simp [State.messagePhase, *]
    split
    · rename_i id selected
      split
      · rename_i row found
        have matchingRow := List.find?_some found
        have rowRecipient : row.recipient = state.scenario.recipient :=
          beq_iff_eq.mp (Bool.and_eq_true_iff.mp matchingRow).2
        split
        · rename_i plan planned
          split
          · rename_i insertion inserted
            let reservation : Queue.Reservation := ⟨row.recipient, row.id, plan.parts.length, 0, turn.previewReservationStamp⟩
            let sent := request state turn (.reserve state.scenario.owner reservation)
            have issued : projection.Advance state sent.state := by
              apply MessageProjection.Advance.unrelated (writes := [])
              · rfl
              · rfl
              · simp [sent, request]
              · simp
            have reservationCovered : ∀ row ∈ Messaging.sqlQueue reservation.recipient state.queued,
                row.createdAt ∈ projection.creationTimestamps := by
              simpa [reservation, rowRecipient] using covered
            split
            · exact .refl projection state
            · rename_i nextRows committed
              split
              · rename_i result responded
                split
                · rename_i persisted
                  let frozen : FrozenNotification := ⟨reservation, plan⟩
                  let next := { sent.state with
                    queued := nextRows
                    queueSnapshot := fun key =>
                      Queue.reserve_preserves_snapshot reservation (state.queueSnapshot key) committed
                    frozen := some frozen }
                  have unchanged : next.scenario = sent.state.scenario := rfl
                  have stored : Queue.reserve sent.state.queued reservation = .ok next.queued := committed
                  split
                  · rename_i confirmed
                    have resultCommitted : result = .committed := beq_iff_eq.mp confirmed
                    have phase : next.messagePhase =
                        (if result = .committed then .reserved reservation else .fenced) := by
                      simp [next, sent, request, State.messagePhase, running, live, noPending, noActive,
                        resultCommitted, frozen]
                    have recorded := reserveJournal_advance projection sent.state next turn reservation result
                      unchanged rfl rfl database recipient rowRecipient idle phase owner locked
                      reservationCovered stored persisted
                    exact issued.trans (recorded.trans (part _ frozen insertion rfl running live noPending
                      noActive rfl rowRecipient (.inr committed)))
                  · rename_i lost
                    have resultLost : result ≠ .committed := by simpa using lost
                    have phase : (fence next state.scenario.owner).1.messagePhase =
                        (if result = .committed then .reserved reservation else .fenced) := by
                      simp [fence, next, sent, request, State.messagePhase, running, resultLost]
                    have recorded := reserveJournal_advance projection sent.state (fence next state.scenario.owner).1
                      turn reservation result rfl rfl rfl database recipient rowRecipient idle phase owner locked
                      reservationCovered stored persisted
                    exact issued.trans recorded
                · exact issued
              · exact issued
          · exact .refl projection state
        · exact .refl projection state
      · exact .refl projection state
    · exact .refl projection state

end Runner
