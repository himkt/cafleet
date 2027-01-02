import Spec.Runner.Message.LineageAccount
import Spec.Runner.Message.LineageStop
import Spec.Runner.Message.Literal
import Spec.Runner.Coherence

namespace Runner

private theorem seen_after_record (notificationDestination : MessageTarget) (history : List WriteRecord) (probe appended : WriteRecord)
    (seen : messageAttemptSeen notificationDestination history probe = true) :
    messageAttemptSeen notificationDestination (history ++ [appended]) probe = true := by
  let identify (entry : WriteRecord) : Nat × Nat := (entry.requestId.invocation, entry.request.attempt)
  let charge (entry : WriteRecord) : Option (Nat × Nat) :=
    if messageTarget notificationDestination.key notificationDestination.id entry.request.target && entry.possiblyEffective then
      some (identify entry) else none
  change ((history ++ [appended]).filterMap charge).contains (identify probe) = true
  change (history.filterMap charge).contains (identify probe) = true at seen
  simp only [List.filterMap_append, List.contains_append, seen, Bool.true_or]

theorem notificationRecord_lineage (state : State) (turn : Turn) (active next : Notification)
    (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (safe : MessageLineage state) (installed : state.notification = some active)
    (pinned : LiteralPin active write) (channel : id.invocation = state.requestChannel)
    (past : id.occurrence < state.occurrence) (attempt : write.attempt ≤ id.occurrence)
    (unawaited : ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ state.awaiting →
      write.target = .message notificationDestination → write.stage ≠ .literal)
    (sameReservation : next.reservation = active.reservation)
    (sameTarget : next.write.target = active.write.target) (sameAttempt : next.write.attempt = active.write.attempt)
    (effective : next.effective = (active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective))
    (progress : 0 < next.write.offset → next.effective = true) :
    MessageLineage (notificationRecord state turn id write result next) := by
  let after := notificationRecord state turn id write result next
  let record : WriteRecord := ⟨id, write, result⟩
  let notificationDestination := state.previewTarget active.reservation
  have addressed : record.request.target = .message notificationDestination := pinned.target.trans (safe.activeTarget active installed)
  have charge : after.previewSeen notificationDestination state.requestChannel active.write.attempt =
      (state.previewSeen notificationDestination state.requestChannel active.write.attempt || record.possiblyEffective) := by
    let probe : WriteRecord := ⟨⟨state.requestChannel, 0⟩, ⟨.message notificationDestination, .literal, active.write.attempt, 0, []⟩, .noIO⟩
    change messageAttemptSeen notificationDestination (state.writes ++ [record]) probe =
      (messageAttemptSeen notificationDestination state.writes probe || record.possiblyEffective)
    have sameChannel : state.requestChannel = record.requestId.invocation := channel.symm
    have track : active.write.attempt = record.request.attempt := pinned.attempt.symm
    calc
      _ = messageAttemptSeen notificationDestination (state.writes ++ [record]) record :=
        messageAttemptSeen_reissue notificationDestination _ record probe sameChannel track
      _ = (messageAttemptSeen notificationDestination state.writes record || record.possiblyEffective) :=
        messageAttemptSeen_append notificationDestination state.writes record addressed
      _ = _ := congrArg (· || record.possiblyEffective)
        (messageAttemptSeen_reissue notificationDestination state.writes record probe sameChannel track).symm
  have retains (notificationDestination : MessageTarget) (channel attempt : Nat) (seen : state.previewSeen notificationDestination channel attempt = true) :
      after.previewSeen notificationDestination channel attempt = true := seen_after_record notificationDestination state.writes _ record seen
  constructor
  · exact safe.frozenValid
  · exact safe.pendingOwner
  · intro current selected
    have same : next = current := Option.some.inj selected
    subst current
    rw [sameReservation, sameTarget]
    exact safe.activeTarget active installed
  · intro current selected
    have same : next = current := Option.some.inj selected
    subst current
    change next.effective = after.previewSeen (state.previewTarget next.reservation) state.requestChannel next.write.attempt
    rw [sameReservation, sameAttempt, effective, safe.activeEffect active installed, charge]
  · intro current selected
    have same : next = current := Option.some.inj selected
    subst current
    exact progress
  · intro pendingId pendingWrite key waiting target literal
    exact False.elim (unawaited pendingId pendingWrite key waiting target literal)
  · intro pendingId pendingWrite key waiting target stage
    exact retains key pendingId.invocation pendingWrite.attempt (safe.awaitingKey pendingId pendingWrite key waiting target stage)
  · intro closing key selected target
    exact retains key state.requestChannel closing.attempt (safe.closingSeen closing key selected target)
  · intro enter selected
    exact retains enter.target state.requestChannel enter.attempt (safe.enterSeen enter selected)
  · exact safe.awaitingOrder
  · exact safe.awaitingStage
  · exact safe.singleLiteral
  · intro entry member target matched
    change entry ∈ state.writes ++ [record] at member
    rcases List.mem_append.mp member with earlier | current
    · exact safe.messageWriteOrder entry earlier target matched
    · have exactRecord := List.mem_singleton.mp current
      subst entry
      exact ⟨attempt, Or.inr ⟨channel, past⟩⟩

theorem resolveNotificationWrite_lineage (state : State) (turn : Turn) (active : Notification)
    (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (safe : MessageLineage state) (coherent : ReservationCoherent state)
    (installed : state.notification = some active) (pinned : LiteralPin active write)
    (valid : Response.matches (.ptyWrite write) (.write result) = true)
    (channel : id.invocation = state.requestChannel) (past : id.occurrence < state.occurrence)
    (attempt : write.attempt ≤ id.occurrence)
    (unawaited : ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ state.awaiting →
      write.target = .message notificationDestination → write.stage ≠ .literal) :
    MessageLineage (resolveNotificationWrite state turn active id write result).1 := by
  obtain ⟨advanced, observed⟩ := activeWrite_advance_valid active.write write result pinned.target pinned.stage
    pinned.attempt pinned.offset pinned.bytes valid
  let record : WriteRecord := ⟨id, write, result⟩
  let notificationDestination := state.previewTarget active.reservation
  have addressed : write.target = .message notificationDestination := pinned.target.trans (safe.activeTarget active installed)
  have logged := notificationRecord_lineage state turn active (id := id) (write := write) (result := result)
  cases advanced with
  | pending next =>
    obtain ⟨target, attemptEq, offset⟩ := ActiveWrite.advance_fields observed
    have progress (positive : 0 < next.offset) : (active.effective || record.possiblyEffective) = true := by
      rcases offset with same | effective
      · exact Bool.or_eq_true_iff.mpr (.inl (safe.activeProgress active installed (same ▸ positive)))
      · exact Bool.or_eq_true_iff.mpr (.inr (effective id))
    simp only [resolveNotificationWrite, observed]
    exact logged { active with write := next, effective := active.effective || record.possiblyEffective }
      safe installed pinned channel past attempt unawaited rfl target attemptEq rfl progress
  | complete next =>
    obtain ⟨target, attemptEq, effective⟩ := ActiveWrite.advance_fields observed
    let completed := { active with write := next, effective := true }
    let written := notificationRecord state turn id write result completed
    have carried : MessageLineage written := logged completed safe installed pinned channel past attempt unawaited
      rfl target attemptEq (by
        change true = (active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective)
        rw [effective id, Bool.or_true]) (fun _ => rfl)
    have same : ∀ pin, written.frozen = some pin → pin.reservation = completed.reservation := by
      intro pin frozen
      obtain ⟨actual, present, same⟩ := coherent.activeFrozen active installed
      have equal : actual = pin := Option.some.inj (present.symm.trans frozen)
      simpa only [← equal] using same
    simp only [resolveNotificationWrite, observed, addressed]
    exact completeNotification_messageLineage written turn completed notificationDestination carried rfl rfl
      (target.trans (safe.activeTarget active installed)) unawaited same
  | stopped unknown =>
    let stopped := { active with effective := active.effective || record.possiblyEffective }
    let written := notificationRecord state turn id write result stopped
    have carried : MessageLineage written := logged stopped safe installed pinned channel past attempt unawaited
      rfl rfl rfl rfl (fun progress => by simp [stopped, safe.activeProgress active installed progress])
    simp only [resolveNotificationWrite, observed]
    exact stopNotification_lineage carried (active := stopped) rfl unawaited

attribute [spec_entry] notificationRecord_lineage resolveNotificationWrite_lineage

end Runner
