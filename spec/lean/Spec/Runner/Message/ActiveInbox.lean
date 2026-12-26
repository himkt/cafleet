import Spec.Runner.Message.Frontier
import Spec.Runner.Message.LineageFresh
import Spec.Runner.Message.LineageReserve
import Spec.Runner.Message.LineageService
import Spec.Runner.Message.Reachable
import Spec.Runner.Message.Stop

namespace Runner

private theorem inboxPending_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (due : Due) (lineage : MessageLineage state)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient) :
    projection.Advance state (servicePending state turn { due with regular := false }).1 := by
  have noRequest : accountingRequest state turn { due with regular := false } = none := by
    cases pending : state.pending <;> simp [accountingRequest, pending]
  unfold servicePending
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i pending present
    split
    · by_cases running : state.status = .running
      · have owner := lineage.pendingOwner pending present
        rw [owner]
        exact stop_fence_advance projection state turn database.symm recipient.symm running
      · let after := (fence state pending.owner).1
        have beforePhase : state.messagePhase = .down := by simp [State.messagePhase, running]
        have afterPhase : after.messagePhase = .down := by simp [after, fence, State.messagePhase, running]
        apply journal_advance projection state after turn .fence .unchanged rfl
        have none : projection.eventsAt (messageMicrostep state after turn .fence .unchanged) = none := by
          simp [MessageProjection.eventsAt, messageMicrostep, guard, database, recipient, afterPhase]
        rw [none]
        have view : projection.view after = projection.view state := by
          have scenario : after.scenario = state.scenario := rfl
          have queued : after.queued = state.queued := rfl
          simp only [MessageProjection.view, scenario, queued, afterPhase, beforePhase]
        rw [view]
        exact .stutter
    · rw [noRequest]
      exact .refl projection state
  · exact .refl projection state

private structure InboxStable (before after : State) : Prop where
  scenario : after.scenario = before.scenario
  queued : after.queued = before.queued
  status : after.status = before.status
  fenced : after.fenced = before.fenced

private theorem InboxStable.trans (first : InboxStable before middle) (second : InboxStable middle after) :
    InboxStable before after :=
  ⟨second.scenario.trans first.scenario, second.queued.trans first.queued,
    second.status.trans first.status, second.fenced.trans first.fenced⟩

