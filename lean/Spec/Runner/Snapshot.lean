import Spec.Queue

open Storage (MessageRow)

namespace Queue

private theorem inQueue {row : MessageRow} {rows : List MessageRow} {recipient : Int} :
    row ∈ Messaging.sqlQueue recipient rows ↔
      row ∈ rows ∧ row.recipient = recipient ∧ row.status = "queued" := by
  simp [Messaging.sqlQueue, Messaging.queuedFor]

private theorem replacedMember {rows : List MessageRow} {updated row : MessageRow}
    (member : row ∈ replace rows updated) :
    row = updated ∨ row ∈ rows ∧ row.id ≠ updated.id := by
  obtain ⟨original, old, same⟩ := List.mem_map.mp (show row ∈ rows.map _ from member)
  by_cases equal : original.id = updated.id
  · exact Or.inl (by simpa only [equal, beq_self_eq_true, ite_true] using same.symm)
  · have identity : original = row := by simpa [equal] using same
    exact Or.inr ⟨identity ▸ old, by simpa only [← identity] using equal⟩

private theorem replacementId (updated row : MessageRow) :
    (if row.id == updated.id then updated else row).id = row.id := by
  by_cases equal : row.id = updated.id <;> simp [equal]

private theorem replacePreservesSnapshot {rows : List MessageRow} {recipient : Int}
    {before updated : MessageRow} (snapshot : Snapshot rows recipient) (member : before ∈ rows)
    (queued : before.status = "queued") (sameId : updated.id = before.id)
    (sameRecipient : updated.recipient = before.recipient)
    (stamp : 0 < updated.previewTotal → updated.previewReservedAt.isSome)
    (exclusive : updated.recipient = recipient → updated.status = "queued" → 0 < updated.previewTotal →
      ∀ other ∈ Messaging.sqlQueue recipient rows, 0 < other.previewTotal → other.id = updated.id) :
    Snapshot (replace rows updated) recipient := by
  constructor
  · intro a aMember b bMember equal
    obtain ⟨oldA, memA, rfl⟩ := List.mem_map.mp (show a ∈ rows.map _ from aMember)
    obtain ⟨oldB, memB, rfl⟩ := List.mem_map.mp (show b ∈ rows.map _ from bMember)
    simp only [replacementId] at equal
    rw [snapshot.uniqueId oldA memA oldB memB equal]
  · intro row appears
    obtain ⟨allRows, belongs, status⟩ := inQueue.mp appears
    rcases replacedMember allRows with rfl | ⟨old, _⟩
    · rw [sameId]
      exact snapshot.generated before (inQueue.mpr ⟨member, sameRecipient.symm.trans belongs, queued⟩)
    · exact snapshot.generated row (inQueue.mpr ⟨old, belongs, status⟩)
  · intro row appears positive
    obtain ⟨allRows, belongs, status⟩ := inQueue.mp appears
    rcases replacedMember allRows with rfl | ⟨old, _⟩
    · exact stamp positive
    · exact snapshot.reservedAt row (inQueue.mpr ⟨old, belongs, status⟩) positive
  · intro lhs lhsQueue rhs rhsQueue lhsReserved rhsReserved
    obtain ⟨lhsRows, lhsRecipient, lhsStatus⟩ := inQueue.mp lhsQueue
    obtain ⟨rhsRows, rhsRecipient, rhsStatus⟩ := inQueue.mp rhsQueue
    rcases replacedMember lhsRows with rfl | ⟨lhsOld, lhsDifferent⟩
    · rcases replacedMember rhsRows with rfl | ⟨rhsOld, rhsDifferent⟩
      · rfl
      · exact False.elim (rhsDifferent (exclusive lhsRecipient lhsStatus lhsReserved rhs
          (inQueue.mpr ⟨rhsOld, rhsRecipient, rhsStatus⟩) rhsReserved))
    · rcases replacedMember rhsRows with rfl | ⟨rhsOld, _⟩
      · exact False.elim (lhsDifferent (exclusive rhsRecipient rhsStatus rhsReserved lhs
          (inQueue.mpr ⟨lhsOld, lhsRecipient, lhsStatus⟩) lhsReserved))
      · exact snapshot.uniqueReservation lhs (inQueue.mpr ⟨lhsOld, lhsRecipient, lhsStatus⟩)
          rhs (inQueue.mpr ⟨rhsOld, rhsRecipient, rhsStatus⟩) lhsReserved rhsReserved

