import Spec.Storage
import Spec.Messaging

open Storage (MessageRow)

namespace Messaging

def queuedFor (recipient : Int) (row : MessageRow) : Bool :=
  row.recipient == recipient && row.status == "queued"

def sqlOrder (a b : MessageRow) : Prop :=
  a.id ≤ b.id

instance (a b : MessageRow) : Decidable (sqlOrder a b) := by
  unfold sqlOrder
  infer_instance

def sqlQueue (recipient : Int) (rows : List MessageRow) : List MessageRow :=
  rows.filter (queuedFor recipient)

def sqlHead (recipient : Int) (rows : List MessageRow) : Option MessageRow :=
  let queued := sqlQueue recipient rows
  match queued.find? (fun row => row.previewReservedAt.isSome) with
  | some reserved => some reserved
  | none => (queued.mergeSort (fun a b => decide (sqlOrder a b))).head?

def select (recipient : Int) (rows : List MessageRow) : Option Int :=
  (sqlHead recipient rows).map (·.id)

def SqlSelection (recipient : Int) (rows : List MessageRow) : Option MessageRow → Prop
  | none => sqlQueue recipient rows = []
  | some row => row ∈ sqlQueue recipient rows ∧
      (row.previewReservedAt.isSome ∨
        ((∀ other ∈ sqlQueue recipient rows, other.previewReservedAt = none) ∧
          ∀ other ∈ sqlQueue recipient rows, row.id ≤ other.id))

theorem sqlHead_agrees (recipient : Int) (rows : List MessageRow) :
    SqlSelection recipient rows (sqlHead recipient rows) := by
  unfold sqlHead
  generalize hq : sqlQueue recipient rows = queued
  dsimp only
  cases found : queued.find? (fun row => row.previewReservedAt.isSome) with
  | some row =>
    change row ∈ sqlQueue recipient rows ∧ _
    rw [hq]
    have positive := List.find?_some (p := fun r : MessageRow => r.previewReservedAt.isSome) found
    exact ⟨List.mem_of_find?_eq_some found, Or.inl positive⟩
  | none =>
    have noReservation : ∀ row ∈ queued, row.previewReservedAt = none := by
      intro row member
      have absent := List.find?_eq_none.mp found row member
      simpa using absent
    let le := fun a b : MessageRow => decide (sqlOrder a b)
    have sorted : (queued.mergeSort le).Pairwise (fun a b => le a b = true) :=
      List.pairwise_mergeSort
        (le := le)
        (fun _ _ _ ab bc => decide_eq_true (Int.le_trans (of_decide_eq_true ab) (of_decide_eq_true bc)))
        (fun a b => by
          change (decide (a.id ≤ b.id) || decide (b.id ≤ a.id)) = true
          rcases Int.le_total a.id b.id with order | order <;> simp [order]) queued
    change SqlSelection recipient rows ((queued.mergeSort le).head?)
    cases merged : queued.mergeSort le with
    | nil =>
      change sqlQueue recipient rows = []
      rw [hq]
      have lengths := List.length_mergeSort (l := queued) (le := le)
      rw [merged] at lengths
      simpa [eq_comm] using lengths
    | cons row rest =>
      change row ∈ sqlQueue recipient rows ∧ _
      rw [hq]
      refine ⟨List.mem_mergeSort.mp (merged.symm ▸ List.mem_cons_self), Or.inr ⟨noReservation, ?_⟩⟩
      intro other member
      have hm := (List.mem_mergeSort (le := le)).mpr member
      rw [merged, List.mem_cons] at hm
      rcases hm with rfl | hm
      · exact Int.le_refl _
      · rw [merged, List.pairwise_cons] at sorted
        exact (of_decide_eq_true (sorted.1 other hm) : sqlOrder row other)

theorem select_none_iff (recipient : Int) (rows : List MessageRow) :
    select recipient rows = none ↔ sqlQueue recipient rows = [] := by
  have spec := sqlHead_agrees recipient rows
  unfold select
  cases head : sqlHead recipient rows with
  | none => simp [head, SqlSelection] at spec ⊢; exact spec
  | some row =>
    rw [head] at spec
    have member := spec.1
    simp only [Option.map_some, reduceCtorEq, false_iff]
    intro empty
    rw [empty] at member
    exact List.not_mem_nil member

