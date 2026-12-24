import Spec.Runner.MessagingProjection

namespace Runner

def State.authorityFor (state : State) (id : RequestId) : Option RequestAuthority :=
  (state.requestAuthorities.find? (·.1 == id)).map (·.2)

def RequestId.precedes (prior next : RequestId) : Prop :=
  prior.invocation < next.invocation ∨
    prior.invocation = next.invocation ∧ prior.occurrence < next.occurrence

def State.authorityFrontier (state : State) : Prop :=
  ∀ entry ∈ state.requestAuthorities, entry.1.precedes state.nextId

theorem RequestId.precedes_trans {first middle last : RequestId}
    (earlier : first.precedes middle) (later : middle.precedes last) :
    first.precedes last := by
  unfold RequestId.precedes at *
  omega

theorem authorityFrontier_transport {before after : State} (frontier : before.authorityFrontier)
    (authorities : after.requestAuthorities = before.requestAuthorities)
    (next : before.nextId = after.nextId ∨ before.nextId.precedes after.nextId) :
    after.authorityFrontier := by
  intro entry member
  have past := frontier entry (authorities ▸ member)
  rcases next with same | advanced
  · exact same ▸ past
  · exact RequestId.precedes_trans past advanced

theorem State.authorityFrontier_fresh (state : State) (frontier : state.authorityFrontier) :
    state.requestAuthorities.find? (·.1 == state.nextId) = none := by
  apply List.find?_eq_none.mpr
  intro entry member
  have prior := frontier entry member
  cases equal : (entry.1 == state.nextId) with
  | false => exact Bool.noConfusion
  | true =>
    have same : entry.1 = state.nextId := beq_iff_eq.mp equal
    rw [same] at prior
    simp [RequestId.precedes] at prior

theorem request_channel (state : State) (turn : Turn) (operation : Request)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)) :
    (request state turn operation preview).id = state.nextId ∧
      (request state turn operation preview).state.requestChannel = state.requestChannel ∧
      (request state turn operation preview).state.occurrence = state.occurrence + 1 :=
  ⟨rfl, rfl, rfl⟩

theorem request_authority (state : State) (turn : Turn) (write : WriteRequest)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked))
    (frontier : state.authorityFrontier) :
    (request state turn (.ptyWrite write) preview).state.authorityFor state.nextId =
      some ⟨state.scenario.owner, turn.owner, turn.paneLocked, turn.now,
        state.drainProof.map (·.acquiredAt), preview⟩ := by
  simp [request, State.authorityFor, List.find?_append, state.authorityFrontier_fresh frontier]

theorem request_authorityFrontier (state : State) (turn : Turn) (operation : Request)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked))
    (frontier : state.authorityFrontier) :
    (request state turn operation preview).state.authorityFrontier := by
  have prior (entry) (member : entry ∈ state.requestAuthorities) :
      entry.1.precedes ⟨state.requestChannel, state.occurrence + 1⟩ := by
    have earlier := frontier entry member
    simp only [RequestId.precedes, State.nextId] at earlier ⊢
    omega
  intro entry member
  cases operation <;> try exact prior entry member
  next write =>
    simp only [request, List.mem_append, List.mem_singleton] at member
    rcases member with member | rfl
    · exact prior entry member
    · simp [request, State.nextId, RequestId.precedes]

@[spec_entry] def State.literalAuthority (state : State) (id : RequestId) (active : Notification) : Prop :=
  ∃ (authority : RequestAuthority)
    (checked : ValidatedPreview authority.owner authority.observedOwner authority.paneLocked),
    state.authorityFor id = some authority ∧ authority.validatedPreview = some checked ∧
      checked.reservation = active.reservation ∧ authority.owner = state.scenario.owner ∧
      ∃ inserted, state.queued = checked.rows ++ inserted

theorem literalAuthority_microstep {before after : State} {turn : Turn} {record : WriteRecord}
    {active : Notification} (certified : before.literalAuthority record.requestId active)
    (rows : MessageRows before.queued (.write record) after.queued) :
    ∃ (authority : RequestAuthority)
      (checked : ValidatedPreview authority.owner authority.observedOwner authority.paneLocked),
      (messageMicrostep before after turn (.write record) rows).requestAuthority = some authority ∧
        authority.validatedPreview = some checked ∧ checked.reservation = active.reservation ∧
        authority.owner = before.scenario.owner ∧ ∃ inserted, before.queued = checked.rows ++ inserted := by
  obtain ⟨authority, checked, found, preview, reservation, owner, appended⟩ := certified
  exact ⟨authority, checked, found, preview, reservation, owner, appended⟩

