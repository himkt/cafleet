import Spec.Runner.Message.Passive

namespace Runner.Passive

variable {recipient : Int} {state : State} {turn : Turn}

private theorem abandonOutstandingStep_passive {entry : RequestId × Request}
    (safe : Passive recipient state) : Passive recipient (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try exact safe
  next write =>
    cases target : write.target <;>
      try simpa only [abandonOutstandingStep, target, recordWrite] using safe
    simp only [abandonOutstandingStep, target, recordWrite]
    apply journal_passive _ rfl
    refine ⟨safe.active, safe.pending, ?_, safe.frozen, safe.rows, safe.valid⟩
    intro n present
    obtain ⟨prior, saved, equal⟩ := Option.map_eq_some_iff.mp present
    have compatible := safe.notification prior saved
    split at equal <;> cases equal <;> exact compatible

@[spec_entry] theorem abandonOutstanding_passive (safe : Passive recipient state) :
    Passive recipient (abandonOutstanding state turn) := by
  have loop (entries : List (RequestId × Request)) (base : State) (valid : Passive recipient base) :
      Passive recipient (entries.foldl (abandonOutstandingStep turn) base) := by
    induction entries generalizing base with
    | nil => exact valid
    | cons entry rest induction =>
      exact induction _ (abandonOutstandingStep_passive valid)
  exact loop state.awaiting { state with awaiting := [] } safe

@[spec_entry] theorem shutdown_passive (safe : Passive recipient state) :
    Passive recipient (shutdown state turn).1 := by
  let base := abandonOutstanding state turn
  have prior : Passive recipient base := abandonOutstanding_passive safe
  by_cases authorized : (turn.owner == .verified base.scenario.owner ||
      Lifecycle.verifiedTerminated base.scenario.owner.process turn.priorOwner) = true
  · simp only [shutdown, ← show base = abandonOutstanding state turn from rfl, authorized, ↓reduceIte]
    apply journal_passive _ rfl
    refine ⟨prior.active, ?_, ?_, ?_, ?_, prior.valid⟩
    · simp
    · simp
    · simp
    · dsimp only
      split
      · rename_i queued id committed
        exact (Queue.retire_preserves_other base.attemptEvidence (base.queueSnapshot recipient)
          prior.active committed).trans prior.rows
      · exact prior.rows
  · simp only [shutdown, ← show base = abandonOutstanding state turn from rfl, authorized]
    exact journal_passive ⟨prior.active, by simp, by simp, by simp, prior.rows, prior.valid⟩ rfl

private theorem restartCompleted_passive {scenario : Scenario}
    (safe : Passive recipient state) (sameRecipient : scenario.recipient = state.scenario.recipient) :
    Passive recipient (restartCompleted state scenario) :=
  ⟨sameRecipient.symm ▸ safe.active, by simp [restartCompleted], by simp [restartCompleted],
    by simp [restartCompleted], safe.rows, safe.valid⟩

@[spec_entry] theorem reopen_passive (safe : Passive recipient state)
    (admitted : entryAdmissible state turn = true) : Passive recipient (reopen state turn).1 := by
  cases requested : turn.reopen with
  | none => simpa [reopen, requested] using safe
  | some scenario =>
    have sameRecipient : scenario.recipient = state.scenario.recipient := by
      cases permitted : canReopen state scenario turn with
      | false => simp [entryAdmissible, requested, permitted] at admitted
      | true =>
        simp only [canReopen, Bool.and_eq_true, beq_iff_eq] at permitted
        exact permitted.1.1.2.symm
    let base := abandonOutstanding state turn
    have prior : Passive recipient base := abandonOutstanding_passive safe
    have original := Identity.abandon_scenario state turn
    have nextRecipient : scenario.recipient = base.scenario.recipient := by
      change scenario.recipient = (abandonOutstanding state turn).scenario.recipient
      rw [original, sameRecipient]
    by_cases sameOwner : scenario.owner = state.scenario.owner
    · by_cases running : state.status = .running
      · simp [reopen, requested, sameOwner, running]
        exact ⟨sameRecipient.symm ▸ safe.active, safe.pending, safe.notification, safe.frozen, safe.rows, safe.valid⟩
      · by_cases occupied : (Messaging.sqlQueue base.scenario.recipient base.queued).any
            (fun row => 0 < row.previewTotal) = true
        · simp [reopen, requested, sameOwner, running, base, occupied, Id.run]
          split
          · exact prior
          · rename_i queued id committed
            apply journal_passive _ rfl
            apply restartCompleted_passive _ (by exact nextRecipient)
            apply journal_passive _ rfl
            exact ⟨prior.active, prior.pending, prior.notification, prior.frozen,
              (Queue.retire_preserves_other base.attemptEvidence (base.queueSnapshot recipient)
                prior.active committed).trans prior.rows, prior.valid⟩
        · simpa [reopen, requested, sameOwner, running, base, occupied] using
            (journal_passive (before := base) (after := restartCompleted base scenario)
              (turn := turn) (action := .restart) (rows := .unchanged)
              (restartCompleted_passive prior nextRecipient) rfl)
    · simp [reopen, requested, sameOwner, Id.run]
      split
      · rename_i queued id fresh committed created
        apply journal_passive _ rfl
        refine ⟨?_, by simp [journal], by simp [journal], by simp [journal], ?_, ?_⟩
        · change scenario.recipient ≠ recipient
          rw [sameRecipient]
          exact safe.active
        · have kept := Queue.retire_preserves_other state.attemptEvidence (state.queueSnapshot recipient)
            safe.active committed
          simp only [journal, passiveRows, List.filterMap_append, List.filterMap_cons, messageMicrostep,
            passiveInsert, List.filterMap_nil, List.append_nil]
          rw [kept, ← abandonOutstanding_queued state turn]
          exact prior.rows
        · simpa only [journal, passiveRows, List.filterMap_append, List.filterMap_cons, messageMicrostep,
            passiveInsert, List.filterMap_nil, List.append_nil] using prior.valid
      · exact safe
      · exact safe

end Runner.Passive
