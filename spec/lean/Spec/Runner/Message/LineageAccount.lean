import Spec.Runner.Message.Lineage

open Storage (MessageRow)

namespace Queue

theorem validate_of_reserved_row {rows : List MessageRow} {r : Reservation} {row : MessageRow}
    (snapshot : Snapshot rows r.recipient) (member : row ∈ Messaging.sqlQueue r.recipient rows)
    (matched : matchesReservation r row = true) (nonnegative : 0 ≤ r.written)
    (beforeFinal : r.written < r.total) : validate rows r = .ok () := by
  have total : row.previewTotal = r.total := by
    have fields : row.id = r.id ∧ row.recipient = r.recipient ∧ row.previewTotal = r.total ∧
        row.previewWritten = r.written ∧ row.previewReservedAt = some r.reservedAt := by
      simpa [matchesReservation, and_assoc] using matched
    exact fields.2.2.1
  have positive : 0 < row.previewTotal := by omega
  let reserved := fun row : MessageRow => decide (0 < row.previewTotal)
  have head : Messaging.sqlHead r.recipient rows = some row := by
    unfold Messaging.sqlHead
    change (match (Messaging.sqlQueue r.recipient rows).find? reserved with
      | some selected => some selected
      | none => _) = some row
    cases selected : (Messaging.sqlQueue r.recipient rows).find? reserved with
    | none =>
      have absent := List.find?_eq_none.mp selected row member
      simp [reserved, positive] at absent
    | some candidate =>
      have candidatePositive : 0 < candidate.previewTotal :=
        of_decide_eq_true (List.find?_some (p := reserved) selected)
      exact congrArg some (snapshot.uniqueReservation candidate (List.mem_of_find?_eq_some selected)
        row member candidatePositive positive)
  simp [validate, checkProgress, expected, head, matched, Int.not_lt.mpr nonnegative,
    Int.not_le.mpr beforeFinal]

theorem validate_advanced {rows after : List MessageRow} {r : Reservation} {completedAt : String}
    (snapshot : Snapshot rows r.recipient) (committed : complete rows r completedAt = .ok after)
    (intermediate : r.written + 1 < r.total) :
    validate after { r with written := r.written + 1 } = .ok () := by
  cases checked : checkProgress r false with
  | error cause =>
    simp only [complete, checked] at committed
    cases committed
  | ok checkedValue =>
    have nonnegative : 0 ≤ r.written := by
      by_cases negative : r.written < 0
      · simp [checkProgress, negative] at checked
      · omega
    have notFinal : r.written + 1 ≠ r.total := by omega
    cases head : Messaging.sqlHead r.recipient rows with
    | none =>
      simp only [complete, checked, expected, head] at committed
      cases committed
    | some row =>
      by_cases matched : matchesReservation r row = true
      · have selected := Messaging.sqlHead_agrees r.recipient rows
        rw [head] at selected
        have member := List.mem_filter.mp selected.1
        let advanced := { r with written := r.written + 1 }
        let updated := { row with previewWritten := r.written + 1 }
        have changed : replace rows updated = after := by
          have rejected : (r.written + 1 == r.total) = false := by simpa using notFinal
          simp only [complete, checked, expected, head, matched, rejected, ↓reduceIte,
            Bool.false_eq_true] at committed
          exact Except.ok.inj committed
        have carried : updated ∈ Messaging.sqlQueue advanced.recipient after := by
          rw [← changed]
          apply List.mem_filter.mpr
          refine ⟨List.mem_map.mpr ⟨row, member.1, ?_⟩, member.2⟩
          simp [updated]
        have fields : row.id = r.id ∧ row.recipient = r.recipient ∧ row.previewTotal = r.total ∧
            row.previewWritten = r.written ∧ row.previewReservedAt = some r.reservedAt := by
          simpa [matchesReservation, and_assoc] using matched
        exact validate_of_reserved_row (complete_preserves_snapshot r completedAt snapshot committed)
          carried (by simp [matchesReservation, updated, fields.1, fields.2.1, fields.2.2.1,
            fields.2.2.2.2]) (by change 0 ≤ r.written + 1; omega) intermediate
      · simp only [complete, checked, expected, head, matched] at committed
        cases committed

end Queue

namespace Runner

def State.NoAwaitingLiteral (state : State) : Prop :=
  ∀ id write part, (id, Request.ptyWrite write) ∈ state.awaiting →
    write.target = .message part → write.stage = .literal → False

theorem MessageLineage.noAwaitingLiteral {state : State} (lineage : MessageLineage state)
    (inactive : state.notification = none) : state.NoAwaitingLiteral := by
  intro id write part member target stage
  obtain ⟨active, present, _⟩ := lineage.awaitingLiteral id write part member target stage
  rw [inactive] at present
  cases present

theorem MessageLineage.journal {before after : State} {turn : Turn} {action : MessageAction}
    {rows : MessageRows before.queued action after.queued}
    (lineage : MessageLineage after) : MessageLineage (journal before after turn action rows) := by
  exact lineage.reframe ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ h => h, fun _ h => h, rfl, rfl,
    Nat.le_refl _, ⟨[], by simp [Runner.journal], by simp⟩⟩

