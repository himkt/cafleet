import Spec.Runner.Coherence
import Spec.Runner.Message.Identity
import Spec.Runner.Message.LineageAdmin
import Spec.Runner.Message.LineageKeys

namespace Runner

private theorem requestHuman_lineage (safe : MessageLineage state) (human : write.target = .human) :
    MessageLineage (request state turn (.ptyWrite write)).state := by
  have old {id : RequestId} {pendingWrite : WriteRequest} {notificationDestination : MessageTarget}
      (pending : (id, Request.ptyWrite pendingWrite) ∈
      (request state turn (.ptyWrite write)).state.awaiting)
      (target : pendingWrite.target = .message notificationDestination) :
      (id, Request.ptyWrite pendingWrite) ∈ state.awaiting := by
    unfold request at pending
    dsimp only at pending
    split at pending
    · rcases List.mem_append.mp pending with already | added
      · exact already
      · have same := List.mem_singleton.mp added
        have requests := Prod.mk.inj same |>.2
        cases requests
        rw [human] at target
        contradiction
    · exact pending
  refine {safe with
    awaitingLiteral := ?_
    awaitingKey := ?_
    awaitingOrder := ?_
    awaitingStage := ?_
    singleLiteral := ?_
    messageWriteOrder := ?_}
  · intro id pending notificationDestination member target literal
    obtain ⟨active, installed, authority, channel, pinned⟩ :=
      safe.awaitingLiteral id pending notificationDestination (old member target) target literal
    exact ⟨active, installed, request_preserves_literalAuthority state turn (.ptyWrite write) none id active authority,
      channel, pinned⟩
  · intro id pending notificationDestination member target stage
    exact safe.awaitingKey id pending notificationDestination (old member target) target stage
  · intro id pending notificationDestination member target
    obtain ⟨attempt, channel, occurrence⟩ := safe.awaitingOrder id pending notificationDestination (old member target) target
    exact ⟨attempt, channel, Nat.lt_succ_of_lt occurrence⟩
  · intro id pending notificationDestination member target
    exact safe.awaitingStage id pending notificationDestination (old member target) target
  · intro id prior otherId other notificationDestination otherDestination member otherMember target otherTarget literal otherLiteral
    exact safe.singleLiteral id prior otherId other notificationDestination otherDestination (old member target)
      (old otherMember otherTarget) target otherTarget literal otherLiteral
  · intro record member notificationDestination target
    obtain ⟨attempt, earlier⟩ := safe.messageWriteOrder record member notificationDestination target
    rcases earlier with previous | ⟨channel, occurrence⟩
    · exact ⟨attempt, .inl previous⟩
    · exact ⟨attempt, .inr ⟨channel, Nat.lt_succ_of_lt occurrence⟩⟩

private theorem recordHuman_lineage {id : RequestId} (safe : MessageLineage state)
    (human : write.target = .human) : MessageLineage (recordWrite state id write result).1 := by
  refine safe.reframe ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ installed => installed,
    fun _ present => present, rfl, rfl, Nat.le_refl _, ⟨[⟨id, write, result⟩], rfl, ?_⟩⟩
  intro record member notificationDestination target
  rw [List.mem_singleton.mp member] at target
  simp [human] at target

private theorem humanWrite_lineage (safe : MessageLineage state)
    (changed : humanWrite state count = .ok next) : MessageLineage next := by
  unfold humanWrite at changed
  dsimp only at changed
  cases observed : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause =>
    rw [observed] at changed
    cases changed
  | ok outer =>
    rw [observed] at changed
    cases changed
    refine safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl ?_ rfl rfl rfl (Nat.le_refl _) rfl)
    intro authority installed
    change (if state.outer.pendingSubmits.length > outer.pendingSubmits.length then none
      else state.enter) = some authority at installed
    split at installed
    · contradiction
    · exact installed

private theorem forwardHuman_lineage (safe : MessageLineage state) (turn : Turn) :
    MessageLineage (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  let write : WriteRequest := ⟨.human, .forward, state.occurrence, 0, state.outer.retained⟩
  let sent := request state turn (.ptyWrite write)
  have sentSafe : MessageLineage sent.state := requestHuman_lineage safe rfl
  have logged (result : WriteResult) : MessageLineage (recordWrite sent.state sent.id write result).1 :=
    recordHuman_lineage sentSafe rfl
  have stopped (result : WriteResult) :
      MessageLineage {(recordWrite sent.state sent.id write result).1 with transportStopped := true} := by
    refine (logged result).reframe ?_
    exact .same rfl rfl rfl rfl rfl rfl rfl (fun _ installed => installed) rfl rfl rfl (Nat.le_refl _) rfl
  dsimp only [recordWrite, Prod.fst, Prod.snd]
  repeat' first
    | exact sentSafe
    | exact logged _
    | exact stopped _
    | (apply humanWrite_lineage _ (by assumption); exact logged _)
    | split

private theorem drainTransport_lineage (safe : MessageLineage state) (turn : Turn) :
    MessageLineage (drainTransport state turn).1 := by
  unfold drainTransport
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | exact safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl
        (fun _ installed => by
          dsimp only at installed
          split at installed <;> first | contradiction | exact installed)
        rfl rfl rfl (Nat.le_refl _) rfl)
    | split

