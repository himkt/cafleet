import Spec.Runner

namespace Runner.Frame

private theorem idPure (value : α) : (pure value : Id α) = value := rfl

def LogExtends (before after : State) : Prop :=
  ∃ messages writes, after.messages = before.messages ++ messages ∧
    after.writes = before.writes ++ writes

theorem LogExtends.same {before after : State}
    (messages : after.messages = before.messages) (writes : after.writes = before.writes) :
    LogExtends before after :=
  ⟨[], [], by simpa using messages, by simpa using writes⟩

theorem LogExtends.refl (state : State) : LogExtends state state := .same rfl rfl

theorem LogExtends.trans {first second third : State}
    (prefix₁ : LogExtends first second) (prefix₂ : LogExtends second third) :
    LogExtends first third := by
  obtain ⟨messages₁, writes₁, m₁, w₁⟩ := prefix₁
  obtain ⟨messages₂, writes₂, m₂, w₂⟩ := prefix₂
  exact ⟨messages₁ ++ messages₂, writes₁ ++ writes₂,
    by rw [m₂, m₁, List.append_assoc], by rw [w₂, w₁, List.append_assoc]⟩

theorem LogExtends.journal {before after : State} (extendsLog : LogExtends before after)
    (source : State) (turn : Turn) (action : MessageAction)
    {rowEffect : MessageRows source.queued action after.queued} :
    LogExtends before (Runner.journal source after turn action rowEffect) := by
  apply extendsLog.trans
  exact ⟨[_], [], rfl, by simp [Runner.journal]⟩

theorem LogExtends.recordWrite (state : State) (id : RequestId) (write : WriteRequest)
    (result : WriteResult) : LogExtends state (Runner.recordWrite state id write result).1 :=
  ⟨[], [⟨id, write, result⟩], by simp [Runner.recordWrite], rfl⟩

def Stable (before after : State) : Prop :=
  LogExtends before after ∧ after.input = before.input

theorem Stable.same {before after : State}
    (m : after.messages = before.messages) (w : after.writes = before.writes)
    (i : after.input = before.input) : Stable before after :=
  ⟨LogExtends.same m w, i⟩

theorem Stable.trans {before middle after : State}
    (first : Stable before middle) (second : Stable middle after) : Stable before after :=
  ⟨first.1.trans second.1, second.2.trans first.2⟩

theorem Stable.journal {before after : State} (stable : Stable before after)
    (source : State) (turn : Turn) (action : MessageAction)
    {rowEffect : MessageRows source.queued action after.queued} :
    Stable before (Runner.journal source after turn action rowEffect) :=
  ⟨stable.1.journal source turn action, stable.2⟩

theorem Stable.reframe {before middle after : State} (stable : Stable before middle)
    (messages : after.messages = middle.messages) (writes : after.writes = middle.writes)
    (input : after.input = middle.input) : Stable before after :=
  stable.trans (.same messages writes input)

theorem request_stable (state : State) (turn : Turn) (operation : Request) :
    Stable state (request state turn operation).state := .same rfl rfl rfl

private theorem record_stable (state : State) (id : RequestId) (write : WriteRequest)
    (result : WriteResult) : Stable state (recordWrite state id write result).1 :=
  ⟨LogExtends.recordWrite state id write result, rfl⟩

theorem applyAccounting_stable (state : State) (pending : Accounting) (response : Response) :
    Stable state (applyAccounting state pending response).1 := by
  unfold applyAccounting
  repeat' first | exact Stable.same rfl rfl rfl | split
private theorem accountJournal_stable (state : State) (turn : Turn) (pending : Accounting) :
    let sent := request state turn (.account pending 0)
    let next := (applyAccounting sent.state pending sent.response).1
    ∀ rows : MessageRows sent.state.queued (.account pending sent.response) next.queued,
      Stable state (journal sent.state next turn (.account pending sent.response) rows) := by
  intro sent next rows
  exact ((request_stable state turn _).trans (applyAccounting_stable _ pending _)).journal _ _ _