private theorem clearPreserves {rows : List MessageRow} (r : Int) {row updated : MessageRow}
    (snapshot : Snapshot rows r) (member : row ∈ rows) (queued : row.status = "queued")
    (sameId : updated.id = row.id) (sameRecipient : updated.recipient = row.recipient)
    (cleared : updated.previewTotal = 0) : Snapshot (replace rows updated) r := by
  apply replacePreservesSnapshot snapshot member queued sameId sameRecipient
  · simp [cleared]
  · simp [cleared]

private theorem expectedFacts {rows : List MessageRow} {r : Reservation} {row : MessageRow}
    (found : expected rows r = .ok row) :
    row ∈ Messaging.sqlQueue r.recipient rows ∧ matchesReservation r row = true := by
  unfold expected at found
  cases head : Messaging.sqlHead r.recipient rows with
  | none => rw [head] at found; nomatch found
  | some candidate =>
    rw [head] at found
    by_cases matched : matchesReservation r candidate
    · simp only [matched, ite_true] at found
      change Except.ok candidate = Except.ok row at found
      have equal := Except.ok.inj found
      subst row
      have selected := Messaging.sqlHead_agrees r.recipient rows
      rw [head] at selected
      exact ⟨selected.1, matched⟩
    · simp only [matched] at found
      nomatch found

@[spec_entry] theorem validated_reservation {rows : List MessageRow} {r : Reservation}
    (valid : validate rows r = .ok ()) :
    ∃ row, row ∈ Messaging.sqlQueue r.recipient rows ∧ matchesReservation r row = true ∧
      0 ≤ r.written ∧ r.written < r.total := by
  have progress : 0 ≤ r.written ∧ r.written < r.total := by
    by_cases negative : r.written < 0
    · simp [validate, checkProgress, negative] at valid
      nomatch valid
    by_cases over : r.total ≤ r.written
    · simp [validate, checkProgress, over] at valid
      nomatch valid
    omega
  have good : checkProgress r false = .ok () := by
    simp [checkProgress, Int.not_lt.mpr progress.1, Int.not_le.mpr progress.2]
  cases found : expected rows r with
  | error _ =>
    simp only [validate, good, found] at valid
    nomatch valid
  | ok row =>
    exact ⟨row, (expectedFacts found).1, (expectedFacts found).2, progress⟩

@[spec_entry] theorem reserve_preserves_snapshot {rows after : List MessageRow} {recipient : Int}
    (r : Reservation) (snapshot : Snapshot rows recipient) (committed : reserve rows r = .ok after) :
    Snapshot after recipient := by
  cases checked : checkProgress r true with
  | error _ => simp only [reserve, checked] at committed; nomatch committed
  | ok _ =>
    cases chosen : Messaging.sqlHead r.recipient rows with
    | none => simp only [reserve, checked, chosen] at committed; nomatch committed
    | some row =>
      let invalid := row.id != r.id || row.previewTotal != 0 || row.previewWritten != 0
      by_cases bad : invalid
      · have unsuitable : (row.id != r.id || row.previewTotal != 0 || row.previewWritten != 0) = true :=
          bad
        simp only [reserve, checked, chosen, unsuitable, ite_true] at committed
        nomatch committed
      · have unset : row.previewTotal = 0 := by
          by_cases equal : row.previewTotal = 0
          · exact equal
          · exact False.elim (bad (by simp [invalid, equal]))
        let updated := { row with previewTotal := r.total, previewReservedAt := some r.reservedAt }
        have picked := Messaging.sqlHead_agrees r.recipient rows
        rw [chosen] at picked
        obtain ⟨old, owner, queued⟩ := inQueue.mp picked.1
        have free : ∀ other ∈ Messaging.sqlQueue r.recipient rows, other.previewTotal ≤ 0 := by
          rcases picked.2 with reserved | clear
          · rw [unset] at reserved
            exact False.elim (Int.lt_irrefl 0 reserved)
          · exact clear.1
        have suitable : (row.id != r.id || row.previewTotal != 0 || row.previewWritten != 0) = false := by
          change invalid = false
          cases decision : invalid with
          | false => rfl
          | true => exact False.elim (bad decision)
        simp only [reserve, checked, chosen, suitable, Bool.false_eq_true, ite_false] at committed
        change Except.ok (replace rows updated) = Except.ok after at committed
        rw [← Except.ok.inj committed]
        apply replacePreservesSnapshot (updated := updated) snapshot old queued rfl rfl
        · simp [updated]
        · intro same _ _ other otherQueue positive
          have receiver : r.recipient = recipient := owner.symm.trans same
          have impossible := free other (receiver.symm ▸ otherQueue)
          exact False.elim (Int.not_lt.mpr impossible positive)

