import Spec.Runner.Message.Literal
import Spec.Runner.Message.Accounting
import Spec.Runner.Message.Stop
import Spec.Runner.Message.Requests
import Spec.Runner.Message.Lineage
import Spec.Runner.Coherence

namespace Runner

private theorem stopped_unknown_effect (active : ActiveWrite) (write : WriteRequest) (result : WriteResult)
    (id : RequestId) (stopped : active.advance write result = .ok (.stopped true)) :
    (⟨id, write, result⟩ : WriteRecord).possiblyEffective = true := by
  cases result with
  | possibleIO => rfl
  | accepted count =>
    by_cases empty : count = 0
    · simp only [ActiveWrite.advance, empty, ite_true] at stopped
      split at stopped <;> (first | contradiction | cases stopped)
    · simp [WriteRecord.possiblyEffective, Nat.pos_of_ne_zero empty]
  | failed =>
    simp only [ActiveWrite.advance] at stopped
    split at stopped <;> (first | contradiction | cases stopped)
  | noIO =>
    cases target : active.target <;> simp [ActiveWrite.advance, target] at stopped <;>
      split at stopped <;> cases stopped

theorem resolveNotificationWrite_validated_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (active : Notification) (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (running : state.status = .running) (unfenced : state.fenced = false) (idleAccounting : state.pending = none)
    (inProgress : state.notification = some active)
    (frozen : ∃ pin, state.frozen = some pin ∧ pin.reservation = active.reservation)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (authority : RequestAuthority) (checked : ValidatedPreview authority.owner authority.observedOwner authority.paneLocked)
    (owner : authority.owner = state.scenario.owner) (authorized : checked.reservation = active.reservation)
    (target : active.reservation.recipient = projection.key.recipient) (positive : 0 < active.reservation.id)
    (priorRows : ∃ appended, state.queued = checked.rows ++ appended)
    (covered : ∀ row ∈ Messaging.sqlQueue active.reservation.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (stage : write.stage = .literal)
    (addressed : write.target = .message ⟨projection.key, active.reservation.id,
      (active.reservation.plan (projection.owner state.scenario.owner) projection.reservationTime).part⟩)
    (valid : ∃ next, active.write.advance write result = .ok next)
    (effectHistory : active.effective = messageAttemptSeen ⟨projection.key, active.reservation.id,
      (active.reservation.plan (projection.owner state.scenario.owner) projection.reservationTime).part⟩
      state.writes ⟨id, write, result⟩) :
    projection.Advance state (resolveNotificationWrite state turn active id write result).1 := by
  have validated : Queue.validate state.queued active.reservation = .ok () := by
    obtain ⟨added, rows⟩ := priorRows
    rw [rows, ← authorized]
    exact Queue.validate_append added checked.reservation checked.validated
  have logged := fun next sameReservation effective => notificationRecord_advance projection state turn id write result
    active next running unfenced idleAccounting inProgress sameReservation effective database recipient authority checked
    owner authorized target positive priorRows covered stage addressed effectHistory
  refine resolveNotificationWrite_advance projection state turn active id write result _ addressed valid logged ?_ ?_
  · intro next _
    let completed := { active with write := next, effective := true }
    let written := notificationRecord state turn id write result completed
    have phase : written.messagePhase = .writing completed.reservation := by
      simp [written, completed, notificationRecord, recordWrite, journal, State.messagePhase, running, unfenced,
        idleAccounting]
    exact completeNotification_advance projection written turn completed _ database.symm recipient.symm target
      running unfenced phase frozen validated covered
  · intro unknown stopped
    let updated := { active with effective := active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective }
    let written := notificationRecord state turn id write result updated
    have pinned : state.frozen.map (·.reservation) = some active.reservation := by
      obtain ⟨pin, installed, same⟩ := frozen
      simp [installed, same]
    apply stopNotification_advance projection written turn updated unknown database.symm recipient.symm target running
      unfenced idleAccounting rfl pinned validated covered
    intro possible _
    have effective := stopped_unknown_effect active.write write result id (possible ▸ stopped)
    simp [updated, effective]

attribute [spec_entry] resolveNotificationWrite_validated_advance

theorem resolveNotificationWrite_authorized_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (active : Notification) (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (running : state.status = .running) (unfenced : state.fenced = false) (idleAccounting : state.pending = none)
    (inProgress : state.notification = some active)
    (frozen : ∃ pin, state.frozen = some pin ∧ pin.reservation = active.reservation)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (target : active.reservation.recipient = projection.key.recipient)
    (authority : state.literalAuthority id active)
    (covered : ∀ row ∈ Messaging.sqlQueue active.reservation.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (stage : write.stage = .literal) (sameTarget : write.target = active.write.target)
    (attempt : write.attempt = active.write.attempt) (offset : write.offset = active.write.offset)
    (bytes : write.bytes = active.write.literal.bytes.drop active.write.offset)
    (addressed : active.write.target = .message ⟨projection.key, active.reservation.id,
      (active.reservation.plan (projection.owner state.scenario.owner) projection.reservationTime).part⟩)
    (valid : Response.matches (.ptyWrite write) (.write result) = true)
    (effectHistory : active.effective = messageAttemptSeen ⟨projection.key, active.reservation.id,
      (active.reservation.plan (projection.owner state.scenario.owner) projection.reservationTime).part⟩
      state.writes ⟨id, write, result⟩) :
    projection.Advance state (resolveNotificationWrite state turn active id write result).1 := by
  obtain ⟨issued, checked, _, _, authorized, owner, priorRows⟩ := authority
  obtain ⟨row, member, matched, _, _⟩ := Queue.validated_reservation checked.validated
  have exactId : row.id = checked.reservation.id := by
    have exactFields : row.id = checked.reservation.id ∧ row.recipient = checked.reservation.recipient ∧
        row.previewTotal = checked.reservation.total ∧ row.previewWritten = checked.reservation.written ∧
        row.previewReservedAt = some checked.reservation.reservedAt := by
      simpa [Queue.matchesReservation, and_assoc] using matched
    exact exactFields.1
  have positive := (checked.snapshot checked.reservation.recipient).generated row member
  rw [exactId, authorized] at positive
  exact resolveNotificationWrite_validated_advance projection state turn active id write result running unfenced
    idleAccounting inProgress frozen database recipient issued checked owner authorized target positive priorRows covered
    stage (sameTarget.trans addressed) (activeWrite_advance_valid active.write write result sameTarget stage attempt offset bytes valid)
    effectHistory

attribute [spec_entry] resolveNotificationWrite_authorized_advance

theorem lateLiteral_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (reply : Reply) (write : WriteRequest) (result : WriteResult) (part : MessagePart)
    (lineage : MessageLineage state) (coherent : ReservationCoherent state)
    (running : state.status = .running) (unfenced : state.fenced = false)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (operation : reply.request = .ptyWrite write) (waiting : (reply.id, reply.request) ∈ state.awaiting)
    (target : write.target = .message part) (stage : write.stage = .literal)
    (observed : writeResult reply.response = some result) (valid : turn.validReplySupply = true)
    (present : reply ∈ turn.replies)
    (covered : ∀ row ∈ Messaging.sqlQueue state.scenario.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    let filtered := { state with awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
    ∃ active, filtered.notification = some active ∧ projection.Advance filtered
      (resolveNotificationWrite filtered turn active reply.id write result).1 := by
  have queuedReply : (reply.id, .ptyWrite write) ∈ state.awaiting := by simpa [operation] using waiting
  obtain ⟨active, installed, authority, channel, pinned⟩ := lineage.awaitingLiteral reply.id write part
    queuedReply target stage
  obtain ⟨pin, frozen, exactReservation⟩ := coherent.activeFrozen active installed
  have activeRecipient := (lineage.frozenValid pin frozen).1
  rw [exactReservation] at activeRecipient
  have localCoverage : ∀ row ∈ Messaging.sqlQueue active.reservation.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps := by simpa only [activeRecipient] using covered
  have progress := Queue.validated_reservation (lineage.frozenValid pin frozen).2
  obtain ⟨_, _, _, nonnegative, _⟩ := progress
  have partIndex : (active.reservation.written + 1).toNat = active.reservation.written.toNat + 1 := by
    rw [exactReservation] at nonnegative
    omega
  let projectedPart : MessagePart := ⟨projection.key, active.reservation.id,
    (active.reservation.plan (projection.owner state.scenario.owner) projection.reservationTime).part⟩
  have projected : state.previewPart active.reservation = projectedPart := by
    simp only [State.previewPart, projectedPart, Queue.Reservation.plan, Messaging.Plan.part, partIndex]
    rw [activeRecipient, ← database, ← recipient]
  have addressed : active.write.target = .message projectedPart := (lineage.activeTarget active installed).trans
    (congrArg WriteTarget.message projected)
  have effective : active.effective = messageAttemptSeen projectedPart state.writes ⟨reply.id, write, result⟩ := by
    rw [lineage.activeEffect active installed, projected]
    unfold State.previewSeen
    symm
    exact messageAttemptSeen_reissue projectedPart state.writes _ _ channel pinned.attempt
  have idle : state.pending = none := by
    cases pending : state.pending with
    | none => rfl
    | some value => rw [coherent.exclusive value pending] at installed; contradiction
  have supplied : Response.matches (.ptyWrite write) reply.response = true := by
    have checked := (List.all_eq_true.mp (Bool.and_eq_true_iff.mp valid).2) reply present
    simpa only [operation] using checked
  have resultMatches := writeResult_matches write reply.response result supplied observed
  exact ⟨active, installed,
    resolveNotificationWrite_authorized_advance projection _ turn active reply.id write result running unfenced idle
      installed ⟨pin, frozen, exactReservation⟩ database recipient (activeRecipient.trans recipient.symm)
      authority localCoverage stage pinned.target pinned.attempt pinned.offset pinned.bytes addressed resultMatches effective⟩

attribute [spec_entry] lateLiteral_advance

end Runner
