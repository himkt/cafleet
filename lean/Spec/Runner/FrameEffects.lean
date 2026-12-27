import Spec.Runner.Frame
import Spec.Runner.Authority

namespace Runner.Frame

private theorem nonordinary_false {target : WriteTarget} (safe : NonordinaryTarget target) :
    isOrdinary target = false := by
  cases target <;> first | rfl | contradiction

theorem request_ordinary_empty {state : State} {turn : Turn} {operation : Request}
    (safe : NonordinaryRequest operation) :
    ordinaryRequests [(request state turn operation).effect] = [] := by
  cases operation <;> try rfl
  case ptyWrite write =>
    simp [ordinaryRequests, InputService.writeRequestOfEffect, request, nonordinary_false safe]

theorem record_ordinary_unchanged {state : State} {id : RequestId} {write : WriteRequest}
    {result : WriteResult} (safe : NonordinaryTarget write.target) :
    ordinaryWrites (recordWrite state id write result).1.writes = ordinaryWrites state.writes := by
  simp [recordWrite, ordinaryWrites, nonordinary_false safe]

private theorem ordinary_diagnostics (causes : List String) :
    ordinaryRequests (causes.map .diagnostic) = [] := by
  induction causes with
  | nil => rfl
  | cons cause rest ih => exact ih

private theorem ordinary_forwarded (reads : List (List UInt8)) :
    ordinaryRequests (reads.map .forwardedOutput) = [] := by
  induction reads with
  | nil => rfl
  | cons bytes rest ih => exact ih

private theorem ordinary_housekeeping (actions : List Housekeeping.Action) :
    ordinaryRequests (actions.map .housekeeping) = [] := by
  induction actions with
  | nil => rfl
  | cons action rest ih => exact ih

private theorem ordinary_status (effects : List DirectorStatus.Effect) :
    ordinaryRequests (effects.map .directorStatus) = [] := by
  induction effects with
  | nil => rfl
  | cons effect rest ih => exact ih

theorem beginDirectorStatus_ordinary (state : State) (turn : Turn) :
    ordinaryRequests (beginDirectorStatus state turn).2 = [] := by
  simp only [beginDirectorStatus, Id.run]
  repeat' first | rfl | apply ordinary_status | split

theorem finishDirectorStatus_ordinary (before state : State) (turn : Turn) (ready : Bool) :
    ordinaryRequests (finishDirectorStatus before state turn ready).2 = [] := by
  simp only [finishDirectorStatus, Id.run]
  repeat' first | rfl | apply ordinary_status | split

def OrdinaryClean (before : State) (output : State × List Effect) : Prop :=
  ordinaryWrites output.1.writes = ordinaryWrites before.writes ∧ ordinaryRequests output.2 = []

