import Spec.Runner.Coherence
import Spec.Runner.Message.LineageKeys
import Spec.Runner.Message.LineageResolve
import Spec.Runner.Message.Literal

namespace Runner

private theorem humanRecord_lineage {id : RequestId} (safe : MessageLineage state) (target : write.target = .human) :
    MessageLineage (recordWrite state id write result).1 := by
  apply safe.reframe
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_, rfl, rfl, Nat.le_refl _, ?_⟩
  · exact fun _ installed => installed
  · exact fun _ member => member
  · refine ⟨[⟨id, write, result⟩], rfl, ?_⟩
    intro record member notificationDestination
    rw [List.mem_singleton.mp member]
    simp [target]

private theorem humanWrite_lineage (safe : MessageLineage state)
    (changed : humanWrite state count = .ok next) : MessageLineage next := by
  cases forwarded : OuterInput.forward state.outer count (snapshot state).screenSeq
    (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, forwarded, Bind.bind, Except.bind] at changed
  | ok outer =>
    simp only [humanWrite, forwarded, Bind.bind, Except.bind, Pure.pure, Except.pure] at changed
    cases changed
    exact safe.reframe ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, by
      intro authority installed
      change (if state.outer.pendingSubmits.length > outer.pendingSubmits.length
        then none else state.enter) = some authority at installed
      split at installed
      · contradiction
      · exact installed, fun _ member => member, rfl, rfl, Nat.le_refl _, ⟨[], by simp, by simp⟩⟩

private theorem stoppedTransport_lineage (safe : MessageLineage state) :
    MessageLineage { state with transportStopped := true } :=
  safe.reframe ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ installed => installed,
    fun _ member => member, rfl, rfl, Nat.le_refl _, ⟨[], by simp, by simp⟩⟩

private def LiteralReplyPreserver (turn : Turn) : Prop :=
  ∀ state active id write result,
    MessageLineage state → ReservationCoherent state → state.notification = some active →
    LiteralPin active write → Response.matches (.ptyWrite write) (.write result) = true →
    id.invocation = state.requestChannel → id.occurrence < state.occurrence →
    write.attempt ≤ id.occurrence →
    (∀ otherId other notificationDestination, (otherId, .ptyWrite other) ∈ state.awaiting →
      other.target = .message notificationDestination → other.stage ≠ .literal) →
    MessageLineage (resolveNotificationWrite state turn active id write result).1

private theorem abandon_reply_state (state : State) (turn : Turn) (entry : RequestId × Request)
    (awaiting : List (RequestId × Request)) :
    abandonOutstandingStep turn { state with processLost := true, awaiting } entry =
      { abandonOutstandingStep turn state entry with processLost := true, awaiting } := by
  rcases entry with ⟨id, operation⟩
  cases operation <;> try rfl
  case ptyWrite write =>
    cases target : write.target <;>
      simp [abandonOutstandingStep, target, recordWrite, journal, messageMicrostep, State.messagePhase]

private theorem abandoned_awaiting (state : State) (turn : Turn) (entry : RequestId × Request) :
    (abandonOutstandingStep turn state entry).awaiting = state.awaiting := by
  rcases entry with ⟨id, operation⟩
  cases operation <;> try rfl
  case ptyWrite write =>
    cases target : write.target <;> simp [abandonOutstandingStep, target, recordWrite, journal]

theorem lateReply_processLost (state : State) (turn : Turn) (reply : Reply) (allow : Bool)
    (running : state.processLost = false) (waiting : (reply.id, reply.request) ∈ state.awaiting)
    (lost : reply.response = .processLost) :
    lateReply state turn reply allow =
      ({ abandonOutstandingStep turn state (reply.id, reply.request) with
          processLost := true
          awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }, []) := by
  simp [lateReply, running, waiting, lost, Id.run, Pure.pure, abandon_reply_state]

