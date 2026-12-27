import Spec.Runner.Message.Active
import Spec.Runner.Message.Dispatch
import Spec.Runner.Message.IssueProjection
import Spec.Runner.Message.LineageResolve

namespace Runner

private theorem noAwaitingLiteral_of_targetFree {state : State} {active : Notification}
    (safe : MessageLineage state) (live : state.notification = some active)
    (clear : notificationTargetFree state active = true) : state.NoAwaitingLiteral := by
  intro id write part pending target stage
  obtain ⟨actual, present, _, _, pin⟩ := safe.awaitingLiteral id write part pending target stage
  have same := Option.some.inj (present.symm.trans live)
  have blocked : state.awaiting.any (fun entry => match entry.2 with
      | .ptyWrite prior => prior.target == active.write.target
      | _ => false) = true := by
    apply List.any_eq_true.mpr
    refine ⟨(id, .ptyWrite write), pending, ?_⟩
    simpa only [same, beq_iff_eq] using pin.target
  exact Bool.noConfusion (clear.symm.trans (congrArg Bool.not blocked))

private theorem stopNotification_echo_eq (state : State) (turn : Turn) (active checked : Notification)
    (reservation : checked.reservation = active.reservation) (write : checked.write = active.write)
    (effective : checked.effective = active.effective) (attempt : checked.attemptedAt = active.attemptedAt) :
    stopNotification state turn checked false = stopNotification state turn active false := by
  cases active
  cases checked
  dsimp only at reservation write effective attempt
  subst_vars
  rfl