theorem select_preserves_reserved_on_insert {recipient : Int} {rows : List MessageRow} {reserved inserted : MessageRow}
    (selected : (sqlQueue recipient rows).find? (fun row => row.previewReservedAt.isSome) = some reserved) :
    select recipient (rows ++ [inserted]) = some reserved.id := by
  have head : (sqlQueue recipient (rows ++ [inserted])).find? (fun row => row.previewReservedAt.isSome) = some reserved := by
    simp only [sqlQueue, List.filter_append] at selected ⊢
    rw [List.find?_append, selected]
    rfl
  simp [select, sqlHead, head]

attribute [spec_entry] select sqlOrder SqlSelection sqlHead_agrees select_none_iff
  select_preserves_reserved_on_insert

end Messaging

namespace Queue

structure Reservation where
  recipient : Int
  id : Int
  reservedAt : String
  deriving DecidableEq, Repr

structure Attempt where
  reservation : Reservation
  attemptedAt : String
  deriving DecidableEq, Repr

inductive Error where
  | changed (id : Int)
  | missingReservationTime (id : Int)
  deriving DecidableEq, Repr

def Error.message : Error → String
  | .changed id => s!"queued message {id} changed during preview reservation"
  | .missingReservationTime id => s!"queued message {id} has no preview reservation timestamp"

def matchesReservation (reservation : Reservation) (row : MessageRow) : Bool :=
  row.id == reservation.id && row.recipient == reservation.recipient &&
    row.previewReservedAt == some reservation.reservedAt

def expected (rows : List MessageRow) (reservation : Reservation) : Except Error MessageRow := do
  let some row := Messaging.sqlHead reservation.recipient rows | throw (.changed reservation.id)
  if matchesReservation reservation row then pure row else throw (.changed reservation.id)

def validate (rows : List MessageRow) (reservation : Reservation) : Except Error Unit := do
  let _ ← expected rows reservation

def replace (rows : List MessageRow) (row : MessageRow) : List MessageRow :=
  rows.map fun old => if old.id == row.id then row else old

def clear (row : MessageRow) : MessageRow :=
  { row with previewReservedAt := none }

def settle (row : MessageRow) (status : Storage.Status) (timestamp : String) : MessageRow :=
  { clear row with status := status.asText, statusTimestamp := timestamp }

def reserve (rows : List MessageRow) (reservation : Reservation) : Except Error (List MessageRow) := do
  let some row := Messaging.sqlHead reservation.recipient rows | throw (.changed reservation.id)
  if row.id != reservation.id || row.previewReservedAt.isSome then
    throw (.changed reservation.id)
  return replace rows { row with previewReservedAt := some reservation.reservedAt }

@[spec_entry] theorem reserve_result {rows after : List MessageRow} {r : Reservation}
    (committed : reserve rows r = .ok after) :
    ∃ row, Messaging.sqlHead r.recipient rows = some row ∧ row.id = r.id ∧
      row.previewReservedAt = none ∧
      after = replace rows { row with previewReservedAt := some r.reservedAt } := by
  cases chosen : Messaging.sqlHead r.recipient rows with
  | none => simp [reserve, chosen] at committed
  | some row =>
    cases invalid : (row.id != r.id || row.previewReservedAt.isSome) with
    | true =>
      simp only [reserve, chosen, invalid, ite_true] at committed
      nomatch committed
    | false =>
      have fields : row.id = r.id ∧ row.previewReservedAt = none := by simpa using invalid
      simp only [reserve, chosen, invalid, Bool.false_eq_true, ite_false] at committed
      change Except.ok (replace rows { row with previewReservedAt := some r.reservedAt }) =
        Except.ok after at committed
      exact ⟨row, rfl, fields.1, fields.2, (Except.ok.inj committed).symm⟩

def release (rows : List MessageRow) (reservation : Reservation) : Except Error (List MessageRow) := do
  let row ← expected rows reservation
  return replace rows (clear row)

