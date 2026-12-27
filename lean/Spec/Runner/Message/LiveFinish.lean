import Spec.Runner.Message.ActiveTransport
import Spec.Runner.Message.LiveIsolation

namespace Runner

private theorem beginDirectorStatus_notification (state : State) (turn : Turn) :
    (beginDirectorStatus state turn).1.notification = state.notification := by
  unfold beginDirectorStatus
  repeat' first | rfl | dsimp only | split

theorem finishDirectorStatus_notificationLive (before state : State) (turn : Turn)
    (drainedAtDecision : Bool) (live : NotificationLive state) :
    NotificationLive (finishDirectorStatus before state turn drainedAtDecision).1 := by
  unfold finishDirectorStatus
  repeat' first | exact live | dsimp only | split

theorem finishPrepared_notificationLive (before state : State) (turn : Turn)
    (drainedAtDecision : Bool) (live : NotificationLive state)
    (cleared : state.transportStopped = true → state.notification = none) :
    NotificationLive (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · intro active installed
    cases installed
  split
  · rename_i stopped
    intro active installed
    change (beginDirectorStatus state { turn with shutdown := true }).1.notification = some active at installed
    rw [beginDirectorStatus_notification, cleared stopped] at installed
    contradiction
  · exact finishDirectorStatus_notificationLive before state turn drainedAtDecision live

theorem finishPrepared_notificationIsolated (before state : State) (turn : Turn)
    (drainedAtDecision : Bool) (isolated : NotificationIsolated state) :
    NotificationIsolated (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact NotificationIsolated.empty rfl
  split
  · rename_i stopped
    apply NotificationIsolated.empty
    change (beginDirectorStatus state { turn with shutdown := true }).1.notification = none
    exact (beginDirectorStatus_notification state _).trans (isolated.cleared stopped)
  · unfold finishDirectorStatus
    repeat' first | exact isolated | dsimp only | split

attribute [spec_entry] finishDirectorStatus_notificationLive finishPrepared_notificationLive
  finishPrepared_notificationIsolated

#print axioms finishPrepared_notificationLive
#print axioms finishPrepared_notificationIsolated

end Runner

attribute [guide_entry] Runner.finishDirectorStatus_notificationLive
  Runner.finishPrepared_notificationLive