private theorem enter_stable (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    InboxStable state (serviceEnter state turn due editor).1 := by
  have resolved (id : RequestId) (write : WriteRequest) (result : WriteResult) :
      InboxStable state
        (resolveEnter (request state turn (.ptyWrite write) (due := due)).state turn id write result) := by
    unfold resolveEnter
    dsimp only
    split <;> exact ⟨rfl, rfl, rfl, rfl⟩
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact ⟨rfl, rfl, rfl, rfl⟩ | exact resolved _ _ _ | split

private theorem ordinary_stable (state : State) (turn : Turn) (editor : Editor.Inspection)
    (owns : Bool) : InboxStable state (serviceOrdinary state turn editor owns).1 := by
  unfold serviceOrdinary
  dsimp only
  repeat' first | exact ⟨rfl, rfl, rfl, rfl⟩ | split

@[spec_entry] theorem serviceInbox_supported (projection : MessageProjection) (prepared : PreparedInbox)
    (turn : Turn) (lineage : MessageLineage prepared.state) (coherent : ReservationCoherent prepared.state)
    (fresh : MessageFresh prepared.state) (frontier : prepared.state.authorityFrontier)
    (valid : turn.validReplySupply = true)
    (database : projection.key.database = prepared.state.scenario.owner.database)
    (recipient : projection.key.recipient = prepared.state.scenario.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue prepared.state.scenario.recipient prepared.state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    MessageLineage (serviceInbox prepared turn).1 ∧ projection.Advance prepared.state (serviceInbox prepared turn).1 := by
  unfold serviceInbox
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact ⟨lineage, .refl projection _⟩
  split
  · let due := { prepared.due with regular := false }
    let accounted := (servicePending prepared.state turn due).1
    have matching (pending : Accounting) (frozen : FrozenNotification)
        (waiting : prepared.state.pending = some pending) (found : prepared.state.frozen = some frozen) :
        frozen.reservation = pending.reservation := by
      obtain ⟨backed, present, agrees⟩ := coherent.pendingFrozen pending waiting
      exact (congrArg FrozenNotification.reservation (Option.some.inj (found.symm.trans present))).trans agrees
    exact ⟨serviceOrdinary_messageLineage
        (servicePending_messageLineage prepared.state turn due lineage coherent.exclusive matching)
        turn prepared.editor true,
      (inboxPending_advance projection prepared.state turn prepared.due lineage database recipient).trans
        (serviceOrdinary_advance projection accounted turn prepared.editor true)⟩
  rename_i accounted
  have idle : prepared.state.pending = none := by simpa using accounted
  split
  · split
    · exact ⟨serviceOrdinary_messageLineage lineage turn prepared.editor _,
        serviceOrdinary_advance projection _ turn prepared.editor _⟩
    · exact ⟨lineage, .refl projection _⟩
  rename_i blocked
  have running : prepared.state.status = .running := by
    by_cases isRunning : prepared.state.status = .running
    · exact isRunning
    · simp [isRunning] at blocked
  have unfenced : prepared.state.fenced = false := by
    cases fenced : prepared.state.fenced
    · rfl
    · simp [fenced] at blocked
  split
  · exact ⟨serviceOrdinary_messageLineage lineage turn prepared.editor _,
      serviceOrdinary_advance projection _ turn prepared.editor _⟩
  let entered := (serviceEnter prepared.state turn prepared.due prepared.editor).1
  have enteredLineage : MessageLineage entered := serviceEnter_lineage lineage turn prepared.due prepared.editor
  have enteredAdvance : projection.Advance prepared.state entered :=
    serviceEnter_lineage_advance projection lineage turn prepared.due prepared.editor
  split
  · exact ⟨enteredLineage, enteredAdvance⟩
  let owns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
  let ordinary := (serviceOrdinary entered turn prepared.editor owns).1
  have served : MessageLineage ordinary := serviceOrdinary_messageLineage enteredLineage turn prepared.editor owns
  have projected : projection.Advance prepared.state ordinary :=
    enteredAdvance.trans (serviceOrdinary_advance projection entered turn prepared.editor owns)
  split
  · exact ⟨served, projected⟩
  have reservations := (enter_fields prepared.state turn prepared.due prepared.editor).trans
    (ordinary_fields entered turn prepared.editor owns)
  have fields := (enter_stable prepared.state turn prepared.due prepared.editor).trans
    (ordinary_stable entered turn prepared.editor owns)
  have ordinaryCoherent : ReservationCoherent ordinary := reservations.coherent coherent
  have ordinaryIdle : ordinary.pending = none := reservations.pending.trans idle
  have ordinaryRunning : ordinary.status = .running := fields.status.trans running
  have ordinaryUnfenced : ordinary.fenced = false := fields.fenced.trans unfenced
  have ordinaryFresh : MessageFresh ordinary := fresh.serviceEnter.serviceOrdinary
  have enteredFrontier : entered.authorityFrontier := serviceEnter_authorityFrontier frontier fresh.channel
  have enteredFresh : MessageFresh entered := fresh.serviceEnter
  have ordinaryFrontier : ordinary.authorityFrontier :=
    serviceOrdinary_authorityFrontier enteredFrontier enteredFresh.channel
  have ordinaryDatabase : projection.key.database = ordinary.scenario.owner.database :=
    database.trans (congrArg (·.owner.database) fields.scenario).symm
  have ordinaryRecipient : projection.key.recipient = ordinary.scenario.recipient :=
    recipient.trans (congrArg Scenario.recipient fields.scenario).symm
  have ordinaryCovered : ∀ row ∈ Messaging.sqlQueue ordinary.scenario.recipient ordinary.queued,
      row.createdAt ∈ projection.creationTimestamps := by
    rw [fields.scenario, fields.queued]
    exact covered
  split
  next active present =>
    obtain ⟨laterLineage, laterAdvance⟩ := advanceNotification_supported projection ordinary turn active false
      served ordinaryCoherent ordinaryFrontier present (ordinaryFresh.active active present) ordinaryRunning
      ordinaryUnfenced valid ordinaryDatabase ordinaryRecipient ordinaryCovered
    exact ⟨laterLineage, projected.trans laterAdvance⟩
  next absent =>
    split
    · obtain ⟨laterLineage, laterAdvance⟩ := startNotification_supported projection ordinary turn prepared.editor
        served ordinaryFrontier ordinaryIdle
        (Option.eq_none_iff_forall_ne_some.mpr absent) ordinaryRunning valid ordinaryDatabase ordinaryRecipient
        ordinaryCovered
      exact ⟨laterLineage, projected.trans laterAdvance⟩
    · exact ⟨served, projected⟩

end Runner
