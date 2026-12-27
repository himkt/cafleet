import Spec.Queue

open Storage (MessageRow)

namespace Queue

theorem ranked_insert (history : List String) (shift : Int) (clock : String → Int)
    (rows : List MessageRow) (row : MessageRow)
    (positive : 0 < row.id) (fresh : ∀ old ∈ rows, old.id ≠ row.id)
    (queued : row.status = "queued") (unreserved : row.previewTotal = 0) :
    rankedRows history shift clock row.recipient (rows ++ [row]) =
      Messaging.put (rankedRows history shift clock row.recipient rows) row.id.toNat
        ⟨rank history shift row.createdAt, .queued, none⟩ := by
  funext id
  have idCast := Int.toNat_of_nonneg (Int.le_of_lt positive)
  unfold rankedRows Messaging.put
  rw [List.find?_append]
  by_cases equal : id = row.id.toNat
  · subst id
    rw [idCast]
    have absent : rows.find? (fun old => old.recipient == row.recipient && old.id == row.id) = none := by
      apply List.find?_eq_none.mpr
      intro old member
      simp [fresh old member]
    simp [absent, queued, unreserved, Storage.status, Except.toOption, rankedReservation, rankedRow]
  · have castNe : row.id ≠ (id : Int) := by
      intro same
      exact equal ((congrArg Int.toNat same).symm)
    simp [equal, castNe, Option.or_none]

theorem ranked_insert_other (history : List String) (shift : Int) (clock : String → Int)
    (rows : List MessageRow) (row : MessageRow) {recipient : Int} (other : row.recipient ≠ recipient) :
    rankedRows history shift clock recipient (rows ++ [row]) = rankedRows history shift clock recipient rows := by
  funext id
  simp [rankedRows, List.find?_append, other, Option.or_none]

theorem ranked_missing (history : List String) (shift : Int) (clock : String → Int)
    (rows : List MessageRow) (recipient : Int) (id : Nat)
    (missing : ∀ row ∈ rows, row.id ≠ (id : Int)) :
    rankedRows history shift clock recipient rows id = none := by
  unfold rankedRows
  have found : rows.find? (fun row => row.recipient == recipient && row.id == (id : Int)) = none := by
    apply List.find?_eq_none.mpr
    intro row member
    simp [missing row member]
  rw [found]
  rfl

private theorem find_congr {rows : List α} {p q : α → Bool} (same : ∀ row ∈ rows, p row = q row) :
    rows.find? p = rows.find? q := by
  induction rows with
  | nil => rfl
  | cons row rest ih =>
    rw [List.find?_cons, List.find?_cons, same row List.mem_cons_self]
    rw [ih (fun r member => same r (List.mem_cons_of_mem _ member))]

private theorem ranked_replace (history : List String) (shift : Int) (clock : String → Int)
    {rows : List MessageRow} {recipient : Int} {before after : MessageRow} {projected : Messaging.Row}
    (snapshot : Snapshot rows recipient) (old : before ∈ Messaging.sqlQueue recipient rows)
    (updatedId : after.id = before.id) (updatedRecipient : after.recipient = recipient)
    (decoded : rankedRow history shift clock after = some projected) :
    rankedRows history shift clock recipient (replace rows after) =
      Messaging.put (rankedRows history shift clock recipient rows) before.id.toNat projected := by
  have fields : before ∈ rows ∧ before.recipient = recipient ∧ before.status = "queued" := by
    simpa [Messaging.sqlQueue, Messaging.queuedFor] using old
  let update := fun (row : MessageRow) => if row.id == after.id then after else row
  funext id
  unfold rankedRows Messaging.put replace
  rw [List.find?_map]
  have unchanged : ∀ row ∈ rows,
      ((update row).recipient == recipient && (update row).id == (id : Int)) =
        (row.recipient == recipient && row.id == (id : Int)) := by
    intro row member
    by_cases same : row.id = after.id
    · have equal := snapshot.uniqueId row member before fields.1 (same.trans updatedId)
      subst row
      simp [update, updatedId, updatedRecipient, fields.2.1]
    · simp [update, same]
  have lookup := find_congr
    (p := (fun row => row.recipient == recipient && row.id == (id : Int)) ∘ update) unchanged
  change ((rows.find? _).map update).bind _ = _
  rw [lookup]
  cases found : rows.find? (fun row => row.recipient == recipient && row.id == (id : Int)) with
  | none =>
    by_cases equal : id = before.id.toNat
    · have miss := List.find?_eq_none.mp found before fields.1
      have cast := Int.toNat_of_nonneg (Int.le_of_lt (snapshot.generated before old))
      rw [equal, cast] at miss
      simp [fields.2.1] at miss
    · simp [equal, found]
  | some row =>
    have rowId : row.id = (id : Int) := by
      have eq : row.recipient = recipient ∧ row.id = (id : Int) := by simpa using List.find?_some found
      exact eq.2
    by_cases equal : id = before.id.toNat
    · have cast := Int.toNat_of_nonneg (Int.le_of_lt (snapshot.generated before old))
      have matched : row.id = after.id := by rw [rowId, equal, cast, updatedId]
      simp [equal, update, matched, decoded]
    · have different : row.id ≠ after.id := by
        intro same
        rw [rowId, updatedId] at same
        exact equal (congrArg Int.toNat same)
      simp [equal, update, different, found]