theorem literalAuthority_transport {before after : State} {id : RequestId} {active : Notification}
    (certified : before.literalAuthority id active)
    (authorities : after.requestAuthorities = before.requestAuthorities)
    (owner : after.scenario.owner = before.scenario.owner)
    (rows : ∃ appended, after.queued = before.queued ++ appended) :
    after.literalAuthority id active := by
  obtain ⟨authority, checked, found, preview, reservation, owning, inserted, previousRows⟩ := certified
  obtain ⟨appended, extension⟩ := rows
  refine ⟨authority, checked, ?_, preview, reservation, owning.trans owner.symm, inserted ++ appended, ?_⟩
  · simpa [State.authorityFor, authorities] using found
  · rw [extension, previousRows, List.append_assoc]

theorem request_literalAuthority (state : State) (turn : Turn) (write : WriteRequest)
    (active : Notification)
    (checked : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)
    (frontier : state.authorityFrontier) (reservation : checked.reservation = active.reservation)
    (rows : checked.rows = state.queued) :
    (request state turn (.ptyWrite write) (some checked)).state.literalAuthority state.nextId active :=
  ⟨_, checked, request_authority state turn write (some checked) frontier, rfl,
    reservation, rfl, [], by
      change state.queued = checked.rows ++ []
      simpa using rows.symm⟩

theorem request_preserves_literalAuthority (state : State) (turn : Turn) (operation : Request)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked))
    (id : RequestId) (active : Notification) (certified : state.literalAuthority id active) :
    (request state turn operation preview).state.literalAuthority id active := by
  obtain ⟨authority, checked, found, validated, reservation, owner, inserted, rows⟩ := certified
  refine ⟨authority, checked, ?_, validated, reservation, owner, inserted, rows⟩
  cases operation <;> try exact found
  next write =>
    cases present : state.requestAuthorities.find? (·.1 == id) with
    | none => simp [State.authorityFor, present] at found
    | some entry =>
      simpa [request, State.authorityFor, List.find?_append, present] using found

theorem request_awaiting (state : State) (turn : Turn) (operation : Request)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked))
    (outstanding : (request state turn operation preview).response = .outstanding) :
    (request state turn operation preview).state.awaiting =
      state.awaiting ++ [(state.nextId, operation)] := by
  change (if (request state turn operation preview).response == .outstanding then
    state.awaiting ++ [(state.nextId, operation)] else state.awaiting) = _
  simp [outstanding]

theorem insertMessage_authority_fields (state : State) (turn : Turn) (row : Storage.MessageRow) :
    let next := (insertMessage state turn row).1
    next.requestAuthorities = state.requestAuthorities ∧ next.scenario.owner = state.scenario.owner ∧
      next.awaiting = state.awaiting ∧ next.notification = state.notification ∧
      next.writes = state.writes ∧ (∃ appended, next.queued = state.queued ++ appended) := by
  unfold insertMessage
  split
  · exact ⟨rfl, rfl, rfl, rfl, rfl, [], by simp⟩
  · exact ⟨rfl, rfl, rfl, rfl, rfl, [row], rfl⟩

theorem insertMessage_literalAuthority (state : State) (turn : Turn) (row : Storage.MessageRow)
    (id : RequestId) (active : Notification) (certified : state.literalAuthority id active) :
    (insertMessage state turn row).1.literalAuthority id active := by
  obtain ⟨authority, owner, _, _, _, appended⟩ := insertMessage_authority_fields state turn row
  exact literalAuthority_transport certified authority owner appended

theorem foldl_insertMessage_literalAuthority (turn : Turn) (rows : List Storage.MessageRow)
    (initial : State × List Effect) (id : RequestId) (active : Notification)
    (certified : initial.1.literalAuthority id active) :
    (rows.foldl (fun accumulated row =>
      let emitted := insertMessage accumulated.1 turn row
      (emitted.1, accumulated.2 ++ emitted.2)) initial).1.literalAuthority id active := by
  induction rows generalizing initial with
  | nil => exact certified
  | cons row rest ih =>
    exact ih _ (insertMessage_literalAuthority initial.1 turn row id active certified)

