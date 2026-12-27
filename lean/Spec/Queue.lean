import Spec.Storage
import Spec.Messaging

open Storage (MessageRow)

namespace Messaging

def queuedFor (recipient : Int) (row : MessageRow) : Bool :=
  row.recipient == recipient && row.status == "queued"

def sqlOrder (a b : MessageRow) : Prop :=
  a.createdAt < b.createdAt ∨ (a.createdAt = b.createdAt ∧ a.id ≤ b.id)

theorem sqlOrder_binary (a b : MessageRow) : sqlOrder a b ↔
    a.createdAt.toByteArray < b.createdAt.toByteArray ∨ (a.createdAt = b.createdAt ∧ a.id ≤ b.id) :=
  Iff.rfl

instance (a b : MessageRow) : Decidable (sqlOrder a b) := by
  unfold sqlOrder
  infer_instance

def sqlQueue (recipient : Int) (rows : List MessageRow) : List MessageRow :=
  rows.filter (queuedFor recipient)

def sqlHead (recipient : Int) (rows : List MessageRow) : Option MessageRow :=
  let queued := sqlQueue recipient rows
  match queued.find? (fun row => 0 < row.previewTotal) with
  | some reserved => some reserved
  | none => (queued.mergeSort (fun a b => decide (sqlOrder a b))).head?

def select (recipient : Int) (rows : List MessageRow) : Option Int :=
  (sqlHead recipient rows).map (·.id)

def SqlSelection (recipient : Int) (rows : List MessageRow) : Option MessageRow → Prop
  | none => sqlQueue recipient rows = []
  | some row => row ∈ sqlQueue recipient rows ∧
      (0 < row.previewTotal ∨
        ((∀ other ∈ sqlQueue recipient rows, other.previewTotal ≤ 0) ∧
          ∀ other ∈ sqlQueue recipient rows, sqlOrder row other))

private theorem sqlOrderRefl (row : MessageRow) : sqlOrder row row :=
  Or.inr ⟨rfl, Int.le_refl _⟩

