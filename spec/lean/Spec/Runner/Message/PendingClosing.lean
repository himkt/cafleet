import Spec.Runner

namespace Runner

private structure NotificationSlots (waiting : Option Accounting) (preview : Option Notification)
    (closing : Option Closing) : Prop where
  pending : ∀ value, waiting = some value → preview = none ∧ closing = none
  active : ∀ value, preview = some value → closing = none

private abbrev Slots (state : State) : Prop :=
  NotificationSlots state.pending state.notification state.closing

private theorem emptySlots (pending : state.pending = none) (active : state.notification = none) :
    Slots state := by
  constructor <;> simp [pending, active]

private theorem closedSlots (closing : state.closing = none) (inactive : state.notification = none) :
    Slots state :=
  ⟨fun _ _ => ⟨inactive, closing⟩, fun _ _ => closing⟩

private theorem activeSlots (pending : state.pending = none) (closing : state.closing = none) :
    Slots state :=
  ⟨by simp [pending], fun _ _ => closing⟩

private theorem noPending (safe : Slots state) (active : state.notification = some notification) :
    state.pending = none := by
  cases present : state.pending with
  | none => rfl
  | some pending => rw [(safe.pending pending present).1] at active; contradiction

private theorem abandonStepSlots (safe : Slots state) :
    Slots (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, request⟩ := entry
  unfold abandonOutstandingStep
  dsimp only
  split
  · rename_i write
    cases write.target <;> try exact safe
    constructor
    · intro pending present
      have prior := safe.pending pending present
      refine ⟨?_, prior.2⟩
      change (state.notification.map _) = none
      rw [prior.1]
      rfl
    · intro active present
      change (state.notification.map _) = some active at present
      cases prior : state.notification with
      | none => simp [prior] at present
      | some old => exact safe.active old prior
  · exact safe

private theorem fenceSlots (state : State) (owner : Lifecycle.Ownership) : Slots (fence state owner).1 :=
  emptySlots rfl rfl

private theorem createdSlots (created : create scenario = .ok state) : Slots state := by
  by_cases invalid : scenario.recipient ≤ 0
  · simp [create, invalid] at created
    contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause =>
    simp [create, invalid, terminal] at created
    contradiction
  | ok frame =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause =>
      simp [create, invalid, terminal, outer] at created
      contradiction
    | ok configured =>
      simp [create, invalid, terminal, outer] at created
      cases created
      exact emptySlots rfl rfl

private theorem journalSlots {rows : MessageRows before.queued action after.queued}
    (safe : Slots after) : Slots (journal before after turn action rows) := safe

private theorem chooseSlots {condition : Prop} [Decidable condition]
    {selected fallback : State × List Effect}
    (valid : Slots selected.1) (otherwise : Slots fallback.1) :
    Slots (if condition then selected else fallback).1 := by
  split <;> assumption

private theorem accountSlots (safe : Slots state) : Slots (applyAccounting state pending reply).1 := by
  unfold applyAccounting
  repeat' first
    | exact safe
    | exact fenceSlots state pending.owner
    | (refine ⟨?_, safe.active⟩; intro _ impossible; cases impossible)
    | split

private theorem completeSlots (closing : state.closing = none) :
    Slots (completeNotification state turn active part).1 := by
  unfold completeNotification
  dsimp only
  split
  · apply journalSlots
    apply accountSlots
    exact closedSlots closing rfl
  · exact closedSlots closing rfl

set_option maxRecDepth 4096 in
set_option maxHeartbeats 2000000 in
private theorem stopSlots {active : Notification} (idle : state.pending = none)
    (unknown : Bool) : Slots (stopNotification state turn active unknown).1 := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases unowned : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left unowned]
    exact fenceSlots state state.scenario.owner
  rw [ite_eq_right unowned]
  by_cases retained : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
    exact emptySlots idle rfl
  rw [ite_eq_right retained]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact fenceSlots state state.scenario.owner
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := request state turn planned.1
  by_cases interrupted : (sent.response == .processLost) = true
  · dsimp only [sent, planned, attempt] at interrupted
    erw [ite_eq_left interrupted]
    exact fenceSlots sent.state state.scenario.owner
  dsimp only [sent, planned, attempt] at interrupted
  erw [ite_eq_right interrupted]
  have finish (next : State) (success : List Effect) (failure : String → List Effect)
      (pending : next.pending = none) (inactive : next.notification = none) :
      Slots (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({next with closing}, success)
        | .error cause => (journalCrash next {next with status := .completed 1} turn, failure cause)).1 := by
    split <;> exact emptySlots pending inactive
  apply finish
  all_goals
    simp only [journal]
    repeat' first | exact idle | rfl | (split <;> try dsimp only)

