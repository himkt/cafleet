import Spec.Runner.Message.ActiveTransport
import Spec.Runner.Message.Dispatch
import Spec.Runner.Message.LiveIsolation

namespace Runner

@[spec_entry] theorem advanceNotification_notificationLive (state : State) (turn : Turn)
    (active : Notification) (echoChecked : Bool) (installed : state.notification = some active)
    (live : NotificationLive state) : NotificationLive (advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_preserves state turn active echoChecked NotificationLive live
  · exact NotificationCondition.empty rfl
  · exact stopNotification_notificationLive _ _ _ _
  · intro stamped write preview _ _ _ evidence sent
    obtain ⟨running, unfenced, _⟩ := live active installed
    have ready : NotificationLive sent.state := fun _ _ => ⟨running, unfenced, rfl⟩
    exact ⟨ready, abandonOutstandingStep_notificationLive _ _ _ ready,
      fun _ => resolve_notification_live ready rfl⟩

private theorem startLiteral_notificationLive (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) (running : state.status = .running) (unfenced : state.fenced = false) :
    NotificationLive (startLiteral state turn frozen insertion).1 := by
  unfold startLiteral
  apply advanceNotification_notificationLive
  · rfl
  · exact fun _ _ => ⟨running, unfenced, rfl⟩

@[spec_entry] theorem startNotification_notificationLive (state : State) (turn : Turn)
    (editor : Editor.Inspection) (running : state.status = .running) (_closing : state.closing = none)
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
      | exact NotificationCondition.empty rfl
      | exact startLiteral_notificationLive _ _ _ _ running unfenced
      | split

end Runner
