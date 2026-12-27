import Spec.Runner.Message.ActiveInbox
import Spec.Runner.Message.ActiveRestart
import Spec.Runner.Message.ActiveTransport
import Spec.Runner.Message.Frontier
import Spec.Runner.Message.LineageInbox
import Spec.Runner.Message.LineageRestart
import Spec.Runner.Message.LineageService
import Spec.Runner.Message.Live
import Spec.Runner.Message.PendingClosing
import Spec.Runner.Message.PendingEntry
import Spec.Runner.Message.Reachable

namespace Runner

private theorem mandatorySupported (projection : MessageProjection)
    (history : Reachable turns effects before) (turn : Turn)
    (admitted : entryAdmissible before turn = true) (pending : Accounting) (wait : Nat)
    (selected : accountingRequest before turn (entryDue before turn) = some (.account pending wait)) :
    let prepared := prepareInbox (prepareTransport before turn).1 turn
    let state := prepared.state
    MessageLineage state → ReservationCoherent state →
    projection.key.database = state.scenario.owner.database →
    projection.key.recipient = state.scenario.recipient →
    (∀ row ∈ Messaging.sqlQueue state.scenario.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) →
    MessageLineage (serviceMandatory prepared turn pending).1 ∧
      projection.Advance state (serviceMandatory prepared turn pending).1 := by
  intro prepared state safe coherent database recipient covered
  obtain ⟨initial, _, observed, _⟩ := accountingRequest_entryFields selected
  obtain ⟨waiting, owner⟩ := accountingRequest_prepareInbox selected admitted
  have running := accountingRequest_prepareInbox_running selected admitted (history.pending_noClosing initial)
  have unfenced := accountingRequest_prepareInbox_unfenced selected admitted
  have inactive := coherent.exclusive pending waiting
  have frozen := coherent.pendingFrozen pending waiting
  have matching : ∀ notificationDestination, state.frozen = some notificationDestination → notificationDestination.reservation = pending.reservation := by
    intro notificationDestination present
    obtain ⟨actual, installed, same⟩ := frozen
    exact (congrArg FrozenNotification.reservation (Option.some.inj (present.symm.trans installed))).trans same
  refine ⟨serviceMandatory_messageLineage prepared turn pending safe inactive matching, ?_⟩
  obtain ⟨notificationDestination, present, same⟩ := frozen
  have checked := safe.frozenValid notificationDestination present
  rw [same] at checked
  exact serviceMandatory_advance projection prepared turn pending database.symm recipient.symm
    (checked.1.trans recipient.symm) (safe.pendingOwner pending waiting)
    (observed.trans (congrArg OwnerObservation.verified owner.symm))
    running unfenced waiting inactive checked.2 (by rw [checked.1]; exact covered)

