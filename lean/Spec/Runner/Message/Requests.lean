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

theorem lateReply_unawaited (state : State) (turn : Turn) (reply : Reply) (allow : Bool)
    (fresh : (reply.id, reply.request) ∉ state.awaiting) :
    lateReply state turn reply allow = (state, []) := by
  cases lost : state.processLost <;> simp [lateReply, lost, fresh]

theorem messageAttemptSeen_reissue (notificationDestination : MessageTarget) (writes : List WriteRecord)
    (first next : WriteRecord) (channel : next.requestId.invocation = first.requestId.invocation)
    (attempt : next.request.attempt = first.request.attempt) :
    messageAttemptSeen notificationDestination writes next = messageAttemptSeen notificationDestination writes first := by
  unfold messageAttemptSeen
  congr 1
  exact Prod.ext channel attempt

theorem messageAttemptSeen_append (notificationDestination : MessageTarget) (writes : List WriteRecord)
    (record : WriteRecord) (target : record.request.target = .message notificationDestination) :
    messageAttemptSeen notificationDestination (writes ++ [record]) record =
      (messageAttemptSeen notificationDestination writes record || record.possiblyEffective) := by
  let identifier (entry : WriteRecord) : Nat × Nat := (entry.requestId.invocation, entry.request.attempt)
  let effective (entry : WriteRecord) : Option (Nat × Nat) :=
    if messageTarget notificationDestination.key notificationDestination.id entry.request.target && entry.possiblyEffective then
      some (identifier entry) else none
  change ((writes ++ [record]).filterMap effective).contains (identifier record) =
    ((writes.filterMap effective).contains (identifier record) || record.possiblyEffective)
  cases effect : record.possiblyEffective <;>
    simp [List.filterMap_append, effective, target, messageTarget, effect]

theorem messageAttemptSeen_append_unrelated (notificationDestination : MessageTarget) (writes : List WriteRecord)
    (prior record : WriteRecord)
    (unrelated : messageTarget notificationDestination.key notificationDestination.id prior.request.target = false) :
    messageAttemptSeen notificationDestination (writes ++ [prior]) record = messageAttemptSeen notificationDestination writes record := by
  let identifier (entry : WriteRecord) : Nat × Nat := (entry.requestId.invocation, entry.request.attempt)
  let effective (entry : WriteRecord) : Option (Nat × Nat) :=
    if messageTarget notificationDestination.key notificationDestination.id entry.request.target && entry.possiblyEffective then
      some (identifier entry) else none
  change ((writes ++ [prior]).filterMap effective).contains (identifier record) =
    (writes.filterMap effective).contains (identifier record)
  simp [List.filterMap_append, effective, unrelated]

theorem messageAttemptSeen_fresh (notificationDestination : MessageTarget) (writes : List WriteRecord)
    (record : WriteRecord)
    (fresh : ∀ prior ∈ writes, prior.request.target = .message notificationDestination →
      prior.requestId.invocation = record.requestId.invocation → prior.request.attempt < record.request.attempt) :
    messageAttemptSeen notificationDestination writes record = false := by
  apply Bool.eq_false_iff.mpr
  intro seen
  let identifier (entry : WriteRecord) : Nat × Nat := (entry.requestId.invocation, entry.request.attempt)
  let effective (entry : WriteRecord) : Option (Nat × Nat) :=
    if messageTarget notificationDestination.key notificationDestination.id entry.request.target && entry.possiblyEffective then
      some (identifier entry) else none
  change (writes.filterMap effective).contains (identifier record) = true at seen
  obtain ⟨prior, member, matched⟩ := List.mem_filterMap.mp (List.contains_iff_mem.mp seen)
  have identity : identifier prior = identifier record := by
    unfold effective at matched
    split at matched
    · exact Option.some.inj matched
    · contradiction
  have target : prior.request.target = .message notificationDestination := by
    unfold effective at matched
    split at matched
    next hold =>
      have addressed : messageTarget notificationDestination.key notificationDestination.id prior.request.target = true := by
        cases value : messageTarget notificationDestination.key notificationDestination.id prior.request.target
        · simp [value] at hold
        · rfl
      cases observed : prior.request.target <;> simp [observed, messageTarget] at addressed
      exact by simp [addressed]
    next => contradiction
  have older := fresh prior member target (congrArg Prod.fst identity)
  exact (Nat.ne_of_lt older) (congrArg Prod.snd identity)

end Runner
