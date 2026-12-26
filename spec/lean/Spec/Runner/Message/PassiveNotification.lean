import Spec.Runner.Message.Passive

namespace Runner.Passive

variable {recipient : Int} {state : State} {turn : Turn} {active : Notification}

private theorem fenced_passive (safe : Passive recipient state) :
    Passive recipient (fence state owner).1 :=
  ⟨safe.active, by simp [fence], by simp [fence], by simp [fence], safe.rows, safe.valid⟩

private theorem note_passive {next : Notification}
    (safe : Passive recipient state) (different : next.reservation.recipient ≠ recipient) :
    Passive recipient { state with notification := some next } := by
  refine ⟨safe.active, safe.pending, ?_, safe.frozen, safe.rows, safe.valid⟩
  intro supplied found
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
  by_cases retained : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
    exact ⟨safe.active, safe.pending, by simp, safe.frozen, safe.rows, safe.valid⟩
  rw [ite_eq_right retained]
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
        | .message part => { next with occupied := some {part}, enter := none }
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact valid
    · exact valid
  have finish (next : State) (effects : List Effect) (valid : Passive recipient next) :
      Passive recipient (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with closing }, sent.effect :: effects)
        | .error cause => (journalCrash next { next with status := .completed 1 } turn,
            sent.effect :: effects ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · exact valid
    · exact crash_passive (before := next) (after := { next with status := .completed 1 })
        (turn := turn) (same := rfl) valid
  apply finish
  apply occupied
  apply journal_passive
  · split
    · rename_i queued stored
      have rows := storedOther stored
      repeat' first
        | exact ⟨safe.active, safe.pending, by simp, by simp, rows, safe.valid⟩
        | exact ⟨safe.active, by simp [fence], by simp [fence], by simp [fence], rows, safe.valid⟩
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
        { (recordWrite state requestId write result).1 with notification := some next }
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

private structure Preserved (recipient : Int) (state : State) : Prop where
  safe : Passive recipient state

theorem advanceNotification_passive (safe : Passive recipient state)
    (different : active.reservation.recipient ≠ recipient) :
    Passive recipient (advanceNotification state turn active echoChecked).1 := by
  suffices result : Preserved recipient (advanceNotification state turn active echoChecked).1 from result.safe
  unfold advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact ⟨safe⟩
  split
  · split
    · exact ⟨journal_passive (fenced_passive safe) rfl⟩
    · exact ⟨safe⟩
  split
  · split
    · exact ⟨stopNotification_passive safe different⟩
    · exact ⟨safe⟩
  split
  · exact ⟨journal_passive (fenced_passive safe) rfl⟩
  · let echoed := (Editor.inspect state.scenario.backend state.scenario.role active.initialFrame).continuationPrefix
        (inspectEditor state) active.insertion active.echoed
        (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
    have echoedReservation {next : Notification} (observed :
        echoed.bind (fun count => some { active with echoed := count }) = some next) :
        next.reservation = active.reservation := by
      cases echo : echoed with
      | none => simp [echo] at observed
      | some count =>
        simp [echo] at observed
        subst next
        rfl
    have stampedReservation (next : Notification) :
        (if next.attemptedAt.isSome then next else { next with attemptedAt := some turn.previewAttemptStamp }).reservation =
          next.reservation := by
      split <;> rfl
    have other {next : Notification} (same : next.reservation = active.reservation) :
        next.reservation.recipient ≠ recipient := by rwa [same]
    let issued (next : Notification) (write : WriteRequest)
        (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked) :=
      let attemptEvidence := next.attemptedAt.map fun stamp =>
        (⟨next.reservation, stamp⟩ : Queue.Attempt)
      request { state with notification := some next, attemptEvidence } turn (.ptyWrite write) (some preview)
    have offered {next : Notification} {write : WriteRequest} {preview}
        (foreign : next.reservation.recipient ≠ recipient) :
        Preserved recipient (issued next write preview).state :=
      ⟨note_passive (state := state) (next := next) safe foreign⟩
    have abandoned {next : Notification} {write : WriteRequest} {preview}
        (foreign : next.reservation.recipient ≠ recipient) :
        let sent := issued next write preview
        Preserved recipient (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write)) :=
      ⟨abandonOutstandingStep_passive (note_passive (state := state) (next := next) safe foreign)⟩
    have processed {next : Notification} {write : WriteRequest} {preview} {result : WriteResult}
        (foreign : next.reservation.recipient ≠ recipient) :
        let sent := issued next write preview
        Preserved recipient (resolveNotificationWrite sent.state turn next sent.id write result).1 :=
      ⟨resolveNotificationWrite_passive
        (note_passive (state := state) (next := next) safe foreign) foreign⟩
    have branch {condition : Prop} [Decidable condition] {yes no : State × List Effect}
        (left : Preserved recipient yes.1) (right : Preserved recipient no.1) :
        Preserved recipient (if condition then yes else no).1 := by
      split <;> assumption
    repeat' first
      | exact ⟨stopNotification_passive safe different⟩
      | exact ⟨stopNotification_passive safe (other (echoedReservation (by assumption)))⟩
      | (first | apply offered | apply processed | apply abandoned) <;>
        first
        | exact other ((stampedReservation _).trans (echoedReservation (by assumption)))
        | exact other (stampedReservation active)
        | exact other (echoedReservation (by assumption))
        | exact different
      | apply branch
      | split

private theorem startPart_passive {insertion : String} (safe : Passive recipient state)
    (different : frozen.reservation.recipient ≠ recipient) :
    Passive recipient (startPart state turn frozen insertion).1 := by
  unfold startPart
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
  · rename_i frozen found
    split
    · split
      · exact startPart_passive safe (safe.frozen frozen found)
      · exact safe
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
          let reservation : Queue.Reservation := ⟨row.recipient, row.id, plan.parts.length, 0, turn.previewReservationStamp⟩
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
                · apply startPart_passive _ different
                  apply journal_passive
                  · refine ⟨safe.active, safe.pending, safe.notification, ?_, rows, safe.valid⟩
                    intro available selected
                    cases selected
                    exact different
                  · rfl
                · apply journal_passive
                  · exact ⟨safe.active, by simp [fence], by simp [fence], by simp [fence], rows, safe.valid⟩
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

attribute [guide_entry] Runner.Passive.resolveNotificationWrite_passive
