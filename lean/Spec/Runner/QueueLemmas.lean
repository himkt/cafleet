import Spec.Queue

open Storage (MessageRow)

namespace Queue

theorem projected_insert
    (rows : List MessageRow) (row : MessageRow)
    (positive : 0 < row.id) (fresh : ∀ old ∈ rows, old.id ≠ row.id)
    (queued : row.status = "queued") (unreserved : row.previewReservedAt = none) :
    projectedRows row.recipient (rows ++ [row]) =
      Messaging.put (projectedRows row.recipient rows) row.id.toNat
        ⟨row.createdAt, .queued, none⟩ := by
  funext id
  have idCast := Int.toNat_of_nonneg (Int.le_of_lt positive)
  unfold projectedRows Messaging.put
  rw [List.find?_append]
  by_cases equal : id = row.id.toNat
  · subst id
    rw [idCast]
    have absent : rows.find? (fun old => old.recipient == row.recipient && old.id == row.id) = none := by
      apply List.find?_eq_none.mpr
      intro old member
      simp [fresh old member]
    simp [absent, queued, unreserved, Storage.status, Except.toOption, projectedReservation, projectedRow]
  · have castNe : row.id ≠ (id : Int) := by
      intro same
      exact equal ((congrArg Int.toNat same).symm)
    simp [equal, castNe, Option.or_none]

theorem projected_insert_other
    (rows : List MessageRow) (row : MessageRow) {recipient : Int} (other : row.recipient ≠ recipient) :
    projectedRows recipient (rows ++ [row]) = projectedRows recipient rows := by
  funext id
  simp [projectedRows, List.find?_append, other, Option.or_none]

theorem projected_missing
    (rows : List MessageRow) (recipient : Int) (id : Nat)
    (missing : ∀ row ∈ rows, row.id ≠ (id : Int)) :
    projectedRows recipient rows id = none := by
  unfold projectedRows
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

private theorem projected_replace
    {rows : List MessageRow} {recipient : Int} {before after : MessageRow} {projected : Messaging.Row}
    (snapshot : Snapshot rows recipient) (old : before ∈ Messaging.sqlQueue recipient rows)
    (updatedId : after.id = before.id) (updatedRecipient : after.recipient = recipient)
    (decoded : projectedRow after = some projected) :
    projectedRows recipient (replace rows after) =
      Messaging.put (projectedRows recipient rows) before.id.toNat projected := by
  have fields : before ∈ rows ∧ before.recipient = recipient ∧ before.status = "queued" := by
    simpa [Messaging.sqlQueue, Messaging.queuedFor] using old
  let update := fun (row : MessageRow) => if row.id == after.id then after else row
  funext id
  unfold projectedRows Messaging.put replace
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

theorem reserve_projects (owner : Nat)
    {rows after : List MessageRow} (r : Reservation) (snapshot : Snapshot rows r.recipient)
    (result : reserve rows r = .ok after) :
    ∃ timestamp,
      let plan := r.plan owner
      let projected := projectedRows r.recipient rows
      Messaging.Head projected plan.id ∧ projected plan.id = some ⟨timestamp, .queued, none⟩ ∧
        projectedRows r.recipient after =
          Messaging.put projected plan.id ⟨timestamp, .queued, some plan.reservation⟩ := by
  obtain ⟨old, head, sameId, unset, rfl⟩ := reserve_result result
  have selection := Messaging.sqlHead_agrees r.recipient rows
  rw [head] at selection
  have oldQueued := selection.1
  have fields : old ∈ rows ∧ old.recipient = r.recipient ∧ old.status = "queued" := by
    simpa [Messaging.sqlQueue, Messaging.queuedFor] using oldQueued
  have projected := select_projected snapshot
  have oldRow := queued_projected snapshot oldQueued
  refine ⟨old.createdAt, ?_, ?_, ?_⟩
  · simpa [Messaging.select, head, sameId, Messaging.Select, Reservation.plan] using projected
  · simpa [Reservation.plan, sameId, unset, projectedReservation] using oldRow
  · let updated := { old with previewReservedAt := some r.reservedAt }
    have decoded : projectedRow updated = some
        ⟨old.createdAt, .queued, some (r.plan owner).reservation⟩ := by
      simp [projectedRow, fields.2.2, Storage.status, Except.toOption, projectedReservation, Reservation.plan, updated]
    simpa [Reservation.plan, sameId, updated] using
      projected_replace (after := updated) snapshot oldQueued rfl fields.2.1 decoded

