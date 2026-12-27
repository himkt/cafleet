import Spec.Runner.Coherence
import Spec.Runner.Message.Lineage
import Spec.Runner.TimestampCoverage

namespace Runner

@[spec_entry] theorem MessageLineage.pending_recipient {state : State} {pending : Accounting}
    (lineage : MessageLineage state) (coherent : ReservationCoherent state)
    (present : state.pending = some pending) : pending.reservation.recipient = state.scenario.recipient := by
  obtain ⟨frozen, pinned, reservation⟩ := coherent.pendingFrozen pending present
  simpa only [reservation] using (lineage.frozenValid frozen pinned).1

@[spec_entry] theorem MessageLineage.active_recipient {state : State} {active : Notification}
    (lineage : MessageLineage state) (coherent : ReservationCoherent state)
    (present : state.notification = some active) : active.reservation.recipient = state.scenario.recipient := by
  obtain ⟨frozen, pinned, reservation⟩ := coherent.activeFrozen active present
  simpa only [reservation] using (lineage.frozenValid frozen pinned).1

@[spec_entry] theorem insertMessage_lineage (state : State) (turn : Turn) (row : Storage.MessageRow)
    (lineage : MessageLineage state) : MessageLineage (insertMessage state turn row).1 := by
  unfold insertMessage
  split
  · exact lineage
  · refine
      { frozenValid := ?_
        pendingOwner := lineage.pendingOwner
        activeTarget := lineage.activeTarget
        activeEffect := lineage.activeEffect
        activeProgress := lineage.activeProgress
        awaitingLiteral := ?_
        awaitingKey := lineage.awaitingKey
        closingSeen := lineage.closingSeen
        enterSeen := lineage.enterSeen
        awaitingOrder := lineage.awaitingOrder
        awaitingStage := lineage.awaitingStage
        singleLiteral := lineage.singleLiteral
        messageWriteOrder := lineage.messageWriteOrder }
    · intro frozen present
      obtain ⟨recipient, validated⟩ := lineage.frozenValid frozen present
      exact ⟨recipient, Queue.validate_append [row] frozen.reservation validated⟩
    · intro id write notificationDestination awaiting target stage
      obtain ⟨active, present, certified, channel, pinned⟩ := lineage.awaitingLiteral id write notificationDestination awaiting target stage
      exact ⟨active, present, literalAuthority_transport certified rfl rfl ⟨[row], rfl⟩, channel, pinned⟩

@[spec_entry] theorem foldl_insertMessage_lineage (turn : Turn) (rows : List Storage.MessageRow)
    (initial : State × List Effect) (lineage : MessageLineage initial.1) :
    MessageLineage (rows.foldl (fun accumulated row =>
      let emitted := insertMessage accumulated.1 turn row
      (emitted.1, accumulated.2 ++ emitted.2)) initial).1 := by
  induction rows generalizing initial with
  | nil => exact lineage
  | cons row rest ih => exact ih _ (insertMessage_lineage initial.1 turn row lineage)

private theorem insertMessage_append_subset (state : State) (turn : Turn) (row : Storage.MessageRow) :
    ∃ appended, (insertMessage state turn row).1.queued = state.queued ++ appended ∧ appended ⊆ [row] := by
  unfold insertMessage
  split
  · exact ⟨[], by simp, by simp⟩
  · exact ⟨[row], rfl, fun _ member => member⟩

@[spec_entry] theorem foldl_insertMessage_append_subset (turn : Turn) (rows : List Storage.MessageRow)
    (initial : State × List Effect) :
    ∃ appended, (rows.foldl (fun accumulated row =>
      let emitted := insertMessage accumulated.1 turn row
      (emitted.1, accumulated.2 ++ emitted.2)) initial).1.queued = initial.1.queued ++ appended ∧
      appended ⊆ rows := by
  induction rows generalizing initial with
  | nil => exact ⟨[], by simp, by simp⟩
  | cons row rest ih =>
    let next := insertMessage initial.1 turn row
    obtain ⟨inserted, first, firstSubset⟩ := insertMessage_append_subset initial.1 turn row
    obtain ⟨appended, remainder, restSubset⟩ := ih (next.1, initial.2 ++ next.2)
    refine ⟨inserted ++ appended, ?_, ?_⟩
    · simp only [List.foldl_cons]
      rw [remainder]
      change next.1.queued ++ appended = initial.1.queued ++ (inserted ++ appended)
      rw [first, List.append_assoc]
    · intro candidate member
      rcases List.mem_append.mp member with earlier | later
      · have same : candidate = row := List.mem_singleton.mp (firstSubset earlier)
        simp [same]
      · exact List.mem_cons_of_mem _ (restSubset later)

@[spec_entry] theorem foldl_insertMessage_creationCovered (turn : Turn) (rows : List Storage.MessageRow)
    (initial : State × List Effect) (covered : CreationCovered timestamps initial.1.queued)
    (incoming : CreationCovered timestamps rows) :
    CreationCovered timestamps (rows.foldl (fun accumulated row =>
      let emitted := insertMessage accumulated.1 turn row
      (emitted.1, accumulated.2 ++ emitted.2)) initial).1.queued := by
  obtain ⟨appended, origin, subset⟩ := foldl_insertMessage_append_subset turn rows initial
  rw [origin]
  intro row member
  rcases List.mem_append.mp member with old | new
  · exact covered row old
  · exact incoming row (subset new)

@[spec_entry] theorem prepareTransport_beforeReplies_creationCovered (state : State) (turn : Turn)
    (reopened : CreationCovered timestamps (reopen state turn).1.queued)
    (incoming : CreationCovered timestamps turn.inserts) :
    let opening := reopen state turn
    let housekeeping := serviceHousekeeping opening.1 turn
    let output := ingest housekeeping.1 turn
    let observed := if observedLost output.1 turn then
      { output.1 with input := InputService.retire output.1.input } else output.1
    let inserted := turn.inserts.foldl (fun accumulated row =>
      let emitted := insertMessage accumulated.1 turn row
      (emitted.1, accumulated.2 ++ emitted.2)) (observed, [])
    CreationCovered timestamps (if opening.1.processLost then opening.1 else inserted.1).queued := by
  let opening := reopen state turn
  let housekeeping := serviceHousekeeping opening.1 turn
  let output := ingest housekeeping.1 turn
  let observed := if observedLost output.1 turn then
    { output.1 with input := InputService.retire output.1.input } else output.1
  have housed : CreationCovered timestamps housekeeping.1.queued := by
    unfold housekeeping serviceHousekeeping
    split
    · exact reopened
    · split <;> exact reopened
  have ready : CreationCovered timestamps observed.queued := by
    unfold observed
    split <;> exact housed
  let inserted := turn.inserts.foldl (fun accumulated row =>
    let emitted := insertMessage accumulated.1 turn row
    (emitted.1, accumulated.2 ++ emitted.2)) (observed, [])
  change CreationCovered timestamps (if opening.1.processLost then opening.1 else inserted.1).queued
  split
  · exact reopened
  · exact foldl_insertMessage_creationCovered turn turn.inserts (observed, []) ready incoming

end Runner
