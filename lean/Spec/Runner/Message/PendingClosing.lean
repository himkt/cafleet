import Spec.Runner.Coherence

namespace Runner

@[spec_entry] theorem State.pending_noClosing {state : State} {pending : Accounting}
    (waiting : state.pending = some pending) : state.closing = none := by
  obtain ⟨frozen, backed, _⟩ := state.reservation_coherent.pendingFrozen pending waiting
  exact state.closing_or_frozen_none.resolve_right (by simp [backed])

@[spec_entry] theorem State.notification_noClosing {state : State} {notification : Notification}
    (active : state.notification = some notification) : state.closing = none := by
  obtain ⟨frozen, backed, _⟩ := state.reservation_coherent.activeFrozen notification active
  exact state.closing_or_frozen_none.resolve_right (by simp [backed])

end Runner
