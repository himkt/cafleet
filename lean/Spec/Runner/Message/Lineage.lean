import Spec.Runner.Message.Requests

namespace Runner

def State.previewTarget (state : State) (reservation : Queue.Reservation) : MessageTarget :=
  ⟨⟨state.scenario.owner.database, reservation.recipient⟩, reservation.id⟩

def State.previewSeen (state : State) (notificationDestination : MessageTarget) (channel attempt : Nat) : Bool :=
  messageAttemptSeen notificationDestination state.writes ⟨⟨channel, 0⟩, ⟨.message notificationDestination, .literal, attempt, 0, []⟩, .noIO⟩

structure LiteralPin (active : Notification) (write : WriteRequest) : Prop where
  target : write.target = active.write.target
  stage : write.stage = .literal
  attempt : write.attempt = active.write.attempt
  offset : write.offset = active.write.offset
  bytes : write.bytes = active.write.literal.bytes.drop active.write.offset

@[spec_entry] def MessageWriteOrder (state : State) : Prop :=
  ∀ record ∈ state.writes, ∀ notificationDestination, record.request.target = .message notificationDestination →
    record.request.attempt ≤ record.requestId.occurrence ∧ record.requestId.precedes state.nextId

def AwaitingMessageOrder (state : State) : Prop :=
  ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ state.awaiting → write.target = .message notificationDestination →
    write.attempt ≤ id.occurrence ∧ id.invocation = state.requestChannel ∧ id.occurrence < state.occurrence

@[spec_entry] structure MessageLineage (state : State) : Prop where
  frozenValid : ∀ frozen, state.frozen = some frozen →
    frozen.reservation.recipient = state.scenario.recipient ∧ Queue.validate state.queued frozen.reservation = .ok ()
  pendingOwner : ∀ pending, state.pending = some pending → pending.owner = state.scenario.owner
  activeTarget : ∀ active, state.notification = some active →
    active.write.target = .message (state.previewTarget active.reservation)
  activeEffect : ∀ active, state.notification = some active →
    active.effective = state.previewSeen (state.previewTarget active.reservation) state.requestChannel active.write.attempt
  activeProgress : ∀ active, state.notification = some active → 0 < active.write.offset → active.effective = true
  awaitingLiteral : ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ state.awaiting →
    write.target = .message notificationDestination → write.stage = .literal →
    ∃ active, state.notification = some active ∧ state.literalAuthority id active ∧
      id.invocation = state.requestChannel ∧ LiteralPin active write
  awaitingKey : ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ state.awaiting →
    write.target = .message notificationDestination → (write.stage = .closePaste ∨ write.stage = .submit) →
    state.previewSeen notificationDestination id.invocation write.attempt = true
  closingSeen : ∀ closing notificationDestination, state.closing = some closing → closing.target = .message notificationDestination →
    state.previewSeen notificationDestination state.requestChannel closing.attempt = true
  enterSeen : ∀ enter, state.enter = some enter → state.previewSeen enter.target state.requestChannel enter.attempt = true
  awaitingOrder : AwaitingMessageOrder state
  awaitingStage : ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ state.awaiting →
    write.target = .message notificationDestination → write.stage = .literal ∨ write.stage = .closePaste ∨ write.stage = .submit
  singleLiteral : ∀ id first otherId other firstDestination otherDestination,
    (id, Request.ptyWrite first) ∈ state.awaiting → (otherId, Request.ptyWrite other) ∈ state.awaiting →
    first.target = .message firstDestination → other.target = .message otherDestination →
    first.stage = .literal → other.stage = .literal → id = otherId ∧ first = other
  messageWriteOrder : MessageWriteOrder state

structure LineageFrame (before after : State) : Prop where
  owner : after.scenario.owner = before.scenario.owner
  recipient : after.scenario.recipient = before.scenario.recipient
  queued : after.queued = before.queued
  frozen : after.frozen = before.frozen
  pending : after.pending = before.pending
  notification : after.notification = before.notification
  closing : after.closing = before.closing
  enter : ∀ entry, after.enter = some entry → before.enter = some entry
  awaiting : ∀ entry ∈ after.awaiting, entry ∈ before.awaiting
  authorities : after.requestAuthorities = before.requestAuthorities
  channel : after.requestChannel = before.requestChannel
  occurrence : before.occurrence ≤ after.occurrence
  writes : ∃ added, after.writes = before.writes ++ added ∧
    ∀ record ∈ added, ∀ notificationDestination, record.request.target ≠ .message notificationDestination