def complete (rows : List MessageRow) (reservation : Reservation) (completedAt : String) : Except Error (List MessageRow) := do
  let row ← expected rows reservation
  return replace rows (settle row .sent completedAt)

def uncertain (rows : List MessageRow) (reservation : Reservation) (attemptedAt : String) : Except Error (List MessageRow) := do
  let row ← expected rows reservation
  return replace rows (settle row .uncertain attemptedAt)

def retire (rows : List MessageRow) (recipient : Int) (attempt : Option Attempt) :
    Except Error (List MessageRow × Option Int) :=
  match rows.find? (fun row => Messaging.queuedFor recipient row && row.previewReservedAt.isSome) with
  | none => pure (rows, none)
  | some row => do
    let some reservedAt := row.previewReservedAt | throw (.missingReservationTime row.id)
    let timestamp := ((attempt.filter (fun a => matchesReservation a.reservation row)).map (·.attemptedAt)).getD reservedAt
    return (replace rows (settle row .uncertain timestamp), some row.id)

def projectedReservation (row : MessageRow) : Option Messaging.Reservation :=
  row.previewReservedAt.map (fun t => ⟨t⟩)

def Reservation.plan (r : Reservation) (owner : Nat) : Messaging.Plan :=
  ⟨r.recipient.toNat, owner, r.id.toNat, ⟨r.reservedAt⟩⟩

def projectedRow (row : MessageRow) :
    Option Messaging.Row := do
  let status ← (Storage.status row.status).toOption
  let status := match status with
    | .queued => Messaging.Status.queued
    | .sent => .sent
    | .uncertain => .uncertain
  return ⟨row.createdAt, status, projectedReservation row⟩

def projectedRows (recipient : Int) (rows : List MessageRow) : Messaging.Rows :=
  fun id => do
    let row ← rows.find? (fun row => row.recipient == recipient && row.id == (id : Int))
    projectedRow row

structure Snapshot (rows : List MessageRow) (recipient : Int) : Prop where
  uniqueId : ∀ a ∈ rows, ∀ b ∈ rows, a.id = b.id → a = b
  generated : ∀ row ∈ Messaging.sqlQueue recipient rows, 0 < row.id
  reservedQueued : ∀ row ∈ rows, row.previewReservedAt.isSome → row.status = "queued"
  uniqueReservation : ∀ a ∈ Messaging.sqlQueue recipient rows, ∀ b ∈ Messaging.sqlQueue recipient rows,
    a.previewReservedAt.isSome → b.previewReservedAt.isSome → a = b

theorem projected_queued
    {rows : List MessageRow} {recipient : Int} {id : Nat} {t : String} {r : Option Messaging.Reservation} :
    projectedRows recipient rows id = some ⟨t, .queued, r⟩ →
      ∃ row ∈ Messaging.sqlQueue recipient rows, row.id = (id : Int) ∧
        t = row.createdAt ∧ r = projectedReservation row := by
  intro found
  unfold projectedRows at found
  cases h : rows.find? (fun row => row.recipient == recipient && row.id == (id : Int)) with
  | none => rw [h] at found; contradiction
  | some row =>
    rw [h] at found
    have inRows := List.mem_of_find?_eq_some h
    have identity : row.recipient = recipient ∧ row.id = (id : Int) := by
      simpa using List.find?_some h
    by_cases queued : row.status = "queued"
    · have fields : row.createdAt = t ∧ projectedReservation row = r := by
        simpa [queued, Storage.status, Except.toOption, projectedRow] using found
      exact ⟨row, by simp [Messaging.sqlQueue, Messaging.queuedFor, inRows, identity.1, queued],
        identity.2, fields.1.symm, fields.2.symm⟩
    · by_cases sent : row.status = "sent"
      · simp [sent, Storage.status, Except.toOption, projectedRow] at found
      · by_cases uncertain : row.status = "uncertain"
        · simp [uncertain, Storage.status, Except.toOption, projectedRow] at found
        · simp [queued, sent, uncertain, Storage.status, Except.toOption, projectedRow] at found

