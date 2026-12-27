import Spec.Runner.Message.Requests

namespace Runner

def State.previewPart (state : State) (reservation : Queue.Reservation) : MessagePart :=
  ⟨⟨state.scenario.owner.database, reservation.recipient⟩, reservation.id, (reservation.written + 1).toNat⟩

def State.previewSeen (state : State) (part : MessagePart) (channel attempt : Nat) : Bool :=
  messageAttemptSeen part state.writes ⟨⟨channel, 0⟩, ⟨.message part, .literal, attempt, 0, []⟩, .noIO⟩

structure LiteralPin (active : Notification) (write : WriteRequest) : Prop where
  target : write.target = active.write.target
  stage : write.stage = .literal
  attempt : write.attempt = active.write.attempt
  offset : write.offset = active.write.offset
  bytes : write.bytes = active.write.literal.bytes.drop active.write.offset

@[spec_entry, guide_entry] def MessageWriteOrder (state : State) : Prop :=
  ∀ record ∈ state.writes, ∀ part, record.request.target = .message part →
    record.request.attempt ≤ record.requestId.occurrence ∧ record.requestId.precedes state.nextId

def AwaitingMessageOrder (state : State) : Prop :=
  ∀ id write part, (id, Request.ptyWrite write) ∈ state.awaiting → write.target = .message part →
    write.attempt ≤ id.occurrence ∧ id.invocation = state.requestChannel ∧ id.occurrence < state.occurrence

@[spec_entry] structure MessageLineage (state : State) : Prop where
  frozenValid : ∀ frozen, state.frozen = some frozen →
    frozen.reservation.recipient = state.scenario.recipient ∧ Queue.validate state.queued frozen.reservation = .ok ()
  pendingOwner : ∀ pending, state.pending = some pending → pending.owner = state.scenario.owner
  activeTarget : ∀ active, state.notification = some active →
    active.write.target = .message (state.previewPart active.reservation)
  activeEffect : ∀ active, state.notification = some active →
    active.effective = state.previewSeen (state.previewPart active.reservation) state.requestChannel active.write.attempt
  activeProgress : ∀ active, state.notification = some active → 0 < active.write.offset → active.effective = true
  awaitingLiteral : ∀ id write part, (id, Request.ptyWrite write) ∈ state.awaiting →
    write.target = .message part → write.stage = .literal →
    ∃ active, state.notification = some active ∧ state.literalAuthority id active ∧
      id.invocation = state.requestChannel ∧ LiteralPin active write
  awaitingKey : ∀ id write part, (id, Request.ptyWrite write) ∈ state.awaiting →
    write.target = .message part → (write.stage = .closePaste ∨ write.stage = .submit) →
    state.previewSeen part id.invocation write.attempt = true
  closingSeen : ∀ closing part, state.closing = some closing → closing.target = .message part →
    state.previewSeen part state.requestChannel closing.attempt = true
  enterSeen : ∀ enter, state.enter = some enter → state.previewSeen enter.part state.requestChannel enter.attempt = true
  awaitingOrder : AwaitingMessageOrder state
  awaitingStage : ∀ id write part, (id, Request.ptyWrite write) ∈ state.awaiting →
    write.target = .message part → write.stage = .literal ∨ write.stage = .closePaste ∨ write.stage = .submit
  singleLiteral : ∀ id first otherId other firstPart otherPart,
    (id, Request.ptyWrite first) ∈ state.awaiting → (otherId, Request.ptyWrite other) ∈ state.awaiting →
    first.target = .message firstPart → other.target = .message otherPart →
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
    ∀ record ∈ added, ∀ part, record.request.target ≠ .message part

theorem messageAttemptSeen_unrelated (part : MessagePart) (before added : List WriteRecord) (record : WriteRecord)
    (unrelated : ∀ entry ∈ added, ∀ target, entry.request.target ≠ .message target) :
    messageAttemptSeen part (before ++ added) record = messageAttemptSeen part before record := by
  induction added generalizing before with
  | nil => simp only [List.append_nil]
  | cons first rest induction =>
    have omitted : messageTarget part.recipient part.message part.part first.request.target = false := by
      cases target : first.request.target with
      | message key => exact False.elim (unrelated first List.mem_cons_self key target)
      | ordinary _ _ | permission _ _ | human => rfl
    rw [← List.singleton_append, ← List.append_assoc, induction, messageAttemptSeen_append_unrelated _ _ _ _ omitted]
    exact fun entry member => unrelated entry (List.mem_cons_of_mem _ member)