theorem messageAttemptSeen_unrelated (notificationDestination : MessageTarget) (before added : List WriteRecord) (record : WriteRecord)
    (unrelated : ∀ entry ∈ added, ∀ target, entry.request.target ≠ .message target) :
    messageAttemptSeen notificationDestination (before ++ added) record = messageAttemptSeen notificationDestination before record := by
  induction added generalizing before with
  | nil => simp only [List.append_nil]
  | cons first rest induction =>
    have omitted : messageTarget notificationDestination.key notificationDestination.id first.request.target = false := by
      cases target : first.request.target with
      | message key => exact False.elim (unrelated first List.mem_cons_self key target)
      | ordinary _ _ | permission _ _ | human => rfl
    rw [← List.singleton_append, ← List.append_assoc, induction, messageAttemptSeen_append_unrelated _ _ _ _ omitted]
    exact fun entry member => unrelated entry (List.mem_cons_of_mem _ member)

theorem MessageLineage.reframe {before after : State} (lineage : MessageLineage before)
    (frame : LineageFrame before after) : MessageLineage after := by
  obtain ⟨added, addedWrites, unrelated⟩ := frame.writes
  have seen (notificationDestination : MessageTarget) (channel attempt : Nat) :
      after.previewSeen notificationDestination channel attempt = before.previewSeen notificationDestination channel attempt := by
    unfold State.previewSeen
    rw [addedWrites]
    exact messageAttemptSeen_unrelated notificationDestination before.writes added _ unrelated
  have notificationDestination (reservation : Queue.Reservation) : after.previewTarget reservation = before.previewTarget reservation := by
    simp only [State.previewTarget, frame.owner]
  have authority (id : RequestId) (active : Notification) :
      after.literalAuthority id active ↔ before.literalAuthority id active := by
    simp only [State.literalAuthority, State.authorityFor, frame.authorities, frame.owner, frame.queued]
  constructor
  · simpa only [frame.frozen, frame.recipient, frame.queued] using lineage.frozenValid
  · simpa only [frame.pending, frame.owner] using lineage.pendingOwner
  · simpa only [frame.notification, notificationDestination] using lineage.activeTarget
  · simpa only [frame.notification, seen, notificationDestination, frame.channel] using lineage.activeEffect
  · simpa only [frame.notification] using lineage.activeProgress
  · intro id write target member addressed stage
    obtain ⟨active, installed, pinned, channel, raw⟩ := lineage.awaitingLiteral id write target
      (frame.awaiting _ member) addressed stage
    exact ⟨active, by simpa only [frame.notification] using installed, (authority id active).mpr pinned,
      by simpa only [frame.channel] using channel, raw⟩
  · intro id write target member addressed stage
    rw [seen]
    exact lineage.awaitingKey id write target (frame.awaiting _ member) addressed stage
  · simpa only [frame.closing, seen, frame.channel] using lineage.closingSeen
  · intro entry installed
    rw [seen, frame.channel]
    exact lineage.enterSeen entry (frame.enter entry installed)
  · intro id write target member addressed
    obtain ⟨attempt, channel, occurrence⟩ := lineage.awaitingOrder id write target (frame.awaiting _ member) addressed
    exact ⟨attempt, by simpa only [frame.channel] using channel, Nat.lt_of_lt_of_le occurrence frame.occurrence⟩
  · intro id write target member addressed
    exact lineage.awaitingStage id write target (frame.awaiting _ member) addressed
  · intro id first otherId other firstDestination otherDestination firstMem otherMem firstTarget otherTarget firstStage otherStage
    exact lineage.singleLiteral id first otherId other firstDestination otherDestination
      (frame.awaiting _ firstMem) (frame.awaiting _ otherMem) firstTarget otherTarget firstStage otherStage
  · intro record member target addressed
    rw [addedWrites, List.mem_append] at member
    rcases member with earlier | appended
    · obtain ⟨attempt, channel | ⟨channel, id⟩⟩ := lineage.messageWriteOrder record earlier target addressed
      · exact ⟨attempt, Or.inl (by simpa only [State.nextId, frame.channel] using channel)⟩
      · exact ⟨attempt, Or.inr ⟨by simpa only [State.nextId, frame.channel] using channel,
          Nat.lt_of_lt_of_le id frame.occurrence⟩⟩
    · exact False.elim (unrelated record appended target addressed)

