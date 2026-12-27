import Spec.Runner.Message.Opening

namespace Runner
namespace JournalTraversal

variable {P : State → Prop} {state : State} {turn : Turn}

variable (same : ∀ {before after}, journalFields before = journalFields after → P before → P after)

private theorem fold {α : Type} (rows : List α) (effects : List Effect)
    (emit : State → α → State × List Effect)
    (preserves : ∀ s row, P s → P (emit s row).1)
    (safe : P state) :
    P (rows.foldl (fun acc row =>
      ((emit acc.1 row).1, acc.2 ++ (emit acc.1 row).2)) (state, effects)).1 := by
  induction rows generalizing state effects with
  | nil => exact safe
  | cons row rows ih =>
    exact ih _ (preserves _ row safe)

include same

theorem prepareTransport
    (reopened : P (reopen state turn).1)
    (inserted : ∀ {s row}, P s → P (insertMessage s turn row).1)
    (resumed : ∀ {s reply}, P s → P (lateReply s turn reply state.pending.isNone).1) :
    P (Runner.prepareTransport state turn).1 := by
  let opening := reopen state turn
  let housekeeping := serviceHousekeeping opening.1 turn
  let output := ingest housekeeping.1 turn
  let observed := if observedLost output.1 turn then
    { output.1 with input := InputService.retire output.1.input } else output.1
  have kept : P housekeeping.1 := same JournalFields.housekeeping reopened
  have ingested : P output.1 := same (before := housekeeping.1) rfl kept
  have retained : P observed := by
    unfold observed
    split
    · exact same (before := output.1) rfl ingested
    · exact ingested
  unfold Runner.prepareTransport
  dsimp only
  split
  · exact reopened
  apply fold _ _ (fun s reply => lateReply s turn reply state.pending.isNone)
  · intro s reply replySafe
    exact resumed replySafe
  · exact fold _ _ (fun s row => insertMessage s turn row)
      (fun _ _ rowSafe => inserted rowSafe) retained

theorem prepareInbox
    (closing : ∀ {s}, P s → P (serviceClosing s turn).1)
    (safe : P state) :
    P (Runner.prepareInbox state turn).state := by
  let closed := serviceClosing state turn
  let human := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  have closedSafe : P closed.1 := closing safe
  have humanSafe : P human.1 := by
    unfold human
    split
    · exact same JournalFields.forward closedSafe
    · exact closedSafe
  have drainedSafe : P (drainInbox human.1 turn).1 := by
    unfold drainInbox
    split
    · exact humanSafe
    · exact same JournalFields.drain humanSafe
  let observed := (drainInbox human.1 turn).1
  let started := (beginInboxStatus observed turn).1
  have statusSafe : P started := by
    unfold started
    unfold beginInboxStatus
    split
    · exact drainedSafe
    · exact same JournalFields.beginStatus drainedSafe
  let scheduleResult := schedule started.deadlines (started.occupied.map (·.target)) turn.now turn.service
  let scheduled := { started with deadlines := scheduleResult.2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled scheduleResult.1 editor
  have scheduledSafe : P scheduled := same (before := started) rfl statusSafe
  have inspectedSafe : P inspected := same JournalFields.occupied scheduledSafe
  change P (if ordinaryBarrierCleared inspected editor
    then { inspected with ordinaryBarrier := none } else inspected)
  split
  · exact same (before := inspected) rfl inspectedSafe
  · exact inspectedSafe

theorem serviceInbox
    (pendingP : ∀ {s due}, P s → P (servicePending s turn due).1)
    (enterP : ∀ {s due editor}, P s → P (serviceEnter s turn due editor).1)
    (advanceP : ∀ {s active}, P s → s.notification = some active →
      P (advanceNotification s turn active false).1)
    (startP : ∀ {s editor}, P s → P (startNotification s turn editor).1)
    {prepared : PreparedInbox} (safe : P prepared.state) :
    P (Runner.serviceInbox prepared turn).1 := by
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [Runner.serviceInbox, Id.run, Pure.pure]
  split
  · exact safe
  split
  · exact same JournalFields.ordinary (pendingP safe)
  split
  · split
    · exact same JournalFields.ordinary safe
    · exact safe
  split
  · exact same JournalFields.ordinary safe
  let entered := serviceEnter state turn due editor
  have entering : P entered.1 := enterP safe
  split
  · exact entering
  let ordinary := serviceOrdinary entered.1 turn editor
    (entered.1.notification.isSome || entered.1.occupied.isSome || entered.1.frozen.isSome)
  have served : P ordinary.1 := same JournalFields.ordinary entering
  split
  · exact served
  split
  · exact advanceP served (by assumption)
  split
  · exact startP served
  · exact served

end JournalTraversal

namespace LocalJournal

variable {key : RecipientKey} {state : State} {turn : Turn}

theorem prepareTransport_local (safe : LocalJournal key state)
    (admitted : entryAdmissible state turn = true) :
    LocalJournal key (prepareTransport state turn).1 :=
  JournalTraversal.prepareTransport ofFields
    (reopen_local safe admitted) insertMessage_local lateReply_local

theorem prepareInbox_local (safe : LocalJournal key state) :
    LocalJournal key (prepareInbox state turn).state :=
  JournalTraversal.prepareInbox ofFields
    serviceClosing_local safe

theorem serviceMandatory_local {prepared : PreparedInbox} {pending : Accounting}
    (safe : LocalJournal key prepared.state) :
    LocalJournal key (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  apply ofFields JournalFields.ordinary
  exact append safe (applyAccounting_local safe)

theorem serviceInbox_local {prepared : PreparedInbox} (safe : LocalJournal key prepared.state) :
    LocalJournal key (serviceInbox prepared turn).1 :=
  JournalTraversal.serviceInbox ofFields servicePending_local serviceEnter_local
    (fun safe _ => advanceNotification_local safe) startNotification_local safe

theorem finishPrepared_local {before : State} {drainedAtDecision : Bool}
    (safe : LocalJournal key state) :
    LocalJournal key (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishProcessLoss_local safe
  split
  · have started : LocalJournal key (beginDirectorStatus state {turn with shutdown := true}).1 :=
      ofFields JournalFields.beginStatus safe
    apply crash <;> first | exact started | rfl
  · exact ofFields JournalFields.finishStatus safe

theorem service_local (safe : LocalJournal key state) (admitted : entryAdmissible state turn = true) :
    LocalJournal key (service state turn).1 := by
  have transported := prepareTransport_local safe admitted
  unfold service
  dsimp only
  split
  · exact finishProcessLoss_local transported
  split
  · exact shutdown_local (ofFields JournalFields.beginStatus transported)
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
