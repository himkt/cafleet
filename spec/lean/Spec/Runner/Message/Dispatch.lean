import Spec.Runner.Message.LineageIssue

namespace Runner

def notificationEcho (state : State) (active : Notification) (echoChecked : Bool) : Option Notification :=
  if echoChecked then some active else do
    let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
    let echoed ← original.continuationPrefix (inspectEditor state) active.insertion active.echoed
      (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
    return { active with echoed }

def notificationTargetFree (state : State) (active : Notification) : Bool :=
  !(state.awaiting.any fun entry => match entry.2 with
    | .ptyWrite prior => prior.target == active.write.target
    | _ => false)

@[spec_entry] theorem advanceNotification_cases (state : State) (turn : Turn) (active : Notification)
    (echoChecked : Bool) (motive : State → Prop) (same : motive state)
    (closed : notificationTargetFree state active = true →
      motive (journal state (fence state state.scenario.owner).1 turn .fence))
    (stopped : ∀ checked, checked.reservation = active.reservation → checked.write = active.write →
      checked.effective = active.effective → checked.attemptedAt = active.attemptedAt →
      notificationTargetFree state active = true → motive (stopNotification state turn checked false).1)
    (issued : ∀ checked write (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked),
      checked.reservation = active.reservation → checked.write = active.write → checked.effective = active.effective →
      checked.attemptedAt = active.attemptedAt → notificationTargetFree state active = true →
      checked.write.request turn.now = some write → preview.reservation = active.reservation → preview.rows = state.queued →
      let stamped := if checked.attemptedAt.isSome then checked else { checked with attemptedAt := some turn.previewAttemptStamp }
      let attemptEvidence := stamped.attemptedAt.map fun time => (⟨stamped.reservation, time⟩ : Queue.Attempt)
      let sent := request { state with notification := some stamped, attemptEvidence } turn (.ptyWrite write) (some preview)
      motive (if sent.response == .processLost then
        (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
      else match writeResult sent.response with
        | some result =>
          let (next, effects) := resolveNotificationWrite sent.state turn stamped sent.id write result
          (next, sent.effect :: effects)
        | _ => (sent.state, [sent.effect])).1) :
    motive (advanceNotification state turn active echoChecked).1 := by
  let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
  let echoed := original.continuationPrefix (inspectEditor state) active.insertion
    active.echoed (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
  have selectedEcho {checked : Notification}
      (found : echoed.bind (fun echoed => some { active with echoed }) = some checked) :
      checked.reservation = active.reservation ∧ checked.write = active.write ∧
      checked.effective = active.effective ∧ checked.attemptedAt = active.attemptedAt := by
    cases h : echoed with
    | none => rw [h] at found; cases found
    | some text => rw [h] at found; cases found; exact ⟨rfl, rfl, rfl, rfl⟩
  have selectedActive {checked : Notification} (found : some active = some checked) :
      checked.reservation = active.reservation ∧ checked.write = active.write ∧
      checked.effective = active.effective ∧ checked.attemptedAt = active.attemptedAt := by
    cases found
    exact ⟨rfl, rfl, rfl, rfl⟩
  unfold advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact same
  rename_i unmatched
  have clear : notificationTargetFree state active = true := by
    unfold notificationTargetFree
    exact congrArg Bool.not (Bool.eq_false_iff.mpr unmatched)
  have stop {checked : Notification} (fields : checked.reservation = active.reservation ∧
      checked.write = active.write ∧ checked.effective = active.effective ∧
      checked.attemptedAt = active.attemptedAt) : motive (stopNotification state turn checked false).1 :=
    stopped checked fields.1 fields.2.1 fields.2.2.1 fields.2.2.2 clear
  split
  · split
    · exact closed clear
    · exact same
  split
  · split
    · exact stop (selectedActive rfl)
    · exact same
  split
  · exact closed clear
  · rename_i unready validated
    have verified : turn.owner = .verified state.scenario.owner := by
      have unowned : ¬(!state.owns turn) = true := by assumption
      by_cases different : turn.owner = .verified state.scenario.owner
      · exact different
      · exact False.elim (unowned (by simp [State.owns, different]))
    have exclusive : turn.paneLocked = true := by
      cases held : turn.paneLocked with
      | true => rfl
      | false => exact False.elim (unready (by simp [held]))
    let preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked :=
      ⟨active.reservation, state.queued, state.queueSnapshot, validated, verified, exclusive⟩
    split
    · split
      · rename_i write selected
        exact issued active write preview rfl rfl rfl rfl clear selected rfl rfl
      · exact stop (selectedActive rfl)
    · split
      · rename_i checked accepted
        have fields := selectedEcho accepted
        split
        · rename_i write selected
          exact issued checked write preview fields.1 fields.2.1 fields.2.2.1 fields.2.2.2
            clear selected rfl rfl
        · exact stop fields
      · exact stop (selectedActive rfl)

end Runner