theorem fence_messageLineage {state : State} {owner : Lifecycle.Ownership}
    (lineage : MessageLineage state) (noLiteral : state.NoAwaitingLiteral) :
    MessageLineage (fence state owner).1 where
  frozenValid := by simp [fence]
  pendingOwner := by simp [fence]
  activeTarget := by simp [fence]
  activeEffect := by simp [fence]
  activeProgress := by simp [fence]
  awaitingLiteral id write part found target stage := (noLiteral id write part found target stage).elim
  awaitingKey := lineage.awaitingKey
  closingSeen := lineage.closingSeen
  enterSeen := by simp [fence]
  awaitingOrder := lineage.awaitingOrder
  awaitingStage := lineage.awaitingStage
  singleLiteral := lineage.singleLiteral
  messageWriteOrder := lineage.messageWriteOrder

theorem requestAccount_messageLineage {state : State} {turn : Turn} {pending : Accounting} {budget : Nat}
    (lineage : MessageLineage state) :
    MessageLineage (request state turn (.account pending budget)).state := by
  let next := (request state turn (.account pending budget)).state
  have previous (id : RequestId) (write : WriteRequest)
      (found : (id, Request.ptyWrite write) ∈ next.awaiting) :
      (id, Request.ptyWrite write) ∈ state.awaiting := by
    change (id, Request.ptyWrite write) ∈
      (if (request state turn (.account pending budget)).response == .outstanding then
        state.awaiting ++ [(state.nextId, Request.account pending budget)] else state.awaiting) at found
    split at found
    · simpa using found
    · exact found
  exact {
    frozenValid := lineage.frozenValid
    pendingOwner := lineage.pendingOwner
    activeTarget := lineage.activeTarget
    activeEffect := lineage.activeEffect
    activeProgress := lineage.activeProgress
    awaitingLiteral := fun id write part found => lineage.awaitingLiteral id write part (previous id write found)
    awaitingKey := fun id write part found => lineage.awaitingKey id write part (previous id write found)
    closingSeen := lineage.closingSeen
    enterSeen := lineage.enterSeen
    awaitingOrder := by
      intro id write part found target
      obtain ⟨attempt, channel, occurrence⟩ := lineage.awaitingOrder id write part (previous id write found) target
      exact ⟨attempt, channel, Nat.lt_succ_of_lt occurrence⟩
    awaitingStage := fun id write part found => lineage.awaitingStage id write part (previous id write found)
    singleLiteral := fun id first otherId other firstPart otherPart found also =>
      lineage.singleLiteral id first otherId other firstPart otherPart (previous id first found)
        (previous otherId other also)
    messageWriteOrder := by
      intro record found part target
      obtain ⟨attempt, older | ⟨channel, occurrence⟩⟩ := lineage.messageWriteOrder record found part target
      · exact ⟨attempt, .inl older⟩
      · exact ⟨attempt, .inr ⟨channel, Nat.lt_succ_of_lt occurrence⟩⟩ }

private theorem recordedAccounting_messageLineage {state : State} {pending : Accounting}
    {rows : List MessageRow} (lineage : MessageLineage state) (inactive : state.notification = none)
    (matching : ∀ frozen, state.frozen = some frozen → frozen.reservation = pending.reservation)
    (committed : Queue.complete state.queued pending.reservation pending.completedAt = .ok rows) :
    MessageLineage { state with
      queued := rows
      queueSnapshot := fun key => Queue.complete_preserves_snapshot pending.reservation pending.completedAt
        (state.queueSnapshot key) committed
      pending := none
      frozen := state.frozen.bind fun prior =>
        let next := { prior.reservation with written := prior.reservation.written + 1 }
        if next.written < next.total then some { prior with reservation := next } else none } where
  frozenValid := by
    intro frozen found
    cases present : state.frozen with
    | none => simp [present] at found
    | some prior =>
      have same := matching prior present
      let next := { prior.reservation with written := prior.reservation.written + 1 }
      change (state.frozen.bind fun old =>
        if old.reservation.written + 1 < old.reservation.total then
          some { old with reservation := { old.reservation with written := old.reservation.written + 1 } }
        else none) = some frozen at found
      by_cases advanced : prior.reservation.written + 1 < prior.reservation.total
      · have eq : { prior with reservation := next } = frozen := by
          simpa [present, Option.bind, advanced, next] using found
        subst frozen
        refine ⟨(lineage.frozenValid prior present).1, ?_⟩
        change Queue.validate rows next = .ok ()
        have intermediate : pending.reservation.written + 1 < pending.reservation.total := by rwa [← same]
        simpa [next, same] using Queue.validate_advanced (state.queueSnapshot pending.reservation.recipient)
          committed intermediate
      · simp [present, Option.bind, advanced] at found
  pendingOwner := by simp
  activeTarget := lineage.activeTarget
  activeEffect := lineage.activeEffect
  activeProgress := lineage.activeProgress
  awaitingLiteral id write part found target stage :=
    (lineage.noAwaitingLiteral inactive id write part found target stage).elim
  awaitingKey := lineage.awaitingKey
  closingSeen := lineage.closingSeen
  enterSeen := lineage.enterSeen
  awaitingOrder := lineage.awaitingOrder
  awaitingStage := lineage.awaitingStage
  singleLiteral := lineage.singleLiteral
  messageWriteOrder := lineage.messageWriteOrder

