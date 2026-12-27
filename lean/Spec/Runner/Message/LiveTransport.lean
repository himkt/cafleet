import Spec.Runner.Message.LiveIsolation
import Spec.Runner.Message.NotificationClearing

namespace Runner

private theorem pendingTarget {active next : ActiveWrite}
    (advanced : active.advance write result = .ok (.pending next)) : next.target = active.target := by
  unfold ActiveWrite.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, WriteAdvance.pending.injEq, reduceCtorEq] at advanced <;>
      subst next <;> rfl

private theorem completeTarget {active next : ActiveWrite}
    (advanced : active.advance write result = .ok (.complete next)) : next.target = active.target := by
  unfold ActiveWrite.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, WriteAdvance.complete.injEq, reduceCtorEq] at advanced <;>
      subst next <;> rfl

private theorem resolveNotificationIsolated {id : RequestId} (safe : NotificationIsolated state)
    (installed : state.notification = some active) :
    NotificationIsolated (resolveNotificationWrite state turn active id write result).1 := by
  obtain ⟨available, nonhuman, excluded⟩ := safe active installed
  unfold resolveNotificationWrite
  split
  · rename_i advanced stepped
    intro next present
    have same := Option.some.inj present
    subst next
    exact ⟨available, by rwa [pendingTarget stepped], excluded⟩
  · rename_i advanced stepped
    have target := completeTarget stepped
    cases write.target
    all_goals first
      | exact NotificationIsolated.empty complete_notification_none
      | (intro next present
         have same := Option.some.inj present
         subst next
         exact ⟨available, by rwa [target], excluded⟩)
  · exact NotificationIsolated.empty (stop_notification_none _ _ _ _)
  · exact NotificationIsolated.empty (stop_notification_none _ _ _ _)

private theorem resolveClosingIsolated {id : RequestId} (safe : NotificationIsolated state) :
    NotificationIsolated (resolveClosing state turn closing id write result).1 := by
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split <;> exact safe.frame rfl rfl (fun _ found => found)

private theorem resolveEnterIsolated {id : RequestId} (safe : NotificationIsolated state) :
    NotificationIsolated (resolveEnter state turn id write result) := by
  unfold resolveEnter
  dsimp only
  split <;> exact safe.frame rfl rfl (fun _ found => found)

private theorem humanWriteIsolated (safe : NotificationIsolated state)
    (written : humanWrite state count = .ok after) : NotificationIsolated after := by
  unfold humanWrite at written
  dsimp only at written
  cases observed : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause =>
    rw [observed] at written
    cases written
  | ok outer =>
    rw [observed] at written
    cases written
    exact safe.frame rfl rfl (fun _ found => found)