theorem completeNotification_stable (state : State) (turn : Turn) (active : Notification)
    (part : MessagePart) : Stable state (completeNotification state turn active part).1 := by
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
  let enter := ((state.queued.find? (·.id == part.message)).map (·.sender)).map fun sender =>
    { part, sender, attempt := active.write.attempt, literalBoundary := (snapshot state).screenSeq,
      bracketed := active.write.literal.bracketed : EnterAuthority }
  let installed := journal state
    { state with pending := some pending, notification := none, occupied := some { part }, enter }
    turn (.complete pending)
  have staged : Stable state installed := (Stable.same rfl rfl rfl).journal state turn (.complete pending)
  simp only [completeNotification]
  split
  · exact staged.trans (accountJournal_stable installed turn pending _)
  · exact staged

set_option maxHeartbeats 1600000 in
theorem stopNotification_stable (state : State) (turn : Turn) (active : Notification)
    (unknown : Bool) : Stable state (stopNotification state turn active unknown).1 := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases unowned : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left unowned]
    exact Stable.journal (Stable.same rfl rfl rfl) _ _ _
  rw [ite_eq_right unowned]
  by_cases retained : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
    exact Stable.same rfl rfl rfl
  rw [ite_eq_right retained]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact Stable.journal (Stable.same rfl rfl rfl) _ _ _
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := request state turn planned.1
  have sentStable : Stable state sent.state := request_stable state turn planned.1
  change Stable state (if sent.response == .processLost then (_ : State × List Effect) else _).1
  split
  · apply Stable.journal
    exact sentStable.reframe rfl rfl rfl
  have occupiedStable (next : State) (stable : Stable state next) :
      Stable state (if unknown || active.effective then
        match active.write.target with
        | .message part => { next with occupied := some { part }, enter := none }
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact stable.reframe rfl rfl rfl
    · exact stable
  have finish (next : State) (recorded : List Effect) (stable : Stable state next) :
      Stable state (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with closing }, sent.effect :: recorded)
        | .error cause =>
          (journalCrash next { next with status := .completed 1 } turn,
            sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · exact stable.reframe rfl rfl rfl
    · unfold journalCrash
      apply Stable.journal
      exact stable.reframe rfl rfl rfl
  apply finish
  apply occupiedStable
  apply Stable.journal
  repeat' first
    | exact sentStable.reframe rfl rfl rfl
    | (have base := sentStable; simp only [sent, planned, attempt, *] at base
       exact base.reframe rfl rfl rfl)
    | split

theorem resolveNotificationWrite_stable (state : State) (turn : Turn)
    (active : Notification) (id : RequestId) (write : WriteRequest) (result : WriteResult) :
    Stable state (resolveNotificationWrite state turn active id write result).1 := by
  delta resolveNotificationWrite
  dsimp only [recordWrite]
  split
  · apply Stable.journal
    exact (record_stable state id write result).reframe rfl rfl rfl
  · split
    · apply Stable.trans _ (completeNotification_stable _ _ _ _)
      apply Stable.journal
      exact (record_stable state id write result).reframe rfl rfl rfl
    · apply Stable.journal
      exact (record_stable state id write result).reframe rfl rfl rfl
  · apply Stable.trans _ (stopNotification_stable _ _ _ _)
    apply Stable.journal
    exact (record_stable state id write result).reframe rfl rfl rfl
  · exact stopNotification_stable _ _ _ _

private theorem resolveClosing_stable (state : State) (turn : Turn) (closing : Closing)
    (id : RequestId) (write : WriteRequest) (result : WriteResult) :
    Stable state (resolveClosing state turn closing id write result).1 := by
  have recorded : Stable state (journal state (recordWrite state id write result).1 turn
      (.write (recordWrite state id write result).2)) :=
    (record_stable _ _ _ _).journal _ _ _
  simp only [resolveClosing, journalCrash, Id.run, idPure, recordWrite]
  split <;> first
    | exact recorded.reframe rfl rfl rfl
    | (apply Stable.journal; exact recorded.reframe rfl rfl rfl)

private theorem resolveEnter_stable (state : State) (turn : Turn) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) :
    Stable state (resolveEnter state turn id write result) := by
  simp only [resolveEnter, recordWrite]
  apply Stable.journal
  by_cases wrote : (⟨id, write, result⟩ : WriteRecord).possiblyEffective = true
  · simp [wrote, Stable, LogExtends]
  · simp [wrote, Stable, LogExtends]