set_option maxHeartbeats 800000 in
private theorem resolveNotificationSlots {id : RequestId} (idle : state.pending = none)
    (closing : state.closing = none) :
    Slots (resolveNotificationWrite state turn active id write result).1 := by
  unfold resolveNotificationWrite
  split
  · exact activeSlots idle closing
  · dsimp only
    split
    · exact completeSlots closing
    · exact activeSlots idle closing
  · let logged := recordWrite state id write result
    let advanced := {active with effective := active.effective || logged.2.possiblyEffective}
    let written := journal state {logged.1 with notification := some advanced} turn (.write logged.2)
    exact stopSlots (state := written) idle _
  · exact stopSlots idle _

private theorem advanceSlots {active : Notification} (idle : state.pending = none)
    (closing : state.closing = none) :
    Slots (advanceNotification state turn active echoChecked).1 := by
  unfold advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact activeSlots idle closing
    | exact fenceSlots state state.scenario.owner
    | exact stopSlots idle _
    | exact resolveNotificationSlots idle closing
    | exact abandonStepSlots (activeSlots idle closing)
    | apply chooseSlots
    | split

private theorem startPartSlots {insertion : String} (idle : state.pending = none) (closing : state.closing = none) :
    Slots (startPart state turn frozen insertion).1 := by
  unfold startPart
  exact advanceSlots idle closing

private theorem startSlots (idle : state.pending = none) (closing : state.closing = none) :
    Slots (startNotification state turn editor).1 := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact activeSlots idle closing
    | exact emptySlots rfl rfl
    | (apply startPartSlots <;> assumption)
    | split

private structure SlotFrame (before after : State) : Prop where
  pending : after.pending = before.pending
  active : after.notification = before.notification
  closing : after.closing = before.closing

private theorem SlotFrame.apply (frame : SlotFrame before after) (safe : Slots before) : Slots after := by
  unfold Slots at *
  rw [frame.pending, frame.active, frame.closing]
  exact safe

private theorem SlotFrame.trans (first : SlotFrame before middle) (second : SlotFrame middle after) :
    SlotFrame before after :=
  ⟨second.pending.trans first.pending, second.active.trans first.active, second.closing.trans first.closing⟩

private theorem humanWriteFrame (changed : humanWrite state count = .ok next) : SlotFrame state next := by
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

private theorem resolveEnterFrame {id : RequestId} : SlotFrame state (resolveEnter state turn id write result) := by
  unfold resolveEnter
  dsimp only
  split <;> exact ⟨rfl, rfl, rfl⟩

private theorem resolveClosingSlots {id : RequestId} (safe : Slots state)
    (installed : state.closing = some closing) :
    Slots (resolveClosing state turn closing id write result).1 := by
  have idle : state.pending = none := by
    cases present : state.pending with
    | none => rfl
    | some pending => rw [(safe.pending pending present).2] at installed; contradiction
  have inactive : state.notification = none := by
    cases present : state.notification with
    | none => rfl
    | some active => rw [safe.active active present] at installed; contradiction
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split <;> exact emptySlots idle inactive

private theorem lateSlots (safe : Slots state) :
    Slots (lateReply state turn reply allowLiteralCompletion).1 := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  let filtered := {state with awaiting := state.awaiting.filter (· != (reply.id, reply.request))}
  have filteredSafe : Slots filtered := safe
  repeat' first
    | exact safe
    | exact filteredSafe
    | exact (resolveEnterFrame (state := filtered)).apply filteredSafe
    | (apply resolveClosingSlots filteredSafe; assumption)
    | (apply resolveNotificationSlots
       · exact noPending safe (by assumption)
       · exact safe.active _ (by assumption))
    | (apply SlotFrame.apply (humanWriteFrame (by assumption)); exact filteredSafe)
    | exact abandonStepSlots filteredSafe
    | split

private theorem abandonSlots (safe : Slots state) : Slots (abandonOutstanding state turn) := by
  have fold (entries : List (RequestId × Request)) (current : State) (safe : Slots current) :
      Slots (entries.foldl (abandonOutstandingStep turn) current) := by
    induction entries generalizing current with
    | nil => exact safe
    | cons item rest ih => exact ih _ (abandonStepSlots safe)
  exact fold state.awaiting {state with awaiting := []} safe