private theorem lateReply_lineage_of_resolver (state : State) (turn : Turn) (reply : Reply)
    (allowLiteralCompletion : Bool) (safe : MessageLineage state) (coherent : ReservationCoherent state)
    (valid : Response.matches reply.request reply.response = true) (resolve : LiteralReplyPreserver turn) :
    MessageLineage (lateReply state turn reply allowLiteralCompletion).1 := by
  rcases reply with ⟨id, operation, response⟩
  by_cases stopped : state.processLost = true
  · simpa [lateReply, stopped] using safe
  have running : state.processLost = false := Bool.eq_false_iff.mpr stopped
  by_cases outstanding : (id, operation) ∈ state.awaiting
  · by_cases lost : response = .processLost
    · rw [lateReply_processLost _ _ _ _ running outstanding lost]
      have recorded := abandonOutstandingStep_lineage (turn := turn) safe outstanding
      refine recorded.reframe ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ present => present,
        ?_, rfl, rfl, Nat.le_refl _, ⟨[], by simp, by simp⟩⟩
      intro entry present
      rw [abandoned_awaiting]
      exact (List.mem_filter.mp present).1
    have survives : (response == .processLost) = false := by
      cases response <;> first | rfl | exact False.elim (lost rfl)
    cases operation <;> try (simpa [lateReply, stopped, outstanding, survives] using safe)
    next write =>
      let keep := fun entry : RequestId × Request => entry != (id, .ptyWrite write)
      let filtered := { state with processLost := false, awaiting := state.awaiting.filter keep }
      have filteredSafe : MessageLineage filtered :=
        safe.reframe ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ present => present,
          fun _ present => (List.mem_filter.mp present).1, rfl, rfl, Nat.le_refl _, ⟨[], by simp [filtered], by simp⟩⟩
      have filteredCoherent : ReservationCoherent filtered :=
        ⟨coherent.pendingFrozen, coherent.activeFrozen, coherent.exclusive⟩
      have key (stage : write.stage = .closePaste ∨ write.stage = .submit) :
          KeyReplyLineage filtered id write := by
        have tracked := safe.keyReply outstanding stage
        exact ⟨tracked.seen, tracked.ordered⟩
      cases observed : writeResult response with
      | none => simpa [lateReply, stopped, outstanding, survives, observed] using safe
      | some result =>
        cases target : write.target <;> cases stage : write.stage <;>
          simp [lateReply, stopped, outstanding, survives, observed, target, stage, Id.run, Pure.pure]
        all_goals try exact filteredSafe
        case message.literal notificationDestination =>
          cases allow : allowLiteralCompletion with
          | false => simpa [allow] using filteredSafe
          | true =>
            obtain ⟨active, installed, _, _, pin⟩ := safe.awaitingLiteral id write notificationDestination outstanding target stage
            obtain ⟨attempt, channel, past⟩ := safe.awaitingOrder id write notificationDestination outstanding target
            have consumed := safe.consumeLiteral outstanding target stage
            have matched := writeResult_matches write response result valid observed
            simpa [allow, installed, filtered, keep] using
              resolve filtered active id write result filteredSafe filteredCoherent
                installed pin matched channel past attempt consumed
        case message.submit notificationDestination =>
          exact resolveEnter_lineage filteredSafe (key (.inr stage)) turn result
        case message.closePaste notificationDestination =>
          cases closing : state.closing with
          | none => simpa [closing, filtered, keep] using filteredSafe
          | some active =>
            simpa [closing, filtered, keep] using resolveClosing_lineage filteredSafe
              (closing := active) closing (key (.inl stage)) turn result
        case human.forward =>
          have recorded (result : WriteResult) :=
            humanRecord_lineage (id := id) (result := result) filteredSafe target
          cases result <;> try exact recorded _
          case accepted bytes =>
            cases changed : humanWrite (recordWrite filtered id write (.accepted bytes)).1 bytes with
            | error cause => simpa [filtered, keep, changed] using recorded (.accepted bytes)
            | ok after =>
              simpa [filtered, keep, changed] using humanWrite_lineage (recorded (.accepted bytes)) changed
          case failed =>
            change MessageLineage { (recordWrite filtered id write .failed).1 with transportStopped := true }
            exact stoppedTransport_lineage (recorded .failed)
          case possibleIO =>
            change MessageLineage { (recordWrite filtered id write .possibleIO).1 with transportStopped := true }
            exact stoppedTransport_lineage (recorded .possibleIO)
  · simpa [lateReply, running, outstanding] using safe