theorem validate_projects (owner : Nat)
    {rows : List MessageRow} (r : Reservation) (snapshot : Snapshot rows r.recipient)
    (result : validate rows r = .ok ()) :
    ∃ timestamp,
      let plan := r.plan owner
      let projected := projectedRows r.recipient rows
      Messaging.Head projected plan.id ∧
        projected plan.id = some ⟨timestamp, .queued, some plan.reservation⟩ := by
  have projected := select_projected snapshot
  cases head : Messaging.sqlHead r.recipient rows with
  | none => simp only [validate, expected, head] at result; nomatch result
  | some row =>
    have spec := Messaging.sqlHead_agrees r.recipient rows
    rw [head] at spec
    have found := queued_projected snapshot spec.1
    by_cases matched : matchesReservation r row
    · have facts : row.id = r.id ∧ row.recipient = r.recipient ∧
          row.previewReservedAt = some r.reservedAt := by
        simpa [matchesReservation, and_assoc] using matched
      refine ⟨row.createdAt, ?_, ?_⟩
      · simpa [Messaging.Select, Messaging.select, head, facts.1, Reservation.plan] using projected
      · simpa [Reservation.plan, projectedReservation, facts] using found
    · simp only [validate, expected, head, matched] at result
      nomatch result

theorem retire_projects
    {rows after : List MessageRow} {recipient id : Int} {attempt : Option Attempt}
    (snapshot : Snapshot rows recipient) (result : retire rows recipient attempt = .ok (after, some id)) :
    ∃ timestamp reservation,
      let before := projectedRows recipient rows
      before id.toNat = some ⟨timestamp, .queued, some reservation⟩ ∧
        projectedRows recipient after =
          Messaging.put before id.toNat ⟨timestamp, .uncertain, none⟩ := by
  let predicate := fun row : MessageRow => Messaging.queuedFor recipient row && row.previewReservedAt.isSome
  cases found : rows.find? predicate with
  | none =>
    have noneFound : rows.find? (fun row => Messaging.queuedFor recipient row && row.previewReservedAt.isSome) = none := found
    simp only [retire, noneFound] at result
    change Except.ok (rows, (none : Option Int)) = Except.ok (after, some id) at result
    have fields : (rows, (none : Option Int)) = (after, some id) := Except.ok.inj result
    have impossible : (none : Option Int) = some id := (Prod.mk.inj fields).2
    nomatch impossible
  | some row =>
    have someFound : rows.find? (fun row => Messaging.queuedFor recipient row && row.previewReservedAt.isSome) = some row := found
    have predicateTrue := List.find?_some found
    have properties : (row.recipient = recipient ∧ row.status = "queued") ∧ row.previewReservedAt.isSome := by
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
      let projected : Messaging.Reservation := ⟨original⟩
      refine ⟨row.createdAt, projected, ?_, ?_⟩
      · rw [← messageId]
        simpa [projectedReservation, stamp, projected] using
          queued_projected snapshot membership
      · rw [← stored, ← messageId]
        apply projected_replace (after := updated) snapshot membership rfl properties.1.1
        rfl

private theorem expected_row {rows : List MessageRow} {r : Reservation} {row : MessageRow}
    (found : expected rows r = .ok row) :
    row ∈ Messaging.sqlQueue r.recipient rows ∧ row.id = r.id ∧ row.recipient = r.recipient ∧
      row.status = "queued" ∧ row.previewReservedAt = some r.reservedAt := by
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
      have facts : candidate.id = r.id ∧ candidate.recipient = r.recipient ∧ candidate.previewReservedAt = some r.reservedAt := by
        simpa [matchesReservation, and_assoc] using matched
      simp only [matched, ite_true] at found
      change Except.ok candidate = Except.ok row at found
      have same := (Except.ok.inj found).symm
      subst row
      exact ⟨member, facts.1, facts.2.1, queued, facts.2.2⟩
    · simp only [matched] at found
      nomatch found

theorem complete_projects (owner : Nat)
    {rows after : List MessageRow} (r : Reservation) (completedAt : String)
    (snapshot : Snapshot rows r.recipient) (result : complete rows r completedAt = .ok after) :
    ∃ timestamp,
      let plan := r.plan owner
      let projected := projectedRows r.recipient rows
      projected plan.id = some ⟨timestamp, .queued, some plan.reservation⟩ ∧
      projectedRows r.recipient after =
        Messaging.put projected plan.id ⟨timestamp, .sent, none⟩ := by
  cases found : expected rows r with
  | error _ => simp only [complete, found] at result; nomatch result
  | ok row =>
    obtain ⟨member, id, recipient, _, atTime⟩ := expected_row found
    let updated := settle row .sent completedAt
    simp only [complete, found] at result
    change Except.ok (replace rows updated) = Except.ok after at result
    rw [← Except.ok.inj result]
    refine ⟨row.createdAt, ?_, ?_⟩
    · simpa [Reservation.plan, projectedReservation, id, atTime] using
        queued_projected snapshot member
    · have decoded : projectedRow updated =
          some ⟨row.createdAt, .sent, none⟩ := rfl
      simpa [Reservation.plan, id] using projected_replace (after := updated)
        snapshot member rfl recipient decoded