theorem prepareTransport_beforeReplies_literalAuthority (before : State) (turn : Turn)
    (id : RequestId) (active : Notification) (certified : before.literalAuthority id active)
    (running : before.status = .running)
    (sameOwner : ∀ scenario, turn.reopen = some scenario →
      scenario.owner = before.scenario.owner) :
    let opening := reopen before turn
    let housekeeping := serviceHousekeeping opening.1 turn
    let output := ingest housekeeping.1 turn
    let state := if observedLost output.1 turn then
      { output.1 with input := InputService.retire output.1.input } else output.1
    (turn.inserts.foldl (fun accumulated row =>
      let emitted := insertMessage accumulated.1 turn row
      (emitted.1, accumulated.2 ++ emitted.2)) (state, [])).1.literalAuthority id active := by
  have opened : (reopen before turn).1.literalAuthority id active := by
    cases candidate : turn.reopen with
    | none => simpa [reopen, candidate] using certified
    | some scenario =>
      have owner := sameOwner scenario candidate
      apply literalAuthority_transport certified
      · simp [reopen, candidate, owner, running]
      · simp [reopen, candidate, owner, running]
      · refine ⟨[], ?_⟩
        simp [reopen, candidate, owner, running]
  have cleaned (state : State) (valid : state.literalAuthority id active) :
      (serviceHousekeeping state turn).1.literalAuthority id active := by
    unfold serviceHousekeeping
    split
    · exact valid
    · split <;> exact valid
  apply foldl_insertMessage_literalAuthority
  split <;> exact cleaned _ opened

theorem lateReply_unawaited (state : State) (turn : Turn) (reply : Reply) (allow : Bool)
    (fresh : (reply.id, reply.request) ∉ state.awaiting) :
    lateReply state turn reply allow = (state, []) := by
  cases lost : state.processLost <;> simp [lateReply, lost, fresh]

theorem foldl_lateReply_unawaited (turn : Turn) (allow : Bool) (replies : List Reply)
    (initial : State × List Effect)
    (fresh : ∀ reply ∈ replies, (reply.id, reply.request) ∉ initial.1.awaiting) :
    (replies.foldl (fun accumulated reply =>
      let emitted := lateReply accumulated.1 turn reply allow
      (emitted.1, accumulated.2 ++ emitted.2)) initial) = initial := by
  induction replies with
  | nil => rfl
  | cons reply rest ih =>
    simpa only [List.foldl_cons, lateReply_unawaited initial.1 turn reply allow (fresh reply (by simp)),
      List.append_nil] using ih (fun later member => fresh later (by simp [member]))

theorem ActiveWrite.request_matches {active : ActiveWrite} {now : Nat} {write : WriteRequest}
    (issued : active.request now = some write) :
    write.target = active.target ∧ write.stage = .literal ∧ write.attempt = active.attempt ∧
      write.offset = active.offset ∧ write.bytes = active.literal.bytes.drop active.offset := by
  cases target : active.target <;> simp only [ActiveWrite.request, target] at issued <;> split at issued
  all_goals simp only [Option.some.injEq, reduceCtorEq] at issued
  all_goals rw [← issued]; exact ⟨rfl, rfl, rfl, rfl, rfl⟩

theorem request_outstanding_literal (state : State) (turn : Turn) (write : WriteRequest)
    (active : Notification)
    (checked : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)
    (frontier : state.authorityFrontier) (reservation : checked.reservation = active.reservation)
    (rows : checked.rows = state.queued) (issued : active.write.request turn.now = some write)
    (outstanding : (request state turn (.ptyWrite write) (some checked)).response = .outstanding) :
    let sent := request state turn (.ptyWrite write) (some checked)
    (sent.id, .ptyWrite write) ∈ sent.state.awaiting ∧ sent.state.literalAuthority sent.id active ∧
      sent.id.invocation = state.requestChannel ∧ write.target = active.write.target ∧
      write.stage = .literal ∧ write.attempt = active.write.attempt := by
  obtain ⟨target, stage, attempt, _, _⟩ := ActiveWrite.request_matches issued
  refine ⟨?_, request_literalAuthority state turn write active checked frontier reservation rows,
    rfl, target, stage, attempt⟩
  rw [request_awaiting state turn (.ptyWrite write) (some checked) outstanding]
  simp [request]