def replyFoldStep (turn : Turn) (allowLiteralCompletion : Bool)
    (accumulated : State × List Effect) (reply : Reply) : State × List Effect :=
  let emitted := lateReply accumulated.1 turn reply allowLiteralCompletion
  (emitted.1, accumulated.2 ++ emitted.2)

private theorem replyFold_lineage_of_resolver (turn : Turn) (allowLiteralCompletion : Bool)
    (replies : List Reply) (initial : State × List Effect) (safe : MessageLineage initial.1)
    (coherent : ReservationCoherent initial.1)
    (valid : ∀ reply ∈ replies, Response.matches reply.request reply.response = true)
    (resolve : LiteralReplyPreserver turn) :
    MessageLineage (replies.foldl (replyFoldStep turn allowLiteralCompletion) initial).1 ∧
      ReservationCoherent (replies.foldl (replyFoldStep turn allowLiteralCompletion) initial).1 := by
  induction replies generalizing initial with
  | nil => exact ⟨safe, coherent⟩
  | cons reply rest ih =>
    exact ih (replyFoldStep turn allowLiteralCompletion initial reply)
      (lateReply_lineage_of_resolver initial.1 turn reply allowLiteralCompletion safe coherent
        (valid reply List.mem_cons_self) resolve)
      (late_reply_coherent initial.1 turn reply allowLiteralCompletion coherent)
      (fun later member => valid later (List.mem_cons_of_mem _ member))

private theorem replyFold_projection_of_resolver (projection : MessageProjection) (turn : Turn)
    (allowLiteralCompletion : Bool) (replies : List Reply) (initial : State × List Effect)
    (safe : MessageLineage initial.1) (coherent : ReservationCoherent initial.1)
    (valid : ∀ reply ∈ replies, Response.matches reply.request reply.response = true)
    (resolve : LiteralReplyPreserver turn)
    (advance : ∀ processed reply remaining, replies = processed ++ reply :: remaining →
      let current := (processed.foldl (replyFoldStep turn allowLiteralCompletion) initial).1
      MessageLineage current → ReservationCoherent current →
      projection.Advance current (lateReply current turn reply allowLiteralCompletion).1) :
    projection.Advance initial.1 (replies.foldl (replyFoldStep turn allowLiteralCompletion) initial).1 := by
  induction replies generalizing initial with
  | nil => exact .refl projection initial.1
  | cons reply rest ih =>
    have first := advance [] reply rest rfl safe coherent
    refine first.trans (ih (replyFoldStep turn allowLiteralCompletion initial reply)
      (lateReply_lineage_of_resolver initial.1 turn reply allowLiteralCompletion safe coherent
        (valid reply List.mem_cons_self) resolve)
      (late_reply_coherent initial.1 turn reply allowLiteralCompletion coherent)
      (fun later member => valid later (List.mem_cons_of_mem _ member)) ?_)
    intro processed next remaining chronology
    dsimp only
    intro lineage coherent
    exact advance (reply :: processed) next remaining (congrArg (reply :: ·) chronology) lineage coherent

private theorem matchedReply (turn : Turn) (valid : turn.validReplySupply = true)
    (member : reply ∈ turn.replies) : Response.matches reply.request reply.response = true := by
  unfold Turn.validReplySupply at valid
  exact List.all_eq_true.mp (Bool.and_eq_true_iff.mp valid).2 reply member

def beforeTransportReplies (state : State) (turn : Turn) : State :=
  let opening := reopen state turn
  if opening.1.processLost then opening.1 else
  let housekeeping := serviceHousekeeping opening.1 turn
  let output := ingest housekeeping.1 turn
  let observed := if observedLost output.1 turn then
    { output.1 with input := InputService.retire output.1.input } else output.1
  (turn.inserts.foldl (fun accumulated row =>
    let emitted := insertMessage accumulated.1 turn row
    (emitted.1, accumulated.2 ++ emitted.2)) (observed, [])).1

