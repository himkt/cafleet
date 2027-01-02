import Spec.Runner.Message.ActiveTransport
import Spec.Runner.Message.LiveIsolation
import Spec.Runner.Message.LineageInbox

namespace Runner

@[spec_entry] theorem prepareInbox_notificationLive (state : State) (turn : Turn)
    (live : NotificationLive state) : NotificationLive (prepareInbox state turn).state := by
  intro active installed
  have fields := prepareInbox_fields state turn
  have previous := fields.notification.symm.trans installed
  rw [fields.fenced, State.notification_noClosing installed,
    prepareInbox_status_of_no_closing state turn (State.notification_noClosing previous)]
  exact ⟨(live active previous).1, (live active previous).2.1, rfl⟩

@[spec_entry] theorem prepareInbox_notificationIsolated (state : State) (turn : Turn)
    (isolated : NotificationIsolated state) : NotificationIsolated (prepareInbox state turn).state := by
  intro active installed
  have previous := (prepareInbox_fields state turn).notification.symm.trans installed
  obtain ⟨stopped, awaiting⟩ := prepareInbox_active_transport state turn previous
  rw [stopped, awaiting]
  exact isolated active previous

end Runner