@[spec_entry] theorem release_preserves_snapshot {rows after : List MessageRow} {recipient : Int}
    (r : Reservation) (snapshot : Snapshot rows recipient) (committed : release rows r = .ok after) :
    Snapshot after recipient := by
  cases checked : checkProgress r true with
  | error _ => simp only [release, checked] at committed; nomatch committed
  | ok _ =>
    cases found : expected rows r with
    | error _ => simp only [release, checked, found] at committed; nomatch committed
    | ok row =>
      obtain ⟨member, _, queued⟩ := inQueue.mp (expectedFacts found).1
      simp only [release, checked, found] at committed
      change Except.ok (replace rows (clear row)) = Except.ok after at committed
      rw [← Except.ok.inj committed]
      exact clearPreserves recipient snapshot member queued rfl rfl rfl

@[spec_entry] theorem complete_preserves_snapshot {rows after : List MessageRow} {recipient : Int}
    (r : Reservation) (completedAt : String) (snapshot : Snapshot rows recipient)
    (committed : complete rows r completedAt = .ok after) : Snapshot after recipient := by
  cases checked : checkProgress r false with
  | error _ => simp only [complete, checked] at committed; nomatch committed
  | ok _ =>
    cases found : expected rows r with
    | error _ => simp only [complete, checked, found] at committed; nomatch committed
    | ok row =>
      obtain ⟨selected, matched⟩ := expectedFacts found
      obtain ⟨member, _, queued⟩ := inQueue.mp selected
      by_cases final : r.written + 1 = r.total
      · simp only [complete, checked, found, final, beq_self_eq_true, ite_true] at committed
        change Except.ok (replace rows (settle row .sent completedAt)) = Except.ok after at committed
        rw [← Except.ok.inj committed]
        exact clearPreserves recipient snapshot member queued rfl rfl rfl
      · let updated := { row with previewWritten := r.written + 1 }
        have ongoing : (r.written + 1 == r.total) = false := by simpa using final
        simp only [complete, checked, found, ongoing, Bool.false_eq_true, ite_false] at committed
        change Except.ok (replace rows updated) = Except.ok after at committed
        rw [← Except.ok.inj committed]
        apply replacePreservesSnapshot (updated := updated) snapshot member queued rfl rfl
        · have facts : row.id = r.id ∧ row.recipient = r.recipient ∧ row.previewTotal = r.total ∧
              row.previewWritten = r.written ∧ row.previewReservedAt = some r.reservedAt := by
            simpa [matchesReservation, and_assoc] using matched
          simp [updated, facts.2.2.2.2]
        · intro same _ positive other otherQueue otherReserved
          have rowQueue : row ∈ Messaging.sqlQueue recipient rows := inQueue.mpr ⟨member, same, queued⟩
          change other.id = row.id
          exact congrArg MessageRow.id (snapshot.uniqueReservation other otherQueue row rowQueue
            otherReserved positive)

