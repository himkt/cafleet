import Spec.Runner

namespace Runner

abbrev NotificationCleared (before after : State) : Prop :=
  after.scenario = before.scenario ∧ after.notification = none

theorem stop_notification_cleared (state : State) (turn : Turn)
    (active : Notification) (unknown : Bool) : NotificationCleared state (stopNotification state turn active unknown).1 := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases retired : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left retired]
    exact ⟨rfl, rfl⟩
  rw [ite_eq_right retired]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact ⟨rfl, rfl⟩
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := request state turn planned.1
  by_cases lost : (sent.response == .processLost) = true
  · dsimp only [sent, planned, attempt] at lost
    erw [ite_eq_left lost]
    exact ⟨rfl, rfl⟩
  dsimp only [sent, planned, attempt] at lost
  erw [ite_eq_right lost]
  have occupied (next : State) (empty : NotificationCleared state next) :
      NotificationCleared state (if unknown || active.effective then
        match active.write.target with
        | .message notificationDestination => { next with occupied := some { target := notificationDestination }, enter := none }
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact empty
    · exact empty
  have finish (next : State) (effects : List Effect) (empty : NotificationCleared state next) :
      NotificationCleared state (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with delivery := .unreserved closing }, sent.effect :: effects)
        | .error cause => (journalCrash next { next with status := .completed 1 } turn,
            sent.effect :: effects ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · exact ⟨empty.1, rfl⟩
    · exact empty
  have journalEmpty {before next : State} {action : MessageAction}
      {rows : MessageRows before.queued action next.queued} (empty : NotificationCleared state next) :
      NotificationCleared state (journal before next turn action rows) := empty
  apply finish
  apply occupied
  apply journalEmpty
  repeat' first | exact ⟨rfl, rfl⟩ | split

@[spec_entry] theorem stop_notification_none (state : State) (turn : Turn)
    (active : Notification) (unknown : Bool) : (stopNotification state turn active unknown).1.notification = none :=
  (stop_notification_cleared state turn active unknown).2

private theorem account_notification_none (empty : state.notification = none) :
    (applyAccounting state pending response).1.notification = none := by
  unfold applyAccounting
  repeat' first | exact empty | rfl | split

@[spec_entry] theorem complete_notification_none :
    (completeNotification state turn active notificationDestination).1.notification = none := by
  unfold completeNotification
  dsimp only
  split
  · exact account_notification_none rfl
  · rfl

end Runner