theorem notificationEcho_preserves (state : State) (active next : Notification) (echoChecked : Bool)
    (checked : (if echoChecked then some active else do
      let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
      let echoed ← original.continuationPrefix (inspectEditor state) active.insertion active.echoed
        (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
      return { active with echoed }) = some next) :
    next.reservation = active.reservation ∧ next.write = active.write ∧
      next.effective = active.effective ∧ next.attemptedAt = active.attemptedAt := by
  split at checked
  · cases checked
    exact ⟨rfl, rfl, rfl, rfl⟩
  · change (Option.bind _ fun echoed => some { active with echoed }) = some next at checked
    obtain ⟨echoed, _, same⟩ := Option.bind_eq_some_iff.mp checked
    cases same
    exact ⟨rfl, rfl, rfl, rfl⟩

theorem advanceNotification_issued (state : State) (turn : Turn) (active : Notification)
    (echoChecked : Bool) (checkedActive : Notification) (write : WriteRequest)
    (clear : state.awaiting.any (fun entry => match entry.2 with
      | .ptyWrite prior => prior.target == active.write.target
      | _ => false) = false)
    (verified : turn.owner = .verified state.scenario.owner)
    (unfenced : state.fenced = false)
    (bound : state.directorBound = true) (locked : turn.paneLocked = true)
    (qualified : requestDrainReady state turn = true)
    (validated : Queue.validate state.queued active.reservation = .ok ())
    (checked : (if echoChecked then some active else do
      let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
      let echoed ← original.continuationPrefix (inspectEditor state) active.insertion active.echoed
        (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
      return { active with echoed }) = some checkedActive)
    (issued : checkedActive.write.request turn.now = some write) :
    let preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked :=
      ⟨active.reservation, state.queued, state.queueSnapshot, validated, verified, locked⟩
    let stamped := if checkedActive.attemptedAt.isSome then checkedActive
      else { checkedActive with attemptedAt := some turn.wallStamp }
    let attemptEvidence := stamped.attemptedAt.map fun attemptedAt =>
      (⟨stamped.reservation, attemptedAt⟩ : Queue.Attempt)
    let issuing := { state with notification := some stamped, attemptEvidence }
    let sent := request issuing turn (.ptyWrite write) (some preview)
    advanceNotification state turn active echoChecked =
      if sent.response == .processLost then
        (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
      else
        match writeResult sent.response with
        | none => (sent.state, [sent.effect])
        | some result =>
          let (next, effects) := resolveNotificationWrite sent.state turn stamped sent.id write result
          (next, sent.effect :: effects) := by
  intro preview stamped attemptEvidence issuing sent
  have owns : state.owns turn = true := by simp [State.owns, verified, unfenced]
  simp only [advanceNotification, Id.run]
  split
  · rename_i blocked
    exact False.elim (Bool.noConfusion (clear.symm.trans blocked))
  · simp only [owns, bound, locked, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceDIte]
    split
    · rename_i rejected
      change (!requestDrainReady state turn) = true at rejected
      simp [qualified] at rejected
    · split
      next cause rejected => rw [validated] at rejected; contradiction
      next accepted =>
        cases echoChecked
        · let continuation : Option Notification := do
            let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
            let echoed ← original.continuationPrefix (inspectEditor state) active.insertion active.echoed
              (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
            return { active with echoed }
          change continuation = some checkedActive at checked
          dsimp only [continuation, bind, pure] at checked
          dsimp only [bind, pure, Id.instMonad]
          simp only [Bool.false_eq_true, ↓reduceIte]
          erw [checked]
          dsimp only
          erw [issued]
          dsimp only
          by_cases lost : (sent.response == .processLost) = true
          · simp [lost, sent, issuing, attemptEvidence, stamped, preview] at *
          · cases h : writeResult sent.response <;>
              simp [lost, h, sent, issuing, attemptEvidence, stamped, preview] at *
        · have selected : active = checkedActive := Option.some.inj checked
          subst checkedActive
          dsimp only [bind, pure, Id.instMonad]
          simp only [↓reduceIte]
          erw [issued]
          dsimp only
          by_cases lost : (sent.response == .processLost) = true
          · simp [lost, sent, issuing, attemptEvidence, stamped, preview] at *
          · cases h : writeResult sent.response <;>
              simp [lost, h, sent, issuing, attemptEvidence, stamped, preview] at *

theorem messageAttemptSeen_reissue (part : MessagePart) (writes : List WriteRecord)
    (first next : WriteRecord) (channel : next.requestId.invocation = first.requestId.invocation)
    (attempt : next.request.attempt = first.request.attempt) :
    messageAttemptSeen part writes next = messageAttemptSeen part writes first := by
  unfold messageAttemptSeen
  congr 1
  exact Prod.ext channel attempt

theorem messageAttemptSeen_append (part : MessagePart) (writes : List WriteRecord)
    (record : WriteRecord) (target : record.request.target = .message part) :
    messageAttemptSeen part (writes ++ [record]) record =
      (messageAttemptSeen part writes record || record.possiblyEffective) := by
  let identifier (entry : WriteRecord) : Nat × Nat := (entry.requestId.invocation, entry.request.attempt)
  let effective (entry : WriteRecord) : Option (Nat × Nat) :=
    if messageTarget part.recipient part.message part.part entry.request.target && entry.possiblyEffective then
      some (identifier entry) else none
  change ((writes ++ [record]).filterMap effective).contains (identifier record) =
    ((writes.filterMap effective).contains (identifier record) || record.possiblyEffective)
  cases effect : record.possiblyEffective <;>
    simp [List.filterMap_append, effective, target, messageTarget, effect]

theorem messageAttemptSeen_append_unrelated (part : MessagePart) (writes : List WriteRecord)
    (prior record : WriteRecord)
    (unrelated : messageTarget part.recipient part.message part.part prior.request.target = false) :
    messageAttemptSeen part (writes ++ [prior]) record = messageAttemptSeen part writes record := by
  let identifier (entry : WriteRecord) : Nat × Nat := (entry.requestId.invocation, entry.request.attempt)
  let effective (entry : WriteRecord) : Option (Nat × Nat) :=
    if messageTarget part.recipient part.message part.part entry.request.target && entry.possiblyEffective then
      some (identifier entry) else none
  change ((writes ++ [prior]).filterMap effective).contains (identifier record) =
    (writes.filterMap effective).contains (identifier record)
  simp [List.filterMap_append, effective, unrelated]

theorem messageAttemptSeen_suffix (part : MessagePart) (state : State)
    (active : Notification) (written suffix : WriteRecord)
    (history : active.effective = messageAttemptSeen part state.writes written)
    (target : written.request.target = .message part)
    (channel : suffix.requestId.invocation = written.requestId.invocation)
    (attempt : suffix.request.attempt = written.request.attempt) :
    messageAttemptSeen part
      (recordWrite state written.requestId written.request written.result).1.writes suffix =
      (active.effective || written.possiblyEffective) := by
  change messageAttemptSeen part (state.writes ++ [written]) suffix = _
  rw [messageAttemptSeen_reissue part _ written suffix channel attempt,
    messageAttemptSeen_append part state.writes written target, history]

theorem messageAttemptSeen_fresh (part : MessagePart) (writes : List WriteRecord)
    (record : WriteRecord)
    (fresh : ∀ prior ∈ writes, prior.request.target = .message part →
      prior.requestId.invocation = record.requestId.invocation → prior.request.attempt < record.request.attempt) :
    messageAttemptSeen part writes record = false := by
  apply Bool.eq_false_iff.mpr
  intro seen
  let identifier (entry : WriteRecord) : Nat × Nat := (entry.requestId.invocation, entry.request.attempt)
  let effective (entry : WriteRecord) : Option (Nat × Nat) :=
    if messageTarget part.recipient part.message part.part entry.request.target && entry.possiblyEffective then
      some (identifier entry) else none
  change (writes.filterMap effective).contains (identifier record) = true at seen
  obtain ⟨prior, member, matched⟩ := List.mem_filterMap.mp (List.contains_iff_mem.mp seen)
  have identity : identifier prior = identifier record := by
    unfold effective at matched
    split at matched
    · exact Option.some.inj matched
    · contradiction
  have target : prior.request.target = .message part := by
    unfold effective at matched
    split at matched
    next hold =>
      have addressed : messageTarget part.recipient part.message part.part prior.request.target = true := by
        cases value : messageTarget part.recipient part.message part.part prior.request.target
        · simp [value] at hold
        · rfl
      cases observed : prior.request.target <;> simp [observed, messageTarget] at addressed
      exact by simp [addressed]
    next => contradiction
  have older := fresh prior member target (congrArg Prod.fst identity)
  exact (Nat.ne_of_lt older) (congrArg Prod.snd identity)

end Runner