private theorem reopenSlots (safe : Slots state) : Slots (reopen state turn).1 := by
  unfold reopen
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have abandoned := abandonSlots (turn := turn) safe
  repeat' first | exact safe | exact abandoned | exact emptySlots rfl rfl | split

private theorem houseSlots (safe : Slots state) : Slots (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact safe | split

private theorem insertSlots (safe : Slots state) : Slots (insertMessage state turn row).1 := by
  unfold insertMessage
  repeat' first | exact safe | split

private theorem insertAllSlots (rows : List Storage.MessageRow) (turn : Turn)
    (prior : State × List Effect) (safe : Slots prior.1) :
    Slots (rows.foldl (fun (current : State × List Effect) row =>
      let inserted := insertMessage current.1 turn row
      (inserted.1, current.2 ++ inserted.2)) prior).1 := by
  induction rows generalizing prior with
  | nil => exact safe
  | cons row rest ih => exact ih _ (insertSlots safe)

private theorem replyAllSlots (rows : List Reply) (turn : Turn) (allow : Bool)
    (prior : State × List Effect) (safe : Slots prior.1) :
    Slots (rows.foldl (fun (current : State × List Effect) reply =>
      let handled := lateReply current.1 turn reply allow
      (handled.1, current.2 ++ handled.2)) prior).1 := by
  induction rows generalizing prior with
  | nil => exact safe
  | cons row rest ih => exact ih _ (lateSlots safe)

private theorem prepareTransportSlots (safe : Slots state) : Slots (prepareTransport state turn).1 := by
  unfold prepareTransport
  dsimp only
  split
  · exact reopenSlots safe
  apply replyAllSlots
  apply insertAllSlots
  have incoming := houseSlots (turn := turn) (reopenSlots (turn := turn) safe)
  split <;> exact incoming

private theorem serviceClosingSlots (safe : Slots state) : Slots (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i closer selected
    repeat' first
      | exact safe
      | exact ⟨fun pending present => ⟨(safe.pending pending present).1, rfl⟩, fun _ _ => rfl⟩
      | exact resolveClosingSlots safe selected
      | exact abandonStepSlots safe
      | split
  · exact safe

private theorem forwardHumanSlots (safe : Slots state) : Slots (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (apply SlotFrame.apply (humanWriteFrame (by assumption)); exact safe)
    | split

private theorem drainInboxSlots (safe : Slots state) : Slots (drainInbox state turn).1 := by
  unfold drainInbox
  split
  · exact safe
  · unfold drainTransport
    dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
    repeat' first | exact safe | split

private theorem beginStatusSlots (safe : Slots state) : Slots (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  simp only [Id.run]
  repeat' first | exact safe | split

private theorem inspectSlots (safe : Slots state) : Slots (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | exact safe | split

private theorem prepareInboxSlots (safe : Slots state) : Slots (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := (serviceClosing state turn).1
  have first : Slots closed := serviceClosingSlots safe
  let forwarded := (if closed.status == .running && !closed.transportStopped && !closed.processLost then
    forwardHuman closed turn else (closed, [])).1
  have second : Slots forwarded := by
    unfold forwarded
    split
    · exact forwardHumanSlots first
    · exact first
  let drained := (drainInbox forwarded turn).1
  have third : Slots drained := drainInboxSlots second
  let ready := (beginInboxStatus drained turn).1
  have fourth : Slots ready := by
    unfold ready beginInboxStatus
    split
    · exact third
    · exact beginStatusSlots third
  let scheduled := schedule ready.deadlines (ready.occupied.map (·.part)) turn.now turn.service
  let timed := {ready with deadlines := scheduled.2}
  let editor := inspectEditor timed
  let inspected := inspectOccupied timed scheduled.1 editor
  have viewed : Slots inspected := inspectSlots fourth
  change Slots (if ordinaryBarrierCleared inspected editor
    then {inspected with ordinaryBarrier := none} else inspected)
  split <;> exact viewed

private theorem enterFrame (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    SlotFrame state (serviceEnter state turn due editor).1 := by
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have resolved {previous : State} {id : RequestId} {write : WriteRequest} {result : WriteResult}
      (prior : SlotFrame state previous) :
      SlotFrame state (resolveEnter previous turn id write result) := prior.trans resolveEnterFrame
  repeat' first
    | exact ⟨rfl, rfl, rfl⟩
    | (apply resolved; exact ⟨rfl, rfl, rfl⟩)
    | split

private theorem ordinaryFrame (state : State) (turn : Turn) (editor : Editor.Inspection) (owns : Bool) :
    SlotFrame state (serviceOrdinary state turn editor owns).1 := by
  unfold serviceOrdinary
  dsimp only
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | split

private theorem pendingSlots (safe : Slots state) : Slots (servicePending state turn due).1 := by
  unfold servicePending
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | exact emptySlots rfl rfl
    | (apply journalSlots; exact accountSlots safe)
    | split

private theorem mandatorySlots {prepared : PreparedInbox} (safe : Slots prepared.state) :
    Slots (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  apply SlotFrame.apply (ordinaryFrame _ _ _ _)
  apply journalSlots
  exact accountSlots safe

private theorem serviceInboxSlots {prepared : PreparedInbox} (safe : Slots prepared.state) :
    Slots (serviceInbox prepared turn).1 := by
  unfold serviceInbox
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  split
  · exact (ordinaryFrame _ _ _ _).apply (pendingSlots safe)
  rename_i noPending
  have idle : state.pending = none := by simpa using noPending
  split
  · split
    · exact (ordinaryFrame _ _ _ _).apply safe
    · exact safe
  rename_i ready
  have noCloser : state.closing = none := by
    cases held : state.closing with
    | none => rfl
    | some closer => simp [held] at ready
  split
  · exact (ordinaryFrame _ _ _ _).apply safe
  let entered := (serviceEnter state turn due editor).1
  have entering := enterFrame state turn due editor
  have enteredSafe : Slots entered := entering.apply safe
  split
  · exact enteredSafe
  let owns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
  let served := (serviceOrdinary entered turn editor owns).1
  have ordinary := ordinaryFrame entered turn editor owns
  have servedSafe : Slots served := ordinary.apply enteredSafe
  have frame := entering.trans ordinary
  have servedIdle := frame.pending.trans idle
  have servedClosed := frame.closing.trans noCloser
  split
  · exact servedSafe
  split
  · exact advanceSlots servedIdle servedClosed
  split
  · exact startSlots servedIdle servedClosed
  · exact servedSafe

private theorem finishDirectorSlots (safe : Slots state) :
    Slots (finishDirectorStatus before state turn drained).1 := by
  unfold finishDirectorStatus
  simp only [Id.run]
  repeat' first | exact safe | split

private theorem finishPreparedSlots (safe : Slots state) :
    Slots (finishPrepared before state turn drained).1 := by
  unfold finishPrepared
  split
  · exact emptySlots rfl rfl
  split
  · exact beginStatusSlots (turn := {turn with shutdown := true}) safe
  · exact finishDirectorSlots safe

private theorem shutdownSlots (state : State) (turn : Turn) : Slots (shutdown state turn).1 := by
  unfold shutdown
  dsimp only
  split
  · exact emptySlots rfl rfl
  repeat' first | exact emptySlots rfl rfl | split

private theorem serviceSlots (safe : Slots state) : Slots (service state turn).1 := by
  unfold service
  dsimp only
  have transported := prepareTransportSlots (turn := turn) safe
  split
  · exact emptySlots rfl rfl
  split
  · exact shutdownSlots _ _
  have prepared := prepareInboxSlots (turn := turn) transported
  apply finishPreparedSlots
  split
  · exact mandatorySlots prepared
  · exact serviceInboxSlots prepared

private theorem reachableSlots (history : Reachable turns effects state) : Slots state := by
  induction history with
  | initial created => exact createdSlots created
  | @extend priorTurns priorEffects before turn emitted after prior advanced ih =>
    by_cases allowed : admissible before turn = true
    · have success : (Except.ok (service before turn) : Except String (State × List Effect)) =
          .ok (after, emitted) := by
        simpa only [step, evaluate, allowed, ite_true] using advanced
      have same : (service before turn).1 = after := congrArg Prod.fst (Except.ok.inj success)
      simpa only [same] using serviceSlots (turn := turn) ih
    · simp [step, evaluate, allowed] at advanced

@[spec_entry] theorem Reachable.pending_noClosing (history : Reachable turns effects state)
    (waiting : state.pending = some pending) : state.closing = none :=
  ((reachableSlots history).pending pending waiting).2

@[spec_entry] theorem Reachable.notification_noClosing (history : Reachable turns effects state)
    (active : state.notification = some notification) : state.closing = none :=
  (reachableSlots history).active notification active

end Runner