private theorem resolveClosing_ordinary (state : State) (turn : Turn) (closing : Closing)
    (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (safe : NonordinaryTarget write.target) :
    OrdinaryClean state (resolveClosing state turn closing id write result) := by
  have writes := record_ordinary_unchanged (state := state) (id := id) (result := result) safe
  unfold OrdinaryClean resolveClosing
  repeat' first | exact ⟨writes, rfl⟩ | split

theorem abandonStep_ordinary (state : State) {turn : Turn}
    (entry : RequestId × Request) (safe : NonordinaryRequest entry.2) :
    ordinaryWrites (abandonOutstandingStep turn state entry).writes = ordinaryWrites state.writes := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try rfl
  case ptyWrite write =>
    have unchanged := record_ordinary_unchanged (state := state) (id := id)
      (result := .possibleIO) safe
    cases h : write.target <;> simpa only [abandonOutstandingStep, h, journal] using unchanged

private theorem serviceClosing_ordinary (state : State) (turn : Turn) (safe : Nonordinary state) :
    OrdinaryClean state (serviceClosing state turn) := by
  unfold serviceClosing
  simp only [Id.run]
  split
  · rename_i closing available
    split
    · exact ⟨rfl, rfl⟩
    split
    · exact ⟨rfl, rfl⟩
    split
    · rename_i write selected
      have target : write.target = closing.target := by
        unfold Closing.request at selected
        split at selected
        · cases selected; rfl
        · contradiction
      have permitted : NonordinaryTarget write.target := by
        rw [target]
        exact safe.closing closing available
      have requested := request_ordinary_empty (state := state) (turn := turn)
        (operation := .ptyWrite write) permitted
      split
      · exact ⟨abandonStep_ordinary _ _ permitted, requested⟩
      split
      · rename_i result _
        have resolved := resolveClosing_ordinary (request state turn (.ptyWrite write)).state
          turn closing (request state turn (.ptyWrite write)).id write result permitted
        exact ⟨resolved.1, by
          change ordinaryRequests ([(request state turn (.ptyWrite write)).effect] ++ _) = []
          rw [ordinaryRequests_append, requested, resolved.2]
          rfl⟩
      · exact ⟨rfl, requested⟩
    · exact ⟨rfl, rfl⟩
  · exact ⟨rfl, rfl⟩

private theorem forwardHuman_ordinary (state : State) (turn : Turn) :
    OrdinaryClean state (forwardHuman state turn) := by
  simp only [forwardHuman, OrdinaryClean, Id.run, recordWrite]
  repeat' first
    | exact ⟨rfl, rfl⟩
    | exact ⟨record_ordinary_unchanged trivial, rfl⟩
    | (rename_i wrote; exact ⟨(congrArg ordinaryWrites (humanWrite_fields wrote).2.1).trans
        (record_ordinary_unchanged trivial), rfl⟩)
    | split

private theorem drainTransport_ordinary (state : State) (turn : Turn) :
    OrdinaryClean state (drainTransport state turn) := by
  unfold drainTransport
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact ⟨rfl, rfl⟩ | split
  all_goals
    refine ⟨rfl, ?_⟩
    repeat' first
      | rfl
      | apply ordinary_forwarded
      | exact ordinary_diagnostics _
      | (simp only [ordinaryRequests_append, ordinary_forwarded, ordinary_diagnostics, List.nil_append]; done)
      | split

theorem prepareInbox_ordinary (state : State) (turn : Turn) (safe : Nonordinary state) :
    ordinaryWrites (prepareInbox state turn).state.writes = ordinaryWrites state.writes ∧
      ordinaryRequests (prepareInbox state turn).effects = [] := by
  unfold prepareInbox
  let closed := serviceClosing state turn
  let human := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  let drained := drainInbox human.1 turn
  let status := beginInboxStatus drained.1 turn
  have closing : OrdinaryClean state closed := serviceClosing_ordinary state turn safe
  have forwarded : OrdinaryClean closed.1 human := by
    unfold human
    split
    · exact forwardHuman_ordinary _ _
    · exact ⟨rfl, rfl⟩
  have drainedClean : OrdinaryClean human.1 drained := by
    unfold drained drainInbox
    split
    · exact ⟨rfl, rfl⟩
    · exact drainTransport_ordinary _ _
  have statusRequests : ordinaryRequests status.2 = [] := by
    unfold status beginInboxStatus
    split
    · rfl
    · exact beginDirectorStatus_ordinary _ _
  have headWrites : ordinaryWrites status.1.writes = ordinaryWrites state.writes := by
    have statusWrites : status.1.writes = drained.1.writes := by
      simp only [status, beginInboxStatus, beginDirectorStatus, Id.run]
      repeat' first | rfl | split
    rw [statusWrites, drainedClean.1, forwarded.1, closing.1]
  let due := (schedule status.1.deadlines (status.1.occupied.map (·.part)) turn.now turn.service)
  let scheduled := { status.1 with deadlines := due.2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled due.1 editor
  have inspectedWrites : inspected.writes = status.1.writes := by
    unfold inspected inspectOccupied
    repeat' first | rfl | split
  constructor
  · change ordinaryWrites (if ordinaryBarrierCleared inspected editor then
      { inspected with ordinaryBarrier := none } else inspected).writes = ordinaryWrites state.writes
    split <;> exact (congrArg ordinaryWrites inspectedWrites).trans headWrites
  · change ordinaryRequests (closed.2 ++ human.2 ++ drained.2 ++ status.2) = []
    simp only [ordinaryRequests_append, closing.2, forwarded.2, drainedClean.2, statusRequests, List.nil_append]

private theorem abandonOutstanding_ordinary (state : State) (turn : Turn) (safe : Nonordinary state) :
    ordinaryWrites (abandonOutstanding state turn).writes = ordinaryWrites state.writes := by
  have fold (entries : List (RequestId × Request)) (initial : State)
      (valid : ∀ entry ∈ entries, NonordinaryRequest entry.2) :
      ordinaryWrites (entries.foldl (abandonOutstandingStep turn) initial).writes =
        ordinaryWrites initial.writes := by
    induction entries generalizing initial with
    | nil => rfl
    | cons request remaining ih =>
      rw [List.foldl_cons, ih _ (fun entry present => valid entry (.tail _ present))]
      exact abandonStep_ordinary initial request (valid request (.head _))
  exact fold state.awaiting { state with awaiting := [] } safe.awaiting

private theorem ordinary_shutdownEffects (effects : List ShutdownInputEffect) :
    ordinaryRequests (effects.map ShutdownInputEffect.toEffect) = [] := by
  induction effects with
  | nil => rfl
  | cons effect remaining ih =>
    cases effect <;>
      simpa only [List.map_cons, ShutdownInputEffect.toEffect, ordinaryRequests,
        List.filterMap_cons, InputService.writeRequestOfEffect] using ih

theorem shutdown_ordinary (state : State) (turn : Turn) (safe : Nonordinary state) :
    OrdinaryClean state (shutdown state turn) := by
  let canceled := abandonOutstanding state turn
  let stopped := shutdownOrdinary canceled turn
  let updated := {canceled with input := stopped.input, occurrence := stopped.occurrence}
  have abandoned := abandonOutstanding_ordinary state turn safe
  have noOutstanding : updated.awaiting = [] := abandonOutstanding_awaiting state turn
  have lostWrites : ordinaryWrites (finishProcessLoss updated turn).writes = ordinaryWrites state.writes := by
    change ordinaryWrites (abandonOutstanding updated turn).writes = _
    unfold abandonOutstanding
    rw [noOutstanding]
    exact abandoned
  have noRequests := ordinary_shutdownEffects stopped.effects
  dsimp only [stopped, canceled] at noRequests
  unfold shutdown
  dsimp only
  split
  · exact ⟨lostWrites, noRequests⟩
  · constructor
    · exact abandoned
    · simp only [ordinaryRequests_append, noRequests, List.nil_append]
      repeat' first | rfl | split

@[spec_entry] theorem finishProcessLoss_ordinary (state : State) (turn : Turn)
    (safe : Nonordinary state) :
    OrdinaryClean state (finishProcessLoss state turn, []) :=
  ⟨abandonOutstanding_ordinary state turn safe, rfl⟩

private theorem account_ordinary (state : State) (pending : Accounting) (response : Response) :
    OrdinaryClean state (applyAccounting state pending response) := by
  simp only [OrdinaryClean, applyAccounting, fence]
  repeat' first | exact ⟨rfl, rfl⟩ | split

private theorem accountExchange_ordinary (state : State) (turn : Turn) (pending : Accounting) :
    let sent := request state turn (.account pending 0)
    let accounted := applyAccounting sent.state pending sent.response
    OrdinaryClean state (accounted.1, sent.effect :: accounted.2) := by
  let sent := request state turn (.account pending 0)
  have clean := account_ordinary sent.state pending sent.response
  refine ⟨clean.1, ?_⟩
  change ordinaryRequests ([sent.effect] ++ _) = []
  rw [ordinaryRequests_append, request_ordinary_empty (state := state) (turn := turn)
    (operation := .account pending 0) trivial, clean.2]
  rfl

private theorem completeNotification_ordinary (state : State) (turn : Turn)
    (active : Notification) (part : MessagePart) :
    OrdinaryClean state (completeNotification state turn active part) := by
  unfold completeNotification
  dsimp only
  split
  · let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
    apply accountExchange_ordinary _ turn pending
  · exact ⟨rfl, rfl⟩

set_option maxHeartbeats 800000 in
private theorem stopNotification_ordinary (state : State) (turn : Turn)
    (active : Notification) (unknown : Bool) :
    OrdinaryClean state (stopNotification state turn active unknown) := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases unowned : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left unowned]
    exact ⟨rfl, rfl⟩
  rw [ite_eq_right unowned]
  by_cases retained : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
    exact ⟨rfl, rfl⟩
  rw [ite_eq_right retained]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact ⟨rfl, rfl⟩
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := request state turn planned.1
  have empty : ordinaryRequests [sent.effect] = [] := by
    apply request_ordinary_empty
    unfold planned
    cases attempt <;> trivial
  by_cases lost : (sent.response == .processLost) = true
  · dsimp only [sent, planned, attempt] at lost
    erw [ite_eq_left lost]
    exact ⟨rfl, empty⟩
  dsimp only [sent, planned, attempt] at lost
  erw [ite_eq_right lost]
  have occupiedStable (next : State) (same : ordinaryWrites next.writes = ordinaryWrites state.writes) :
      ordinaryWrites (if unknown || active.effective then
        match active.write.target with
        | .message part => {next with occupied := some {part}, enter := none}
        | _ => next
        else next).writes = ordinaryWrites state.writes := by
    split
    · cases active.write.target <;> exact same
    · exact same
  have journalStable (before next : State) (action : MessageAction)
      (rows : MessageRows before.queued action next.queued)
      (same : ordinaryWrites next.writes = ordinaryWrites state.writes) :
      ordinaryWrites (journal before next turn action rows).writes = ordinaryWrites state.writes := same
  have finish (next : State) (recorded : List Effect)
      (same : ordinaryWrites next.writes = ordinaryWrites state.writes)
      (clean : ordinaryRequests recorded = []) :
      OrdinaryClean state (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({next with closing}, sent.effect :: recorded)
        | .error cause => (journalCrash next {next with status := .completed 1} turn,
            sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])) := by
    split
    · refine ⟨same, ?_⟩
      change ordinaryRequests ([sent.effect] ++ recorded) = []
      rw [ordinaryRequests_append, empty, clean]
      rfl
    · refine ⟨same, ?_⟩
      change ordinaryRequests ([sent.effect] ++ (recorded ++ _)) = []
      rw [ordinaryRequests_append, ordinaryRequests_append, empty, clean]
      rfl
  apply finish
  · apply occupiedStable
    apply journalStable
    repeat' first | rfl | split
  · repeat' first | rfl | split

