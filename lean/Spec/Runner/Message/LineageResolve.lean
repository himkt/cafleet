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

private theorem pendingWrite_data (active : Notification) (write : WriteRequest) (result : WriteResult)
    (next : ActiveWrite) (id : RequestId) (prior : 0 < active.write.offset → active.effective = true)
    (pin : LiteralPin active write) (valid : Response.matches (.ptyWrite write) (.write result) = true)
    (produced : active.write.advance write result = .ok (.pending next)) :
    next.target = active.write.target ∧ next.attempt = active.write.attempt ∧
      (0 < next.offset → (active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective) = true) := by
  obtain ⟨target, stage, attempt, offset, bytes⟩ := pin
  cases result with
  | noIO =>
    cases shape : active.write.target <;> simp [ActiveWrite.advance, target, stage, attempt, offset, bytes, shape] at produced
    all_goals cases produced <;> exact ⟨shape, rfl, fun progress => by simp [prior progress]⟩
  | failed | possibleIO =>
    simp [ActiveWrite.advance, target, stage, attempt, offset, bytes] at produced
    cases produced
  | accepted count =>
    have fits : count ≤ write.bytes.length := by simpa [Response.matches] using valid
    have within : ¬active.write.literal.bytes.length - active.write.offset < count := by
      simpa only [bytes, List.length_drop] using Nat.not_lt.mpr fits
    by_cases zero : count = 0
    · subst count
      simp [ActiveWrite.advance, target, stage, attempt, offset, bytes] at produced
      cases produced
      exact ⟨rfl, rfl, fun progress => by simp [prior progress]⟩
    · simp [ActiveWrite.advance, target, stage, attempt, offset, bytes, zero, within] at produced
      split at produced
      · cases produced
      · cases produced
        exact ⟨rfl, rfl, fun _ => by simp [WriteRecord.possiblyEffective, Nat.pos_of_ne_zero zero]⟩

private theorem completeWrite_data (active : Notification) (write : WriteRequest) (result : WriteResult)
    (next : ActiveWrite) (pin : LiteralPin active write) (valid : Response.matches (.ptyWrite write) (.write result) = true)
    (produced : active.write.advance write result = .ok (.complete next)) :
    next.target = active.write.target ∧ next.attempt = active.write.attempt := by
  obtain ⟨target, stage, attempt, offset, bytes⟩ := pin
  cases result with
  | noIO =>
    cases shape : active.write.target <;> simp [ActiveWrite.advance, target, stage, attempt, offset, bytes, shape] at produced
    all_goals cases produced
  | failed | possibleIO =>
    simp [ActiveWrite.advance, target, stage, attempt, offset, bytes] at produced
    cases produced
  | accepted count =>
    have fits : count ≤ write.bytes.length := by simpa [Response.matches] using valid
    have within : ¬active.write.literal.bytes.length - active.write.offset < count := by
      simpa only [bytes, List.length_drop] using Nat.not_lt.mpr fits
    by_cases zero : count = 0
    · subst count
      simp [ActiveWrite.advance, target, stage, attempt, offset, bytes] at produced
      cases produced
    · simp [ActiveWrite.advance, target, stage, attempt, offset, bytes, zero, within] at produced
      split at produced
      · cases produced
        exact ⟨rfl, rfl⟩
      · cases produced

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
    obtain ⟨target, attemptEq, progress⟩ := pendingWrite_data active write result next id
      (safe.activeProgress active installed) pinned valid observed
    simp only [resolveNotificationWrite, observed]
    exact logged { active with write := next, effective := active.effective || record.possiblyEffective }
      safe installed pinned channel past attempt unawaited rfl target attemptEq rfl progress
  | complete next =>
    have wrote := activeWrite_complete_has_effect active.write write result next id observed
    let completed := { active with write := next, effective := true }
    let written := notificationRecord state turn id write result completed
    have targetAndAttempt := completeWrite_data active write result next pinned valid observed
    have carried : MessageLineage written := logged completed safe installed pinned channel past attempt unawaited
      rfl targetAndAttempt.1 targetAndAttempt.2 (by
        change true = (active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective)
        rw [wrote, Bool.or_true]) (fun _ => rfl)
    have same : ∀ pin, written.frozen = some pin → pin.reservation = completed.reservation := by
      intro pin frozen
      obtain ⟨actual, present, same⟩ := coherent.activeFrozen active installed
      have equal : actual = pin := Option.some.inj (present.symm.trans frozen)
      simpa only [← equal] using same
    simp only [resolveNotificationWrite, observed, addressed]
    exact completeNotification_messageLineage written turn completed notificationDestination carried rfl rfl
      (targetAndAttempt.1.trans (safe.activeTarget active installed)) unawaited same
  | stopped unknown =>
    let stopped := { active with effective := active.effective || record.possiblyEffective }
    let written := notificationRecord state turn id write result stopped
    have carried : MessageLineage written := logged stopped safe installed pinned channel past attempt unawaited
      rfl rfl rfl rfl (fun progress => by simp [stopped, safe.activeProgress active installed progress])
    simp only [resolveNotificationWrite, observed]
    exact stopNotification_lineage carried (active := stopped) rfl unawaited

attribute [spec_entry] notificationRecord_lineage resolveNotificationWrite_lineage

end Runner

attribute [guide_entry] Runner.resolveNotificationWrite_lineage
