import Spec.Runner.Message.Dispatch
import Spec.Runner.Message.Passive

namespace Runner.Passive

variable {recipient : Int} {state : State} {turn : Turn} {active : Notification}

private theorem fenced_passive (safe : Passive recipient state) :
    Passive recipient (fence state owner).1 :=
  unreserved_passive safe state.closing

private theorem note_passive {next : Notification}
    (safe : Passive recipient state) (different : next.reservation.recipient ≠ recipient) :
    Passive recipient { state with delivery := .writing next } := by
  refine ⟨safe.active, by simp [State.pending, DeliveryState.pending], ?_, ?_, safe.rows, safe.valid⟩
  · intro supplied found
    cases found
    exact different
  · intro supplied found
    cases found
    exact different

theorem stopNotification_passive (safe : Passive recipient state)
    (different : active.reservation.recipient ≠ recipient) :
    Passive recipient (stopNotification state turn active unknown).1 := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases retired : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left retired]
    exact journal_passive (fenced_passive safe) rfl
  rw [ite_eq_right retired]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact journal_passive (fenced_passive safe) rfl
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := request state turn planned.1
  change Passive recipient (if sent.response == Response.processLost then
    (_ : State × List Effect) else _).1
  split
  · exact journal_passive (fenced_passive (state := sent.state) safe) rfl
  have storedOther {queued : List Storage.MessageRow} (stored : planned.2 = .ok queued) :
      queued.filter (·.recipient == recipient) = passiveRows recipient state.messages := by
    rw [← safe.rows]
    cases stamped : attempt with
    | none =>
      exact Queue.release_preserves_other _ (state.queueSnapshot recipient) different
        (by simpa [planned, stamped] using stored)
    | some stamp =>
      exact Queue.uncertain_preserves_other _ stamp (state.queueSnapshot recipient) different
        (by simpa [planned, stamped] using stored)
  have occupied (next : State) (valid : Passive recipient next) :
      Passive recipient (if unknown || active.effective then
        match active.write.target with
        | .message notificationDestination => { next with occupied := some { target := notificationDestination }, enter := none }
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact valid
    · exact valid
  have finish (next : State) (effects : List Effect) (valid : Passive recipient next) :
      Passive recipient (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with delivery := .unreserved closing }, sent.effect :: effects)
        | .error cause => (journalCrash next { next with status := .completed 1 } turn,
            sent.effect :: effects ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · exact unreserved_passive valid _
    · exact crash_passive (before := next) (after := { next with status := .completed 1 })
        (turn := turn) (same := rfl) valid
  apply finish
  apply occupied
  apply journal_passive
  · split
    · rename_i queued stored
      have rows := storedOther stored
      repeat' first
        | exact ⟨safe.active, by simp [fence, State.pending, DeliveryState.pending],
            by simp [fence, State.notification, DeliveryState.notification],
            by simp [fence, State.frozen, DeliveryState.frozen], rows, safe.valid⟩
        | exact fenced_passive (owner := state.scenario.owner) safe
        | split
    · exact fenced_passive (owner := state.scenario.owner) safe
  · change passiveInsert recipient (match attempt with
      | some stamp => .interrupt active.reservation stamp _
      | none => .release active.reservation _) = none
    cases attempt <;> rfl

theorem resolveNotificationWrite_passive (safe : Passive recipient state)
    (different : active.reservation.recipient ≠ recipient) :
    Passive recipient (resolveNotificationWrite state turn active requestId write result).1 := by
  unfold resolveNotificationWrite
  have written (next : Notification) (same : next.reservation = active.reservation) :
      Passive recipient (journal state
        { (recordWrite state requestId write result).1 with delivery := .writing next }
        turn (.write (recordWrite state requestId write result).2)) := by
    apply journal_passive
    · apply note_passive safe
      rwa [same]
    · rfl
  split
  · rename_i next advanced
    exact written { active with write := next, effective :=
      active.effective || (recordWrite state requestId write result).2.possiblyEffective } rfl
  · rename_i next advanced
    have preserved := written { active with write := next, effective := true } rfl
    cases write.target
    all_goals first | exact preserved | exact completeNotification_passive preserved different
  · exact stopNotification_passive (written { active with effective :=
      active.effective || (recordWrite state requestId write result).2.possiblyEffective } rfl) different
  · exact stopNotification_passive safe different

theorem advanceNotification_passive (safe : Passive recipient state)
    (different : active.reservation.recipient ≠ recipient) :
    Passive recipient (advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_preserves state turn active echoChecked (Passive recipient) safe
  · exact journal_passive (fenced_passive safe) rfl
  · exact stopNotification_passive safe different
  · intro stamped write preview reservation _ _ evidence sent
    have other : stamped.reservation.recipient ≠ recipient := by rwa [reservation]
    have next : Passive recipient sent.state := note_passive (state := state) (next := stamped) safe other
    exact ⟨next, abandonOutstandingStep_passive next, fun _ => resolveNotificationWrite_passive next other⟩

private theorem startLiteral_passive {insertion : String} (safe : Passive recipient state)
    (different : frozen.reservation.recipient ≠ recipient) :
    Passive recipient (startLiteral state turn frozen insertion).1 := by
  unfold startLiteral
  apply advanceNotification_passive
  · exact note_passive safe different
  · exact different

theorem startNotification_passive (safe : Passive recipient state) :
    Passive recipient (startNotification state turn editor).1 := by
  unfold startNotification
  simp only [Id.run, Pure.pure]
  split
  · exact safe
  split
  · exact safe
  split
  · exact safe
  split
  · split
    · rename_i row found
      have observed := List.find?_some found
      have rowRecipient : row.recipient = state.scenario.recipient :=
        beq_iff_eq.mp (Bool.and_eq_true_iff.mp observed).2
      split
      · rename_i plan planned
        split
        · rename_i insertion inserted
          let reservation : Queue.Reservation := ⟨row.recipient, row.id, turn.previewReservationStamp⟩
          let frozen : FrozenNotification := ⟨reservation, plan⟩
          have different : reservation.recipient ≠ recipient := by
            simpa only [reservation, rowRecipient] using safe.active
          split
          · exact safe
          · rename_i queued committed
            have rows := (Queue.reserve_preserves_other reservation (state.queueSnapshot recipient)
              different committed).trans safe.rows
            split
            · rename_i outcome responded
              split
              · split
                · apply startLiteral_passive _ different
                  apply journal_passive
                  · refine ⟨safe.active, by simp [State.pending, DeliveryState.pending],
                      by simp [State.notification, DeliveryState.notification], ?_, rows, safe.valid⟩
                    intro available selected
                    cases selected
                    exact different
                  · rfl
                · apply journal_passive
                  · exact ⟨safe.active, by simp [fence, State.pending, DeliveryState.pending],
                      by simp [fence, State.notification, DeliveryState.notification],
                      by simp [fence, State.frozen, DeliveryState.frozen], rows, safe.valid⟩
                  · rfl
              · exact safe
            · exact safe
        · exact safe
      · exact safe
    · exact safe
  · exact safe

attribute [spec_entry] stopNotification_passive resolveNotificationWrite_passive
  advanceNotification_passive startNotification_passive

end Runner.Passive
