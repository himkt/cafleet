import Spec.Runner.Message.PassiveRestart
import Spec.Runner.Message.PassiveNotification

namespace Runner
namespace Passive

variable {recipient : Int} {state : State} {turn : Turn}

theorem lateReply_passive {reply : Reply} {allowLiteralCompletion : Bool}
    (safe : Passive recipient state) :
    Passive recipient (lateReply state turn reply allowLiteralCompletion).1 := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (apply resolveNotificationWrite_passive; exact safe; exact safe.notification _ (by assumption))
    | exact resolveClosing_passive safe
    | exact resolveEnter_passive safe
    | (apply abandonOutstandingStep_passive; exact safe)
    | dsimp only
    | split
  all_goals
    rename_i changed
    apply human_passive (changed := changed)
    exact safe

private theorem fold_passive {α : Type} (rows : List α) (effects : List Effect)
    (emit : State → α → State × List Effect)
    (preserves : ∀ s row, Passive recipient s → Passive recipient (emit s row).1)
    (safe : Passive recipient state) :
    Passive recipient (rows.foldl (fun acc row =>
      ((emit acc.1 row).1, acc.2 ++ (emit acc.1 row).2)) (state, effects)).1 := by
  induction rows generalizing state effects with
  | nil => exact safe
  | cons row rows ih =>
    exact ih _ (preserves _ row safe)

theorem prepareTransport_passive (safe : Passive recipient state)
    (admitted : entryAdmissible state turn = true) :
    Passive recipient (prepareTransport state turn).1 := by
  let opening := reopen state turn
  let housekeeping := serviceHousekeeping opening.1 turn
  let output := ingest housekeeping.1 turn
  let observed := if observedLost output.1 turn then
    { output.1 with input := InputService.retire output.1.input } else output.1
  have kept : Passive recipient housekeeping.1 :=
    serviceHousekeeping_passive (turn := turn) (reopen_passive safe admitted)
  have ingested : Passive recipient output.1 := kept
  have retained : Passive recipient observed := by
    unfold observed
    split <;> exact ingested
  unfold prepareTransport
  dsimp only
  split
  · exact reopen_passive safe admitted
  apply fold_passive _ _ (fun s reply => lateReply s turn reply state.pending.isNone)
  · intro s reply replySafe
    exact lateReply_passive replySafe
  · exact fold_passive _ _ (fun s row => insertMessage s turn row)
      (fun _ _ rowSafe => insertMessage_passive rowSafe) retained