theorem stop_projects (owner : Nat)
    {rows after : List MessageRow} (r : Reservation) (attemptedAt : Option String)
    (snapshot : Snapshot rows r.recipient)
    (result : (attemptedAt.elim (release rows r) (uncertain rows r)) = .ok after) :
    ∃ timestamp,
      let plan := r.plan owner
      let previous := projectedRows r.recipient rows
      previous plan.id = some ⟨timestamp, .queued, some plan.reservation⟩ ∧
      projectedRows r.recipient after = Messaging.put previous plan.id
        ⟨timestamp, attemptedAt.elim .queued (fun _ => .uncertain), none⟩ := by
  let update := fun row : MessageRow => attemptedAt.elim (clear row) (settle row .uncertain)
  have updated : (do
      let row ← expected rows r
      pure (replace rows (update row))) = .ok after := by
    cases attemptedAt <;> exact result
  cases found : expected rows r with
  | error _ => rw [found] at updated; nomatch updated
  | ok row =>
    obtain ⟨member, id, recipient, status, atTime⟩ := expected_row found
    rw [found] at updated
    change Except.ok (replace rows (update row)) = Except.ok after at updated
    rw [← Except.ok.inj updated]
    refine ⟨row.createdAt, ?_, ?_⟩
    · simpa [Reservation.plan, projectedReservation, id, atTime] using
        queued_projected snapshot member
    · have identity : (update row).id = row.id := by cases attemptedAt <;> rfl
      have recipientStable : (update row).recipient = r.recipient := by
        cases attemptedAt <;> exact recipient
      have decoded : projectedRow (update row) = some
          ⟨row.createdAt, attemptedAt.elim .queued (fun _ => .uncertain), none⟩ := by
        cases attemptedAt <;> simp [update, projectedRow, clear, settle, status, Storage.status,
          Storage.Status.asText, Except.toOption, projectedReservation]
      simpa [Reservation.plan, id] using projected_replace snapshot member identity recipientStable decoded

theorem clean_projects
    (rows : List MessageRow) (recipient : Int)
    (clean : ∀ row ∈ Messaging.sqlQueue recipient rows, row.previewReservedAt = none) :
    ∀ id r, ¬Messaging.Reserved (projectedRows recipient rows) id r := by
  intro id r hasReservation
  obtain ⟨_, found⟩ := hasReservation
  obtain ⟨row, member, _, _, projected⟩ := projected_queued found
  have nonpositive := clean row member
  simp [projectedReservation, nonpositive] at projected

theorem validate_append {rows : List MessageRow} (extra : List MessageRow) (r : Reservation)
    (validated : validate rows r = .ok ()) : validate (rows ++ extra) r = .ok () := by
  cases chosen : Messaging.sqlHead r.recipient rows with
  | none =>
    simp [validate, expected, chosen] at validated
    nomatch validated
  | some row =>
    by_cases matched : matchesReservation r row
    · have fields : row.id = r.id ∧ row.recipient = r.recipient ∧
          row.previewReservedAt = some r.reservedAt := by
        simpa [matchesReservation, and_assoc] using matched
      have positive : row.previewReservedAt.isSome := by simp [fields.2.2]
      have member : row ∈ Messaging.sqlQueue r.recipient rows := by
        have selected := Messaging.sqlHead_agrees r.recipient rows
        rw [chosen] at selected
        exact selected.1
      have oldReserved : (Messaging.sqlQueue r.recipient rows).find? (fun candidate => candidate.previewReservedAt.isSome) = some row := by
        unfold Messaging.sqlHead at chosen
        cases found : (Messaging.sqlQueue r.recipient rows).find? (fun candidate => candidate.previewReservedAt.isSome) with
        | none =>
          exact False.elim ((List.find?_eq_none.mp found row member) positive)
        | some selected =>
          simp only [found] at chosen
          exact chosen
      have reserveStill : (Messaging.sqlQueue r.recipient (rows ++ extra)).find?
          (fun candidate => candidate.previewReservedAt.isSome) = some row := by
        simp only [Messaging.sqlQueue, List.filter_append] at oldReserved ⊢
        rw [List.find?_append, oldReserved]
        rfl
      simp [validate, expected, Messaging.sqlHead, reserveStill, matched]
      rfl
    · simp [validate, expected, chosen, matched] at validated
      nomatch validated

theorem projected_filter
    (recipient : Int) (rows : List MessageRow) :
    projectedRows recipient (rows.filter (·.recipient == recipient)) =
      projectedRows recipient rows := by
  funext id
  unfold projectedRows
  rw [List.find?_filter]
  have predicate : (fun row : MessageRow =>
      decide ((row.recipient == recipient) ∧ (row.recipient == recipient && row.id == (id : Int)))) =
      (fun row => row.recipient == recipient && row.id == (id : Int)) := by
    funext row
    apply Bool.eq_iff_iff.mpr
    simp
  rw [predicate]

theorem projected_same_recipient_rows
    (recipient : Int) {before after : List MessageRow}
    (same : before.filter (·.recipient == recipient) = after.filter (·.recipient == recipient)) :
    projectedRows recipient before = projectedRows recipient after := by
  rw [← projected_filter recipient before, same, projected_filter]

attribute [spec_entry] projected_insert projected_insert_other projected_missing reserve_projects validate_projects retire_projects
  complete_projects stop_projects clean_projects validate_append projected_filter projected_same_recipient_rows

end Queue

attribute [guide_entry] Queue.validate_append