private theorem sqlOrderTotal (a b : MessageRow) : sqlOrder a b ∨ sqlOrder b a := by
  rcases Std.lt_trichotomy a.createdAt b.createdAt with h | h | h
  · exact Or.inl (Or.inl h)
  · rcases Int.le_total a.id b.id with h' | h'
    · exact Or.inl (Or.inr ⟨h, h'⟩)
    · exact Or.inr (Or.inr ⟨h.symm, h'⟩)
  · exact Or.inr (Or.inl h)

private theorem sqlOrderTrans {a b c : MessageRow} :
    sqlOrder a b → sqlOrder b c → sqlOrder a c := by
  rintro (ab | ⟨ab, ids₁⟩) (bc | ⟨bc, ids₂⟩)
  · exact Or.inl (Std.lt_trans ab bc)
  · exact Or.inl (bc ▸ ab)
  · exact Or.inl (ab.symm ▸ bc)
  · exact Or.inr ⟨ab.trans bc, Int.le_trans ids₁ ids₂⟩

theorem sqlHead_agrees (recipient : Int) (rows : List MessageRow) :
    SqlSelection recipient rows (sqlHead recipient rows) := by
  unfold sqlHead
  generalize hq : sqlQueue recipient rows = queued
  dsimp only
  cases found : queued.find? (fun row => decide (0 < row.previewTotal)) with
  | some row =>
    change row ∈ sqlQueue recipient rows ∧ _
    rw [hq]
    have positive := List.find?_some (p := fun r : MessageRow => decide (0 < r.previewTotal)) found
    exact ⟨List.mem_of_find?_eq_some found, Or.inl (of_decide_eq_true positive)⟩
  | none =>
    have noReservation : ∀ row ∈ queued, row.previewTotal ≤ 0 := by
      intro row member
      have absent := List.find?_eq_none.mp found row member
      simpa using absent
    let le := fun a b : MessageRow => decide (sqlOrder a b)
    have sorted : (queued.mergeSort le).Pairwise (fun a b => le a b = true) :=
      List.pairwise_mergeSort
        (le := le)
        (fun _ _ _ ab bc => decide_eq_true (sqlOrderTrans (of_decide_eq_true ab) (of_decide_eq_true bc)))
        (fun a b => by simpa only [le, Bool.or_eq_true, decide_eq_true_eq] using sqlOrderTotal a b) queued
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
      · exact sqlOrderRefl _
      · rw [merged, List.pairwise_cons] at sorted
        exact of_decide_eq_true (sorted.1 other hm)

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
    (selected : (sqlQueue recipient rows).find? (fun row => decide (0 < row.previewTotal)) = some reserved) :
    select recipient (rows ++ [inserted]) = some reserved.id := by
  have head : (sqlQueue recipient (rows ++ [inserted])).find? (fun row => decide (0 < row.previewTotal)) = some reserved := by
    simp only [sqlQueue, List.filter_append] at selected ⊢
    rw [List.find?_append, selected]
    rfl
  simp [select, sqlHead, head]

attribute [spec_entry] select sqlOrder sqlOrder_binary SqlSelection sqlHead_agrees select_none_iff
  select_preserves_reserved_on_insert

end Messaging

namespace Queue

structure Reservation where
  recipient : Int
  id : Int
  total : Int
  written : Int
  reservedAt : String
  deriving DecidableEq, Repr

structure Attempt where
  reservation : Reservation
  attemptedAt : String
  deriving DecidableEq, Repr

inductive Error where
  | invalidProgress (reservation : Reservation)
  | changed (id : Int)
  | missingReservationTime (id : Int)
  deriving DecidableEq, Repr

def Error.message : Error → String
  | .invalidProgress r => s!"invalid preview progress {r.written} of {r.total} for message {r.id}"
  | .changed id => s!"queued message {id} changed during preview reservation"
  | .missingReservationTime id => s!"queued message {id} has no preview reservation timestamp"

def checkProgress (reservation : Reservation) (zeroRequired : Bool) : Except Error Unit :=
  if reservation.written < 0 || reservation.written ≥ reservation.total ||
      (zeroRequired && reservation.written != 0) then
    .error (.invalidProgress reservation)
  else .ok ()

def matchesReservation (reservation : Reservation) (row : MessageRow) : Bool :=
  row.id == reservation.id && row.recipient == reservation.recipient &&
    row.previewTotal == reservation.total && row.previewWritten == reservation.written &&
    row.previewReservedAt == some reservation.reservedAt

def expected (rows : List MessageRow) (reservation : Reservation) : Except Error MessageRow := do
  let some row := Messaging.sqlHead reservation.recipient rows | throw (.changed reservation.id)
  if matchesReservation reservation row then pure row else throw (.changed reservation.id)

def validate (rows : List MessageRow) (reservation : Reservation) : Except Error Unit := do
  checkProgress reservation false
  let _ ← expected rows reservation

def replace (rows : List MessageRow) (row : MessageRow) : List MessageRow :=
  rows.map fun old => if old.id == row.id then row else old

def clear (row : MessageRow) : MessageRow :=
  { row with previewTotal := 0, previewWritten := 0, previewReservedAt := none }

def settle (row : MessageRow) (status : Storage.Status) (timestamp : String) : MessageRow :=
  { clear row with status := status.asText, statusTimestamp := timestamp }

def reserve (rows : List MessageRow) (reservation : Reservation) : Except Error (List MessageRow) := do
  checkProgress reservation true
  let some row := Messaging.sqlHead reservation.recipient rows | throw (.changed reservation.id)
  if row.id != reservation.id || row.previewTotal != 0 || row.previewWritten != 0 then
    throw (.changed reservation.id)
  return replace rows { row with previewTotal := reservation.total, previewReservedAt := some reservation.reservedAt }

def release (rows : List MessageRow) (reservation : Reservation) : Except Error (List MessageRow) := do
  checkProgress reservation true
  let row ← expected rows reservation
  return replace rows (clear row)

def complete (rows : List MessageRow) (reservation : Reservation) (completedAt : String) : Except Error (List MessageRow) := do
  checkProgress reservation false
  let row ← expected rows reservation
  let next := reservation.written + 1
  let updated := if next == reservation.total then settle row .sent completedAt else
    { row with previewWritten := next }
  return replace rows updated

def uncertain (rows : List MessageRow) (reservation : Reservation) (attemptedAt : String) : Except Error (List MessageRow) := do
  checkProgress reservation false
  let row ← expected rows reservation
  return replace rows (settle row .uncertain attemptedAt)

def retire (rows : List MessageRow) (recipient : Int) (attempt : Option Attempt) :
    Except Error (List MessageRow × Option Int) :=
  match rows.find? (fun row => Messaging.queuedFor recipient row && 0 < row.previewTotal) with
  | none => pure (rows, none)
  | some row => do
    let some reservedAt := row.previewReservedAt | throw (.missingReservationTime row.id)
    let timestamp := ((attempt.filter (fun a => matchesReservation a.reservation row)).map (·.attemptedAt)).getD reservedAt
    return (replace rows (settle row .uncertain timestamp), some row.id)

def timestampDomain (historyTimestamps : List String) : List String :=
  historyTimestamps.eraseDups.mergeSort (fun a b => decide (a ≤ b))

def rank (historyTimestamps : List String) (shift : Int) (timestamp : String) : Int :=
  Int.ofNat ((timestampDomain historyTimestamps).idxOf timestamp) + shift

private theorem rank_monotone {history : List String} {a b : String} (shift : Int)
    (ha : a ∈ history) (hb : b ∈ history) (less : a < b) : rank history shift a < rank history shift b := by
  let domain := timestampDomain history
  have ha' : a ∈ domain := by simpa [domain, timestampDomain] using ha
  have hb' : b ∈ domain := by simpa [domain, timestampDomain] using hb
  have sorted : domain.Pairwise (· ≤ ·) := by
    unfold domain timestampDomain
    simpa using List.pairwise_mergeSort
      (le := fun a b : String => decide (a ≤ b))
      (fun _ _ _ ab bc => decide_eq_true (Std.le_trans (of_decide_eq_true ab) (of_decide_eq_true bc)))
      (fun a b => by simpa only [Bool.or_eq_true, decide_eq_true_eq] using (Std.le_total (a := a) (b := b)))
      history.eraseDups
  have aIndex := List.idxOf_lt_length_of_mem ha'
  have bIndex := List.idxOf_lt_length_of_mem hb'
  have order : domain.idxOf a < domain.idxOf b := by
    by_cases notLess : domain.idxOf a < domain.idxOf b
    · exact notLess
    have notLess : domain.idxOf b ≤ domain.idxOf a := by omega
    rcases Nat.eq_or_lt_of_le notLess with eq | gt
    · have equalValues : a = b := by
        have same := congrArg (fun i => domain[i]?) eq
        simpa [List.getElem?_eq_getElem, aIndex, bIndex, List.getElem_idxOf, eq_comm] using same
      exact False.elim ((Std.ne_of_lt less) equalValues)
    · have le := sorted.rel_getElem_of_lt bIndex aIndex gt
      rw [List.getElem_idxOf, List.getElem_idxOf] at le
      exact False.elim ((Std.not_lt_of_ge le) less)
  unfold rank
  change (Int.ofNat (domain.idxOf a)) + shift < (Int.ofNat (domain.idxOf b)) + shift
  exact Int.add_lt_add_right (Int.ofNat_lt.mpr order) _

theorem rank_comparison {history : List String} {a b : String} (shift : Int)
    (ha : a ∈ history) (hb : b ∈ history) :
    (rank history shift a < rank history shift b ↔ a < b) ∧
    (rank history shift a = rank history shift b ↔ a = b) := by
  refine ⟨⟨?_, rank_monotone shift ha hb⟩, ⟨?_, by rintro rfl; rfl⟩⟩
  · intro ordered
    rcases Std.lt_trichotomy a b with less | rfl | greater
    · exact less
    · omega
    · have opposite := rank_monotone shift hb ha greater
      omega

  · intro equal
    rcases Std.lt_trichotomy a b with less | rfl | greater
    · have ordered := rank_monotone shift ha hb less
      omega
    · rfl
    · have opposite := rank_monotone shift hb ha greater
      omega

theorem rank_prefix_stable {history : List String} (shift : Int) (timestamp : String)
    {before after : MessageRow} (old : before.createdAt = timestamp) (new : after.createdAt = timestamp) :
    rank history shift before.createdAt = rank history shift after.createdAt := by rw [old, new]

def rankedReservation (reservationTime : String → Int) (row : MessageRow) : Option Messaging.Reservation :=
  if 0 < row.previewTotal then
    row.previewReservedAt.map (fun t => ⟨row.previewTotal.toNat, row.previewWritten.toNat, reservationTime t⟩)
  else none

def Reservation.plan (r : Reservation) (owner : Nat) (reservationTime : String → Int) : Messaging.Plan :=
  ⟨r.recipient.toNat, owner, r.id.toNat, ⟨r.total.toNat, r.written.toNat, reservationTime r.reservedAt⟩⟩

def rankedRow (history : List String) (shift : Int) (clock : String → Int) (row : MessageRow) :
    Option Messaging.Row := do
  let status ← (Storage.status row.status).toOption
  let status := match status with
    | .queued => Messaging.Status.queued
    | .sent => .sent
    | .uncertain => .uncertain
  return ⟨rank history shift row.createdAt, status, rankedReservation clock row⟩

def rankedRows (historyTimestamps : List String) (shift : Int) (reservationTime : String → Int)
    (recipient : Int) (rows : List MessageRow) : Messaging.Rows :=
  fun id => do
    let row ← rows.find? (fun row => row.recipient == recipient && row.id == (id : Int))
    rankedRow historyTimestamps shift reservationTime row

structure Snapshot (rows : List MessageRow) (recipient : Int) : Prop where
  uniqueId : ∀ a ∈ rows, ∀ b ∈ rows, a.id = b.id → a = b
  generated : ∀ row ∈ Messaging.sqlQueue recipient rows, 0 < row.id
  reservedAt : ∀ row ∈ Messaging.sqlQueue recipient rows, 0 < row.previewTotal → row.previewReservedAt.isSome
  uniqueReservation : ∀ a ∈ Messaging.sqlQueue recipient rows, ∀ b ∈ Messaging.sqlQueue recipient rows,
    0 < a.previewTotal → 0 < b.previewTotal → a = b

theorem ranked_queued {history : List String} {shift : Int} {clock : String → Int}
    {rows : List MessageRow} {recipient : Int} {id : Nat} {t : Int} {r : Option Messaging.Reservation} :
    rankedRows history shift clock recipient rows id = some ⟨t, .queued, r⟩ →
      ∃ row ∈ Messaging.sqlQueue recipient rows, row.id = (id : Int) ∧
        t = rank history shift row.createdAt ∧ r = rankedReservation clock row := by
  intro found
  unfold rankedRows at found
  cases h : rows.find? (fun row => row.recipient == recipient && row.id == (id : Int)) with
  | none => rw [h] at found; contradiction
  | some row =>
    rw [h] at found
    have inRows := List.mem_of_find?_eq_some h
    have identity : row.recipient = recipient ∧ row.id = (id : Int) := by
      simpa using List.find?_some h
    by_cases queued : row.status = "queued"
    · have fields : rank history shift row.createdAt = t ∧ rankedReservation clock row = r := by
        simpa [queued, Storage.status, Except.toOption, rankedRow] using found
      exact ⟨row, by simp [Messaging.sqlQueue, Messaging.queuedFor, inRows, identity.1, queued],
        identity.2, fields.1.symm, fields.2.symm⟩
    · by_cases sent : row.status = "sent"
      · simp [sent, Storage.status, Except.toOption, rankedRow] at found
      · by_cases uncertain : row.status = "uncertain"
        · simp [uncertain, Storage.status, Except.toOption, rankedRow] at found
        · simp [queued, sent, uncertain, Storage.status, Except.toOption, rankedRow] at found

theorem queued_ranked {history : List String} {shift : Int} {clock : String → Int}
    {rows : List MessageRow} {recipient : Int} {row : MessageRow} (snapshot : Snapshot rows recipient)
    (member : row ∈ Messaging.sqlQueue recipient rows) :
    rankedRows history shift clock recipient rows row.id.toNat =
      some ⟨rank history shift row.createdAt, .queued, rankedReservation clock row⟩ := by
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
  unfold rankedRows
  rw [idCast, selected]
  simp [fields.2.2, Storage.status, Except.toOption, rankedRow]

theorem select_ranked {history : List String} (shift : Int) (clock : String → Int)
    {recipient : Int} {rows : List MessageRow} (snapshot : Snapshot rows recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue recipient rows, row.createdAt ∈ history) :
    Messaging.Select (rankedRows history shift clock recipient rows)
      ((Messaging.select recipient rows).map Int.toNat) := by
  have sql := Messaging.sqlHead_agrees recipient rows
  unfold Messaging.select
  cases head : Messaging.sqlHead recipient rows with
  | none =>
    rw [head] at sql
    intro id time reservation found
    obtain ⟨row, member, _⟩ := ranked_queued found
    have empty : Messaging.sqlQueue recipient rows = [] := sql
    rw [empty] at member
    exact List.not_mem_nil member
  | some row =>
    rw [head] at sql
    obtain ⟨member, selected⟩ := sql
    refine ⟨rank history shift row.createdAt, rankedReservation clock row,
      queued_ranked snapshot member, ?_, ?_⟩
    · intro id reservation reserved
      obtain ⟨time, found⟩ := reserved
      obtain ⟨other, belongs, idMatches, _, isReserved⟩ := ranked_queued found
      have positive : 0 < other.previewTotal := by
        by_cases nonzero : 0 < other.previewTotal
        · exact nonzero
        · simp [rankedReservation, nonzero] at isReserved
      rcases selected with rowReserved | ⟨noReservation, _⟩
      · have equal := snapshot.uniqueReservation other belongs row member positive rowReserved
        rw [equal] at idMatches
        change id = row.id.toNat
        exact (congrArg Int.toNat idMatches).symm
      · have impossible := noReservation other belongs
        omega
    · intro noReservation id time reservation found
      obtain ⟨other, belongs, identity, timeMatches, _⟩ := ranked_queued found
      rcases selected with rowReserved | ⟨_, oldest⟩
      · have hasTime := snapshot.reservedAt row member rowReserved
        cases stamp : row.previewReservedAt <;> simp [rankedReservation, rowReserved, stamp] at hasTime noReservation
      · have rankOrder := rank_comparison shift (covered row member) (covered other belongs)
        rcases oldest other belongs with earlier | ⟨same, smaller⟩
        · exact Or.inl (timeMatches ▸ rankOrder.1.mpr earlier)
        · refine Or.inr ⟨timeMatches ▸ rankOrder.2.mpr same, ?_⟩
          change row.id.toNat ≤ id
          rw [identity] at smaller
          exact Int.toNat_le_toNat smaller

theorem select_ranked_iff {history : List String} (shift : Int) (clock : String → Int)
    {recipient : Int} {rows : List MessageRow} (snapshot : Snapshot rows recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue recipient rows, row.createdAt ∈ history) (candidate : Option Nat) :
    Messaging.Select (rankedRows history shift clock recipient rows) candidate ↔
      candidate = (Messaging.select recipient rows).map Int.toNat :=
  ⟨fun proof => Messaging.selection_unique proof (select_ranked shift clock snapshot covered),
    fun equal => equal ▸ select_ranked shift clock snapshot covered⟩

theorem equal_progress_rejected (rows : List MessageRow) (reservation : Reservation)
    (boundary : reservation.written = reservation.total) :
    validate rows reservation = .error (.invalidProgress reservation) := by
  simp only [validate, checkProgress, boundary, Int.le_refl, decide_true, Bool.or_true]
  rfl


attribute [spec_entry] validate reserve release complete uncertain retire timestampDomain rank rankedRows
  rank_comparison rank_prefix_stable Snapshot select_ranked select_ranked_iff equal_progress_rejected
  Reservation.plan

#print axioms rank_comparison
#print axioms select_ranked
#print axioms select_ranked_iff

end Queue

attribute [guide_entry] Messaging.sqlHead_agrees Queue.complete Queue.retire