theorem abandonOutstandingStep_notificationIsolated (safe : NotificationIsolated state) :
    NotificationIsolated (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, request⟩ := entry
  unfold abandonOutstandingStep
  dsimp only
  split
  · rename_i write
    cases write.target <;> try exact safe.frame rfl rfl (fun _ found => found)
    intro active installed
    change (state.notification.map _) = some active at installed
    cases prior : state.notification with
    | none => simp [prior] at installed
    | some old =>
      obtain ⟨available, target, excluded⟩ := safe old prior
      simp only [prior, Option.map_some, Option.some.injEq] at installed
      split at installed <;> cases installed <;> exact ⟨available, target, excluded⟩
  · exact safe

private theorem lateReplyIsolated (state : State) (turn : Turn) (reply : Reply) (allow : Bool)
    (safe : NotificationIsolated state) : NotificationIsolated (lateReply state turn reply allow).1 := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  split
  · exact safe
  rename_i absent
  have present : (reply.id, reply.request) ∈ state.awaiting := by simpa using absent
  let current := {state with awaiting := state.awaiting.filter (· != (reply.id, reply.request))}
  have filtered : NotificationIsolated current := safe.frame rfl rfl
    (fun _ found => (List.mem_filter.mp found).1)
  split
  · exact abandonOutstandingStep_notificationIsolated (filtered.frame rfl rfl (fun _ found => found))
  split
  · rename_i write issued
    have inactive (human : write.target = .human) : state.notification = none := by
      cases installed : state.notification with
      | none => rfl
      | some active =>
        have excluded := (safe active installed).2.2 reply.id write human
        exact False.elim (excluded (by simpa only [issued] using present))
    repeat' first
      | exact safe
      | exact filtered
      | exact resolveNotificationIsolated filtered (by assumption)
      | exact resolveClosingIsolated filtered
      | exact resolveEnterIsolated filtered
      | (apply humanWriteIsolated _ (by assumption); exact filtered.frame rfl rfl (fun _ found => found))
      | exact NotificationIsolated.empty (inactive (by assumption))
      | split
  · exact safe

private theorem abandonIsolated (safe : NotificationIsolated state) :
    NotificationIsolated (abandonOutstanding state turn) := by
  have fold (entries : List (RequestId × Request)) (current : State) (safe : NotificationIsolated current) :
      NotificationIsolated (entries.foldl (abandonOutstandingStep turn) current) := by
    induction entries generalizing current with
    | nil => exact safe
    | cons item rest ih => exact ih _ (abandonOutstandingStep_notificationIsolated safe)
  exact fold state.awaiting {state with awaiting := []} (safe.frame rfl rfl (by simp))

private theorem reopenIsolated (safe : NotificationIsolated state) : NotificationIsolated (reopen state turn).1 := by
  unfold reopen
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have abandoned := abandonIsolated (turn := turn) safe
  repeat' first
    | exact safe
    | exact safe.frame rfl rfl (fun _ found => found)
    | exact abandoned
    | exact NotificationIsolated.empty rfl
    | split

private theorem housekeepingIsolated (safe : NotificationIsolated state) :
    NotificationIsolated (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact safe.frame rfl rfl (fun _ found => found) | split

private theorem insertIsolated (safe : NotificationIsolated state) :
    NotificationIsolated (insertMessage state turn row).1 := by
  unfold insertMessage
  split <;> exact safe.frame rfl rfl (fun _ found => found)

private theorem foldIsolated {α : Type} (items : List α) (initial : State × List Effect)
    (emit : State → α → State × List Effect)
    (preserves : ∀ state item, NotificationIsolated state → NotificationIsolated (emit state item).1)
    (safe : NotificationIsolated initial.1) :
    NotificationIsolated (items.foldl (fun accumulated item =>
      let emitted := emit accumulated.1 item
      (emitted.1, accumulated.2 ++ emitted.2)) initial).1 := by
  induction items generalizing initial with
  | nil => exact safe
  | cons item rest ih => exact ih _ (preserves _ item safe)

@[spec_entry] theorem prepareTransport_notificationIsolated (state : State) (turn : Turn)
    (isolated : NotificationIsolated state) : NotificationIsolated (prepareTransport state turn).1 := by
  let opened := reopen state turn
  let handled := serviceHousekeeping opened.1 turn
  let output := ingest handled.1 turn
  let initial := if observedLost output.1 turn then
    {output.1 with input := InputService.retire output.1.input} else output.1
  have handledSafe : NotificationIsolated handled.1 := housekeepingIsolated (reopenIsolated isolated)
  have initialSafe : NotificationIsolated initial := by
    unfold initial
    split <;> exact handledSafe.frame rfl rfl (fun _ found => found)
  let inserted := turn.inserts.foldl (fun acc row =>
    let emitted := insertMessage acc.1 turn row
    (emitted.1, acc.2 ++ emitted.2)) (initial, [])
  have insertedSafe : NotificationIsolated inserted.1 :=
    foldIsolated turn.inserts (initial, []) (fun current row => insertMessage current turn row)
      (fun _ _ safe => insertIsolated safe) initialSafe
  unfold prepareTransport
  dsimp only
  split
  · exact reopenIsolated isolated
  · exact foldIsolated turn.replies (inserted.1, []) (fun current reply =>
      lateReply current turn reply state.pending.isNone) (fun _ _ safe => lateReplyIsolated _ _ _ _ safe) insertedSafe

end Runner
