import Spec.Runner.Message.ActiveTransport
import Spec.Runner.Message.LiveIsolation

namespace Runner

@[spec_entry] theorem advanceNotification_notificationLive (state : State) (turn : Turn)
    (active : Notification) (echoChecked : Bool) (installed : state.notification = some active)
    (live : NotificationLive state) : NotificationLive (advanceNotification state turn active echoChecked).1 := by
  have ready := live active installed
  unfold advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact live
    | exact NotificationLive.empty (stop_notification_none _ _ _ _)
    | exact NotificationLive.empty rfl
    | (apply resolve_notification_live
       · exact fun _ _ => ready
       · rfl)
    | exact fun _ _ => ready
    | split

private theorem startPart_notificationLive (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) (running : state.status = .running) (unfenced : state.fenced = false)
    (closing : state.closing = none) : NotificationLive (startPart state turn frozen insertion).1 := by
  unfold startPart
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
      | exact startPart_notificationLive _ _ _ _ running unfenced closing
      | split

end Runner