@[spec_entry] theorem applyAccounting_messageLineage (state : State) (pending : Accounting) (reply : Response)
    (lineage : MessageLineage state) (inactive : state.notification = none)
    (matching : ∀ frozen, state.frozen = some frozen → frozen.reservation = pending.reservation) :
    MessageLineage (applyAccounting state pending reply).1 := by
  have noLiteral := lineage.noAwaitingLiteral inactive
  unfold applyAccounting
  repeat' first
    | exact lineage
    | exact fence_messageLineage (owner := pending.owner) lineage noLiteral
    | exact recordedAccounting_messageLineage lineage inactive matching (by assumption)
    | exact fence_messageLineage
        (recordedAccounting_messageLineage lineage inactive matching (by assumption)) noLiteral
    | split

theorem journalAccount_messageLineage (state : State) (turn : Turn) (pending : Accounting) (budget : Nat)
    (lineage : MessageLineage state) (inactive : state.notification = none)
    (matching : ∀ frozen, state.frozen = some frozen → frozen.reservation = pending.reservation) :
    let sent := request state turn (.account pending budget)
    MessageLineage (journal sent.state (applyAccounting sent.state pending sent.response).1 turn
      (.account pending sent.response) (applyAccounting_rowEffect sent.state pending sent.response)) :=
  (applyAccounting_messageLineage _ _ _ (requestAccount_messageLineage lineage) inactive matching).journal

@[spec_entry] theorem completeNotification_messageLineage (state : State) (turn : Turn) (active : Notification)
    (part : MessagePart) (lineage : MessageLineage state) (present : state.notification = some active)
    (effective : active.effective = true) (target : active.write.target = .message part)
    (noLiteral : state.NoAwaitingLiteral)
    (matching : ∀ frozen, state.frozen = some frozen → frozen.reservation = active.reservation) :
    MessageLineage (completeNotification state turn active part).1 := by
  have partMatches : state.previewPart active.reservation = part :=
    WriteTarget.message.inj ((lineage.activeTarget active present).symm.trans target)
  have seen : state.previewSeen part state.requestChannel active.write.attempt = true := by
    rw [← partMatches, ← lineage.activeEffect active present]
    exact effective
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
  let occupied : Occupied := { part }
  let sender := (state.queued.find? (·.id == part.message)).map (·.sender)
  let enter := sender.map fun id =>
    { part
      sender := id
      attempt := active.write.attempt
      literalBoundary := (snapshot state).screenSeq
      bracketed := active.write.literal.bracketed : EnterAuthority }
  let next := { state with pending := some pending, notification := none, occupied := some occupied, enter }
  let installed := journal state next turn (.complete pending)
  have staged : MessageLineage next := {
    frozenValid := lineage.frozenValid
    pendingOwner := by
      intro current found
      change some pending = some current at found
      cases found
      rfl
    activeTarget := by simp [next]
    activeEffect := by simp [next]
    activeProgress := by simp [next]
    awaitingLiteral := fun id write part found target stage => (noLiteral id write part found target stage).elim
    awaitingKey := lineage.awaitingKey
    closingSeen := lineage.closingSeen
    enterSeen := by
      intro authority found
      change enter = some authority at found
      cases senderKnown : sender with
      | none => simp [enter, senderKnown] at found
      | some senderId =>
        simp only [enter, senderKnown, Option.map_some, Option.some.injEq] at found
        subst authority
        exact seen
    awaitingOrder := lineage.awaitingOrder
    awaitingStage := lineage.awaitingStage
    singleLiteral := lineage.singleLiteral
    messageWriteOrder := lineage.messageWriteOrder }
  unfold completeNotification
  change MessageLineage (if installed.owns turn && !turn.shutdown then _ else (installed, [])).1
  split
  · exact journalAccount_messageLineage installed turn pending 0 staged.journal rfl matching
  · exact staged.journal

@[spec_entry] theorem servicePending_messageLineage (state : State) (turn : Turn) (due : Due)
    (lineage : MessageLineage state)
    (inactive : ∀ pending, state.pending = some pending → state.notification = none)
    (matching : ∀ pending frozen, state.pending = some pending → state.frozen = some frozen →
      frozen.reservation = pending.reservation) :
    MessageLineage (servicePending state turn due).1 := by
  unfold servicePending
  simp only [Id.run, Pure.pure]
  split
  · rename_i pending present
    split
    · exact (fence_messageLineage lineage (lineage.noAwaitingLiteral (inactive pending present))).journal
    · split
      · rename_i operation selected
        have exactRequest : operation = .account pending 0 := by
          simp [accountingRequest, present] at selected
          exact selected.2.symm
        subst operation
        exact journalAccount_messageLineage state turn pending 0 lineage (inactive pending present)
          (fun frozen => matching pending frozen present)
      · exact lineage
  · exact lineage

end Runner
