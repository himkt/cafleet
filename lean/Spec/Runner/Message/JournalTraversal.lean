import Spec.Runner

namespace Runner

structure JournalFields where
  scenario : Scenario
  pending : Option Accounting
  notification : Option Notification
  frozen : Option FrozenNotification
  queued : List Storage.MessageRow
  messages : List MessageMicrostep

def journalFields (s : State) : JournalFields :=
  ⟨s.scenario, s.pending, s.notification, s.frozen, s.queued, s.messages⟩

namespace JournalFields

variable {state : State} {turn : Turn}

theorem human (changed : humanWrite state count = .ok next) :
    journalFields state = journalFields next := by
  cases observed : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, observed, Bind.bind, Except.bind] at changed
  | ok view =>
    simp only [humanWrite, observed, Bind.bind, Except.bind, Pure.pure, Except.pure] at changed
    cases changed
    rfl

theorem forward : journalFields state = journalFields (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad, recordWrite]
  repeat' first | rfl | split
  rename_i changed
  have unchanged := human changed
  exact unchanged

theorem housekeeping : journalFields state = journalFields (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | rfl | dsimp only | split

theorem occupied : journalFields state = journalFields (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | rfl | dsimp only | split

theorem drain : journalFields state = journalFields (drainTransport state turn).1 := by
  unfold drainTransport
  repeat' first | rfl | dsimp only | split

theorem beginStatus : journalFields state = journalFields (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  repeat' first | rfl | dsimp only | split

theorem finishStatus : journalFields state = journalFields (finishDirectorStatus before state turn ready).1 := by
  unfold finishDirectorStatus
  repeat' first | rfl | dsimp only | split

theorem ordinary : journalFields state = journalFields (serviceOrdinary state turn editor owns).1 := by
  unfold serviceOrdinary
  repeat' first | rfl | dsimp only | split

end JournalFields

namespace JournalTraversal

variable {P : State → Prop} {state : State} {turn : Turn}

variable (same : ∀ {before after}, journalFields before = journalFields after → P before → P after)

private theorem fold {α : Type} (rows : List α) (effects : List Effect)
    (emit : State → α → State × List Effect)
    (preserves : ∀ s row, P s → P (emit s row).1)
    (safe : P state) :
    P (rows.foldl (fun acc row =>
      ((emit acc.1 row).1, acc.2 ++ (emit acc.1 row).2)) (state, effects)).1 := by
  induction rows generalizing state effects with
  | nil => exact safe
  | cons row rows ih =>
    exact ih _ (preserves _ row safe)

include same

theorem prepareTransport
    (reopened : P (reopen state turn).1)
    (inserted : ∀ {s row}, P s → P (insertMessage s turn row).1)
    (resumed : ∀ {s reply}, P s → P (lateReply s turn reply state.pending.isNone).1) :
    P (Runner.prepareTransport state turn).1 := by
  let opening := reopen state turn
  let housekeeping := serviceHousekeeping opening.1 turn
  let output := ingest housekeeping.1 turn
  let observed := if observedLost output.1 turn then
    { output.1 with input := InputService.retire output.1.input } else output.1
  have kept : P housekeeping.1 := same JournalFields.housekeeping reopened
  have ingested : P output.1 := same (before := housekeeping.1) rfl kept
  have retained : P observed := by
    unfold observed
    split
    · exact same (before := output.1) rfl ingested
    · exact ingested
  unfold Runner.prepareTransport
  dsimp only
  split
  · exact reopened
  apply fold _ _ (fun s reply => lateReply s turn reply state.pending.isNone)
  · intro s reply replySafe
    exact resumed replySafe
  · exact fold _ _ (fun s row => insertMessage s turn row)
      (fun _ _ rowSafe => inserted rowSafe) retained

theorem prepareInbox
    (closing : ∀ {s}, P s → P (serviceClosing s turn).1)
    (safe : P state) :
    P (Runner.prepareInbox state turn).state := by
  let closed := serviceClosing state turn
  let human := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  have closedSafe : P closed.1 := closing safe
  have humanSafe : P human.1 := by
    unfold human
    split
    · exact same JournalFields.forward closedSafe
    · exact closedSafe
  have drainedSafe : P (drainInbox human.1 turn).1 := by
    unfold drainInbox
    split
    · exact humanSafe
    · exact same JournalFields.drain humanSafe
  let observed := (drainInbox human.1 turn).1
  let started := (beginInboxStatus observed turn).1
  have statusSafe : P started := by
    unfold started
    unfold beginInboxStatus
    split
    · exact drainedSafe
    · exact same JournalFields.beginStatus drainedSafe
  let scheduleResult := schedule started.deadlines (started.occupied.map (·.target)) turn.now turn.service
  let scheduled := { started with deadlines := scheduleResult.2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled scheduleResult.1 editor
  have scheduledSafe : P scheduled := same (before := started) rfl statusSafe
  have inspectedSafe : P inspected := same JournalFields.occupied scheduledSafe
  change P (if ordinaryBarrierCleared inspected editor
    then { inspected with ordinaryBarrier := none } else inspected)
  split
  · exact same (before := inspected) rfl inspectedSafe
  · exact inspectedSafe

theorem serviceInbox
    (pendingP : ∀ {s due}, P s → P (servicePending s turn due).1)
    (enterP : ∀ {s due editor}, P s → P (serviceEnter s turn due editor).1)
    (advanceP : ∀ {s active}, P s → s.notification = some active →
      P (advanceNotification s turn active false).1)
    (startP : ∀ {s editor}, P s → P (startNotification s turn editor).1)
    {prepared : PreparedInbox} (safe : P prepared.state) :
    P (Runner.serviceInbox prepared turn).1 := by
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [Runner.serviceInbox, Id.run, Pure.pure]
  split
  · exact safe
  split
  · exact same JournalFields.ordinary (pendingP safe)
  split
  · split
    · exact same JournalFields.ordinary safe
    · exact safe
  split
  · exact same JournalFields.ordinary safe
  let entered := serviceEnter state turn due editor
  have entering : P entered.1 := enterP safe
  split
  · exact entering
  let ordinary := serviceOrdinary entered.1 turn editor
    entered.1.notificationOwns
  have served : P ordinary.1 := same JournalFields.ordinary entering
  split
  · exact served
  split
  · exact advanceP served (by assumption)
  split
  · exact startP served
  · exact served

end JournalTraversal

end Runner