theorem humanWrite_fields {state next : State} {count : Nat}
    (wrote : humanWrite state count = .ok next) :
    next.messages = state.messages ∧ next.writes = state.writes ∧ next.input = state.input := by
  cases observed : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause =>
    unfold humanWrite at wrote
    dsimp only at wrote
    rw [observed] at wrote
    cases wrote
  | ok view =>
    unfold humanWrite at wrote
    dsimp only at wrote
    rw [observed] at wrote
    cases wrote
    exact ⟨rfl, rfl, rfl⟩

private theorem humanWrite_stable {state next : State} {count : Nat}
    (wrote : humanWrite state count = .ok next) : Stable state next :=
  let fields := humanWrite_fields wrote
  Stable.same fields.1 fields.2.1 fields.2.2

theorem abandonOutstandingStep_stable (state : State) (turn : Turn)
    (entry : RequestId × Request) : Stable state (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try exact Stable.same rfl rfl rfl
  case ptyWrite write =>
    simp only [abandonOutstandingStep]
    split
    · apply Stable.journal
      exact (record_stable state id write .possibleIO).reframe rfl rfl rfl
    · exact record_stable state id write .possibleIO

private theorem lateReply_stable (state : State) (turn : Turn) (reply : Reply) (allow : Bool) :
    Stable state (lateReply state turn reply allow).1 := by
  delta lateReply
  dsimp only [Id.run, idPure, recordWrite]
  let filtered := { state with awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
  have stableFiltered : Stable state filtered := .same rfl rfl rfl
  let lost := { filtered with processLost := true }
  have stableLost : Stable state lost := .same rfl rfl rfl
  repeat' first
    | exact Stable.same rfl rfl rfl
    | exact stableLost.trans (abandonOutstandingStep_stable lost turn (reply.id, reply.request))
    | exact stableFiltered.trans (resolveNotificationWrite_stable filtered _ _ _ _ _)
    | exact stableFiltered.trans (resolveClosing_stable filtered _ _ _ _ _)
    | exact stableFiltered.trans (resolveEnter_stable filtered _ _ _ _)
    | exact stableFiltered.trans (record_stable filtered _ _ _)
    | (rename_i succeeded; apply Stable.trans _ (humanWrite_stable succeeded)
       exact stableFiltered.trans (record_stable filtered _ _ _))
    | split

private theorem fold_stable {α : Type} (items : List α)
    (step : State → α → State × List Effect)
    (framed : ∀ state item, Stable state (step state item).1)
    (initial : State × List Effect) :
    Stable initial.1 (items.foldl (fun acc x =>
      let next := step acc.1 x
      (next.1, acc.2 ++ next.2)) initial).1 := by
  induction items generalizing initial with
  | nil => exact Stable.same rfl rfl rfl
  | cons item rest ih => exact (framed initial.1 item).trans (ih _)

private theorem insertMessage_stable (state : State) (turn : Turn) (row : Storage.MessageRow) :
    Stable state (insertMessage state turn row).1 := by
  unfold insertMessage
  split
  · exact Stable.same rfl rfl rfl
  · exact (Stable.same rfl rfl rfl).journal _ _ _

private theorem abandonOutstanding_stable (state : State) (turn : Turn) :
    Stable state (abandonOutstanding state turn) := by
  unfold abandonOutstanding
  apply List.foldlRecOn (motive := fun next => Stable state next)
  · exact Stable.same rfl rfl rfl
  · intro next prior entry _
    exact prior.trans (abandonOutstandingStep_stable next turn entry)

private theorem reopen_logs (state : State) (turn : Turn) : LogExtends state (reopen state turn).1 := by
  have abandoned := (abandonOutstanding_stable state turn).1
  simp only [reopen, Id.run, idPure]
  repeat' first
    | exact LogExtends.refl _
    | exact LogExtends.same rfl rfl
    | exact abandoned
    | exact abandoned.trans (LogExtends.same rfl rfl)
    | apply LogExtends.journal
    | split

theorem reopen_input (state : State) (turn : Turn) :
    (reopen state turn).1.input = state.input ∨
      (reopen state turn).1.input = InputService.retire state.input := by
  have preserved := (abandonOutstanding_stable state turn).2
  simp only [reopen, Id.run, idPure]
  repeat' first
    | exact Or.inl rfl
    | exact Or.inl preserved
    | exact Or.inr (congrArg InputService.retire preserved)
    | split

private theorem housekeeping_logs (state : State) (turn : Turn) :
    LogExtends state (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact LogExtends.same rfl rfl | split

theorem serviceHousekeeping_input (state : State) (turn : Turn) :
    (serviceHousekeeping state turn).1.input = state.input ∨
    (∃ evidence, turn.housekeeping = some evidence ∧
      (serviceHousekeeping state turn).1.input =
        (Housekeeping.service state.housekeeping state.input turn.now evidence).input) ∨
    (turn.housekeeping = none ∧ (serviceHousekeeping state turn).1.input =
      (Housekeeping.serviceWithoutResponse state.housekeeping state.input turn.now state.scenario.owner).input) := by
  unfold serviceHousekeeping
  repeat' first
    | exact Or.inl rfl
    | exact Or.inr (Or.inl ⟨_, by assumption, rfl⟩)
    | exact Or.inr (Or.inr ⟨by assumption, rfl⟩)
    | split

theorem prepareTransport_logs (state : State) (turn : Turn) :
    LogExtends state (prepareTransport state turn).1 := by
  unfold prepareTransport
  dsimp only
  by_cases lost : (reopen state turn).1.processLost = true
  · rw [ite_eq_left lost]
    exact reopen_logs state turn
  rw [ite_eq_right lost]
  let opened := (reopen state turn).1
  let handled := (serviceHousekeeping opened turn).1
  let entered := (ingest handled turn).1
  let initial := if observedLost entered turn then
    { entered with input := InputService.retire entered.input } else entered
  have first : LogExtends state initial := by
    have prefixLog := (reopen_logs state turn).trans (housekeeping_logs opened turn)
    apply prefixLog.trans
    dsimp only [initial]
    split <;> exact LogExtends.same rfl rfl
  have insertions := fold_stable turn.inserts (fun next row => insertMessage next turn row)
    (fun next row => insertMessage_stable next turn row) (initial, [])
  have replies := fold_stable turn.replies (fun next reply => lateReply next turn reply state.pending.isNone)
    (fun next reply => lateReply_stable next turn reply state.pending.isNone)
    ((turn.inserts.foldl (fun acc row =>
      let sent := insertMessage acc.1 turn row
      (sent.1, acc.2 ++ sent.2)) (initial, [])).1, [])
  exact (first.trans insertions.1).trans replies.1

theorem prepareTransport_input (state : State) (turn : Turn) :
    (prepareTransport state turn).1.input =
      let opened := (reopen state turn).1
      let handled := (serviceHousekeeping opened turn).1
      let entered := (ingest handled turn).1
      if opened.processLost then opened.input
      else if observedLost entered turn then InputService.retire handled.input else handled.input := by
  unfold prepareTransport
  dsimp only
  by_cases lost : (reopen state turn).1.processLost = true
  · rw [ite_eq_left lost, ite_eq_left lost]
  rw [ite_eq_right lost, ite_eq_right lost]
  let opened := (reopen state turn).1
  let handled := (serviceHousekeeping opened turn).1
  let entered := (ingest handled turn).1
  let initial := if observedLost entered turn then
    { entered with input := InputService.retire entered.input } else entered
  let inserted := turn.inserts.foldl (fun acc row =>
    let next := insertMessage acc.1 turn row
    (next.1, acc.2 ++ next.2)) (initial, [])
  have insertions := fold_stable turn.inserts (fun next row => insertMessage next turn row)
    (fun next row => insertMessage_stable next turn row) (initial, [])
  have replies := fold_stable turn.replies (fun next reply => lateReply next turn reply state.pending.isNone)
    (fun next reply => lateReply_stable next turn reply state.pending.isNone) (inserted.1, [])
  change _ = (if observedLost entered turn then InputService.retire handled.input else handled.input)
  rw [replies.2, insertions.2]
  dsimp only [initial]
  split <;> rfl

theorem finishProcessLoss_input (state : State) (turn : Turn) :
    (finishProcessLoss state turn).input = InputService.retire state.input :=
  congrArg InputService.retire (abandonOutstanding_stable state turn).2

theorem finishProcessLoss_logs (state : State) (turn : Turn) :
    LogExtends state (finishProcessLoss state turn) := by
  unfold finishProcessLoss journalCrash
  apply LogExtends.journal
  exact (abandonOutstanding_stable state turn).1.trans (LogExtends.same rfl rfl)

def shutdownPreparedInput (state : State) (turn : Turn) : InputService.State :=
  (shutdownOrdinary (abandonOutstanding state turn) turn).input

theorem shutdown_input (state : State) (turn : Turn) :
    (shutdown state turn).1.input = InputService.retire (shutdownPreparedInput state turn) := by
  let stopped := shutdownOrdinary (abandonOutstanding state turn) turn
  change (if stopped.lost then (_ : State × List Effect) else _).1.input = _
  split
  · exact finishProcessLoss_input _ _
  · repeat' first | rfl | split

theorem shutdown_input_trace (state : State) (turn : Turn) :
    ShutdownInputTrail state.input (shutdownPreparedInput state turn) := by
  have trace := (shutdownOrdinary (abandonOutstanding state turn) turn).trail
  change ShutdownInputTrail (abandonOutstanding state turn).input (shutdownPreparedInput state turn) at trace
  exact (congrArg (fun before => ShutdownInputTrail before (shutdownPreparedInput state turn))
    (abandonOutstanding_stable state turn).2) ▸ trace

theorem shutdown_logs (state : State) (turn : Turn) : LogExtends state (shutdown state turn).1 := by
  have stable := (abandonOutstanding_stable state turn).1
  let stopped := shutdownOrdinary (abandonOutstanding state turn) turn
  change LogExtends state (if stopped.lost then (_ : State × List Effect) else _).1
  split
  · exact (stable.trans (LogExtends.same rfl rfl)).trans (finishProcessLoss_logs _ _)
  · repeat' first | exact stable.trans (LogExtends.same rfl rfl) | apply LogExtends.journal | split

private theorem serviceClosing_stable (state : State) (turn : Turn) :
    Stable state (serviceClosing state turn).1 := by
  simp only [serviceClosing, journalCrash, Id.run, idPure]
  repeat' first
    | exact Stable.same rfl rfl rfl
    | exact request_stable _ _ _
    | exact (request_stable _ _ _).trans (abandonOutstandingStep_stable _ _ _)
    | exact (request_stable _ _ _).trans (resolveClosing_stable _ _ _ _ _ _)
    | apply Stable.journal
    | split

private theorem forwardHuman_stable (state : State) (turn : Turn) :
    Stable state (forwardHuman state turn).1 := by
  simp only [forwardHuman, Id.run, idPure, recordWrite]
  repeat' first
    | exact Stable.same rfl rfl rfl
    | exact request_stable _ _ _
    | exact (request_stable _ _ _).trans (record_stable _ _ _ _)
    | exact (Stable.trans (request_stable _ _ _) (record_stable _ _ _ _)).reframe rfl rfl rfl
    | (rename_i succeeded; exact (Stable.trans (request_stable _ _ _)
        (record_stable _ _ _ _)).trans (humanWrite_stable succeeded))
    | apply Stable.journal
    | split

private theorem drainTransport_stable (state : State) (turn : Turn) :
    Stable state (drainTransport state turn).1 := by
  simp only [drainTransport, Id.run, idPure]
  repeat' first | exact Stable.same rfl rfl rfl | split

private theorem drainInbox_stable (state : State) (turn : Turn) :
    Stable state (drainInbox state turn).1 := by
  unfold drainInbox
  split
  · exact Stable.same rfl rfl rfl
  · exact drainTransport_stable _ _

private theorem inspectOccupied_stable (state : State) (due : Due) (editor : Editor.Inspection) :
    Stable state (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | exact Stable.same rfl rfl rfl | split

theorem beginDirectorStatus_stable (state : State) (turn : Turn) :
    Stable state (beginDirectorStatus state turn).1 := by
  simp only [beginDirectorStatus, Id.run, idPure]
  repeat' first | exact Stable.same rfl rfl rfl | split

private theorem beginInboxStatus_stable (state : State) (turn : Turn) :
    Stable state (beginInboxStatus state turn).1 := by
  unfold beginInboxStatus
  split
  · exact Stable.same rfl rfl rfl
  · exact beginDirectorStatus_stable _ _

theorem finishDirectorStatus_stable (before state : State) (turn : Turn)
    (drainedAtDecision : Bool) : Stable state (finishDirectorStatus before state turn drainedAtDecision).1 := by
  simp only [finishDirectorStatus, Id.run, idPure]
  repeat' first | exact Stable.same rfl rfl rfl | split

private theorem prepareInbox_stable (state : State) (turn : Turn) :
    Stable state (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := serviceClosing state turn
  let forwarded := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  have throughForward : Stable closed.1 forwarded.1 := by
    unfold forwarded
    split
    · exact forwardHuman_stable _ _
    · exact Stable.same rfl rfl rfl
  let drained := drainInbox forwarded.1 turn
  let status := beginInboxStatus drained.1 turn
  let deadlines := schedule status.1.deadlines (status.1.occupied.map (·.part)) turn.now turn.service
  let scheduled := { status.1 with deadlines := deadlines.2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled deadlines.1 editor
  have throughStatus : Stable state status.1 :=
    (((serviceClosing_stable state turn).trans throughForward).trans
      (drainInbox_stable forwarded.1 turn)).trans (beginInboxStatus_stable drained.1 turn)
  have throughInspection : Stable state inspected :=
    (throughStatus.reframe (after := scheduled) rfl rfl rfl).trans (inspectOccupied_stable _ _ _)
  change Stable state
    (if ordinaryBarrierCleared inspected editor then
      { inspected with ordinaryBarrier := none } else inspected)
  split <;> exact throughInspection.reframe rfl rfl rfl

theorem prepareInbox_logs (state : State) (turn : Turn) :
    LogExtends state (prepareInbox state turn).state := (prepareInbox_stable state turn).1

theorem prepareInbox_input (state : State) (turn : Turn) :
    (prepareInbox state turn).state.input = state.input := (prepareInbox_stable state turn).2

theorem serviceOrdinary_messages (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) :
    (serviceOrdinary state turn editor notificationOwns).1.messages = state.messages := by
  by_cases blocked : (state.scenario.role != .member || !turn.service ||
      state.transportStopped || state.processLost) = true
  · simp [serviceOrdinary, blocked]
  · cases observed : InputService.service state.input (ordinaryContext state turn editor notificationOwns)
        (ordinaryRequestTurn (ordinaryContext state turn editor notificationOwns) turn) with
    | error cause => simp [serviceOrdinary, blocked, observed]
    | ok product =>
      obtain ⟨input, effects, writes⟩ := product
      simp [serviceOrdinary, blocked, observed]

theorem serviceOrdinary_message_fields (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) :
    let next := (serviceOrdinary state turn editor notificationOwns).1
    next.messages = state.messages ∧ next.queued = state.queued ∧ next.scenario = state.scenario ∧
      next.messagePhase = state.messagePhase := by
  by_cases blocked : (state.scenario.role != .member || !turn.service ||
      state.transportStopped || state.processLost) = true
  · simp [serviceOrdinary, blocked]
  · cases observed : InputService.service state.input (ordinaryContext state turn editor notificationOwns)
        (ordinaryRequestTurn (ordinaryContext state turn editor notificationOwns) turn) with
    | error cause => simp [serviceOrdinary, blocked, observed]
    | ok product =>
      obtain ⟨input, effects, writes⟩ := product
      simp [serviceOrdinary, blocked, observed, State.messagePhase]

theorem serviceOrdinary_logs (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) :
    LogExtends state (serviceOrdinary state turn editor notificationOwns).1 := by
  by_cases blocked : (state.scenario.role != .member || !turn.service ||
      state.transportStopped || state.processLost) = true
  · simpa [serviceOrdinary, blocked] using LogExtends.refl state
  · cases observed : InputService.service state.input (ordinaryContext state turn editor notificationOwns)
        (ordinaryRequestTurn (ordinaryContext state turn editor notificationOwns) turn) with
    | error cause => simpa [serviceOrdinary, blocked, observed] using LogExtends.refl state
    | ok product =>
      obtain ⟨input, effects, writes⟩ := product
      exact ⟨[], writes, by simp [serviceOrdinary, blocked, observed], by simp [serviceOrdinary, blocked, observed]⟩

def isOrdinary : WriteTarget → Bool
  | .ordinary .. => true
  | _ => false

def ordinaryRequests (effects : List Effect) : List (RequestId × WriteRequest) :=
  (effects.filterMap InputService.writeRequestOfEffect).filter (fun pair => isOrdinary pair.2.target)

def ordinaryWrites (writes : List WriteRecord) : List WriteRecord :=
  writes.filter (fun record => isOrdinary record.request.target)

theorem ordinaryRequests_append (first second : List Effect) :
    ordinaryRequests (first ++ second) = ordinaryRequests first ++ ordinaryRequests second := by
  simp [ordinaryRequests]

theorem ordinaryWrites_append (first second : List WriteRecord) :
    ordinaryWrites (first ++ second) = ordinaryWrites first ++ ordinaryWrites second := by
  simp [ordinaryWrites]

private theorem ptyEffect {effect : Effect} {id : RequestId} {write : WriteRequest}
    (emits : InputService.writeRequestOfEffect effect = some (id, write)) :
    effect = .request id (.ptyWrite write) := by
  cases effect <;> try contradiction
  rename_i requestId request
  cases request <;> try contradiction
  cases emits
  rfl

theorem service_write_projection
    (result : InputService.service state context turn = .ok (next, effects, writes)) :
    ordinaryWrites writes = writes ∧
      ordinaryRequests effects = writes.map (fun record => (record.requestId, record.request)) := by
  have correlated := InputService.service_write_requests result
  have authorized : ∀ record ∈ writes, isOrdinary record.request.target = true := by
    intro record member
    have requested : (record.requestId, record.request) ∈
        effects.filterMap InputService.writeRequestOfEffect := by
      rw [correlated]
      exact List.mem_map.mpr ⟨record, member, rfl⟩
    obtain ⟨effect, present, emits⟩ := List.mem_filterMap.mp requested
    rw [ptyEffect emits] at present
    obtain ⟨entry, _, target, _⟩ := InputService.service_write_authorized result present
    rw [target]
    rfl
  constructor
  · exact List.filter_eq_self.mpr authorized
  · unfold ordinaryRequests
    rw [correlated]
    apply List.filter_eq_self.mpr
    intro pair member
    obtain ⟨record, present, rfl⟩ := List.mem_map.mp member
    exact authorized record present

theorem serviceOrdinary_factor (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) :
    let next := serviceOrdinary state turn editor notificationOwns
    (next.1.input = state.input ∧ next.1.writes = state.writes ∧ ordinaryRequests next.2 = []) ∨
    ∃ writes, InputService.service state.input (ordinaryContext state turn editor notificationOwns)
        (ordinaryRequestTurn (ordinaryContext state turn editor notificationOwns) turn) =
          .ok (next.1.input, next.2, writes) ∧
      next.1.writes = state.writes ++ writes := by
  by_cases blocked : (state.scenario.role != .member || !turn.service ||
      state.transportStopped || state.processLost) = true
  · exact Or.inl (by simp [serviceOrdinary, blocked, ordinaryRequests])
  · cases observed : InputService.service state.input (ordinaryContext state turn editor notificationOwns)
        (ordinaryRequestTurn (ordinaryContext state turn editor notificationOwns) turn) with
    | error cause =>
      exact Or.inl (by simp [serviceOrdinary, blocked, observed, ordinaryRequests,
        InputService.writeRequestOfEffect])
    | ok product =>
      obtain ⟨input, effects, writes⟩ := product
      exact Or.inr ⟨writes, by simp [serviceOrdinary, blocked, observed], by simp [serviceOrdinary, blocked, observed]⟩

theorem serviceOrdinary_ordinary_suffix (state : State) (turn : Turn)
    (editor : Editor.Inspection) (notificationOwns : Bool) :
    ∃ suffix, (serviceOrdinary state turn editor notificationOwns).1.writes = state.writes ++ suffix ∧
      ∀ record ∈ suffix, isOrdinary record.request.target = true := by
  rcases serviceOrdinary_factor state turn editor notificationOwns with unchanged | advanced
  · exact ⟨[], by simpa using unchanged.2.1, by simp⟩
  · obtain ⟨writes, result, appended⟩ := advanced
    exact ⟨writes, appended, List.filter_eq_self.mp (service_write_projection result).1⟩

attribute [spec_entry] LogExtends prepareTransport_logs prepareInbox_logs prepareInbox_input
  serviceOrdinary_logs serviceOrdinary_message_fields serviceOrdinary_factor ordinaryRequests ordinaryWrites
  reopen_input serviceHousekeeping_input prepareTransport_input shutdown_input service_write_projection
  shutdown_logs serviceOrdinary_ordinary_suffix

end Runner.Frame

attribute [guide_entry] Runner.Frame.LogExtends Runner.Frame.reopen_input
  Runner.Frame.shutdown_input Runner.Frame.prepareTransport_input
  Runner.Frame.serviceOrdinary_factor Runner.Frame.ordinaryRequests Runner.Frame.ordinaryWrites
  Runner.Frame.service_write_projection