set_option maxHeartbeats 400000 in
private theorem resolveNotificationWrite_ordinary (state : State) (turn : Turn)
    (active : Notification) (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (target : NonordinaryTarget write.target) :
    OrdinaryClean state (resolveNotificationWrite state turn active id write result) := by
  have recorded := record_ordinary_unchanged (state := state) (id := id) (result := result) target
  have compose {intermediate : State} {outcome : State × List Effect}
      (same : ordinaryWrites intermediate.writes = ordinaryWrites state.writes)
      (clean : OrdinaryClean intermediate outcome) : OrdinaryClean state outcome :=
    ⟨clean.1.trans same, clean.2⟩
  simp only [resolveNotificationWrite, journal]
  repeat' first
    | exact ⟨recorded, rfl⟩
    | exact compose recorded (completeNotification_ordinary _ _ _ _)
    | exact compose recorded (stopNotification_ordinary _ _ _ _)
    | split
  all_goals
    have later := stopNotification_ordinary state turn active true
    exact ⟨later.1, later.2⟩

private theorem resolveEnter_ordinary (state : State) (turn : Turn) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) (target : NonordinaryTarget write.target) :
    ordinaryWrites (resolveEnter state turn id write result).writes = ordinaryWrites state.writes := by
  simp only [resolveEnter, journal]
  split <;> exact record_ordinary_unchanged target

