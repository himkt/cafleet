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
      let stamped := if checked.attemptedAt.isSome then checked else { checked with attemptedAt := some turn.wallStamp }
      let attemptEvidence := stamped.attemptedAt.map fun time => (⟨stamped.reservation, time⟩ : Queue.Attempt)
      let sent := request { state with notification := some stamped, attemptEvidence } turn (.ptyWrite write) (some preview)
      motive (match writeResult sent.response with
        | none => (sent.state, [sent.effect])
        | some result => let resolved := resolveNotificationWrite sent.state turn stamped sent.id write result
                         (resolved.1, sent.effect :: resolved.2)).1) :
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
  have noResult {observed : Option WriteResult}
      (missing : ∀ result, observed = some result → False) : observed = none := by
    cases observed with
    | none => rfl
    | some result => exact False.elim (missing result rfl)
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
  have sentCases {checked : Notification} {write : WriteRequest}
      (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)
      (fields : checked.reservation = active.reservation ∧ checked.write = active.write ∧
        checked.effective = active.effective ∧ checked.attemptedAt = active.attemptedAt)
      (selected : checked.write.request turn.now = some write)
      (reservation : preview.reservation = active.reservation) (rows : preview.rows = state.queued) :
      let stamped := if checked.attemptedAt.isSome then checked else {checked with attemptedAt := some turn.wallStamp}
      let attemptEvidence := stamped.attemptedAt.map fun time => (⟨stamped.reservation, time⟩ : Queue.Attempt)
      let sent := request {state with notification := some stamped, attemptEvidence} turn (.ptyWrite write) (some preview)
      (∀ result, writeResult sent.response = some result →
        motive (resolveNotificationWrite sent.state turn stamped sent.id write result).1) ∧
        (writeResult sent.response = none → motive sent.state) := by
    dsimp only
    have processed := issued checked write preview fields.1 fields.2.1 fields.2.2.1
      fields.2.2.2 clear selected reservation rows
    constructor
    · intro _ observed
      simpa only [observed] using processed
    · intro observed
      simpa only [observed] using processed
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
        have sent := sentCases preview (selectedActive rfl) selected rfl rfl
        split
        · exact sent.1 _ (by assumption)
        · exact sent.2 (noResult (by assumption))
      · exact stop (selectedActive rfl)
    · split
      · rename_i checked accepted
        have fields := selectedEcho accepted
        split
        · rename_i write selected
          have sent := sentCases preview fields selected rfl rfl
          split
          · exact sent.1 _ (by assumption)
          · exact sent.2 (noResult (by assumption))
        · exact stop fields
      · exact stop (selectedActive rfl)

end Runner