@[spec_entry] theorem uncertain_preserves_snapshot {rows after : List MessageRow} {recipient : Int}
    (r : Reservation) (attemptedAt : String) (snapshot : Snapshot rows recipient)
    (committed : uncertain rows r attemptedAt = .ok after) : Snapshot after recipient := by
  cases checked : checkProgress r false with
  | error _ => simp only [uncertain, checked] at committed; nomatch committed
  | ok _ =>
    cases found : expected rows r with
    | error _ => simp only [uncertain, checked, found] at committed; nomatch committed
    | ok row =>
      obtain ⟨member, _, queued⟩ := inQueue.mp (expectedFacts found).1
      simp only [uncertain, checked, found] at committed
      change Except.ok (replace rows (settle row .uncertain attemptedAt)) = Except.ok after at committed
      rw [← Except.ok.inj committed]
      exact clearPreserves recipient snapshot member queued rfl rfl rfl

@[spec_entry] theorem retire_preserves_snapshot {rows after : List MessageRow} {recipient owner : Int}
    {retired : Option Int} (attempt : Option Attempt) (snapshot : Snapshot rows recipient)
    (committed : retire rows owner attempt = .ok (after, retired)) : Snapshot after recipient := by
  unfold retire at committed
  cases found : rows.find? (fun row => Messaging.queuedFor owner row && 0 < row.previewTotal) with
  | none =>
    simp only [found] at committed
    change Except.ok (rows, none) = Except.ok (after, retired) at committed
    have equal : rows = after := congrArg Prod.fst (Except.ok.inj committed)
    exact equal ▸ snapshot
  | some row =>
    have old := List.mem_of_find?_eq_some found
    have selected := List.find?_some found
    have queued : row.status = "queued" := by
      have facts : (row.recipient = owner ∧ row.status = "queued") ∧ 0 < row.previewTotal := by
        simpa [Messaging.queuedFor] using selected
      exact facts.1.2
    cases stamp : row.previewReservedAt with
    | none => simp only [found, stamp] at committed; nomatch committed
    | some value =>
      simp only [found, stamp] at committed
      let time := ((attempt.filter (fun a => matchesReservation a.reservation row)).map (·.attemptedAt)).getD value
      change Except.ok (replace rows (settle row .uncertain time), some row.id) =
        Except.ok (after, retired) at committed
      have equal : replace rows (settle row .uncertain time) = after :=
        congrArg Prod.fst (Except.ok.inj committed)
      rw [← equal]
      exact clearPreserves recipient snapshot old queued rfl rfl rfl

@[spec_entry] theorem insert_preserves_snapshot {rows : List MessageRow} {recipient : Int}
    (row : MessageRow) (snapshot : Snapshot rows recipient) (positive : 0 < row.id)
    (fresh : ∀ before ∈ rows, before.id ≠ row.id) (unreserved : row.previewTotal = 0) :
    Snapshot (rows ++ [row]) recipient := by
  constructor
  · intro a aMember b bMember equal
    simp only [List.mem_append, List.mem_singleton] at aMember bMember
    rcases aMember with aOld | rfl <;> rcases bMember with bOld | rfl
    · exact snapshot.uniqueId a aOld b bOld equal
    · exact False.elim (fresh a aOld equal)
    · exact False.elim (fresh b bOld equal.symm)
    · rfl
  · intro added queued
    obtain ⟨member, same, status⟩ := inQueue.mp queued
    simp only [List.mem_append, List.mem_singleton] at member
    rcases member with old | rfl
    · exact snapshot.generated added (inQueue.mpr ⟨old, same, status⟩)
    · exact positive
  · intro added queued reserved
    obtain ⟨member, same, status⟩ := inQueue.mp queued
    simp only [List.mem_append, List.mem_singleton] at member
    rcases member with old | rfl
    · exact snapshot.reservedAt added (inQueue.mpr ⟨old, same, status⟩) reserved
    · simp [unreserved] at reserved
  · intro a aQueue b bQueue aReserved bReserved
    obtain ⟨aMember, aRecipient, aStatus⟩ := inQueue.mp aQueue
    obtain ⟨bMember, bRecipient, bStatus⟩ := inQueue.mp bQueue
    simp only [List.mem_append, List.mem_singleton] at aMember bMember
    rcases aMember with aOld | rfl <;> rcases bMember with bOld | rfl
    · exact snapshot.uniqueReservation a (inQueue.mpr ⟨aOld, aRecipient, aStatus⟩)
        b (inQueue.mpr ⟨bOld, bRecipient, bStatus⟩) aReserved bReserved
    · simp [unreserved] at bReserved
    · simp [unreserved] at aReserved
    · rfl

