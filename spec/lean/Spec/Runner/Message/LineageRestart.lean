import Spec.Runner.Message.LineageFresh
import Spec.Runner.Message.LineageStop

namespace Runner

private theorem abandon_awaiting_empty (state : State) (turn : Turn) :
    (abandonOutstanding state turn).awaiting = [] := by
  have fold (entries : List (RequestId × Request)) (before : State) :
      (entries.foldl (abandonOutstandingStep turn) before).awaiting = before.awaiting := by
    induction entries generalizing before with
    | nil => rfl
    | cons entry rest ih =>
      rw [List.foldl_cons, ih]
      obtain ⟨id, operation⟩ := entry
      cases operation <;> try rfl
      case ptyWrite write =>
        cases target : write.target <;> simp [abandonOutstandingStep, target, recordWrite, journal]
  exact fold state.awaiting { state with awaiting := [] }

private theorem cleared_lineage {before after : State}
    (lineage : MessageLineage before)
    (awaiting : after.awaiting = [])
    (frozen : after.frozen = none) (pending : after.pending = none)
    (notification : after.notification = none) (closing : after.closing = none) (enter : after.enter = none)
    (writes : after.writes = before.writes)
    (progress : before.nextId = after.nextId ∨ before.nextId.precedes after.nextId) :
    MessageLineage after := by
  constructor <;> first
    | exact lineage.writeOrder.transport writes progress
    | simp [awaiting, frozen, pending, notification, closing, enter]

@[spec_entry] theorem shutdown_lineage (state : State) (turn : Turn)
    (lineage : MessageLineage state) : MessageLineage (shutdown state turn).1 := by
  have prior := abandonOutstanding_lineage state turn lineage
  have awaiting := abandon_awaiting_empty state turn
  unfold shutdown
  repeat' first
    | exact cleared_lineage prior awaiting rfl rfl rfl rfl rfl rfl (.inl rfl)
    | dsimp only
    | split

@[spec_entry] theorem reopen_lineage (state : State) (turn : Turn)
    (lineage : MessageLineage state) (fresh : MessageFresh state)
    (admitted : entryAdmissible state turn = true) : MessageLineage (reopen state turn).1 := by
  cases opened : turn.reopen with
  | none => simpa only [reopen, opened, Id.run, Pure.pure] using lineage
  | some scenario =>
    have eligible : canReopen state scenario turn = true := by
      simp only [entryAdmissible, opened, Bool.and_eq_true] at admitted
      exact admitted.1.1.1.1.1.1.1
    have sameRecipient : state.scenario.recipient = scenario.recipient := by
      simp only [canReopen, Bool.and_eq_true, beq_iff_eq] at eligible
      exact eligible.1.1.2
    have later : state.scenario.invocation < scenario.invocation := by
      simp only [canReopen, Bool.and_eq_true, decide_eq_true_eq] at eligible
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
