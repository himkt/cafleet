import Spec.Runner

namespace Runner

private theorem closing_fields {id : RequestId} (installed : state.closing = some closing) :
    let next := (resolveClosing state turn closing id write result).1
    next.pending = state.pending ∧ next.fenced = state.fenced := by
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have idle : state.pending = none := by
    cases delivery : state.delivery <;>
      simp_all [State.closing, State.pending, DeliveryState.closing, DeliveryState.pending]
  split <;> exact ⟨idle.symm, rfl⟩

private theorem enter_fields {id : RequestId} :
    let next := resolveEnter state turn id write result
    next.pending = state.pending ∧ next.fenced = state.fenced ∧
      next.closing = state.closing ∧ next.status = state.status := by
  unfold resolveEnter
  dsimp only
  split <;> exact ⟨rfl, rfl, rfl, rfl⟩

private theorem human_fields (changed : humanWrite state count = .ok next) :
    next.pending = state.pending ∧ next.fenced = state.fenced ∧
      next.closing = state.closing ∧ next.status = state.status := by
  cases forwarded : OuterInput.forward state.outer count (snapshot state).screenSeq
    (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, forwarded, Bind.bind, Except.bind] at changed
  | ok outer =>
    simp only [humanWrite, forwarded, Bind.bind, Except.bind, Pure.pure, Except.pure] at changed
    cases changed
    exact ⟨rfl, rfl, rfl, rfl⟩

private theorem abandon_fields (state : State) (turn : Turn) (entry : RequestId × Request) :
    let next := abandonOutstandingStep turn state entry
    next.pending = state.pending ∧ next.fenced = state.fenced ∧
      next.closing = state.closing ∧ next.status = state.status := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try exact ⟨rfl, rfl, rfl, rfl⟩
  case ptyWrite write =>
    unfold abandonOutstandingStep
    dsimp only
    split <;> exact ⟨by simp [recordWrite, journal, State.pending], rfl,
      by simp [recordWrite, journal, State.closing], rfl⟩

@[spec_entry] theorem lateReply_pending_false (state : State) (turn : Turn) (reply : Reply) :
    (lateReply state turn reply false).1.pending = state.pending := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | rfl
    | exact (abandon_fields _ _ _).1
    | exact (closing_fields (by assumption)).1
    | exact enter_fields.1
    | split
  rename_i accepted
  exact (human_fields accepted).1

@[spec_entry] theorem lateReply_entryFields_false (state : State) (turn : Turn) (reply : Reply) :
    (lateReply state turn reply false).1.fenced = state.fenced ∧
      (state.closing = none →
        (lateReply state turn reply false).1.closing = none ∧
          (lateReply state turn reply false).1.status = state.status) := by
  constructor
  · unfold lateReply
    dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
    repeat' first
      | rfl
      | exact (abandon_fields _ _ _).2.1
      | (unfold resolveClosing; dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]; split <;> rfl)
      | exact enter_fields.2.1
      | split
    rename_i accepted
    exact (human_fields accepted).2.1
  · intro missing
    have noClosing : state.delivery.closing = none := missing
    unfold lateReply
    dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
    simp only [State.closing, noClosing, Bool.false_eq_true, ↓reduceIte]
    split
    · exact ⟨missing, rfl⟩
    · split
      · exact ⟨missing, rfl⟩
      · split
        · let filtered := { state with
              processLost := true
              awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
          obtain ⟨closing, status⟩ := (abandon_fields filtered turn (reply.id, reply.request)).2.2
          exact ⟨closing.trans missing, status⟩
        · repeat' first
            | constructor <;> first | rfl | exact missing
            | rw [← missing]
              exact enter_fields.2.2
            | contradiction
            | split
          rename_i accepted
          refine ⟨(human_fields accepted).2.2.1.trans ?_, (human_fields accepted).2.2.2⟩
          exact missing

end Runner
