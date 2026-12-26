import Spec.Runner.Message.Opening

namespace Runner
namespace LocalJournal

variable {key : RecipientKey} {state : State} {turn : Turn}

private theorem fold_local {α : Type} (rows : List α) (effects : List Effect)
    (emit : State → α → State × List Effect)
    (preserves : ∀ s row, LocalJournal key s → LocalJournal key (emit s row).1)
    (safe : LocalJournal key state) :
    LocalJournal key (rows.foldl (fun acc row =>
      ((emit acc.1 row).1, acc.2 ++ (emit acc.1 row).2)) (state, effects)).1 := by
  induction rows generalizing state effects with
  | nil => exact safe
  | cons row rows ih =>
    exact ih _ (preserves _ row safe)

theorem prepareTransport_local (safe : LocalJournal key state)
    (admitted : entryAdmissible state turn = true) :
    LocalJournal key (prepareTransport state turn).1 := by
  let opening := reopen state turn
  let housekeeping := serviceHousekeeping opening.1 turn
  let output := ingest housekeeping.1 turn
  let observed := if observedLost output.1 turn then
    { output.1 with input := InputService.retire output.1.input } else output.1
  have kept : LocalJournal key housekeeping.1 :=
    serviceHousekeeping_local (turn := turn) (reopen_local safe admitted)
  have ingested : LocalJournal key output.1 := kept
  have retained : LocalJournal key observed := by
    unfold observed
    split <;> exact ingested
  unfold prepareTransport
  dsimp only
  split
  · exact reopen_local safe admitted
  apply fold_local _ _ (fun s reply => lateReply s turn reply state.pending.isNone)
  · intro s reply replySafe
    exact lateReply_local replySafe
  · exact fold_local _ _ (fun s row => insertMessage s turn row)
      (fun _ _ rowSafe => insertMessage_local rowSafe) retained

theorem prepareInbox_local (safe : LocalJournal key state) :
    LocalJournal key (prepareInbox state turn).state := by
  let closed := serviceClosing state turn
  let human := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  have closedSafe : LocalJournal key closed.1 := serviceClosing_local safe
  have humanSafe : LocalJournal key human.1 := by
    unfold human
    split
    · exact forwardHuman_local closedSafe
    · exact closedSafe
  have drainedSafe : LocalJournal key (drainInbox human.1 turn).1 := by
    unfold drainInbox
    split
    · exact humanSafe
    · exact drainTransport_local humanSafe
  let observed := (drainInbox human.1 turn).1
  let started := (beginInboxStatus observed turn).1
  have statusSafe : LocalJournal key started := by
    unfold started
    unfold beginInboxStatus
    split
    · exact drainedSafe
    · exact beginDirectorStatus_local drainedSafe
  let scheduleResult := schedule started.deadlines (started.occupied.map (·.part)) turn.now turn.service
  let scheduled := { started with deadlines := scheduleResult.2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled scheduleResult.1 editor
  have scheduledSafe : LocalJournal key scheduled := statusSafe
  have inspectedSafe : LocalJournal key inspected := inspectOccupied_local scheduledSafe
  change LocalJournal key (if ordinaryBarrierCleared inspected editor
    then { inspected with ordinaryBarrier := none } else inspected)
  split <;> exact inspectedSafe

theorem serviceMandatory_local {prepared : PreparedInbox} {pending : Accounting}
    (safe : LocalJournal key prepared.state) :
    LocalJournal key (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  apply serviceOrdinary_local
  exact append safe (applyAccounting_local safe)

theorem serviceInbox_local {prepared : PreparedInbox} (safe : LocalJournal key prepared.state) :
    LocalJournal key (serviceInbox prepared turn).1 := by
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [serviceInbox, Id.run, Pure.pure]
  split
  · exact safe
  split
  · exact serviceOrdinary_local (servicePending_local safe)
  split
  · split
    · exact serviceOrdinary_local safe
    · exact safe
  split
  · exact serviceOrdinary_local safe
  let entered := serviceEnter state turn due editor
  have entering : LocalJournal key entered.1 := serviceEnter_local safe
  split
  · exact entering
  let ordinary := serviceOrdinary entered.1 turn editor
    (entered.1.notification.isSome || entered.1.occupied.isSome || entered.1.frozen.isSome)
  have served : LocalJournal key ordinary.1 := serviceOrdinary_local entering
  split
  · exact served
  split
  · exact advanceNotification_local served
  split
  · exact startNotification_local served
  · exact served

theorem finishProcessLoss_local (safe : LocalJournal key state) :
    LocalJournal key (finishProcessLoss state turn) := by
  have observed : LocalJournal key (abandonOutstanding state turn) := abandonOutstanding_local safe
  unfold finishProcessLoss
  apply crash <;> first | exact observed | rfl

theorem finishPrepared_local {before : State} {drainedAtDecision : Bool}
    (safe : LocalJournal key state) :
    LocalJournal key (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishProcessLoss_local safe
  split
  · have started : LocalJournal key (beginDirectorStatus state {turn with shutdown := true}).1 :=
      beginDirectorStatus_local safe
    apply crash <;> first | exact started | rfl
  · exact finishDirectorStatus_local safe

theorem service_local (safe : LocalJournal key state) (admitted : entryAdmissible state turn = true) :
    LocalJournal key (service state turn).1 := by
  have transported := prepareTransport_local safe admitted
  unfold service
  dsimp only
  split
  · exact finishProcessLoss_local transported
  split
  · exact shutdown_local (beginDirectorStatus_local transported)
  · apply finishPrepared_local
    have prepared := prepareInbox_local (turn := turn) transported
    split
    · exact serviceMandatory_local prepared
    · exact serviceInbox_local prepared

end LocalJournal

theorem Reachable.message_keys_local (history : Reachable turns effects state) :
    ∀ entry ∈ state.messages, (⟨entry.owner.database, entry.recipient⟩ : RecipientKey) = state.recipientKey := by
  have localJournal {turns effects state} (trace : Reachable turns effects state) :
      LocalJournal state.recipientKey state := by
    induction trace with
    | initial created =>
      refine ⟨rfl, ?_⟩
      rw [(create_message_fields created).2.2.2.1]
      simp
    | extend previous advanced ih =>
      have key := step_recipientKey advanced
      unfold step evaluate at advanced
      split at advanced
      · rename_i valid
        have safe := LocalJournal.service_local ih (Bool.and_eq_true_iff.mp valid).1
        rw [Except.ok.inj advanced] at safe
        rwa [key]
      · contradiction
  exact (localJournal history).entries

attribute [spec_entry] Reachable.message_keys_local

#print axioms Reachable.message_keys_local

end Runner

attribute [guide_entry] Runner.Reachable.message_keys_local
