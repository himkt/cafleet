import Spec.Runner.Message.LineageFresh
import Spec.Runner.Message.LineageStop

namespace Runner

private theorem cleared_lineage {before after : State}
    (lineage : MessageLineage before)
    (awaiting : after.awaiting = [])
    (frozen : after.frozen = none) (pending : after.pending = none)
    (notification : after.notification = none) (closing : after.closing = none) (enter : after.enter = none)
    (writes : after.writes = before.writes)
    (progress : before.nextId = after.nextId ∨ before.nextId.precedes after.nextId) :
    MessageLineage after := by
  constructor <;> first
    | exact lineage.messageWriteOrder.transport writes progress
    | simp [AwaitingMessageOrder, awaiting, frozen, pending, notification, closing, enter]

@[spec_entry] theorem finishProcessLoss_lineage (state : State) (turn : Turn)
    (lineage : MessageLineage state) : MessageLineage (finishProcessLoss state turn) := by
  unfold finishProcessLoss
  exact cleared_lineage (abandonOutstanding_lineage state turn lineage) (abandonOutstanding_awaiting state turn)
    rfl rfl rfl rfl rfl rfl (.inl rfl)

@[spec_entry] theorem shutdown_lineage (state : State) (turn : Turn)
    (lineage : MessageLineage state) : MessageLineage (shutdown state turn).1 := by
  let base := abandonOutstanding state turn
  let stopped := shutdownOrdinary base turn
  let adjusted := { base with input := stopped.input, occurrence := stopped.occurrence }
  have prior := abandonOutstanding_lineage state turn lineage
  have existingWrites : adjusted.writes = base.writes ++ [] := by
    change base.writes = base.writes ++ []
    simp
  have advanced : MessageLineage adjusted := prior.reframe
    ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ installed => installed, fun _ member => member,
      rfl, rfl, shutdownOrdinary_occurrence base turn, ⟨[], existingWrites, by simp⟩⟩
  have awaiting : adjusted.awaiting = [] := abandonOutstanding_awaiting state turn
  unfold shutdown
  repeat' first
    | exact finishProcessLoss_lineage adjusted turn advanced
    | exact cleared_lineage advanced awaiting rfl rfl rfl rfl rfl rfl (.inl rfl)
    | dsimp only
    | split

@[spec_entry] theorem reopen_lineage (state : State) (turn : Turn)
    (lineage : MessageLineage state) (fresh : MessageFresh state)
    (admitted : entryAdmissible state turn = true) : MessageLineage (reopen state turn).1 := by
  cases opened : turn.reopen with
  | none => simpa only [reopen, opened, Id.run, Pure.pure] using lineage
  | some scenario =>
    have eligible : canReopen state scenario turn = true := by
      delta entryAdmissible at admitted
      simp only [opened, Bool.and_eq_true] at admitted
      exact admitted.1.1.1.1.1.1.1
    delta canReopen at eligible
    have sameRecipient : state.scenario.recipient = scenario.recipient := by
      simp only [Bool.and_eq_true, beq_iff_eq] at eligible
      exact eligible.1.1.2
    have later : state.scenario.invocation < scenario.invocation := by
      simp only [Bool.and_eq_true, decide_eq_true_eq] at eligible
      exact eligible.1.2
    have advances : (abandonOutstanding state turn).nextId.precedes ⟨scenario.invocation, 0⟩ := by
      rw [(fresh.abandon (turn := turn)).2]
      exact .inl (Nat.lt_of_le_of_lt fresh.channel later)
    have prior := abandonOutstanding_lineage state turn lineage
    simp only [reopen, opened, Id.run, Pure.pure]
    split
    · rename_i sameOwner
      split
      · exact lineage.reframe ⟨(beq_iff_eq.mp sameOwner), sameRecipient.symm, rfl, rfl, rfl, rfl, rfl,
          fun _ installed => installed, fun _ member => member, rfl, rfl, Nat.le_refl _,
          ⟨[], by simp, by simp⟩⟩
      · repeat' first
          | exact prior
          | exact cleared_lineage prior rfl rfl rfl rfl rfl rfl rfl (.inl rfl)
          | split
    · split
      · exact cleared_lineage prior rfl rfl rfl rfl rfl rfl rfl (.inr advances)
      · exact lineage
      · exact lineage

end Runner