private theorem beginDirectorStatus_lineage (safe : MessageLineage state) (turn : Turn) :
    MessageLineage (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  simp only [Id.run]
  repeat' first
    | exact safe
    | exact safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl
        (fun _ installed => installed) rfl rfl rfl (Nat.le_refl _) rfl)
    | exact safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl
        (fun _ installed => by cases installed) rfl rfl rfl (Nat.le_refl _) rfl)
    | split

private theorem inspectOccupied_lineage (safe : MessageLineage state) (due : Due)
    (editor : Editor.Inspection) : MessageLineage (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first
    | exact safe
    | exact safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl
        (fun _ installed => installed) rfl rfl rfl (Nat.le_refl _) rfl)
    | exact safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl
        (fun _ installed => by cases installed) rfl rfl rfl (Nat.le_refl _) rfl)
    | split

@[spec_entry] theorem prepareInbox_lineage (safe : MessageLineage state) (turn : Turn) :
    MessageLineage (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := (serviceClosing state turn).1
  have close : MessageLineage closed := serviceClosing_lineage safe turn
  let human := (if closed.status == .running && !closed.transportStopped && !closed.processLost then
    forwardHuman closed turn else (closed, [])).1
  have forward : MessageLineage human := by
    unfold human
    split
    · exact forwardHuman_lineage close turn
    · exact close
  let drained := (drainInbox human turn).1
  have drain : MessageLineage drained := by
    unfold drained drainInbox
    split
    · exact forward
    · exact drainTransport_lineage forward turn
  let ready := (beginInboxStatus drained turn).1
  have beginStatus : MessageLineage ready := by
    unfold ready beginInboxStatus
    split
    · exact drain
    · exact beginDirectorStatus_lineage drain turn
  let scheduled := schedule ready.deadlines (ready.occupied.map (·.target)) turn.now turn.service
  let timed := {ready with deadlines := scheduled.2}
  let editor := inspectEditor timed
  let inspected := inspectOccupied timed scheduled.1 editor
  have readyLineage : MessageLineage timed := by
    refine beginStatus.reframe ?_
    exact .same rfl rfl rfl rfl rfl rfl rfl (fun _ installed => installed) rfl rfl rfl (Nat.le_refl _) rfl
  have viewed : MessageLineage inspected := inspectOccupied_lineage readyLineage scheduled.1 editor
  change MessageLineage (if ordinaryBarrierCleared inspected editor
    then {inspected with ordinaryBarrier := none} else inspected)
  split
  · exact viewed.reframe (.same rfl rfl rfl rfl rfl rfl rfl (fun _ installed => installed)
      rfl rfl rfl (Nat.le_refl _) rfl)
  · exact viewed

@[spec_entry] theorem prepareInbox_coherent (safe : ReservationCoherent state) (turn : Turn) :
    ReservationCoherent (prepareInbox state turn).state :=
  (prepared_fields state turn).coherent safe

private structure InboxFrame (before after : State) : Prop where
  queued : after.queued = before.queued
  fenced : after.fenced = before.fenced
  status : after.status = before.status

private theorem InboxFrame.trans (first : InboxFrame before middle) (second : InboxFrame middle after) :
    InboxFrame before after :=
  ⟨second.queued.trans first.queued, second.fenced.trans first.fenced, second.status.trans first.status⟩

private theorem humanWrite_frame (changed : humanWrite state count = .ok next) :
    InboxFrame state next := by
  unfold humanWrite at changed
  dsimp only at changed
  cases observed : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause =>
    rw [observed] at changed
    cases changed
  | ok outer =>
    rw [observed] at changed
    cases changed
    exact ⟨rfl, rfl, rfl⟩

private theorem forwardHuman_frame (state : State) (turn : Turn) :
    InboxFrame state (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have forwarded (previous next : State) {count : Nat} (response : humanWrite previous count = .ok next)
      (frame : InboxFrame state previous) : InboxFrame state next :=
    frame.trans (humanWrite_frame response)
  repeat' first
    | exact ⟨rfl, rfl, rfl⟩
    | (apply forwarded _ _ (by assumption); exact ⟨rfl, rfl, rfl⟩)
    | split

private theorem drainInbox_frame (state : State) (turn : Turn) :
    InboxFrame state (drainInbox state turn).1 := by
  unfold drainInbox
  split
  · exact ⟨rfl, rfl, rfl⟩
  · unfold drainTransport
    dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
    repeat' first | exact ⟨rfl, rfl, rfl⟩ | split

private theorem beginInboxStatus_frame (state : State) (turn : Turn) :
    InboxFrame state (beginInboxStatus state turn).1 := by
  unfold beginInboxStatus
  split
  · exact ⟨rfl, rfl, rfl⟩
  · unfold beginDirectorStatus
    simp only [Id.run]
    repeat' first | exact ⟨rfl, rfl, rfl⟩ | split

private theorem prepareInbox_afterClosing (state : State) (turn : Turn) :
    InboxFrame (serviceClosing state turn).1 (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := (serviceClosing state turn).1
  let human := (if closed.status == .running && !closed.transportStopped && !closed.processLost then
    forwardHuman closed turn else (closed, [])).1
  have forward : InboxFrame closed human := by
    unfold human
    split
    · exact forwardHuman_frame closed turn
    · exact ⟨rfl, rfl, rfl⟩
  let drained := (drainInbox human turn).1
  let ready := (beginInboxStatus drained turn).1
  have settled : InboxFrame closed ready :=
    forward.trans ((drainInbox_frame human turn).trans (beginInboxStatus_frame drained turn))
  let scheduled := schedule ready.deadlines (ready.occupied.map (·.target)) turn.now turn.service
  let timed := {ready with deadlines := scheduled.2}
  let editor := inspectEditor timed
  let inspected := inspectOccupied timed scheduled.1 editor
  have viewed : InboxFrame ready inspected := by
    unfold inspected inspectOccupied
    repeat' first | exact ⟨rfl, rfl, rfl⟩ | split
  change InboxFrame closed (if ordinaryBarrierCleared inspected editor
    then {inspected with ordinaryBarrier := none} else inspected)
  have result := settled.trans viewed
  split <;> exact ⟨result.queued, result.fenced, result.status⟩

private theorem closingReplyOperational (state : State) (turn : Turn) (closing : Closing) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) :
    let closed := (resolveClosing state turn closing id write result).1
    closed.queued = state.queued ∧ closed.fenced = state.fenced ∧
      (closed.status = state.status ∨ closed.status = .completed 1) := by
  unfold resolveClosing
  dsimp only [Id.run, Pure.pure, Bind.bind, Id.instMonad]
  split <;> first | exact ⟨rfl, rfl, .inl rfl⟩ | exact ⟨rfl, rfl, .inr rfl⟩

private theorem abandonStep_frame (state : State) (turn : Turn) (entry : RequestId × Request) :
    InboxFrame state (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try exact ⟨rfl, rfl, rfl⟩
  next write =>
    unfold abandonOutstandingStep
    dsimp only
    split <;> exact ⟨rfl, rfl, rfl⟩

private theorem closingOperational (state : State) (turn : Turn) :
    let closed := (serviceClosing state turn).1
    closed.queued = state.queued ∧ closed.fenced = state.fenced ∧
      (closed.status = state.status ∨ closed.status = .completed 1) := by
  have abandoned (current : State) (entry : RequestId × Request) (before : InboxFrame state current) :
      let next := abandonOutstandingStep turn current entry
      next.queued = state.queued ∧ next.fenced = state.fenced ∧
        (next.status = state.status ∨ next.status = .completed 1) := by
    have frame := before.trans (abandonStep_frame current turn entry)
    exact ⟨frame.queued, frame.fenced, .inl frame.status⟩
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact ⟨rfl, rfl, .inl rfl⟩
    | exact ⟨rfl, rfl, .inr rfl⟩
    | exact closingReplyOperational _ _ _ _ _ _
    | (apply abandoned; exact ⟨rfl, rfl, rfl⟩)
    | split

@[spec_entry] structure InboxFields (before after : State) : Prop where
  scenario : after.scenario = before.scenario
  queued : after.queued = before.queued
  pending : after.pending = before.pending
  notification : after.notification = before.notification
  frozen : after.frozen = before.frozen
  fenced : after.fenced = before.fenced
  status : after.status = before.status ∨ after.status = .completed 1

@[spec_entry] theorem prepareInbox_fields (state : State) (turn : Turn) :
    InboxFields state (prepareInbox state turn).state := by
  have reservations := prepared_fields state turn
  have afterClosing := prepareInbox_afterClosing state turn
  have closed := closingOperational state turn
  refine ⟨Identity.prepared_scenario state turn, afterClosing.queued.trans closed.1,
    reservations.pending, reservations.active, reservations.frozen,
    afterClosing.fenced.trans closed.2.1, ?_⟩
  rw [afterClosing.status]
  exact closed.2.2

@[spec_entry] theorem prepareInbox_status_of_no_closing (state : State) (turn : Turn)
    (noClosing : state.closing = none) : (prepareInbox state turn).state.status = state.status := by
  rw [(prepareInbox_afterClosing state turn).status]
  simp [serviceClosing, noClosing]

@[spec_entry] theorem InboxFields.running (fields : InboxFields before after)
    (running : after.status = .running) : before.status = .running := by
  rcases fields.status with same | stopped
  · exact same.symm.trans running
  · rw [stopped] at running
    contradiction

@[spec_entry] theorem InboxFields.phase (fields : InboxFields before after) :
    after.messagePhase = before.messagePhase ∨ after.messagePhase = .down := by
  rcases fields.status with same | down
  · exact .inl (by simp only [State.messagePhase, same, fields.fenced, fields.pending,
      fields.notification, fields.frozen])
  · exact .inr (by simp [State.messagePhase, down])

end Runner

attribute [guide_entry] Runner.InboxFields Runner.InboxFields.running