set_option maxHeartbeats 3000000 in
@[spec_entry] theorem advanceNotification_supported (projection : MessageProjection) (state : State) (turn : Turn)
    (active : Notification) (echoChecked : Bool) (lineage : MessageLineage state) (coherent : ReservationCoherent state)
    (frontier : state.authorityFrontier) (live : state.notification = some active)
    (order : active.write.attempt ≤ state.occurrence) (running : state.status = .running)
    (unfenced : state.fenced = false) (valid : turn.validReplySupply = true)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue state.scenario.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    MessageLineage (advanceNotification state turn active echoChecked).1 ∧
      projection.Advance state (advanceNotification state turn active echoChecked).1 := by
  obtain ⟨frozen, installed, frozenReservation⟩ := coherent.activeFrozen active live
  have activeRecipient := (lineage.frozenValid frozen installed).1
  have validated := (lineage.frozenValid frozen installed).2
  rw [frozenReservation] at activeRecipient validated
  have idle : state.pending = none := by
    cases pending : state.pending with
    | none => rfl
    | some selected => rw [coherent.exclusive selected pending] at live; contradiction
  have checkedTarget := activeRecipient.trans recipient.symm
  have localCoverage : ∀ row ∈ Messaging.sqlQueue active.reservation.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps := by simpa only [activeRecipient] using covered
  have frozenMap : state.frozen.map (·.reservation) = some active.reservation := by simp [installed, frozenReservation]
  apply advanceNotification_cases state turn active echoChecked
    (fun after => MessageLineage after ∧ projection.Advance state after) ⟨lineage, .refl projection state⟩
  · intro clear
    exact ⟨(fence_messageLineage lineage (noAwaitingLiteral_of_targetFree lineage live clear)).journal,
      stop_fence_advance projection state turn database.symm recipient.symm running⟩
  · intro checked reservation write effective attempt clear
    rw [stopNotification_echo_eq state turn active checked reservation write effective attempt]
    exact ⟨stopNotification_lineage lineage live (noAwaitingLiteral_of_targetFree lineage live clear),
      stopNotification_advance projection state turn active false database.symm recipient.symm checkedTarget running
        unfenced idle (by simp [live]) frozenMap validated localCoverage (by simp)⟩
  · intro checked write preview reservation rawWrite effective _ clear requested previewReservation previewRows
    let stamped := if checked.attemptedAt.isSome then checked else { checked with attemptedAt := some turn.previewAttemptStamp }
    let attemptEvidence := stamped.attemptedAt.map fun time => (⟨stamped.reservation, time⟩ : Queue.Attempt)
    let staging := { state with notification := some stamped, attemptEvidence }
    let sent := request staging turn (.ptyWrite write) (some preview)
    have stamps : stamped.reservation = active.reservation ∧ stamped.write = active.write ∧ stamped.effective = active.effective := by
      unfold stamped
      split <;> exact ⟨reservation, rawWrite, effective⟩
    have stampedRequest : stamped.write.request turn.now = some write := by
      rw [stamps.2.1, ← rawWrite]
      exact requested
    have stampOrder : stamped.write.attempt ≤ staging.occurrence := by
      change stamped.write.attempt ≤ state.occurrence
      simpa only [stamps.2.1] using order
    have previewStamp : preview.reservation = stamped.reservation := previewReservation.trans stamps.1.symm
    have previewSource : preview.rows = staging.queued := previewRows
    have staged : MessageLineage staging := notificationEdit_messageLineage state active stamped attemptEvidence lineage
      live stamps.1 stamps.2.1 stamps.2.2
    have stageClear : notificationTargetFree staging stamped = true := by
      change (!(state.awaiting.any fun entry => match entry.2 with
        | .ptyWrite prior => prior.target == stamped.write.target | _ => false)) = true
      rw [stamps.2.1]
      exact clear
    have free : staging.awaiting.any (fun entry => match entry.2 with
        | .ptyWrite prior => prior.target == stamped.write.target | _ => false) = false := by
      apply Bool.eq_false_iff.mpr
      intro denied
      exact Bool.noConfusion (stageClear.symm.trans (congrArg Bool.not denied))
    have issuedLineage : MessageLineage sent.state := issuedLiteral_messageLineage staging turn stamped write preview
      staged frontier rfl previewStamp previewSource stampedRequest stampOrder free
    have sentActive : sent.state.notification = some stamped := rfl
    have sentRunning : sent.state.status = .running := running
    have sentUnfenced : sent.state.fenced = false := unfenced
    have sentIdle : sent.state.pending = none := idle
    have samePhase : sent.state.messagePhase = state.messagePhase := by
      simp only [State.messagePhase, sentRunning, sentUnfenced, sentIdle, sentActive, running, unfenced, idle,
        live, stamps.1, stamps.2.2]
    have advance : projection.Advance state sent.state := .frame projection rfl rfl samePhase rfl rfl
    obtain ⟨address, stage, attempt, offset, bytes⟩ := ActiveWrite.request_matches stampedRequest
    let pin : LiteralPin stamped write := ⟨address, stage, attempt, offset, bytes⟩
    have unawaited (replied : sent.response ≠ .outstanding) : sent.state.NoAwaitingLiteral := by
      have awaits : sent.state.awaiting = staging.awaiting := by
        change (if sent.response == .outstanding then staging.awaiting ++ [(sent.id, .ptyWrite write)]
          else staging.awaiting) = staging.awaiting
        simp [replied]
      intro id prior part member target literal
      rw [awaits] at member
      exact noAwaitingLiteral_of_targetFree staged rfl stageClear id prior part member target literal
    have sentOrder : write.attempt ≤ sent.id.occurrence := by
      change write.attempt ≤ staging.occurrence
      simpa only [attempt] using stampOrder
    have authority := request_literalAuthority staging turn write stamped preview frontier previewStamp previewSource
    have stampedTarget : stamped.reservation.recipient = projection.key.recipient := by simpa only [stamps.1] using checkedTarget
    have stampedCoverage : ∀ row ∈ Messaging.sqlQueue stamped.reservation.recipient sent.state.queued,
        row.createdAt ∈ projection.creationTimestamps := by
      change ∀ row ∈ Messaging.sqlQueue stamped.reservation.recipient state.queued,
        row.createdAt ∈ projection.creationTimestamps
      simpa only [stamps.1] using localCoverage
    obtain ⟨_, _, _, nonnegative, _⟩ := Queue.validated_reservation preview.validated
    rw [previewStamp] at nonnegative
    have partIndex : (stamped.reservation.written + 1).toNat = stamped.reservation.written.toNat + 1 := by omega
    have key : (⟨state.scenario.owner.database, stamped.reservation.recipient⟩ : RecipientKey) = projection.key := by
      cases exactKey : projection.key with
      | mk path receiver =>
        rw [exactKey] at database stampedTarget
        change path = state.scenario.owner.database at database
        change stamped.reservation.recipient = receiver at stampedTarget
        rw [database, stampedTarget]
    let selected : MessagePart := ⟨projection.key, stamped.reservation.id,
      (stamped.reservation.plan (projection.owner state.scenario.owner) projection.reservationTime).part⟩
    have projected : sent.state.previewPart stamped.reservation = selected := by
      change state.previewPart stamped.reservation = selected
      simp only [State.previewPart, selected, Queue.Reservation.plan, Messaging.Plan.part, partIndex]
      rw [key]
    have addressed := (issuedLineage.activeTarget stamped sentActive).trans (congrArg WriteTarget.message projected)
    have history (result : WriteResult) :
        stamped.effective = messageAttemptSeen selected sent.state.writes ⟨sent.id, write, result⟩ := by
      rw [issuedLineage.activeEffect stamped sentActive, projected]
      unfold State.previewSeen
      symm
      exact messageAttemptSeen_reissue selected sent.state.writes _ _ rfl attempt
    let outcome := if sent.response == .processLost then
        (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
      else match writeResult sent.response with
        | some result =>
          let (next, effects) := resolveNotificationWrite sent.state turn stamped sent.id write result
          (next, sent.effect :: effects)
        | _ => (sent.state, [sent.effect])
    change MessageLineage outcome.1 ∧ projection.Advance state outcome.1
    unfold outcome
    by_cases lost : (sent.response == .processLost) = true
    · simp only [ite_eq_left lost]
      have response : sent.response = .processLost := beq_iff_eq.mp lost
      have clear := unawaited (by rw [response]; decide)
      have message := address.trans addressed
      have retained := notificationRecord_lineage sent.state turn stamped { stamped with effective := true }
        sent.id write .possibleIO issuedLineage sentActive pin rfl (Nat.lt_succ_self _) sentOrder clear
        rfl rfl rfl (by change true = _; simp [WriteRecord.possiblyEffective]) (fun _ => rfl)
      have same : abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write) =
          notificationRecord sent.state turn sent.id write .possibleIO { stamped with effective := true } := by
        simp [abandonOutstandingStep, message, addressed, stage, sentActive, notificationRecord, recordWrite]
      exact ⟨same.symm ▸ retained, advance.trans (abandonNotificationWrite_authorized_advance projection sent.state
        turn stamped sent.id write running unfenced idle sentActive database recipient stampedTarget authority
        stampedCoverage stage address addressed (history .possibleIO))⟩
    · simp only [ite_eq_right lost]
      cases observed : writeResult sent.response with
      | none => exact ⟨issuedLineage, advance⟩
      | some result =>
        have validResponse := writeResult_matches write sent.response result
          (request_response_matches staging turn (.ptyWrite write) (some preview) valid) observed
        have replied : sent.response ≠ .outstanding := by
          intro outstanding
          rw [outstanding] at observed
          cases observed
        have sentCoherent : ReservationCoherent sent.state := by
          refine ⟨?_, ?_, ?_⟩
          · intro pending present
            rw [sentIdle] at present
            cases present
          · intro current present
            have same := Option.some.inj (sentActive.symm.trans present)
            exact ⟨frozen, installed, frozenReservation.trans (stamps.1.symm.trans (congrArg Notification.reservation same))⟩
          · intro pending present
            rw [sentIdle] at present
            cases present
        have retained := resolveNotificationWrite_lineage sent.state turn stamped sent.id write result issuedLineage
          sentCoherent sentActive pin validResponse rfl (Nat.lt_succ_self _) sentOrder (unawaited replied)
        exact ⟨retained, advance.trans (resolveNotificationWrite_authorized_advance projection sent.state turn stamped
          sent.id write result running unfenced idle sentActive ⟨frozen, installed, frozenReservation.trans stamps.1.symm⟩
          database recipient stampedTarget authority stampedCoverage stage address attempt offset bytes addressed validResponse
          (history result))⟩