@[spec_entry] theorem MessageWriteOrder.freshPreview (ordered : MessageWriteOrder state) (notificationDestination : MessageTarget) :
    state.previewSeen notificationDestination state.requestChannel state.occurrence = false := by
  unfold State.previewSeen
  apply messageAttemptSeen_fresh
  intro prior member target channel
  obtain ⟨attempt, issued⟩ := ordered prior member notificationDestination target
  have earlier : prior.requestId.occurrence < state.occurrence := by
    change prior.requestId.invocation = state.requestChannel at channel
    rcases issued with previous | current
    · exact False.elim (Nat.ne_of_lt previous channel)
    · exact current.2
  exact Nat.lt_of_le_of_lt attempt earlier

theorem MessageLineage.requestNonMessage (safe : MessageLineage state) (turn : Turn) (operation : Request)
    (other : ∀ write destination, operation = .ptyWrite write → write.target ≠ .message destination) :
    MessageLineage (request state turn operation).state := by
  have old {id : RequestId} {write : WriteRequest} {destination : MessageTarget}
      (pending : (id, Request.ptyWrite write) ∈ (request state turn operation).state.awaiting)
      (target : write.target = .message destination) :
      (id, Request.ptyWrite write) ∈ state.awaiting := by
    change (id, Request.ptyWrite write) ∈
      (if (request state turn operation).response == .outstanding then
        state.awaiting ++ [(state.nextId, operation)] else state.awaiting) at pending
    split at pending
    · rcases List.mem_append.mp pending with prior | added
      · exact prior
      · exact (other write destination (Prod.mk.inj (List.mem_singleton.mp added)).2.symm target).elim
    · exact pending
  refine {safe with
    awaitingLiteral := ?_
    awaitingKey := ?_
    awaitingOrder := ?_
    awaitingStage := ?_
    singleLiteral := ?_
    messageWriteOrder := ?_}
  · intro id pending destination member target literal
    obtain ⟨active, installed, authority, channel, pinned⟩ :=
      safe.awaitingLiteral id pending destination (old member target) target literal
    exact ⟨active, installed, request_preserves_literalAuthority state turn operation none id active authority,
      channel, pinned⟩
  · intro id pending destination member target stage
    exact safe.awaitingKey id pending destination (old member target) target stage
  · intro id pending destination member target
    obtain ⟨attempt, channel, occurrence⟩ := safe.awaitingOrder id pending destination (old member target) target
    exact ⟨attempt, channel, Nat.lt_succ_of_lt occurrence⟩
  · intro id pending destination member target
    exact safe.awaitingStage id pending destination (old member target) target
  · intro id prior otherId other destination otherDestination member otherMember target otherTarget literal otherLiteral
    exact safe.singleLiteral id prior otherId other destination otherDestination (old member target)
      (old otherMember otherTarget) target otherTarget literal otherLiteral
  · intro record member destination target
    obtain ⟨attempt, earlier⟩ := safe.messageWriteOrder record member destination target
    rcases earlier with previous | ⟨channel, occurrence⟩
    · exact ⟨attempt, .inl previous⟩
    · exact ⟨attempt, .inr ⟨channel, Nat.lt_succ_of_lt occurrence⟩⟩

theorem MessageLineage.consumeLiteral {state : State} (lineage : MessageLineage state)
    {id : RequestId} {write : WriteRequest} {notificationDestination : MessageTarget}
    (pending : (id, Request.ptyWrite write) ∈ state.awaiting)
    (target : write.target = .message notificationDestination) (stage : write.stage = .literal) :
    ∀ otherId other otherDestination,
      (otherId, Request.ptyWrite other) ∈ state.awaiting.filter (· != (id, Request.ptyWrite write)) →
      other.target = .message otherDestination → other.stage ≠ .literal := by
  intro otherId other otherDestination listed addressed literal
  obtain ⟨present, remains⟩ := List.mem_filter.mp listed
  obtain ⟨sameId, sameWrite⟩ := lineage.singleLiteral id write otherId other notificationDestination otherDestination
    pending present target addressed stage literal
  subst otherId
  subst other
  simp at remains

theorem create_messageLineage {scenario : Scenario} {state : State} (created : create scenario = .ok state) :
    MessageLineage state := by
  obtain ⟨_, _, rfl⟩ := create_eq created
  constructor <;> simp [AwaitingMessageOrder, MessageWriteOrder, State.frozen, State.pending,
    State.notification, State.closing, DeliveryState.frozen, DeliveryState.pending,
    DeliveryState.notification, DeliveryState.closing]

attribute [spec_entry] State.previewTarget State.previewSeen LiteralPin LineageFrame MessageLineage.reframe
  create_messageLineage

end Runner
