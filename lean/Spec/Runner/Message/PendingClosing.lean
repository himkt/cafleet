import Spec.Runner.Coherence

namespace Runner

@[spec_entry] theorem Reachable.pending_noClosing (history : Reachable turns effects state)
    (waiting : state.pending = some pending) : state.closing = none := by
  obtain ⟨frozen, backed, _⟩ := history.reservation_coherent.pendingFrozen pending waiting
  exact history.closing_or_frozen_none.resolve_right (by simp [backed])

@[spec_entry] theorem Reachable.notification_noClosing (history : Reachable turns effects state)
    (active : state.notification = some notification) : state.closing = none := by
  obtain ⟨frozen, backed, _⟩ := history.reservation_coherent.activeFrozen notification active
  exact history.closing_or_frozen_none.resolve_right (by simp [backed])

end Runner