@[spec_entry] theorem startPart_supported (projection : MessageProjection) (state : State) (turn : Turn)
    (frozen : FrozenNotification) (insertion : String) (lineage : MessageLineage state)
    (frontier : state.authorityFrontier) (installed : state.frozen = some frozen) (idleAccounting : state.pending = none)
    (idle : state.notification = none) (running : state.status = .running) (unfenced : state.fenced = false)
    (valid : turn.validReplySupply = true) (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue state.scenario.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    MessageLineage (startPart state turn frozen insertion).1 ∧
      projection.Advance state (startPart state turn frozen insertion).1 := by
  let frame := snapshot state
  let active : Notification := ⟨frozen.reservation,
    { target := .message (state.previewPart frozen.reservation)
      attempt := state.occurrence
      literal := Literal.pin frame (state.scenario.backend == .codex) insertion
      deadline := turn.now + 200 },
    frame, insertion, state.outer.editorGeneration, 0, false, none⟩
  let started := { state with notification := some active }
  have issued := startPart_messageLineage state turn frozen insertion lineage idle
  have path : startPart state turn frozen insertion = advanceNotification started turn active true := issued.1
  have staged : MessageLineage started := issued.2.1
  have coherent : ReservationCoherent started := by
    refine ⟨?_, ?_, ?_⟩
    · intro pending present
      change state.pending = some pending at present
      rw [idleAccounting] at present
      cases present
    · intro current present
      have same : active = current := Option.some.inj present
      exact ⟨frozen, installed, congrArg Notification.reservation same⟩
    · intro pending present
      change state.pending = some pending at present
      rw [idleAccounting] at present
      cases present
  have phase : started.messagePhase = state.messagePhase := by
    simp [started, active, State.messagePhase, running, unfenced, idleAccounting, idle, installed]
  have setup : projection.Advance state started := .frame projection rfl rfl phase rfl rfl
  obtain ⟨safe, advance⟩ := advanceNotification_supported projection started turn active true staged coherent frontier rfl
    (Nat.le_refl _) running unfenced valid database recipient covered
  rw [path]
  exact ⟨safe, setup.trans advance⟩

end Runner
