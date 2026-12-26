import Spec.Runner

namespace Runner

@[spec_entry] def NotificationIsolated (state : State) : Prop :=
  ∀ active, state.notification = some active →
    state.transportStopped = false ∧ active.write.target ≠ .human ∧ ∀ id write, write.target = .human →
      (id, Request.ptyWrite write) ∉ state.awaiting

theorem NotificationIsolated.empty {state : State} (empty : state.notification = none) :
    NotificationIsolated state := by
  simp [NotificationIsolated, empty]

theorem NotificationIsolated.frame {before after : State} (isolated : NotificationIsolated before)
    (notification : after.notification = before.notification) (stopped : after.transportStopped = before.transportStopped)
    (awaiting : ∀ entry ∈ after.awaiting, entry ∈ before.awaiting) : NotificationIsolated after := by
  intro active installed
  rw [notification] at installed
  obtain ⟨available, target, excluded⟩ := isolated active installed
  exact ⟨stopped.trans available, target, fun id write human found => excluded id write human (awaiting _ found)⟩

theorem NotificationIsolated.cleared {state : State} (isolated : NotificationIsolated state)
    (stopped : state.transportStopped = true) : state.notification = none := by
  cases installed : state.notification with
  | none => rfl
  | some active =>
    have available := (isolated active installed).1
    rw [stopped] at available
    contradiction

end Runner

attribute [guide_entry] Runner.NotificationIsolated