theorem reserve_projects (history : List String) (shift : Int) (clock : String → Int) (owner : Nat)
    {rows after : List MessageRow} (r : Reservation) (snapshot : Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (result : reserve rows r = .ok after) :
    ∃ timestamp,
      let plan := r.plan owner clock
      let projected := rankedRows history shift clock r.recipient rows
      Messaging.Head projected plan.id ∧ projected plan.id = some ⟨timestamp, .queued, none⟩ ∧
        0 < plan.reservation.total ∧ plan.reservation.written = 0 ∧
        rankedRows history shift clock r.recipient after =
          Messaging.put projected plan.id ⟨timestamp, .queued, some plan.reservation⟩ := by
  have successful : 0 < r.total ∧ r.written = 0 := by
    by_cases h : r.written < 0 ∨ r.total ≤ r.written ∨ r.written ≠ 0
    · rcases h with neg | invalid | nonzero
      · simp [reserve, checkProgress, neg] at result; contradiction
      · simp [reserve, checkProgress, invalid] at result; contradiction
      · simp [reserve, checkProgress, nonzero] at result; contradiction
    · omega
  obtain ⟨total, written⟩ := successful
  have projected := select_ranked shift clock snapshot covered
  cases head : Messaging.sqlHead r.recipient rows with
  | none =>
    simp [reserve, checkProgress, head, written, Int.not_le.mpr total] at result
    contradiction
  | some old =>
    have selection := Messaging.sqlHead_agrees r.recipient rows
    rw [head] at selection
    have oldQueued := selection.1
    have fields : old ∈ rows ∧ old.recipient = r.recipient ∧ old.status = "queued" := by
      simpa [Messaging.sqlQueue, Messaging.queuedFor] using oldQueued
    by_cases valid : old.id = r.id ∧ old.previewTotal = 0 ∧ old.previewWritten = 0
    · obtain ⟨sameId, oldTotal, oldWritten⟩ := valid
      let updated := { old with previewTotal := r.total, previewReservedAt := some r.reservedAt }
      have replaced : replace rows updated = after := by
        simp [reserve, checkProgress, written, Int.not_le.mpr total, head, sameId, oldTotal, oldWritten] at result
        let normalized := { old with
          id := r.id
          previewTotal := r.total
          previewWritten := 0
          previewReservedAt := some r.reservedAt }
        change Except.ok (replace rows normalized) = Except.ok after at result
        simpa only [updated, normalized, sameId, oldWritten] using Except.ok.inj result
      have projectedHead : Messaging.Head (rankedRows history shift clock r.recipient rows) r.id.toNat := by
        simpa [Messaging.select, head, sameId, Messaging.Select] using projected
      have oldRow := queued_ranked (history := history) (shift := shift) (clock := clock) snapshot oldQueued
      refine ⟨rank history shift old.createdAt, projectedHead, ?_, ?_, ?_, ?_⟩
      · simpa [Reservation.plan, sameId, oldTotal, rankedReservation] using oldRow
      · simp [Reservation.plan]; omega
      · simp [Reservation.plan, written]
      · rw [← replaced]
        have decoded : rankedRow history shift clock updated = some
            ⟨rank history shift old.createdAt, .queued, some (r.plan owner clock).reservation⟩ := by
          simp [rankedRow, fields.2.2, Storage.status, Except.toOption, rankedReservation,
            Reservation.plan, total, oldWritten, written, updated]
        simpa [Reservation.plan, sameId] using
          ranked_replace history shift clock (after := updated) snapshot oldQueued rfl fields.2.1 decoded
    · have mismatch : (¬old.id = r.id ∨ ¬old.previewTotal = 0) ∨ ¬old.previewWritten = 0 := by
        grind
      simp [reserve, checkProgress, head, written, Int.not_le.mpr total, mismatch] at result
      contradiction

theorem validate_projects (history : List String) (shift : Int) (clock : String → Int) (owner : Nat)
    {rows : List MessageRow} (r : Reservation) (snapshot : Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (result : validate rows r = .ok ()) :
    ∃ timestamp,
      let plan := r.plan owner clock
      let projected := rankedRows history shift clock r.recipient rows
      Messaging.Head projected plan.id ∧
        projected plan.id = some ⟨timestamp, .queued, some plan.reservation⟩ := by
  have projected := select_ranked shift clock snapshot covered
  have progress : r.written ≥ 0 ∧ r.written < r.total := by
    by_cases negative : r.written < 0
    · simp [validate, checkProgress, negative] at result
      contradiction
    by_cases invalid : r.total ≤ r.written
    · simp [validate, checkProgress, invalid] at result
      contradiction
    omega
  have good : checkProgress r false = .ok () := by
    simp [checkProgress, Int.not_lt.mpr progress.1, Int.not_le.mpr progress.2]
  cases head : Messaging.sqlHead r.recipient rows with
  | none =>
    simp [validate, good, expected, head] at result
    contradiction
  | some row =>
    have spec := Messaging.sqlHead_agrees r.recipient rows
    rw [head] at spec
    have found := queued_ranked (history := history) (shift := shift) (clock := clock) snapshot spec.1
    by_cases matched : matchesReservation r row
    · have facts : row.id = r.id ∧ row.recipient = r.recipient ∧ row.previewTotal = r.total ∧
          row.previewWritten = r.written ∧ row.previewReservedAt = some r.reservedAt := by
        simpa [matchesReservation, and_assoc] using matched
      have positive : 0 < r.total := by omega
      refine ⟨rank history shift row.createdAt, ?_, ?_⟩
      · simpa [Messaging.Select, Messaging.select, head, facts.1, Reservation.plan] using projected
      · simpa [Reservation.plan, rankedReservation, facts, positive] using found
    · simp [validate, good, expected, head, matched] at result
      contradiction

theorem retire_projects (history : List String) (shift : Int) (clock : String → Int)
    {rows after : List MessageRow} {recipient id : Int} {attempt : Option Attempt}
    (snapshot : Snapshot rows recipient) (result : retire rows recipient attempt = .ok (after, some id)) :
    ∃ timestamp reservation,
      let before := rankedRows history shift clock recipient rows
      before id.toNat = some ⟨timestamp, .queued, some reservation⟩ ∧
        rankedRows history shift clock recipient after =
          Messaging.put before id.toNat ⟨timestamp, .uncertain, none⟩ := by
  let predicate := fun row : MessageRow => Messaging.queuedFor recipient row && 0 < row.previewTotal
  cases found : rows.find? predicate with
  | none =>
    have noneFound : rows.find? (fun row => Messaging.queuedFor recipient row && 0 < row.previewTotal) = none := found
    simp only [retire, noneFound] at result
    change Except.ok (rows, (none : Option Int)) = Except.ok (after, some id) at result
    have fields : (rows, (none : Option Int)) = (after, some id) := Except.ok.inj result
    have impossible : (none : Option Int) = some id := (Prod.mk.inj fields).2
    nomatch impossible
  | some row =>
    have someFound : rows.find? (fun row => Messaging.queuedFor recipient row && 0 < row.previewTotal) = some row := found
    have predicateTrue := List.find?_some found
    have properties : (row.recipient = recipient ∧ row.status = "queued") ∧ 0 < row.previewTotal := by
      simpa [predicate, Messaging.queuedFor, and_assoc] using predicateTrue
    have membership : row ∈ Messaging.sqlQueue recipient rows := by
      simp [Messaging.sqlQueue, Messaging.queuedFor, List.mem_of_find?_eq_some found, properties.1]
    cases stamp : row.previewReservedAt with
    | none => simp [retire, someFound, stamp] at result
    | some original =>
      let attempted := ((attempt.filter (fun a => matchesReservation a.reservation row)).map (·.attemptedAt)).getD original
      let updated := settle row .uncertain attempted
      simp only [retire, someFound, stamp] at result
      change Except.ok (replace rows updated, some row.id) = Except.ok (after, some id) at result
      obtain ⟨stored, identity⟩ := Prod.mk.inj (Except.ok.inj result)
      have messageId := Option.some.inj identity
      let projected : Messaging.Reservation := ⟨row.previewTotal.toNat, row.previewWritten.toNat, clock original⟩
      refine ⟨rank history shift row.createdAt, projected, ?_, ?_⟩
      · rw [← messageId]
        simpa [rankedReservation, properties.2, stamp, projected] using
          queued_ranked (history := history) (shift := shift) (clock := clock) snapshot membership
      · rw [← stored, ← messageId]
        apply ranked_replace history shift clock (after := updated) snapshot membership rfl properties.1.1
        rfl

private theorem expected_row {rows : List MessageRow} {r : Reservation} {row : MessageRow}
    (found : expected rows r = .ok row) :
    row ∈ Messaging.sqlQueue r.recipient rows ∧ row.id = r.id ∧ row.recipient = r.recipient ∧
      row.status = "queued" ∧ row.previewTotal = r.total ∧ row.previewWritten = r.written ∧
      row.previewReservedAt = some r.reservedAt := by
  unfold expected at found
  cases head : Messaging.sqlHead r.recipient rows with
  | none =>
    rw [head] at found
    nomatch found
  | some candidate =>
    rw [head] at found
    by_cases matched : matchesReservation r candidate
    · have spec := Messaging.sqlHead_agrees r.recipient rows
      rw [head] at spec
      have member := spec.1
      have queued : candidate.status = "queued" := by
        have h : candidate ∈ rows ∧ candidate.recipient = r.recipient ∧ candidate.status = "queued" := by
          simpa [Messaging.sqlQueue, Messaging.queuedFor] using member
        exact h.2.2
      have facts : candidate.id = r.id ∧ candidate.recipient = r.recipient ∧ candidate.previewTotal = r.total ∧
          candidate.previewWritten = r.written ∧ candidate.previewReservedAt = some r.reservedAt := by
        simpa [matchesReservation, and_assoc] using matched
      simp only [matched, ite_true] at found
      change Except.ok candidate = Except.ok row at found
      have same := (Except.ok.inj found).symm
      subst row
      exact ⟨member, facts.1, facts.2.1, queued, facts.2.2⟩
    · simp only [matched] at found
      nomatch found

theorem complete_projects (history : List String) (shift : Int) (clock : String → Int) (owner : Nat)
    {rows after : List MessageRow} (r : Reservation) (completedAt : String)
    (snapshot : Snapshot rows r.recipient) (result : complete rows r completedAt = .ok after) :
    ∃ timestamp,
      let plan := r.plan owner clock
      let projected := rankedRows history shift clock r.recipient rows
      projected plan.id = some ⟨timestamp, .queued, some plan.reservation⟩ ∧
      ((plan.part = plan.reservation.total ∧ rankedRows history shift clock r.recipient after =
          Messaging.put projected plan.id ⟨timestamp, .sent, none⟩) ∨
      (plan.part < plan.reservation.total ∧ rankedRows history shift clock r.recipient after =
          Messaging.put projected plan.id ⟨timestamp, .queued, some plan.next.reservation⟩)) := by
  have progress : 0 ≤ r.written ∧ r.written < r.total := by
    by_cases negative : r.written < 0
    · simp [complete, checkProgress, negative] at result
      nomatch result
    by_cases invalid : r.total ≤ r.written
    · simp [complete, checkProgress, invalid] at result
      nomatch result
    omega
  have good : checkProgress r false = .ok () := by
    simp [checkProgress, Int.not_lt.mpr progress.1, Int.not_le.mpr progress.2]
  cases found : expected rows r with
  | error cause =>
    simp only [complete, good, found] at result
    nomatch result
  | ok row =>
    obtain ⟨member, id, recipient, status, total, written, atTime⟩ := expected_row found
    have positive : 0 < r.total := by omega
    refine ⟨rank history shift row.createdAt, ?_, ?_⟩
    · simpa [Reservation.plan, rankedReservation, id, total, written, atTime, positive] using
        queued_ranked (history := history) (shift := shift) (clock := clock) snapshot member
    by_cases final : r.written + 1 = r.total
    · let updated := settle row .sent completedAt
      have replacement : replace rows updated = after := by
        simp only [complete, good, found, final, beq_self_eq_true, ite_true] at result
        change Except.ok (replace rows updated) = Except.ok after at result
        exact Except.ok.inj result
      refine Or.inl ⟨?_, ?_⟩
      · simp only [Reservation.plan, Messaging.Plan.part]
        omega
      · rw [← replacement]
        have decoded : rankedRow history shift clock updated = some ⟨rank history shift row.createdAt, .sent, none⟩ := rfl
        simpa [Reservation.plan, id] using ranked_replace history shift clock (after := updated)
          snapshot member rfl recipient decoded

    · let updated := { row with previewWritten := r.written + 1 }
      have replacement : replace rows updated = after := by
        have notFinal : (r.written + 1 == r.total) = false := by simpa using final
        simp only [complete, good, found, notFinal, Bool.false_eq_true, ite_false] at result
        change Except.ok (replace rows updated) = Except.ok after at result
        exact Except.ok.inj result
      refine Or.inr ⟨?_, ?_⟩
      · simp only [Reservation.plan, Messaging.Plan.part]
        omega
      · rw [← replacement]
        have nextPart : (r.written + 1).toNat = r.written.toNat + 1 := by omega
        have decoded : rankedRow history shift clock updated = some
            ⟨rank history shift row.createdAt, .queued, some (r.plan owner clock).next.reservation⟩ := by
          simp [rankedRow, updated, status, Storage.status, Except.toOption, rankedReservation,
            total, positive, atTime, Reservation.plan, Messaging.Plan.next, Messaging.Plan.part, nextPart]
        simpa [Reservation.plan, id] using ranked_replace history shift clock (after := updated)
          snapshot member rfl recipient decoded

theorem stop_projects (history : List String) (shift : Int) (clock : String → Int) (owner : Nat)
    {rows after : List MessageRow} (r : Reservation) (attemptedAt : Option String)
    (snapshot : Snapshot rows r.recipient)
    (result : (attemptedAt.elim (release rows r) (uncertain rows r)) = .ok after) :
    ∃ timestamp,
      let plan := r.plan owner clock
      let previous := rankedRows history shift clock r.recipient rows
      previous plan.id = some ⟨timestamp, .queued, some plan.reservation⟩ ∧
      (attemptedAt = none → plan.reservation.written = 0) ∧
      rankedRows history shift clock r.recipient after = Messaging.put previous plan.id
        ⟨timestamp, attemptedAt.elim .queued (fun _ => .uncertain), none⟩ := by
  let zeroRequired := attemptedAt.isNone
  let update := fun row : MessageRow => attemptedAt.elim (clear row) (settle row .uncertain)
  have updated : (do
      checkProgress r zeroRequired
      let row ← expected rows r
      pure (replace rows (update row))) = .ok after := by
    cases attemptedAt <;> exact result
  cases progress : checkProgress r zeroRequired with
  | error cause =>
    rw [progress] at updated
    nomatch updated
  | ok marker =>
    have bounds : 0 ≤ r.written ∧ r.written < r.total := by
      by_cases negative : r.written < 0
      · simp [checkProgress, negative] at progress
      by_cases invalid : r.total ≤ r.written
      · simp [checkProgress, invalid] at progress
      omega
    cases found : expected rows r with
    | error cause =>
      rw [progress, found] at updated
      nomatch updated
    | ok row =>
      obtain ⟨member, id, recipient, status, total, written, atTime⟩ := expected_row found
      have positive : 0 < r.total := by omega
      rw [progress, found] at updated
      change Except.ok (replace rows (update row)) = Except.ok after at updated
      refine ⟨rank history shift row.createdAt, ?_, ?_, ?_⟩
      · simpa [Reservation.plan, rankedReservation, id, total, written, atTime, positive] using
          queued_ranked (history := history) (shift := shift) (clock := clock) snapshot member
      · intro noStamp
        have zero : r.written = 0 := by
          by_cases wrong : r.written ≠ 0
          · simp [zeroRequired, noStamp, checkProgress, wrong] at progress
          · exact Classical.byContradiction wrong
        simp [Reservation.plan, zero]
      · rw [← Except.ok.inj updated]
        have identity : (update row).id = row.id := by cases attemptedAt <;> rfl
        have recipientStable : (update row).recipient = r.recipient := by
          cases attemptedAt <;> exact recipient
        have decoded : rankedRow history shift clock (update row) = some
            ⟨rank history shift row.createdAt, attemptedAt.elim .queued (fun _ => .uncertain), none⟩ := by
          cases attemptedAt <;> simp [update, rankedRow, clear, settle, status, Storage.status,
            Storage.Status.asText, Except.toOption, rankedReservation]
        simpa [Reservation.plan, id] using ranked_replace history shift clock snapshot member identity recipientStable decoded

theorem clean_projects (history : List String) (shift : Int) (clock : String → Int)
    (rows : List MessageRow) (recipient : Int)
    (clean : ∀ row ∈ Messaging.sqlQueue recipient rows, row.previewTotal ≤ 0) :
    ∀ id r, ¬Messaging.Reserved (rankedRows history shift clock recipient rows) id r := by
  intro id r hasReservation
  obtain ⟨_, found⟩ := hasReservation
  obtain ⟨row, member, _, _, projected⟩ := ranked_queued found
  have nonpositive := clean row member
  simp [rankedReservation, Int.not_lt.mpr nonpositive] at projected

theorem validate_append {rows : List MessageRow} (extra : List MessageRow) (r : Reservation)
    (validated : validate rows r = .ok ()) : validate (rows ++ extra) r = .ok () := by
  have progress : 0 ≤ r.written ∧ r.written < r.total := by
    by_cases negative : r.written < 0
    · simp [validate, checkProgress, negative] at validated
      nomatch validated
    by_cases invalid : r.total ≤ r.written
    · simp [validate, checkProgress, invalid] at validated
      nomatch validated
    omega
  have good : checkProgress r false = .ok () := by
    simp [checkProgress, Int.not_lt.mpr progress.1, Int.not_le.mpr progress.2]
  cases chosen : Messaging.sqlHead r.recipient rows with
  | none =>
    simp [validate, good, expected, chosen] at validated
    nomatch validated
  | some row =>
    by_cases matched : matchesReservation r row
    · have totals : row.previewTotal = r.total := by
        have facts : row.id = r.id ∧ row.recipient = r.recipient ∧ row.previewTotal = r.total ∧
            row.previewWritten = r.written ∧ row.previewReservedAt = some r.reservedAt := by
          simpa [matchesReservation, and_assoc] using matched
        exact facts.2.2.1
      have positive : 0 < row.previewTotal := by rw [totals]; omega
      have member : row ∈ Messaging.sqlQueue r.recipient rows := by
        have selected := Messaging.sqlHead_agrees r.recipient rows
        rw [chosen] at selected
        exact selected.1
      have oldReserved : (Messaging.sqlQueue r.recipient rows).find? (fun candidate => decide (0 < candidate.previewTotal)) = some row := by
        unfold Messaging.sqlHead at chosen
        cases found : (Messaging.sqlQueue r.recipient rows).find? (fun candidate => decide (0 < candidate.previewTotal)) with
        | none =>
          exact False.elim ((List.find?_eq_none.mp found row member) (decide_eq_true positive))
        | some selected =>
          simp only [found] at chosen
          exact chosen
      have reserveStill : (Messaging.sqlQueue r.recipient (rows ++ extra)).find?
          (fun candidate => decide (0 < candidate.previewTotal)) = some row := by
        simp only [Messaging.sqlQueue, List.filter_append] at oldReserved ⊢
        rw [List.find?_append, oldReserved]
        rfl
      simp [validate, good, expected, Messaging.sqlHead, reserveStill, matched]
    · simp [validate, good, expected, chosen, matched] at validated
      nomatch validated

theorem ranked_filter (history : List String) (shift : Int) (clock : String → Int)
    (recipient : Int) (rows : List MessageRow) :
    rankedRows history shift clock recipient (rows.filter (·.recipient == recipient)) =
      rankedRows history shift clock recipient rows := by
  funext id
  unfold rankedRows
  rw [List.find?_filter]
  have predicate : (fun row : MessageRow =>
      decide ((row.recipient == recipient) ∧ (row.recipient == recipient && row.id == (id : Int)))) =
      (fun row => row.recipient == recipient && row.id == (id : Int)) := by
    funext row
    apply Bool.eq_iff_iff.mpr
    simp
  rw [predicate]

theorem ranked_same_recipient_rows (history : List String) (shift : Int) (clock : String → Int)
    (recipient : Int) {before after : List MessageRow}
    (same : before.filter (·.recipient == recipient) = after.filter (·.recipient == recipient)) :
    rankedRows history shift clock recipient before = rankedRows history shift clock recipient after := by
  rw [← ranked_filter history shift clock recipient before, same, ranked_filter]

attribute [spec_entry] ranked_insert ranked_insert_other ranked_missing reserve_projects validate_projects retire_projects
  complete_projects stop_projects clean_projects validate_append ranked_filter ranked_same_recipient_rows

end Queue

attribute [guide_entry] Queue.validate_append
