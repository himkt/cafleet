import Spec.Runner

namespace Runner

def notificationEcho (state : State) (active : Notification) (echoChecked : Bool) : Option Notification :=
  if echoChecked then some active else do
    let echoed ← active.echoedPrefix state
    return { active with echoed }

theorem notificationEcho_preserves (state : State) (active next : Notification) (echoChecked : Bool)
    (checked : notificationEcho state active echoChecked = some next) :
    next.reservation = active.reservation ∧ next.write = active.write ∧
      next.effective = active.effective ∧ next.attemptedAt = active.attemptedAt := by
  unfold notificationEcho at checked
  split at checked
  · cases checked
    exact ⟨rfl, rfl, rfl, rfl⟩
  · change (Option.bind _ fun echoed => some { active with echoed }) = some next at checked
    obtain ⟨echoed, _, same⟩ := Option.bind_eq_some_iff.mp checked
    cases same
    exact ⟨rfl, rfl, rfl, rfl⟩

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
      let sent := request { state with delivery := .writing stamped, attemptEvidence } turn (.ptyWrite write) (some preview)
      motive (if sent.response == .processLost then
        (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
      else match writeResult sent.response with
        | some result =>
          let (next, effects) := resolveNotificationWrite sent.state turn stamped sent.id write result
          (next, sent.effect :: effects)
        | _ => (sent.state, [sent.effect])).1) :
    motive (advanceNotification state turn active echoChecked).1 := by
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
    · exact stop ⟨rfl, rfl, rfl, rfl⟩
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
      · exact stop ⟨rfl, rfl, rfl, rfl⟩
    · split
      · rename_i checked accepted
        have fields := notificationEcho_preserves state active checked false accepted
        split
        · rename_i write selected
          exact issued checked write preview fields.1 fields.2.1 fields.2.2.1 fields.2.2.2
            clear selected rfl rfl
        · exact stop fields
      · exact stop ⟨rfl, rfl, rfl, rfl⟩

theorem stopNotification_echo_eq (state : State) (turn : Turn) (active checked : Notification)
    (reservation : checked.reservation = active.reservation) (write : checked.write = active.write)
    (effective : checked.effective = active.effective) (attempt : checked.attemptedAt = active.attemptedAt) :
    stopNotification state turn checked false = stopNotification state turn active false := by
  cases active
  cases checked
  dsimp only at reservation write effective attempt
  subst_vars
  rfl

theorem advanceNotification_preserves (state : State) (turn : Turn) (active : Notification)
    (echoChecked : Bool) (motive : State → Prop) (same : motive state)
    (closed : motive (journal state (fence state state.scenario.owner).1 turn .fence))
    (stopped : motive (stopNotification state turn active false).1)
    (issued : ∀ stamped write (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked),
      stamped.reservation = active.reservation → stamped.write = active.write →
      active.write.request turn.now = some write →
      let evidence := stamped.attemptedAt.map fun time => (⟨stamped.reservation, time⟩ : Queue.Attempt)
      let sent := request { state with delivery := .writing stamped, attemptEvidence := evidence }
        turn (.ptyWrite write) (some preview)
      motive sent.state ∧ motive (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write)) ∧
        ∀ result, motive (resolveNotificationWrite sent.state turn stamped sent.id write result).1) :
    motive (advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_cases state turn active echoChecked motive same (fun _ => closed)
  · intro checked reservation write effective attempt _
    rwa [stopNotification_echo_eq state turn active checked reservation write effective attempt]
  · intro checked write preview reservation original _ _ _ requested _ _ stamped evidence sent
    have fields : stamped.reservation = active.reservation ∧ stamped.write = active.write := by
      unfold stamped
      split <;> exact ⟨reservation, original⟩
    rw [original] at requested
    obtain ⟨pending, abandoned, resolved⟩ := issued stamped write preview fields.1 fields.2 requested
    split
    · exact abandoned
    split
    · exact resolved _
    · exact pending

end Runner
