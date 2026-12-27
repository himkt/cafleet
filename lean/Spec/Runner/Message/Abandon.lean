import Spec.Runner.Message.Literal
import Spec.Runner.Message.Requests

namespace Runner

structure AbandonedLiteral (projection : MessageProjection) (state : State) (id : RequestId)
    (write : WriteRequest) (notificationDestination : MessageTarget) (active : Notification) : Prop where
  running : state.status = .running
  unfenced : state.fenced = false
  noPending : state.pending = none
  activeNotification : state.notification = some active
  database : projection.key.database = state.scenario.owner.database
  recipient : projection.key.recipient = state.scenario.recipient
  authority : state.literalAuthority id active
  reservationRecipient : active.reservation.recipient = projection.key.recipient
  positive : 0 < active.reservation.id
  covered : ∀ row ∈ Messaging.sqlQueue active.reservation.recipient state.queued,
    row.createdAt ∈ projection.creationTimestamps
  pinnedDestination : notificationDestination = ⟨projection.key, active.reservation.id⟩
  pinnedTarget : active.write.target = .message notificationDestination
  effectHistory : active.effective = messageAttemptSeen notificationDestination state.writes ⟨id, write, .possibleIO⟩

def AbandonEntryProvenance (projection : MessageProjection) (state : State) : RequestId × Request → Prop
  | (id, .ptyWrite write) =>
    match write.target with
    | .message notificationDestination =>
      if write.stage = .literal then ∃ active, AbandonedLiteral projection state id write notificationDestination active
      else messageAttemptSeen notificationDestination state.writes ⟨id, write, .possibleIO⟩ = true
    | _ => True
  | _ => True

private theorem abandonLiteral_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (id : RequestId) (write : WriteRequest) (notificationDestination : MessageTarget) (active : Notification)
    (target : write.target = .message notificationDestination) (stage : write.stage = .literal)
    (provenance : AbandonedLiteral projection state id write notificationDestination active) :
    projection.Advance state (abandonOutstandingStep turn state (id, .ptyWrite write)) := by
  obtain ⟨authority, checked, _, _, reservation, owner, previousRows⟩ := provenance.authority
  have recorded := notificationRecord_advance projection state turn id write .possibleIO active
    { active with effective := true } provenance.running provenance.unfenced provenance.noPending
    provenance.activeNotification rfl (by simp [WriteRecord.possiblyEffective]) provenance.database
    provenance.recipient authority checked owner reservation provenance.reservationRecipient provenance.positive
    previousRows provenance.covered stage (target.trans (congrArg WriteTarget.message provenance.pinnedDestination))
    (provenance.effectHistory.trans (congrArg
      (fun p => messageAttemptSeen p state.writes ⟨id, write, .possibleIO⟩) provenance.pinnedDestination))
  simpa [abandonOutstandingStep, notificationRecord, recordWrite, target, stage,
    provenance.activeNotification, provenance.pinnedTarget] using recorded

private theorem abandonLaterStage_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (id : RequestId) (write : WriteRequest) (notificationDestination : MessageTarget) (target : write.target = .message notificationDestination)
    (stage : write.stage ≠ .literal)
    (seen : messageAttemptSeen notificationDestination state.writes ⟨id, write, .possibleIO⟩ = true) :
    projection.Advance state (abandonOutstandingStep turn state (id, .ptyWrite write)) := by
  let record : WriteRecord := ⟨id, write, .possibleIO⟩
  let after := (recordWrite state id write .possibleIO).1
  have first : firstMessageEffect projection.key state.writes record = none := by
    simp [firstMessageEffect, record, target, seen]
  have step : projection.Advance state (journal state after turn (.write record)) := by
    apply journal_advance projection state after turn (.write record) .unchanged rfl
    have silent : projection.eventsAt (messageMicrostep state after turn (.write record) .unchanged) = none := by
      cases phase : state.messagePhase <;>
        simp [MessageProjection.eventsAt, messageMicrostep, guard, first, phase, record, stage]
    rw [silent]
    exact .idleRecord first
  simpa [abandonOutstandingStep, target, stage, recordWrite, after, record] using step

theorem abandonOutstandingStep_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (entry : RequestId × Request) (provenance : AbandonEntryProvenance projection state entry) :
    projection.Advance state (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try exact MessageProjection.Advance.refl projection state
  case ptyWrite write =>
    cases target : write.target with
    | message notificationDestination =>
      by_cases stage : write.stage = .literal
      · have certified : ∃ active, AbandonedLiteral projection state id write notificationDestination active := by
          simpa [AbandonEntryProvenance, target, stage] using provenance
        obtain ⟨active, backed⟩ := certified
        exact abandonLiteral_advance projection state turn id write notificationDestination active target stage backed
      · have seen : messageAttemptSeen notificationDestination state.writes ⟨id, write, .possibleIO⟩ = true := by
          simpa [AbandonEntryProvenance, target, stage] using provenance
        exact abandonLaterStage_advance projection state turn id write notificationDestination target stage seen
    | ordinary _ _ | permission _ _ | human =>
      have first : firstMessageEffect projection.key state.writes ⟨id, write, .possibleIO⟩ = none := by
        simp [firstMessageEffect, target]
      refine ⟨[], ?_, ?_⟩
      · simp [abandonOutstandingStep, target, recordWrite, MessageProjection.events]
      · simpa [abandonOutstandingStep, target] using
          (MessageSegment.empty.next (recordWrite_stutter projection state id write .possibleIO first))

theorem abandonOutstanding_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (provenance : ∀ prior entry later, state.awaiting = prior ++ entry :: later →
      AbandonEntryProvenance projection
        (prior.foldl (abandonOutstandingStep turn) { state with awaiting := [] }) entry) :
    projection.Advance state (abandonOutstanding state turn) := by
  let initial := { state with awaiting := [] }
  have cleared : projection.Advance state initial := ⟨[], rfl, .empty⟩
  have fold (entries : List (RequestId × Request)) (current : State)
      (backed : ∀ prior entry later, entries = prior ++ entry :: later →
        AbandonEntryProvenance projection (prior.foldl (abandonOutstandingStep turn) current) entry) :
      projection.Advance current (entries.foldl (abandonOutstandingStep turn) current) := by
    induction entries generalizing current with
    | nil => exact MessageProjection.Advance.refl projection current
    | cons entry rest ih =>
      let next := abandonOutstandingStep turn current entry
      have head := abandonOutstandingStep_advance projection current turn entry (backed [] entry rest rfl)
      apply head.trans
      apply ih next
      intro prior following later split
      exact backed (entry :: prior) following later (congrArg (entry :: ·) split)
  exact cleared.trans (fold state.awaiting initial provenance)

attribute [spec_entry] abandonOutstanding_advance

end Runner
