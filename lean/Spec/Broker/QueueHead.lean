import Spec.Broker

namespace Storage

inductive QueueCreation where
  | text (bytes : ByteArray)
  | blob (bytes : ByteArray)

def QueueCreation.bytes : QueueCreation → ByteArray
  | .text bytes | .blob bytes => bytes

def QueueCreation.storageOrder : QueueCreation → Nat
  | .text _ => 0
  | .blob _ => 1

structure QueueHeadRow where
  id : Int
  recipient : Int
  createdAt : QueueCreation
  status : String
  previewTotal : Int

def QueueHeadRow.ofMessageRow (row : MessageRow) : QueueHeadRow :=
  ⟨row.id, row.recipient, .text row.createdAt.toByteArray, row.status, row.previewTotal⟩

end Storage

namespace Messaging

open Storage (MessageRow QueueHeadRow)

def sqlRawOrder (a b : QueueHeadRow) : Prop :=
  a.createdAt.storageOrder < b.createdAt.storageOrder ∨
    (a.createdAt.storageOrder = b.createdAt.storageOrder ∧
      (a.createdAt.bytes < b.createdAt.bytes ∨ (a.createdAt.bytes = b.createdAt.bytes ∧ a.id ≤ b.id)))

instance (a b : QueueHeadRow) : Decidable (sqlRawOrder a b) := by
  unfold sqlRawOrder
  infer_instance

private def rawQueuedFor (recipient : Int) (row : QueueHeadRow) : Bool :=
  row.recipient == recipient && row.status == "queued"

def selectRaw (recipient : Int) (rows : List QueueHeadRow) : Option Int :=
  let queued := rows.filter (rawQueuedFor recipient)
  match queued.find? (fun row => 0 < row.previewTotal) with
  | some reserved => some reserved.id
  | none => (queued.mergeSort fun a b => decide (sqlRawOrder a b)).head?.map (·.id)

theorem sqlRawOrder_typed (a b : MessageRow) :
    sqlRawOrder (QueueHeadRow.ofMessageRow a) (QueueHeadRow.ofMessageRow b) ↔ sqlOrder a b := by
  rw [sqlOrder_binary]
  simp [sqlRawOrder, QueueHeadRow.ofMessageRow, Storage.QueueCreation.storageOrder, Storage.QueueCreation.bytes,
    String.toByteArray_inj]

theorem selectRaw_typed (recipient : Int) (rows : List MessageRow) :
    selectRaw recipient (rows.map QueueHeadRow.ofMessageRow) = select recipient rows := by
  have filtered : (rows.map QueueHeadRow.ofMessageRow).filter (rawQueuedFor recipient) =
      (sqlQueue recipient rows).map QueueHeadRow.ofMessageRow := by
    rw [List.filter_map]
    rfl
  have sorted : ((sqlQueue recipient rows).map QueueHeadRow.ofMessageRow).mergeSort
      (fun a b => decide (sqlRawOrder a b)) =
      ((sqlQueue recipient rows).mergeSort (fun a b => decide (sqlOrder a b))).map QueueHeadRow.ofMessageRow := by
    symm
    apply List.map_mergeSort
    intro a _ b _
    exact decide_eq_decide.mpr (sqlRawOrder_typed a b).symm
  unfold selectRaw select sqlHead
  rw [filtered]
  dsimp only
  rw [List.find?_map]
  change (match ((sqlQueue recipient rows).find? (fun row => 0 < row.previewTotal)).map
      QueueHeadRow.ofMessageRow with
    | some row => some row.id
    | none => (((sqlQueue recipient rows).map QueueHeadRow.ofMessageRow).mergeSort
      (fun a b => decide (sqlRawOrder a b))).head?.map QueueHeadRow.id) = _
  cases (sqlQueue recipient rows).find? (fun row => decide (0 < row.previewTotal)) with
  | some row => rfl
  | none => simp [sorted, QueueHeadRow.ofMessageRow, Option.map_map, Function.comp_def]

end Messaging

namespace Broker

def queuedHeadId (recipient : Int) (rows : List Storage.QueueHeadRow) : Option Int :=
  Messaging.selectRaw recipient rows

theorem queuedHeadId_typed (recipient : Int) (rows : List Storage.MessageRow) :
    queuedHeadId recipient (rows.map Storage.QueueHeadRow.ofMessageRow) = Messaging.select recipient rows :=
  Messaging.selectRaw_typed recipient rows

end Broker

attribute [spec_entry] Storage.QueueCreation Storage.QueueHeadRow Storage.QueueHeadRow.ofMessageRow
  Messaging.sqlRawOrder Messaging.selectRaw Messaging.sqlRawOrder_typed Messaging.selectRaw_typed
  Broker.queuedHeadId Broker.queuedHeadId_typed

attribute [guide_entry] Messaging.selectRaw Messaging.selectRaw_typed Broker.queuedHeadId_typed