theorem queued_projected
    {rows : List MessageRow} {recipient : Int} {row : MessageRow} (snapshot : Snapshot rows recipient)
    (member : row ∈ Messaging.sqlQueue recipient rows) :
    projectedRows recipient rows row.id.toNat =
      some ⟨row.createdAt, .queued, projectedReservation row⟩ := by
  have fields : row ∈ rows ∧ row.recipient = recipient ∧ row.status = "queued" := by
    simpa [Messaging.sqlQueue, Messaging.queuedFor] using member
  have idCast := Int.toNat_of_nonneg (Int.le_of_lt (snapshot.generated row member))
  have selected : rows.find? (fun other => other.recipient == recipient && other.id == row.id) = some row := by
    cases found : rows.find? (fun other => other.recipient == recipient && other.id == row.id) with
    | none =>
      have impossible := List.find?_eq_none.mp found row fields.1
      simp [fields.2.1] at impossible
    | some other =>
      have matching : other.recipient = recipient ∧ other.id = row.id := by
        simpa using List.find?_some found
      exact congrArg some (snapshot.uniqueId other (List.mem_of_find?_eq_some found) row fields.1 matching.2)
  unfold projectedRows
  rw [idCast, selected]
  simp [fields.2.2, Storage.status, Except.toOption, projectedRow]

theorem select_projected {recipient : Int} {rows : List MessageRow} (snapshot : Snapshot rows recipient) :
    Messaging.Select (projectedRows recipient rows)
      ((Messaging.select recipient rows).map Int.toNat) := by
  have sql := Messaging.sqlHead_agrees recipient rows
  unfold Messaging.select
  cases head : Messaging.sqlHead recipient rows with
  | none =>
    rw [head] at sql
    intro id time reservation found
    obtain ⟨row, member, _⟩ := projected_queued found
    have empty : Messaging.sqlQueue recipient rows = [] := sql
    rw [empty] at member
    exact List.not_mem_nil member
  | some row =>
    rw [head] at sql
    obtain ⟨member, selected⟩ := sql
    refine ⟨row.createdAt, projectedReservation row,
      queued_projected snapshot member, ?_, ?_⟩
    · intro id reservation reserved
      obtain ⟨time, found⟩ := reserved
      obtain ⟨other, belongs, idMatches, _, isReserved⟩ := projected_queued found
      have positive : other.previewReservedAt.isSome := by
        cases stamp : other.previewReservedAt with
        | none => simp [projectedReservation, stamp] at isReserved
        | some _ => rfl
      rcases selected with rowReserved | ⟨noReservation, _⟩
      · have equal := snapshot.uniqueReservation other belongs row member positive rowReserved
        rw [equal] at idMatches
        change id = row.id.toNat
        exact (congrArg Int.toNat idMatches).symm
      · have impossible := noReservation other belongs
        simp [impossible] at positive
    · intro noReservation id time reservation found
      obtain ⟨other, belongs, identity, _, _⟩ := projected_queued found
      rcases selected with rowReserved | ⟨_, leastId⟩
      · cases stamp : row.previewReservedAt with
        | none => simp [stamp] at rowReserved
        | some time => simp [projectedReservation, stamp] at noReservation
      · have smaller : row.id ≤ other.id := leastId other belongs
        rw [identity] at smaller
        exact Int.toNat_le_toNat smaller

theorem select_projected_iff {recipient : Int} {rows : List MessageRow} (snapshot : Snapshot rows recipient) (candidate : Option Nat) :
    Messaging.Select (projectedRows recipient rows) candidate ↔
      candidate = (Messaging.select recipient rows).map Int.toNat :=
  ⟨fun proof => Messaging.selection_unique proof (select_projected snapshot),
    fun equal => equal ▸ select_projected snapshot⟩

attribute [spec_entry] validate reserve release complete uncertain retire projectedRows
  Snapshot select_projected select_projected_iff
  Reservation.plan

#print axioms select_projected
#print axioms select_projected_iff

end Queue

attribute [guide_entry] Messaging.sqlHead_agrees Queue.complete Queue.retire