private theorem serviceSupported (projection : MessageProjection)
    (history : Reachable turns effects before) (turn : Turn) (admitted : Admissible before turn)
    (lineage : MessageLineage before) (fresh : MessageFresh before)
    (database : projection.key.database = before.scenario.owner.database)
    (recipient : projection.key.recipient = before.scenario.recipient)
    (covered : RecipientCreationCovered projection.key.recipient projection.creationTimestamps before.queued)
    (incoming : RecipientCreationCovered projection.key.recipient projection.creationTimestamps turn.inserts) :
    projection.Advance before (service before turn).1 ∧ MessageLineage (service before turn).1 := by
  have allowed : entryAdmissible before turn = true := (Bool.and_eq_true_iff.mp admitted).1
  have valid : turn.validReplySupply = true := by
    simp only [entryAdmissible, Bool.and_eq_true] at allowed
    exact allowed.1.1.1.2
  let transported := (prepareTransport before turn).1
  have consistent := history.reservation_coherent
  have coherent : ReservationCoherent transported := (transport_coherent before turn consistent).1
  obtain ⟨transport, safe, coverage, live⟩ :=
    activeTransport projection before turn admitted lineage consistent fresh database recipient covered incoming
      history.notificationLive
  have opened := Identity.reopen_key before turn allowed
  have db : projection.key.database = transported.scenario.owner.database := by
    rw [show transported.scenario = _ from Identity.transport_scenario before turn]
    exact database.trans (congrArg RecipientKey.database opened.symm)
  have address : projection.key.recipient = transported.scenario.recipient := by
    rw [show transported.scenario = _ from Identity.transport_scenario before turn]
    exact recipient.trans (congrArg RecipientKey.recipient opened.symm)
  unfold service
  dsimp only
  split
  · exact ⟨transport.trans (finishProcessLoss_active_advance projection transported turn safe coherent db address
      (fun active installed => ⟨(live active installed).1, (live active installed).2.1⟩) coverage),
      finishProcessLoss_lineage transported turn safe⟩
  split
  · refine ⟨transport.trans (beginDirectorStatus_shutdown_active_advance projection transported turn
      safe coherent db address ?_ coverage), ?_⟩
    · intro active installed
      exact ⟨(live active installed).1, (live active installed).2.1⟩
    · exact shutdown_lineage _ turn (beginDirectorStatus_messageLineage safe turn)
  · let prepared := prepareInbox transported turn
    have preparedPath : projection.Advance before prepared.state := transport.trans
      (prepareInbox_advance projection transported turn (serviceClosing_lineage_advance projection safe turn db))
    have preparedSafe := prepareInbox_lineage safe turn
    have preparedCoherent := prepareInbox_coherent coherent turn
    have preparedLive := prepareInbox_notificationLive transported turn live
    have preparedIsolated := prepareInbox_notificationIsolated transported turn live
      (prepareTransport_notificationIsolated before turn history.notificationIsolated)
    have fields := prepareInbox_fields transported turn
    have preparedDb : projection.key.database = prepared.state.scenario.owner.database := by
      rw [fields.scenario]
      exact db
    have preparedRecipient : projection.key.recipient = prepared.state.scenario.recipient := by
      rw [fields.scenario]
      exact address
    have preparedCovered : RecipientCreationCovered prepared.state.scenario.recipient
        projection.creationTimestamps prepared.state.queued := by
      rw [← preparedRecipient, fields.queued]
      exact coverage
    have publish (worked : State) (same : worked.scenario = prepared.state.scenario)
        (supported : MessageLineage worked ∧ projection.Advance prepared.state worked)
        (workedCoherent : ReservationCoherent worked) (workedLive : NotificationLive worked)
        (workedCovered : RecipientCreationCovered prepared.state.scenario.recipient
          projection.creationTimestamps worked.queued) :
        projection.Advance before (finishPrepared before worked turn prepared.drainReady).1 ∧
        MessageLineage (finishPrepared before worked turn prepared.drainReady).1 := by
      have workedDb : projection.key.database = worked.scenario.owner.database := by rw [same]; exact preparedDb
      have workedRecipient : projection.key.recipient = worked.scenario.recipient := by rw [same]; exact preparedRecipient
      have lost := finishProcessLoss_active_advance projection worked turn supported.1 workedCoherent workedDb
        workedRecipient (fun active installed => ⟨(workedLive active installed).1, (workedLive active installed).2.1⟩)
        (by rw [preparedRecipient]; exact workedCovered)
      exact ⟨preparedPath.trans (supported.2.trans (finishPrepared_advance projection before worked turn
        prepared.drainReady workedDb (fun _ => lost))),
        finishPrepared_messageLineage before worked turn prepared.drainReady supported.1⟩
    split
    · rename_i pending wait selected
      change (if prepared.state.processLost then none else accountingRequest before turn (entryDue before turn)) =
        some (.account pending wait) at selected
      have requested : accountingRequest before turn (entryDue before turn) = some (.account pending wait) := by
        by_cases dead : prepared.state.processLost = true
        · simp [dead] at selected
        · simpa [dead] using selected
      have waiting := (accountingRequest_prepareInbox requested allowed).1
      exact publish _ (Identity.mandatory_scenario prepared turn pending)
        (mandatorySupported projection history turn allowed pending wait requested
          preparedSafe preparedCoherent preparedDb preparedRecipient preparedCovered)
        (mandatory_coherent_of_pending prepared turn pending preparedCoherent waiting)
        (serviceMandatory_notificationLive prepared turn pending preparedLive preparedIsolated)
        (serviceMandatory_covered prepared turn pending preparedCovered)
    · exact publish _ (Identity.inbox_scenario prepared turn)
        (serviceInbox_supported projection prepared turn preparedSafe preparedCoherent
          (fresh.prepareTransport allowed).prepareInbox (reachable_prepared_frontier history allowed)
          valid preparedDb preparedRecipient preparedCovered)
        (inbox_coherent prepared turn preparedCoherent)
        (serviceInbox_notificationLive prepared turn preparedLive preparedIsolated)
        (serviceInbox_covered prepared turn preparedCovered)

theorem Reachable.active_supported (projection : MessageProjection)
    (history : Reachable turns effects before) (transition : step before turn emitted after)
    (database : projection.key.database = before.scenario.owner.database)
    (recipient : projection.key.recipient = before.scenario.recipient)
    (lineage : MessageLineage before) (fresh : MessageFresh before)
    (covered : ∀ row ∈ Messaging.sqlQueue before.scenario.recipient before.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (incoming : ∀ row ∈ turn.inserts, row.recipient = before.scenario.recipient →
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance before after ∧ MessageLineage after := by
  unfold step evaluate at transition
  split at transition
  · rename_i admitted
    have result : (service before turn).1 = after := congrArg Prod.fst (Except.ok.inj transition)
    rw [← result]
    apply serviceSupported projection history turn admitted lineage fresh database recipient
    · rw [recipient]
      exact covered
    · rw [recipient]
      intro row member
      obtain ⟨raw, selected⟩ := List.mem_filter.mp member
      exact incoming row raw (eq_of_beq (Bool.and_eq_true_iff.mp selected).1)
  · contradiction

theorem Reachable.active_advance (projection : MessageProjection)
    (history : Reachable turns effects before) (transition : step before turn emitted after)
    (database : projection.key.database = before.scenario.owner.database)
    (recipient : projection.key.recipient = before.scenario.recipient)
    (lineage : MessageLineage before) (fresh : MessageFresh before)
    (covered : ∀ row ∈ Messaging.sqlQueue before.scenario.recipient before.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (incoming : ∀ row ∈ turn.inserts, row.recipient = before.scenario.recipient →
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance before after :=
  (history.active_supported projection transition database recipient lineage fresh covered incoming).1

attribute [spec_entry] Reachable.active_supported Reachable.active_advance

end Runner

attribute [guide_entry] Runner.Reachable.active_supported Runner.Reachable.active_advance
