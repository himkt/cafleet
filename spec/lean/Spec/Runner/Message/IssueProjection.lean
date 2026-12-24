import Spec.Runner.Message.LineageIssue
import Spec.Runner.Message.Active

namespace Runner

@[spec_entry] theorem advanceNotification_issued_advance (projection : MessageProjection)
    (state : State) (turn : Turn) (active : Notification) (echoChecked : Bool)
    (checkedActive : Notification) (write : WriteRequest)
    (lineage : MessageLineage state) (coherent : ReservationCoherent state) (frontier : state.authorityFrontier)
    (live : state.notification = some active) (order : active.write.attempt ≤ state.occurrence)
    (clear : state.awaiting.any (fun entry => match entry.2 with
      | .ptyWrite prior => prior.target == active.write.target
      | _ => false) = false)
    (running : state.status = .running) (unfenced : state.fenced = false)
    (idleAccounting : state.pending = none)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (verified : turn.owner = .verified state.scenario.owner)
    (bound : state.directorBound = true) (locked : turn.paneLocked = true)
    (qualified : requestDrainReady state turn = true)
    (validated : Queue.validate state.queued active.reservation = .ok ())
    (checked : (if echoChecked then some active else do
      let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
      let echoed ← original.continuationPrefix (inspectEditor state) active.insertion active.echoed
        (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
      return { active with echoed }) = some checkedActive)
    (issued : checkedActive.write.request turn.now = some write)
    (valid : turn.validReplySupply = true)
    (covered : ∀ row ∈ Messaging.sqlQueue state.scenario.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance state (advanceNotification state turn active echoChecked).1 := by
  let preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked :=
    ⟨active.reservation, state.queued, state.queueSnapshot, validated, verified, locked⟩
  let stamped := if checkedActive.attemptedAt.isSome then checkedActive
    else { checkedActive with attemptedAt := some turn.wallStamp }
  let attemptEvidence := stamped.attemptedAt.map fun attemptedAt =>
    (⟨stamped.reservation, attemptedAt⟩ : Queue.Attempt)
  let issuing := { state with notification := some stamped, attemptEvidence }
  let sent := request issuing turn (.ptyWrite write) (some preview)
  obtain ⟨dispatch, sentLineage, installed, authority, pin, effectHistory⟩ :=
    advanceNotification_lineageIssue state turn active echoChecked checkedActive write lineage frontier live order
      clear verified unfenced bound locked qualified validated checked issued
  obtain ⟨reservation, _, effective, _⟩ := notificationEcho_preserves state active checkedActive echoChecked checked
  have stampedFields : stamped.reservation = active.reservation ∧ stamped.effective = active.effective := by
    dsimp only [stamped]
    split <;> exact ⟨reservation, effective⟩
  have sentPhase : sent.state.messagePhase =
      (if stamped.effective then .writing stamped.reservation else .reserved stamped.reservation) := by
    have sentRunning : sent.state.status = .running := running
    have sentUnfenced : sent.state.fenced = false := unfenced
    have sentIdle : sent.state.pending = none := idleAccounting
    have sentActive : sent.state.notification = some stamped := installed
    simp [State.messagePhase, sentRunning, sentUnfenced, sentIdle, sentActive]
  have phase : sent.state.messagePhase = state.messagePhase := by
    rw [sentPhase, stampedFields.1, stampedFields.2]
    simp [State.messagePhase, running, unfenced, idleAccounting, live]
  have frame : projection.Advance state sent.state :=
    MessageProjection.Advance.frame projection rfl rfl phase rfl rfl
  rw [dispatch]
  change projection.Advance state (match writeResult sent.response with
    | none => (sent.state, [sent.effect])
    | some result =>
      let (next, effects) := resolveNotificationWrite sent.state turn stamped sent.id write result
      (next, sent.effect :: effects)).1
  cases observed : writeResult sent.response with
  | none => exact frame
  | some result =>
    have resolved := writeResult_matches write sent.response result
      (request_response_matches issuing turn (.ptyWrite write) (some preview) valid) observed
    obtain ⟨frozen, frozenAt, frozenReservation⟩ := coherent.activeFrozen active live
    have frozenStamped : frozen.reservation = stamped.reservation := frozenReservation.trans stampedFields.1.symm
    have activeRecipient := (lineage.frozenValid frozen frozenAt).1
    have stampedRecipient : stamped.reservation.recipient = state.scenario.recipient := by
      rw [← frozenStamped]
      exact activeRecipient
    have localCoverage : ∀ row ∈ Messaging.sqlQueue stamped.reservation.recipient sent.state.queued,
        row.createdAt ∈ projection.creationTimestamps := by
      rw [stampedRecipient]
      exact covered
    obtain ⟨_, _, _, nonnegative, _⟩ := Queue.validated_reservation validated
    have partIndex : (stamped.reservation.written + 1).toNat = stamped.reservation.written.toNat + 1 := by
      rw [stampedFields.1]
      omega
    let projectedPart : MessagePart := ⟨projection.key, stamped.reservation.id,
      (stamped.reservation.plan (projection.owner sent.state.scenario.owner) projection.reservationTime).part⟩
    have projectedKey : (⟨state.scenario.owner.database, stamped.reservation.recipient⟩ : RecipientKey) =
        projection.key := by
      cases key : projection.key with
      | mk path receiver =>
        rw [key] at database recipient
        change path = state.scenario.owner.database at database
        change receiver = state.scenario.recipient at recipient
        rw [database, recipient, stampedRecipient]
    have projected : state.previewPart stamped.reservation = projectedPart := by
      simp only [State.previewPart, projectedPart, Queue.Reservation.plan, Messaging.Plan.part, partIndex]
      rw [projectedKey]
    have addressed : stamped.write.target = .message projectedPart :=
      (sentLineage.activeTarget stamped installed).trans (congrArg WriteTarget.message projected)
    have history := effectHistory result
    rw [projected] at history
    exact frame.trans (resolveNotificationWrite_authorized_advance projection sent.state turn stamped
      sent.id write result running unfenced idleAccounting installed ⟨frozen, frozenAt, frozenStamped⟩
      database recipient (stampedRecipient.trans recipient.symm) authority localCoverage pin.stage pin.target
      pin.attempt pin.offset pin.bytes addressed resolved history)

end Runner