@[spec_entry] theorem replace_local {rows : List MessageRow} {recipient : Int} {before updated : MessageRow}
    (snapshot : Snapshot rows recipient) (member : before ∈ rows) (sameId : updated.id = before.id)
    (sameRecipient : updated.recipient = before.recipient) (different : before.recipient ≠ recipient) :
    (replace rows updated).filter (·.recipient == recipient) = rows.filter (·.recipient == recipient) := by
  let update : MessageRow → MessageRow := fun row => if row.id == updated.id then updated else row
  let own : MessageRow → Bool := fun row => row.recipient == recipient
  change List.filter own (rows.map update) = rows.filter own
  rw [List.filter_map]
  have retained : rows.filter (own ∘ update) = rows.filter own := by
    apply List.filter_congr
    intro row old
    by_cases equal : row.id = updated.id
    · have original := snapshot.uniqueId row old before member (equal.trans sameId)
      subst row
      simp [own, update, sameId, sameRecipient]
    · simp [own, update, equal]
  rw [retained]
  calc
    (rows.filter own).map update = (rows.filter own).map id := by
      apply List.map_congr_left
      intro row kept
      have old := (List.mem_filter.mp kept).1
      have owner : row.recipient = recipient := by simpa [own] using (List.mem_filter.mp kept).2
      have otherId : row.id ≠ updated.id := by
        intro equal
        have original := snapshot.uniqueId row old before member (equal.trans sameId)
        exact different ((congrArg MessageRow.recipient original).symm.trans owner)
      simp [update, otherId]
    _ = rows.filter own := List.map_id _

private theorem expectedUpdateOther {rows after : List MessageRow} {recipient : Int}
    (r : Reservation) (zero : Bool) (update : MessageRow → MessageRow)
    (sameId : ∀ row, (update row).id = row.id)
    (sameRecipient : ∀ row, (update row).recipient = row.recipient)
    (snapshot : Snapshot rows recipient) (different : r.recipient ≠ recipient)
    (committed : (do
        checkProgress r zero
        let row ← expected rows r
        return replace rows (update row)) = .ok after) :
    after.filter (·.recipient == recipient) = rows.filter (·.recipient == recipient) := by
  cases checked : checkProgress r zero with
  | error _ => rw [checked] at committed; nomatch committed
  | ok _ =>
    rw [checked] at committed
    cases found : expected rows r with
    | error _ => simp only [found] at committed; nomatch committed
    | ok row =>
      simp only [found] at committed
      change Except.ok (replace rows (update row)) = Except.ok after at committed
      rw [← Except.ok.inj committed]
      obtain ⟨member, owner, _⟩ := inQueue.mp (expectedFacts found).1
      exact replace_local snapshot member (sameId row) (sameRecipient row)
        (fun same => different (owner.symm.trans same))

@[spec_entry] theorem reserve_preserves_other {rows after : List MessageRow} {recipient : Int}
    (r : Reservation) (snapshot : Snapshot rows recipient) (different : r.recipient ≠ recipient)
    (committed : reserve rows r = .ok after) :
    after.filter (·.recipient == recipient) = rows.filter (·.recipient == recipient) := by
  cases checked : checkProgress r true with
  | error _ => simp only [reserve, checked] at committed; nomatch committed
  | ok _ =>
    cases chosen : Messaging.sqlHead r.recipient rows with
    | none => simp only [reserve, checked, chosen] at committed; nomatch committed
    | some row =>
      let invalid := row.id != r.id || row.previewTotal != 0 || row.previewWritten != 0
      cases guard : invalid with
      | true =>
        change (row.id != r.id || row.previewTotal != 0 || row.previewWritten != 0) = true at guard
        simp only [reserve, checked, chosen, guard, ite_true] at committed
        nomatch committed
      | false =>
        change (row.id != r.id || row.previewTotal != 0 || row.previewWritten != 0) = false at guard
        simp only [reserve, checked, chosen, guard, Bool.false_eq_true, ite_false] at committed
        let updated := { row with previewTotal := r.total, previewReservedAt := some r.reservedAt }
        change Except.ok (replace rows updated) = Except.ok after at committed
        rw [← Except.ok.inj committed]
        have picked := Messaging.sqlHead_agrees r.recipient rows
        rw [chosen] at picked
        obtain ⟨member, owner, _⟩ := inQueue.mp picked.1
        exact replace_local (updated := updated) snapshot member rfl rfl
          (fun same => different (owner.symm.trans same))