@[spec_entry] theorem prepareTransport_replyFold (state : State) (turn : Turn) :
    (prepareTransport state turn).1 =
      (turn.replies.foldl (replyFoldStep turn state.pending.isNone) (beforeTransportReplies state turn, [])).1 := by
  have inactive (replies : List Reply) (initial : State × List Effect)
      (stopped : initial.1.processLost = true) :
      replies.foldl (replyFoldStep turn state.pending.isNone) initial = initial := by
    induction replies with
    | nil => rfl
    | cons reply rest ih =>
      simpa [replyFoldStep, lateReply, stopped] using ih
  by_cases stopped : (reopen state turn).1.processLost = true
  · simp only [prepareTransport, beforeTransportReplies, stopped, ite_true]
    rw [inactive turn.replies ((reopen state turn).1, []) stopped]
  · simp only [prepareTransport, beforeTransportReplies, stopped, Bool.false_eq_true, ite_false] <;> rfl

private theorem literalReplyPreserver (turn : Turn) : LiteralReplyPreserver turn := by
  intro state active id write result
  exact resolveNotificationWrite_lineage state turn active id write result

@[spec_entry] theorem lateReply_lineage (state : State) (turn : Turn) (reply : Reply)
    (allowLiteralCompletion : Bool) (safe : MessageLineage state) (coherent : ReservationCoherent state)
    (valid : Response.matches reply.request reply.response = true) :
    MessageLineage (lateReply state turn reply allowLiteralCompletion).1 :=
  lateReply_lineage_of_resolver state turn reply allowLiteralCompletion safe coherent valid
    (literalReplyPreserver turn)

@[spec_entry] theorem replyFold_prefix_lineage (turn : Turn) (allowLiteralCompletion : Bool)
    (processed remaining : List Reply) (initial : State × List Effect)
    (chronology : turn.replies = processed ++ remaining)
    (safe : MessageLineage initial.1) (coherent : ReservationCoherent initial.1)
    (valid : turn.validReplySupply = true) :
    MessageLineage (processed.foldl (replyFoldStep turn allowLiteralCompletion) initial).1 ∧
      ReservationCoherent (processed.foldl (replyFoldStep turn allowLiteralCompletion) initial).1 :=
  replyFold_lineage_of_resolver turn allowLiteralCompletion processed initial safe coherent
    (fun _ member => matchedReply turn valid (chronology.symm ▸ List.mem_append_left _ member))
    (literalReplyPreserver turn)

@[spec_entry] theorem replyFold_projection (projection : MessageProjection) (turn : Turn)
    (allowLiteralCompletion : Bool) (initial : State × List Effect)
    (safe : MessageLineage initial.1) (coherent : ReservationCoherent initial.1)
    (valid : turn.validReplySupply = true)
    (advance : ∀ processed reply remaining, turn.replies = processed ++ reply :: remaining →
      let current := (processed.foldl (replyFoldStep turn allowLiteralCompletion) initial).1
      MessageLineage current → ReservationCoherent current →
      projection.Advance current (lateReply current turn reply allowLiteralCompletion).1) :
    projection.Advance initial.1 (turn.replies.foldl (replyFoldStep turn allowLiteralCompletion) initial).1 :=
  replyFold_projection_of_resolver projection turn allowLiteralCompletion turn.replies initial safe coherent
    (fun _ => matchedReply turn valid) (literalReplyPreserver turn) advance

@[spec_entry] theorem prepareTransport_replyLineage (state : State) (turn : Turn)
    (safe : MessageLineage (beforeTransportReplies state turn))
    (coherent : ReservationCoherent (beforeTransportReplies state turn))
    (valid : turn.validReplySupply = true) :
    MessageLineage (prepareTransport state turn).1 ∧ ReservationCoherent (prepareTransport state turn).1 := by
  rw [prepareTransport_replyFold]
  exact replyFold_prefix_lineage turn state.pending.isNone turn.replies [] _ (by simp) safe coherent valid

attribute [spec_entry] replyFoldStep beforeTransportReplies

end Runner
