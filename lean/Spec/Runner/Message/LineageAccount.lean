import Spec.Runner.Message.Lineage

open Storage (MessageRow)

namespace Queue

theorem validate_of_reserved_row {rows : List MessageRow} {r : Reservation} {row : MessageRow}
    (snapshot : Snapshot rows r.recipient) (member : row ∈ Messaging.sqlQueue r.recipient rows)
    (matched : matchesReservation r row = true) : validate rows r = .ok () := by
  have fields : row.id = r.id ∧ row.recipient = r.recipient ∧ row.previewReservedAt = some r.reservedAt := by
    simpa [matchesReservation, and_assoc] using matched
  have marked : row.previewReservedAt.isSome = true := by
    simp [fields.2.2]
  let reserved := fun row : MessageRow => row.previewReservedAt.isSome
  have head : Messaging.sqlHead r.recipient rows = some row := by
    unfold Messaging.sqlHead
    change (match (Messaging.sqlQueue r.recipient rows).find? reserved with
      | some selected => some selected
      | none => _) = some row
    cases selected : (Messaging.sqlQueue r.recipient rows).find? reserved with
    | none =>
      have absent := List.find?_eq_none.mp selected row member
      simp [reserved, marked] at absent
    | some candidate =>
      have candidateMarked : candidate.previewReservedAt.isSome = true :=
        List.find?_some (p := reserved) selected
      exact congrArg some (snapshot.uniqueReservation candidate (List.mem_of_find?_eq_some selected)
        row member candidateMarked marked)
  simp [validate, expected, head, matched]
  rfl

end Queue

namespace Runner

def State.NoAwaitingLiteral (state : State) : Prop :=
  ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ state.awaiting →
    write.target = .message notificationDestination → write.stage = .literal → False

theorem MessageLineage.noAwaitingLiteral {state : State} (lineage : MessageLineage state)
    (inactive : state.notification = none) : state.NoAwaitingLiteral := by
  intro id write notificationDestination member target stage
  obtain ⟨active, present, _⟩ := lineage.awaitingLiteral id write notificationDestination member target stage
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
  awaitingLiteral id write notificationDestination found target stage := (noLiteral id write notificationDestination found target stage).elim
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
    awaitingLiteral := fun id write notificationDestination found => lineage.awaitingLiteral id write notificationDestination (previous id write found)
    awaitingKey := fun id write notificationDestination found => lineage.awaitingKey id write notificationDestination (previous id write found)
    closingSeen := lineage.closingSeen
    enterSeen := lineage.enterSeen
    awaitingOrder := by
      intro id write notificationDestination found target
      obtain ⟨attempt, channel, occurrence⟩ := lineage.awaitingOrder id write notificationDestination (previous id write found) target
      exact ⟨attempt, channel, Nat.lt_succ_of_lt occurrence⟩
    awaitingStage := fun id write notificationDestination found => lineage.awaitingStage id write notificationDestination (previous id write found)
    singleLiteral := fun id first otherId other firstDestination otherDestination found also =>
      lineage.singleLiteral id first otherId other firstDestination otherDestination (previous id first found)
        (previous otherId other also)
    messageWriteOrder := by
      intro record found notificationDestination target
      obtain ⟨attempt, older | ⟨channel, occurrence⟩⟩ := lineage.messageWriteOrder record found notificationDestination target
      · exact ⟨attempt, .inl older⟩
      · exact ⟨attempt, .inr ⟨channel, Nat.lt_succ_of_lt occurrence⟩⟩ }

private theorem recordedAccounting_messageLineage {state : State} {pending : Accounting}
    {rows : List MessageRow} (lineage : MessageLineage state) (inactive : state.notification = none)
    (committed : Queue.complete state.queued pending.reservation pending.completedAt = .ok rows) :
    MessageLineage { state with
      queued := rows
      queueSnapshot := fun key => Queue.complete_preserves_snapshot pending.reservation pending.completedAt
        (state.queueSnapshot key) committed
      pending := none
      frozen := none } where
  frozenValid := by simp
  pendingOwner := by simp
  activeTarget := lineage.activeTarget
  activeEffect := lineage.activeEffect
  activeProgress := lineage.activeProgress
  awaitingLiteral id write notificationDestination found target stage :=
    (lineage.noAwaitingLiteral inactive id write notificationDestination found target stage).elim
  awaitingKey := lineage.awaitingKey
  closingSeen := lineage.closingSeen
  enterSeen := lineage.enterSeen
  awaitingOrder := lineage.awaitingOrder
  awaitingStage := lineage.awaitingStage
  singleLiteral := lineage.singleLiteral
  messageWriteOrder := lineage.messageWriteOrder

@[spec_entry] theorem applyAccounting_messageLineage (state : State) (pending : Accounting) (reply : Response)
    (lineage : MessageLineage state) (inactive : state.notification = none)
    (_matching : ∀ frozen, state.frozen = some frozen → frozen.reservation = pending.reservation) :
    MessageLineage (applyAccounting state pending reply).1 := by
  have noLiteral := lineage.noAwaitingLiteral inactive
  unfold applyAccounting
  repeat' first
    | exact lineage
    | exact fence_messageLineage (owner := pending.owner) lineage noLiteral
    | exact recordedAccounting_messageLineage lineage inactive (by assumption)
    | exact fence_messageLineage
        (recordedAccounting_messageLineage lineage inactive (by assumption)) noLiteral
    | split

theorem journalAccount_messageLineage (state : State) (turn : Turn) (pending : Accounting) (budget : Nat)
    (lineage : MessageLineage state) (inactive : state.notification = none)
    (matching : ∀ frozen, state.frozen = some frozen → frozen.reservation = pending.reservation) :
    let sent := request state turn (.account pending budget)
    MessageLineage (journal sent.state (applyAccounting sent.state pending sent.response).1 turn
      (.account pending sent.response) (applyAccounting_rowEffect sent.state pending sent.response)) :=
  (applyAccounting_messageLineage _ _ _ (requestAccount_messageLineage lineage) inactive matching).journal

@[spec_entry] theorem completeNotification_messageLineage (state : State) (turn : Turn) (active : Notification)
    (notificationDestination : MessageTarget) (lineage : MessageLineage state) (present : state.notification = some active)
    (effective : active.effective = true) (target : active.write.target = .message notificationDestination)
    (noLiteral : state.NoAwaitingLiteral)
    (matching : ∀ frozen, state.frozen = some frozen → frozen.reservation = active.reservation) :
    MessageLineage (completeNotification state turn active notificationDestination).1 := by
  have destinationMatches : state.previewTarget active.reservation = notificationDestination :=
    WriteTarget.message.inj ((lineage.activeTarget active present).symm.trans target)
  have seen : state.previewSeen notificationDestination state.requestChannel active.write.attempt = true := by
    rw [← destinationMatches, ← lineage.activeEffect active present]
    exact effective
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
  let occupied : Occupied := { target := notificationDestination }
  let enter := notificationEnterAuthority state active notificationDestination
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
    awaitingLiteral := fun id write notificationDestination found target stage => (noLiteral id write notificationDestination found target stage).elim
    awaitingKey := lineage.awaitingKey
    closingSeen := lineage.closingSeen
    enterSeen := by
      intro authority found
      change enter = some authority at found
      obtain ⟨sameDestination, sameAttempt⟩ := notificationEnterAuthority_fields found
      rw [sameDestination, sameAttempt]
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
