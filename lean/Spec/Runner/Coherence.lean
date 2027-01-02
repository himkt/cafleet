import Spec.Runner

namespace Runner

@[spec_entry] structure ReservationCoherent (state : State) : Prop where
  pendingFrozen : ∀ pending, state.pending = some pending →
    ∃ frozen, state.frozen = some frozen ∧ frozen.reservation = pending.reservation
  activeFrozen : ∀ active, state.notification = some active →
    ∃ frozen, state.frozen = some frozen ∧ frozen.reservation = active.reservation
  exclusive : ∀ pending, state.pending = some pending → state.notification = none

@[spec_entry] theorem State.reservation_coherent (state : State) : ReservationCoherent state := by
  constructor <;> cases phase : state.delivery <;>
    simp [State.pending, State.notification, State.frozen, phase,
      DeliveryState.pending, DeliveryState.notification, DeliveryState.frozen]

@[spec_entry] theorem State.closing_or_frozen_none (state : State) :
    state.closing = none ∨ state.frozen = none := by
  cases phase : state.delivery <;>
    simp [State.closing, State.frozen, phase, DeliveryState.closing, DeliveryState.frozen]

@[spec_entry] theorem accounting_committed_frozen (state : State) (pending : Accounting)
    (rows : List Storage.MessageRow)
    (committed : Queue.complete state.queued pending.reservation pending.completedAt = .ok rows) :
    let next := (applyAccounting state pending (.accounting (.committed true))).1
    next.pending = none ∧ next.notification = none ∧ next.frozen = none ∧
      next.occupied = state.occupied ∧ next.enter = state.enter := by
  simp only [applyAccounting, Response.accountingDecision, AccountingObservation.classify]
  split
  · rename_i cause rejected
    rw [committed] at rejected
    contradiction
  · simp [State.pending, State.notification, State.frozen, DeliveryState.pending,
      DeliveryState.notification, DeliveryState.frozen]

end Runner
