import Spec.Runner.Message.Passive

namespace Runner.Passive

variable {recipient : Int} {state : State} {turn : Turn}

@[spec_entry] theorem abandonOutstanding_passive (safe : Passive recipient state) :
    Passive recipient (abandonOutstanding state turn) := by
  unfold abandonOutstanding
  apply List.foldlRecOn (motive := Passive recipient)
  · exact safe
  · intro _ preserved _ _
    exact abandonOutstandingStep_passive preserved

@[spec_entry] theorem finishProcessLoss_passive (safe : Passive recipient state) :
    Passive recipient (finishProcessLoss state turn) := by
  have prior : Passive recipient (abandonOutstanding state turn) := abandonOutstanding_passive safe
  unfold finishProcessLoss
  apply crash_passive <;> first | exact unreserved_passive prior none | rfl

@[spec_entry] theorem shutdown_passive (safe : Passive recipient state) :
    Passive recipient (shutdown state turn).1 := by
  let base := abandonOutstanding state turn
  have prior : Passive recipient base := abandonOutstanding_passive safe
  let stopped := shutdownOrdinary base turn
  let adjusted := { base with input := stopped.input, occurrence := stopped.occurrence }
  unfold shutdown
  dsimp only
  split
  · exact finishProcessLoss_passive (state := adjusted) prior
  · by_cases authorized : (turn.owner == .verified (abandonOutstanding state turn).scenario.owner ||
        Lifecycle.verifiedTerminated (abandonOutstanding state turn).scenario.owner.process turn.priorOwner) = true
    · simp only [authorized, ↓reduceIte]
      refine journal_passive ⟨prior.active, ?_, ?_, prior.valid, prior.entries⟩ rfl rfl
      · simp [State.frozen, DeliveryState.frozen]
      · dsimp only
        split
        · rename_i queued id committed
          exact (Queue.retire_preserves_other base.attemptEvidence (base.queueSnapshot recipient)
            prior.active committed).trans prior.rows
        · exact prior.rows
    · simp only [authorized]
      exact journal_passive (unreserved_passive prior none) rfl rfl

private theorem restartCompleted_passive {scenario : Scenario}
    (safe : Passive recipient state)
    (key : (⟨scenario.owner.database, scenario.recipient⟩ : RecipientKey) = state.recipientKey) :
    Passive recipient (restartCompleted state scenario) := by
  unfold Passive
  rw [show (restartCompleted state scenario).recipientKey = state.recipientKey from key]
  exact unreserved_passive safe none

@[spec_entry] theorem reopen_passive (safe : Passive recipient state)
    (admitted : entryAdmissible state turn = true) : Passive recipient (reopen state turn).1 := by
  cases requested : turn.reopen with
  | none => simpa [reopen, requested] using safe
  | some scenario =>
    have current := Identity.canReopen_key state turn scenario admitted requested
    let base := abandonOutstanding state turn
    have prior : Passive recipient base := abandonOutstanding_passive safe
    have key : (⟨scenario.owner.database, scenario.recipient⟩ : RecipientKey) = base.recipientKey := by
      change _ = (abandonOutstanding state turn).recipientKey
      rw [State.recipientKey, Identity.abandon_scenario]
      exact current
    by_cases sameOwner : scenario.owner = state.scenario.owner
    · by_cases running : state.status = .running
      · simp [reopen, requested, sameOwner, running]
        change PassiveFields recipient ⟨scenario.owner.database, scenario.recipient⟩ _ _ _
        rw [current]
        exact safe
      · by_cases occupied : (Messaging.sqlQueue base.scenario.recipient base.queued).any
            (·.previewReservedAt.isSome) = true
        · simp [reopen, requested, sameOwner, running, base, occupied, Id.run]
          split
          · exact prior
          · rename_i queued id committed
            refine journal_passive (restartCompleted_passive ?_ key) rfl key
            refine journal_passive ?_ rfl rfl
            exact ⟨prior.active, prior.frozen,
              (Queue.retire_preserves_other base.attemptEvidence (base.queueSnapshot recipient)
                prior.active committed).trans prior.rows, prior.valid, prior.entries⟩
        · simpa [reopen, requested, sameOwner, running, base, occupied] using
            (journal_passive (before := base) (after := restartCompleted base scenario)
              (turn := turn) (action := .restart) (rows := .unchanged)
              (restartCompleted_passive prior key) rfl key)
    · simp [reopen, requested, sameOwner, Id.run]
      split
      · rename_i queued id fresh committed created
        refine journal_passive ?_ rfl key
        change PassiveFields recipient ⟨scenario.owner.database, scenario.recipient⟩ _ _ _
        rw [key]
        refine ⟨prior.active, by simp [journal, State.frozen, DeliveryState.frozen], ?_, ?_, ?_⟩
        · have kept := Queue.retire_preserves_other none (state.queueSnapshot recipient)
            safe.active committed
          simp only [journal, passiveRows, List.filterMap_append, List.filterMap_cons, messageMicrostep,
            passiveInsert, List.filterMap_nil, List.append_nil]
          rw [kept, ← abandonOutstanding_queued state turn]
          exact prior.rows
        · simpa only [journal, passiveRows, List.filterMap_append, List.filterMap_cons, messageMicrostep,
            passiveInsert, List.filterMap_nil, List.append_nil] using prior.valid
        · exact journal_local prior.entries rfl
      · exact safe
      · exact safe

end Runner.Passive