@[spec_entry] theorem release_preserves_other {rows after : List MessageRow} {recipient : Int}
    (r : Reservation) (snapshot : Snapshot rows recipient) (different : r.recipient ≠ recipient)
    (committed : release rows r = .ok after) :
    after.filter (·.recipient == recipient) = rows.filter (·.recipient == recipient) :=
  expectedUpdateOther r true clear (fun _ => rfl) (fun _ => rfl) snapshot different committed

@[spec_entry] theorem complete_preserves_other {rows after : List MessageRow} {recipient : Int}
    (r : Reservation) (completedAt : String) (snapshot : Snapshot rows recipient)
    (different : r.recipient ≠ recipient) (committed : complete rows r completedAt = .ok after) :
    after.filter (·.recipient == recipient) = rows.filter (·.recipient == recipient) := by
  let update := fun (row : MessageRow) => if r.written + 1 == r.total then settle row .sent completedAt
    else { row with previewWritten := r.written + 1 }
  apply expectedUpdateOther r false update _ _ snapshot different committed
  · intro row
    dsimp only [update]
    split <;> rfl
  · intro row
    dsimp only [update]
    split <;> rfl

@[spec_entry] theorem uncertain_preserves_other {rows after : List MessageRow} {recipient : Int}
    (r : Reservation) (attemptedAt : String) (snapshot : Snapshot rows recipient)
    (different : r.recipient ≠ recipient) (committed : uncertain rows r attemptedAt = .ok after) :
    after.filter (·.recipient == recipient) = rows.filter (·.recipient == recipient) :=
  expectedUpdateOther r false (fun row => settle row .uncertain attemptedAt) (fun _ => rfl) (fun _ => rfl)
    snapshot different committed

@[spec_entry] theorem retire_preserves_other {rows after : List MessageRow} {recipient owner : Int}
    {retired : Option Int} (attempt : Option Attempt) (snapshot : Snapshot rows recipient)
    (different : owner ≠ recipient) (committed : retire rows owner attempt = .ok (after, retired)) :
    after.filter (·.recipient == recipient) = rows.filter (·.recipient == recipient) := by
  unfold retire at committed
  cases found : rows.find? (fun row => Messaging.queuedFor owner row && 0 < row.previewTotal) with
  | none =>
    simp only [found] at committed
    change Except.ok (rows, none) = Except.ok (after, retired) at committed
    have equal : rows = after := congrArg Prod.fst (Except.ok.inj committed)
    rw [← equal]
  | some row =>
    have member := List.mem_of_find?_eq_some found
    have selected := List.find?_some found
    have facts : (row.recipient = owner ∧ row.status = "queued") ∧ 0 < row.previewTotal := by
      simpa [Messaging.queuedFor] using selected
    cases stamp : row.previewReservedAt with
    | none => simp only [found, stamp] at committed; nomatch committed
    | some value =>
      simp only [found, stamp] at committed
      let time := ((attempt.filter (fun a => matchesReservation a.reservation row)).map (·.attemptedAt)).getD value
      let updated := settle row .uncertain time
      change Except.ok (replace rows updated, some row.id) = Except.ok (after, retired) at committed
      have equal : replace rows updated = after := congrArg Prod.fst (Except.ok.inj committed)
      rw [← equal]
      exact replace_local (updated := updated) snapshot member rfl rfl
        (fun same => different (facts.1.1.symm.trans same))

@[spec_entry] theorem insert_preserves_other (rows : List MessageRow) (row : MessageRow) {recipient : Int}
    (different : row.recipient ≠ recipient) :
    (rows ++ [row]).filter (·.recipient == recipient) = rows.filter (·.recipient == recipient) := by
  simp [different]

end Queue