theorem MessageLineage.reframe {before after : State} (lineage : MessageLineage before)
    (frame : LineageFrame before after) : MessageLineage after := by
  obtain ⟨added, addedWrites, unrelated⟩ := frame.writes
  have seen (part : MessagePart) (channel attempt : Nat) :
      after.previewSeen part channel attempt = before.previewSeen part channel attempt := by
    unfold State.previewSeen
    rw [addedWrites]
    exact messageAttemptSeen_unrelated part before.writes added _ unrelated
  have part (reservation : Queue.Reservation) : after.previewPart reservation = before.previewPart reservation := by
    simp only [State.previewPart, frame.owner]
  have authority (id : RequestId) (active : Notification) :
      after.literalAuthority id active ↔ before.literalAuthority id active := by
    simp only [State.literalAuthority, State.authorityFor, frame.authorities, frame.owner, frame.queued]
  constructor
  · simpa only [frame.frozen, frame.recipient, frame.queued] using lineage.frozenValid
  · simpa only [frame.pending, frame.owner] using lineage.pendingOwner
  · simpa only [frame.notification, part] using lineage.activeTarget
  · simpa only [frame.notification, seen, part, frame.channel] using lineage.activeEffect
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
  · intro id first otherId other firstPart otherPart firstMem otherMem firstTarget otherTarget firstStage otherStage
    exact lineage.singleLiteral id first otherId other firstPart otherPart
      (frame.awaiting _ firstMem) (frame.awaiting _ otherMem) firstTarget otherTarget firstStage otherStage
  · intro record member target addressed
    rw [addedWrites, List.mem_append] at member
    rcases member with earlier | appended
    · obtain ⟨attempt, channel | ⟨channel, id⟩⟩ := lineage.messageWriteOrder record earlier target addressed
      · exact ⟨attempt, Or.inl (by simpa only [State.nextId, frame.channel] using channel)⟩
      · exact ⟨attempt, Or.inr ⟨by simpa only [State.nextId, frame.channel] using channel,
          Nat.lt_of_lt_of_le id frame.occurrence⟩⟩
    · exact False.elim (unrelated record appended target addressed)

theorem MessageLineage.filterAwaiting {state : State} (lineage : MessageLineage state)
    (keep : RequestId × Request → Bool) : MessageLineage { state with awaiting := state.awaiting.filter keep } :=
  lineage.reframe ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ installed => installed,
    fun _ member => (List.mem_filter.mp member).1, rfl, rfl, Nat.le_refl _, ⟨[], by simp, by simp⟩⟩

theorem MessageLineage.consumeLiteral {state : State} (lineage : MessageLineage state)
    {id : RequestId} {write : WriteRequest} {part : MessagePart}
    (pending : (id, Request.ptyWrite write) ∈ state.awaiting)
    (target : write.target = .message part) (stage : write.stage = .literal) :
    ∀ otherId other otherPart,
      (otherId, Request.ptyWrite other) ∈ state.awaiting.filter (· != (id, Request.ptyWrite write)) →
      other.target = .message otherPart → other.stage ≠ .literal := by
  intro otherId other otherPart listed addressed literal
  obtain ⟨present, remains⟩ := List.mem_filter.mp listed
  obtain ⟨sameId, sameWrite⟩ := lineage.singleLiteral id write otherId other part otherPart
    pending present target addressed stage literal
  subst otherId
  subst other
  simp at remains

theorem create_messageLineage {scenario : Scenario} {state : State} (created : create scenario = .ok state) :
    MessageLineage state := by
  unfold create at created
  split at created
  · contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause => rw [terminal] at created; cases created
  | ok value =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause => rw [terminal, outer] at created; cases created
    | ok configured =>
      rw [terminal, outer] at created
      cases created
      constructor <;> simp [AwaitingMessageOrder, MessageWriteOrder]

attribute [spec_entry] State.previewPart State.previewSeen LiteralPin LineageFrame MessageLineage.reframe
  MessageLineage.filterAwaiting create_messageLineage

end Runner

attribute [guide_entry] Runner.LiteralPin Runner.MessageLineage
