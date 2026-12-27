import Spec.Runner.Message.ActiveTransport
import Spec.Runner.Message.LiveIsolation

namespace Runner

@[spec_entry] theorem advanceNotification_notificationLive (state : State) (turn : Turn)
    (active : Notification) (echoChecked : Bool) (installed : state.notification = some active)
    (live : NotificationLive state) : NotificationLive (advanceNotification state turn active echoChecked).1 := by
  have ready := live active installed
  have finishes (echoed : Notification) (write : WriteRequest)
      (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked) :
      let stamped := if echoed.attemptedAt.isSome then echoed
        else { echoed with attemptedAt := some turn.previewAttemptStamp }
      let evidence := stamped.attemptedAt.map fun stamp => (⟨stamped.reservation, stamp⟩ : Queue.Attempt)
      let sent := request { state with notification := some stamped, attemptEvidence := evidence }
        turn (.ptyWrite write) (some preview)
      NotificationLive (Id.run do
        if sent.response == .processLost then
          return (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
        let some result := writeResult sent.response | return (sent.state, [sent.effect])
        let (next, effects) := resolveNotificationWrite sent.state turn stamped sent.id write result
        return (next, sent.effect :: effects)).1 := by
    intro stamped evidence sent
    have issuedLive : NotificationLive sent.state := fun _ _ => ready
    dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
    by_cases lost : (sent.response == .processLost) = true
    · rw [ite_eq_left lost]
      exact abandonOutstandingStep_notificationLive sent.state turn (sent.id, .ptyWrite write) issuedLive
    rw [ite_eq_right lost]
    cases result : writeResult sent.response with
    | none => exact issuedLive
    | some value => exact resolve_notification_live issuedLive rfl
  unfold advanceNotification
  simp only [Id.run]
  split
  · exact live
  split
  · split
    · exact NotificationLive.empty rfl
    · exact live
  rename_i owned
  split
  · split
    · exact stopNotification_notificationLive _ _ _ _
    · exact live
  rename_i readyToWrite
  split
  · exact NotificationLive.empty rfl
  rename_i validated
  have verified : turn.owner = .verified state.scenario.owner := by
    by_cases observed : turn.owner = .verified state.scenario.owner
    · exact observed
    · exact False.elim (owned (by simp [State.owns, observed]))
  have locked : turn.paneLocked = true := by
    cases held : turn.paneLocked
    · simp [held] at readyToWrite
    · rfl
  let preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked :=
    ⟨active.reservation, state.queued, state.queueSnapshot, validated, verified, locked⟩
  cases echoChecked
  · dsimp only [Bind.bind, Pure.pure, Id.instMonad]
    simp only [Bool.false_eq_true, ↓reduceIte]
    split
    · rename_i echoed checked
      split
      · rename_i write issued
        exact finishes echoed write preview
      · exact stopNotification_notificationLive _ _ _ _
    · exact stopNotification_notificationLive _ _ _ _
  · dsimp only [Bind.bind, Pure.pure, Id.instMonad]
    simp only [↓reduceIte]
    split
    · rename_i write issued
      exact finishes active write preview
    · exact stopNotification_notificationLive _ _ _ _

private theorem startLiteral_notificationLive (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) (running : state.status = .running) (unfenced : state.fenced = false)
    (closing : state.closing = none) : NotificationLive (startLiteral state turn frozen insertion).1 := by
  unfold startLiteral
  apply advanceNotification_notificationLive
  · rfl
  · exact fun _ _ => ⟨running, unfenced, closing⟩

@[spec_entry] theorem startNotification_notificationLive (state : State) (turn : Turn)
    (editor : Editor.Inspection) (running : state.status = .running) (closing : state.closing = none)
    (live : NotificationLive state) : NotificationLive (startNotification state turn editor).1 := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact live
  · rename_i rejected
    have unfenced : state.fenced = false := by
      cases blocked : state.fenced
      · rfl
      · simp [State.owns, blocked] at rejected
    repeat' first
      | exact live.frame rfl rfl rfl rfl
      | exact NotificationLive.empty rfl
      | exact startLiteral_notificationLive _ _ _ _ running unfenced closing
      | split

end Runner
