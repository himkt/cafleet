import Spec.Runner.Message.PassiveService
import Spec.Runner.Message.Foreign

namespace Runner

open Storage (MessageRow)

private def passiveEvent (projection : MessageProjection) (row : MessageRow) : Messaging.Event :=
  .insert row.id.toNat (Queue.rank projection.creationTimestamps projection.creationShift row.createdAt)
    .confirmed

private def passiveView (projection : MessageProjection) (rows : List MessageRow) :=
  MessageView.ofRows projection.creationTimestamps projection.creationShift
    projection.reservationTime projection.key rows (.idle 0)

private theorem passive_view (projection : MessageProjection) (state : State)
    (database : projection.key.database = state.scenario.owner.database)
    (safe : Passive projection.key.recipient state) :
    projection.view state = passiveView projection (passiveRows projection.key.recipient state.messages) := by
  rw [← safe.rows, projection.view_local state database, ite_eq_right (Ne.symm safe.active)]
  simp only [passiveView, MessageView.ofRows, Queue.ranked_filter]

private theorem passive_events (projection : MessageProjection) (state : State)
    (database : projection.key.database = state.scenario.owner.database)
    (safe : Passive projection.key.recipient state) (entries : List MessageMicrostep)
    (keys : ∀ entry ∈ entries, (⟨entry.owner.database, entry.recipient⟩ : RecipientKey) = state.recipientKey) :
    entries.reverse.filterMap projection.eventsAt =
      (passiveRows projection.key.recipient entries).reverse.map (passiveEvent projection) := by
  have single (entry : MessageMicrostep) (present : entry ∈ entries) :
      projection.eventsAt entry = (passiveInsert projection.key.recipient entry.action).map
        (passiveEvent projection) := by
    have db : entry.owner.database = projection.key.database :=
      (congrArg RecipientKey.database (keys entry present)).trans database.symm
    have different : entry.recipient ≠ projection.key.recipient := by
      have same : entry.recipient = state.scenario.recipient := congrArg RecipientKey.recipient (keys entry present)
      exact fun eq => safe.active (same.symm.trans eq)
    cases action : entry.action <;> simp [MessageProjection.eventsAt, passiveInsert, action, db,
      different, guard, passiveEvent]
    next row =>
      by_cases own : row.recipient = projection.key.recipient <;> simp [own]
  rw [List.filterMap_reverse, List.map_reverse]
  apply congrArg List.reverse
  unfold passiveRows
  clear keys
  induction entries with
  | nil => rfl
  | cons head tail ih =>
    rw [List.filterMap_cons, single head List.mem_cons_self, List.filterMap_cons]
    have rest := ih (fun entry member => single entry (List.mem_cons_of_mem head member))
    cases passiveInsert projection.key.recipient head.action <;> simp [rest]

private theorem removeLast {rows : List MessageRow} {row : MessageRow} {recipient : Int}
    (valid : ValidInsertions recipient (rows ++ [row])) :
    ValidInsertions recipient rows ∧ row.recipient = recipient ∧ 0 < row.id ∧
      (∀ previous ∈ rows, previous.id ≠ row.id) ∧ row.status = "queued" ∧ row.previewReservedAt = none := by
  generalize equal : rows ++ [row] = allRows at valid
  cases valid with
  | empty => simp at equal
  | @snoc earlier last prior own positive fresh queued unused =>
    have lengths := congrArg List.length equal
    simp at lengths
    obtain ⟨rfl, lastEqual⟩ := List.append_inj equal lengths
    simp only [List.cons.injEq] at lastEqual
    cases lastEqual.1
    exact ⟨prior, own, positive, fresh, queued, unused⟩

private theorem passive_segment (projection : MessageProjection) (writes : List WriteRecord)
    (rows newest : List MessageRow)
    (valid : ValidInsertions projection.key.recipient (rows ++ newest.reverse)) :
    MessageSegment projection.key (passiveView projection rows) writes
      (newest.map (passiveEvent projection)) (passiveView projection (rows ++ newest.reverse)) writes := by
  induction newest with
  | nil =>
    simp only [List.reverse_nil, List.append_nil, List.map_nil]
    exact .empty
  | cons row tail ih =>
    rw [List.reverse_cons, ← List.append_assoc] at valid ⊢
    obtain ⟨earlier, own, positive, fresh, queued, unused⟩ := removeLast valid
    exact (ih earlier).next (MessageMove.insert projection.key projection.creationTimestamps
      projection.creationShift projection.reservationTime _ row (.idle 0) writes own positive fresh queued unused)

theorem Reachable.inactive_advance (projection : MessageProjection)
    (history : Reachable turns effects before) (transition : step before turn emitted after)
    (database : projection.key.database = before.scenario.owner.database)
    (different : before.scenario.recipient ≠ projection.key.recipient) :
    projection.Advance before after := by
  have next := Reachable.extend history transition
  have same := step_recipientKey transition
  have db : projection.key.database = after.scenario.owner.database :=
    database.trans (congrArg RecipientKey.database same).symm
  have other : after.scenario.recipient ≠ projection.key.recipient :=
    fun eq => different ((congrArg RecipientKey.recipient same).symm.trans eq)
  have old := history.passive different
  have current := next.passive other
  obtain ⟨entries, records, appended, written⟩ :=
    (Frame.evaluate_factor (Frame.reachableNonordinary history) transition).1
  have events := passive_events projection after db current entries (by
    intro entry member
    apply next.message_keys_local
    rw [appended]
    exact List.mem_append_right _ member)
  have rows : passiveRows projection.key.recipient after.messages =
      passiveRows projection.key.recipient before.messages ++ passiveRows projection.key.recipient entries := by
    rw [appended, passiveRows, List.filterMap_append]
    rfl
  refine ⟨_, (projection.events_append _ _ _ appended).trans (congrArg (· ++ projection.events before) events), ?_⟩
  have first := passive_segment projection before.writes (passiveRows projection.key.recipient before.messages)
    (passiveRows projection.key.recipient entries).reverse (by rw [List.reverse_reverse, ← rows]; exact current.valid)
  rw [List.reverse_reverse, ← rows, ← passive_view projection after db current,
    ← passive_view projection before database old] at first
  have rest := MessageSegment.foreignRecords projection.key (projection.view after) before.writes records (by
    intro record member notificationDestination target
    have sameKey := next.message_writes_recipient record (by rw [written]; exact List.mem_append_right _ member)
      notificationDestination target
    intro equal
    exact other (congrArg RecipientKey.recipient (sameKey.symm.trans equal)))
  rw [written]
  exact first.concat rest

attribute [spec_entry] Reachable.inactive_advance
#print axioms Reachable.inactive_advance

end Runner