private theorem lateReply_ordinary (state : State) (turn : Turn) (reply : Reply)
    (allow : Bool) (safe : Nonordinary state) :
    OrdinaryClean state (lateReply state turn reply allow) := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact ⟨rfl, rfl⟩
  split
  · exact ⟨rfl, rfl⟩
  rename_i absent
  have present : (reply.id, reply.request) ∈ state.awaiting := by simpa using absent
  have requestSafe : NonordinaryRequest reply.request := safe.awaiting _ present
  split
  · exact ⟨abandonStep_ordinary _ _ requestSafe, rfl⟩
  split
  · rename_i write issued
    have target : NonordinaryTarget write.target := by
      simpa only [issued, NonordinaryRequest] using requestSafe
    repeat' first
      | exact ⟨rfl, rfl⟩
      | exact resolveNotificationWrite_ordinary _ _ _ _ _ _ target
      | exact resolveClosing_ordinary _ _ _ _ _ _ target
      | exact ⟨resolveEnter_ordinary _ _ _ _ _ target, rfl⟩
      | exact ⟨record_ordinary_unchanged target, rfl⟩
      | (rename_i wrote; exact ⟨(congrArg ordinaryWrites (humanWrite_fields wrote).2.1).trans
          (record_ordinary_unchanged target), rfl⟩)
      | split
  · exact ⟨rfl, rfl⟩

private theorem reopen_ordinary (state : State) (turn : Turn) (safe : Nonordinary state) :
    OrdinaryClean state (reopen state turn) := by
  have abandoned := abandonOutstanding_ordinary state turn safe
  simp only [reopen, OrdinaryClean, Id.run, journal]
  repeat' first | exact ⟨rfl, rfl⟩ | exact ⟨abandoned, rfl⟩ | split

private theorem housekeeping_ordinary (state : State) (turn : Turn) :
    OrdinaryClean state (serviceHousekeeping state turn) := by
  unfold OrdinaryClean serviceHousekeeping
  repeat' first | exact ⟨rfl, rfl⟩ | split
  all_goals exact ⟨rfl, by
    rw [ordinaryRequests_append, ordinary_housekeeping, ordinary_diagnostics]; rfl⟩