theorem prepareInbox_passive (safe : Passive recipient state) :
    Passive recipient (prepareInbox state turn).state := by
  let closed := serviceClosing state turn
  let human := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  have closedSafe : Passive recipient closed.1 := serviceClosing_passive safe
  have humanSafe : Passive recipient human.1 := by
    unfold human
    split
    · exact forwardHuman_passive closedSafe
    · exact closedSafe
  let drained := (drainInbox human.1 turn).1
  have drainedSafe : Passive recipient drained := by
    unfold drained drainInbox
    split
    · exact humanSafe
    · exact drainTransport_passive humanSafe
  let started := (beginInboxStatus drained turn).1
  have statusSafe : Passive recipient started := by
    unfold started beginInboxStatus
    split
    · exact drainedSafe
    · exact beginDirectorStatus_passive drainedSafe
  let scheduleResult := schedule started.deadlines (started.occupied.map (·.part)) turn.now turn.service
  let scheduled := { started with deadlines := scheduleResult.2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled scheduleResult.1 editor
  have scheduledSafe : Passive recipient scheduled := statusSafe
  have inspectedSafe : Passive recipient inspected := inspectOccupied_passive scheduledSafe
  change Passive recipient (if ordinaryBarrierCleared inspected editor
    then { inspected with ordinaryBarrier := none } else inspected)
  split <;> exact inspectedSafe

theorem serviceMandatory_passive {prepared : PreparedInbox} {pending : Accounting}
    (safe : Passive recipient prepared.state) (different : pending.reservation.recipient ≠ recipient) :
    Passive recipient (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  apply serviceOrdinary_passive
  apply journal_passive _ rfl
  exact applyAccounting_passive safe different

theorem serviceInbox_passive {prepared : PreparedInbox} (safe : Passive recipient prepared.state) :
    Passive recipient (serviceInbox prepared turn).1 := by
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [serviceInbox, Id.run, Pure.pure]
  split
  · exact safe
  split
  · exact serviceOrdinary_passive (servicePending_passive safe)
  split
  · split
    · exact serviceOrdinary_passive safe
    · exact safe
  split
  · exact serviceOrdinary_passive safe
  let entered := serviceEnter state turn due editor
  have entering : Passive recipient entered.1 := serviceEnter_passive safe
  split
  · exact entering
  let ordinary := serviceOrdinary entered.1 turn editor
    (entered.1.notification.isSome || entered.1.occupied.isSome || entered.1.frozen.isSome)
  have served : Passive recipient ordinary.1 := serviceOrdinary_passive entering
  split
  · exact served
  split
  · rename_i active present
    exact advanceNotification_passive served (served.notification active present)
  split
  · exact startNotification_passive served
  · exact served

theorem finishPrepared_passive {before : State} {drainedAtDecision : Bool}
    (safe : Passive recipient state) :
    Passive recipient (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishProcessLoss_passive safe
  split
  · have started : Passive recipient (beginDirectorStatus state {turn with shutdown := true}).1 :=
      beginDirectorStatus_passive safe
    apply crash_passive <;> first | exact started | rfl
  · exact finishDirectorStatus_passive safe

private theorem accountingRequest_pending {due : Due} {pending : Accounting} {wait : Nat}
    (chosen : accountingRequest state turn due = some (.account pending wait)) :
    state.pending = some pending := by
  change (state.pending.bind fun item =>
    if state.status == .running && due.regular && !turn.shutdown && state.owns turn &&
      turn.owner == .verified item.owner then
      some (Request.account item 0) else none) = some (Request.account pending wait) at chosen
  cases waiting : state.pending with
  | none =>
    rw [waiting] at chosen
    contradiction
  | some current =>
    rw [waiting] at chosen
    change (if state.status == .running && due.regular && !turn.shutdown && state.owns turn &&
      turn.owner == .verified current.owner then some (Request.account current 0) else none) =
        some (Request.account pending wait) at chosen
    split at chosen
    · cases chosen
      rfl
    · contradiction

theorem service_passive (safe : Passive recipient state) (admitted : entryAdmissible state turn = true) :
    Passive recipient (service state turn).1 := by
  have transported := prepareTransport_passive safe admitted
  unfold service
  dsimp only
  split
  · exact finishProcessLoss_passive transported
  split
  · exact shutdown_passive (beginDirectorStatus_passive transported)
  · apply finishPrepared_passive
    have prepared := prepareInbox_passive (turn := turn) transported
    by_cases dead : (prepareInbox (prepareTransport state turn).1 turn).state.processLost = true
    · rw [ite_eq_left dead]
      exact serviceInbox_passive prepared
    rw [ite_eq_right dead]
    split
    · apply serviceMandatory_passive prepared
      apply safe.pending
      exact accountingRequest_pending (by assumption)
    · exact serviceInbox_passive prepared

end Passive

theorem Reachable.passive (history : Reachable turns effects state)
    (different : state.scenario.recipient ≠ recipient) : Passive recipient state := by
  induction history with
  | initial created => exact Passive.created_passive created different
  | extend previous advanced ih =>
    have same := congrArg RecipientKey.recipient (step_recipientKey advanced)
    have previousDifferent := fun equal => different (same.trans equal)
    unfold step evaluate at advanced
    split at advanced
    · rename_i valid
      have safe := Passive.service_passive (ih previousDifferent) (Bool.and_eq_true_iff.mp valid).1
      rw [Except.ok.inj advanced] at safe
      exact safe
    · contradiction

attribute [spec_entry] Reachable.passive

#print axioms Reachable.passive

end Runner

attribute [guide_entry] Runner.Reachable.passive
