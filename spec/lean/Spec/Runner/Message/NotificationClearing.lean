import Spec.Runner

namespace Runner

@[spec_entry] theorem stop_notification_none (state : State) (turn : Turn)
    (active : Notification) (unknown : Bool) : (stopNotification state turn active unknown).1.notification = none := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases retired : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left retired]
    rfl
  rw [ite_eq_right retired]
  by_cases retained : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
  rw [ite_eq_right retained]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    rfl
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
    rfl
  dsimp only [sent, planned, attempt] at lost
  erw [ite_eq_right lost]
  have occupied (next : State) (empty : next.notification = none) :
      (if unknown || active.effective then
        match active.write.target with
        | .message part => { next with occupied := some {part}, enter := none }
        | _ => next
        else next).notification = none := by
    split
    · cases active.write.target <;> exact empty
    · exact empty
  have finish (next : State) (effects : List Effect) (empty : next.notification = none) :
      (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with closing }, sent.effect :: effects)
        | .error cause => (journalCrash next { next with status := .completed 1 } turn,
            sent.effect :: effects ++ [Effect.diagnostic cause, Effect.exit 1])).1.notification = none := by
    split <;> exact empty
  have journalEmpty {before next : State} {action : MessageAction}
      {rows : MessageRows before.queued action next.queued} (empty : next.notification = none) :
      (journal before next turn action rows).notification = none := empty
  apply finish
  apply occupied
  apply journalEmpty
  repeat' first | rfl | split

private theorem account_notification_none (empty : state.notification = none) :
    (applyAccounting state pending response).1.notification = none := by
  unfold applyAccounting
  repeat' first | exact empty | rfl | split

@[spec_entry] theorem complete_notification_none :
    (completeNotification state turn active part).1.notification = none := by
  unfold completeNotification
  dsimp only
  split
  · exact account_notification_none rfl
  · rfl

end Runner