private theorem fold_ordinary {α : Type} (items : List α) (initial : State × List Effect)
    (step : State → α → State × List Effect)
    (framed : ∀ state item, Nonordinary state →
      Nonordinary (step state item).1 ∧ OrdinaryClean state (step state item))
    (safe : Nonordinary initial.1) (empty : ordinaryRequests initial.2 = []) :
    Nonordinary (items.foldl (fun acc item =>
      let next := step acc.1 item
      (next.1, acc.2 ++ next.2)) initial).1 ∧
    OrdinaryClean initial.1 (items.foldl (fun acc item =>
      let next := step acc.1 item
      (next.1, acc.2 ++ next.2)) initial) := by
  induction items generalizing initial with
  | nil => exact ⟨safe, rfl, empty⟩
  | cons item rest ih =>
    have next := framed initial.1 item safe
    have tailEmpty : ordinaryRequests (initial.2 ++ (step initial.1 item).2) = [] := by
      rw [ordinaryRequests_append, empty, next.2.2]
      rfl
    have result := ih ((step initial.1 item).1, initial.2 ++ (step initial.1 item).2)
      next.1 tailEmpty
    exact ⟨result.1, result.2.1.trans next.2.1, result.2.2⟩

theorem prepareTransport_ordinary (state : State) (turn : Turn) (safe : Nonordinary state) :
    OrdinaryClean state (prepareTransport state turn) := by
  unfold prepareTransport
  dsimp only
  split
  · exact reopen_ordinary state turn safe
  let opened := reopen state turn
  let handled := serviceHousekeeping opened.1 turn
  let entered := ingest handled.1 turn
  let initial := if observedLost entered.1 turn then
    { entered.1 with input := InputService.retire entered.1.input } else entered.1
  have openProof := reopen_ordinary state turn safe
  have houseProof := housekeeping_ordinary opened.1 turn
  have initialWrites : ordinaryWrites initial.writes = ordinaryWrites handled.1.writes := by
    unfold initial
    split <;> rfl
  have openedSafe := reopenNonordinary (turn := turn) safe
  have handledSafe : Nonordinary handled.1 := by
    unfold handled serviceHousekeeping
    repeat' first | exact ⟨openedSafe.awaiting, openedSafe.closing, openedSafe.notification⟩ | split
  have initialSafe : Nonordinary initial := by
    unfold initial
    split <;> exact ⟨handledSafe.awaiting, handledSafe.closing, handledSafe.notification⟩
  have insertFrame (current : State) (row : Storage.MessageRow) (valid : Nonordinary current) :
      Nonordinary (insertMessage current turn row).1 ∧
        OrdinaryClean current (insertMessage current turn row) := by
    unfold insertMessage
    split <;> exact ⟨⟨valid.awaiting, valid.closing, valid.notification⟩, rfl, rfl⟩
  have inserted := fold_ordinary turn.inserts (initial, []) (fun current row => insertMessage current turn row)
    insertFrame initialSafe rfl
  let insertedPair := turn.inserts.foldl (fun acc row =>
    let emitted := insertMessage acc.1 turn row
    (emitted.1, acc.2 ++ emitted.2)) (initial, [])
  let resumedPair := turn.replies.foldl (fun acc reply =>
    let emitted := lateReply acc.1 turn reply state.pending.isNone
    (emitted.1, acc.2 ++ emitted.2)) (insertedPair.1, [])
  have resumed := fold_ordinary turn.replies (insertedPair.1, [])
    (fun current reply => lateReply current turn reply state.pending.isNone)
    (fun current reply valid => ⟨lateNonordinary valid, lateReply_ordinary current turn reply _ valid⟩)
    inserted.1 rfl
  constructor
  · exact (resumed.2.1.trans inserted.2.1).trans
      (initialWrites.trans (houseProof.1.trans openProof.1))
  · change ordinaryRequests
      (opened.2 ++ handled.2 ++ entered.2 ++ insertedPair.2 ++ resumedPair.2) = []
    have openRequests : ordinaryRequests opened.2 = [] := openProof.2
    have houseRequests : ordinaryRequests handled.2 = [] := houseProof.2
    have enteredRequests : ordinaryRequests entered.2 = [] := by
      unfold entered ingest
      simp only [ordinaryRequests_append, ordinary_forwarded, List.append_nil]
      split <;> rfl
    have insertRequests : ordinaryRequests insertedPair.2 = [] := inserted.2.2
    have resumeRequests : ordinaryRequests resumedPair.2 = [] := resumed.2.2
    simp only [ordinaryRequests_append, openRequests, houseRequests, enteredRequests,
      insertRequests, resumeRequests, List.nil_append]

attribute [spec_entry] prepareInbox_ordinary shutdown_ordinary prepareTransport_ordinary

end Runner.Frame
