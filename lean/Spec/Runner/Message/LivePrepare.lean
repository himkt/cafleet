import Spec.Runner.Message.ActiveTransport
import Spec.Runner.Message.LiveIsolation

namespace Runner

private structure InboxNotificationFrame (before after : State) : Prop where
  notification : after.notification = before.notification
  status : after.status = before.status
  fenced : after.fenced = before.fenced
  closing : after.closing = before.closing
  stopped : after.transportStopped = before.transportStopped
  awaiting : after.awaiting = before.awaiting

private theorem InboxNotificationFrame.trans {before middle after : State}
    (first : InboxNotificationFrame before middle) (last : InboxNotificationFrame middle after) :
    InboxNotificationFrame before after :=
  ⟨last.notification.trans first.notification, last.status.trans first.status, last.fenced.trans first.fenced,
    last.closing.trans first.closing, last.stopped.trans first.stopped, last.awaiting.trans first.awaiting⟩

private theorem abandonStep_notificationNone {state : State} {turn : Turn} {entry : RequestId × Request}
    (inactive : state.notification = none) :
    (abandonOutstandingStep turn state entry).notification = none := by
  obtain ⟨id, operation⟩ := entry
  unfold abandonOutstandingStep
  dsimp only
  split
  · rename_i write
    cases write.target <;> try exact inactive
    change (state.delivery.abandon write).notification = none
    rw [DeliveryState.abandon_notification]
    change state.notification.map _ = none
    simp only [inactive, Option.map_none]
  · exact inactive

private theorem closing_notification (state : State) (turn : Turn) :
    (serviceClosing state turn).1.notification = none ∨ (serviceClosing state turn).1 = state := by
  cases closing : state.closing with
  | none => simp [serviceClosing, closing]
  | some pending =>
    have inactive : state.notification = none := by
      cases installed : state.notification with
      | none => rfl
      | some _ => rw [State.notification_noClosing installed] at closing; contradiction
    apply Or.inl
    simp only [serviceClosing, closing, Id.run]
    repeat' first
      | rfl
      | exact inactive
      | exact abandonStep_notificationNone (by exact inactive)
      | dsimp only
      | split
    unfold resolveClosing
    dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
    split <;> rfl

private theorem humanWrite_notification {state next : State} {count : Nat}
    (written : humanWrite state count = .ok next) : next.notification = state.notification := by
  cases forwarded : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, forwarded, Bind.bind, Except.bind] at written
  | ok outer =>
    simp only [humanWrite, forwarded, Bind.bind, Except.bind, Pure.pure, Except.pure] at written
    cases written
    rfl

private theorem forwardHuman_notification (state : State) (turn : Turn) :
    (forwardHuman state turn).1.notification = none ∨ (forwardHuman state turn).1 = state := by
  cases installed : state.notification with
  | some active => simp [forwardHuman, installed]
  | none =>
    apply Or.inl
    unfold forwardHuman
    repeat' first
      | exact installed
      | (rename_i written; exact (humanWrite_notification written).trans installed)
      | dsimp only
      | split

private theorem drainInbox_notificationFrame (state : State) (turn : Turn) :
    InboxNotificationFrame state (drainInbox state turn).1 := by
  unfold drainInbox drainTransport
  repeat' first | exact ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩ | dsimp only | split

private theorem beginInboxStatus_notificationFrame (state : State) (turn : Turn) :
    InboxNotificationFrame state (beginInboxStatus state turn).1 := by
  unfold beginInboxStatus beginDirectorStatus
  repeat' first | exact ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩ | dsimp only | split

private theorem inspectOccupied_notificationFrame (state : State) (due : Due) (editor : Editor.Inspection) :
    InboxNotificationFrame state (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | exact ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩ | split

private theorem prepareInbox_notification (state : State) (turn : Turn) :
    let next := (prepareInbox state turn).state
    next.notification = none ∨ InboxNotificationFrame state next := by
  let closed := (serviceClosing state turn).1
  let forwarded := (if closed.status == .running && !closed.transportStopped && !closed.processLost then
    forwardHuman closed turn else (closed, [])).1
  let drained := (drainInbox forwarded turn).1
  let started := (beginInboxStatus drained turn).1
  let scheduled := schedule started.deadlines (started.occupied.map (·.target)) turn.now turn.service
  let timed := { started with deadlines := scheduled.2 }
  let editor := inspectEditor timed
  let inspected := inspectOccupied timed scheduled.1 editor
  have front : forwarded.notification = none ∨ forwarded = state := by
    have closedOrSame := closing_notification state turn
    unfold forwarded
    split
    · rcases forwardHuman_notification closed turn with inactive | same
      · exact Or.inl inactive
      · simpa only [same] using closedOrSame
    · exact closedOrSame
  have timedFrame : InboxNotificationFrame started timed := ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩
  have inspectedFrame : InboxNotificationFrame forwarded inspected :=
    (drainInbox_notificationFrame forwarded turn).trans
      ((beginInboxStatus_notificationFrame drained turn).trans
        (timedFrame.trans (inspectOccupied_notificationFrame timed scheduled.1 editor)))
  have tail : InboxNotificationFrame forwarded (prepareInbox state turn).state := by
    change InboxNotificationFrame forwarded (if ordinaryBarrierCleared inspected editor then
        { inspected with ordinaryBarrier := none } else inspected)
    split <;> exact ⟨inspectedFrame.notification, inspectedFrame.status, inspectedFrame.fenced,
      inspectedFrame.closing, inspectedFrame.stopped, inspectedFrame.awaiting⟩
  rcases front with inactive | same
  · exact Or.inl (tail.notification.trans inactive)
  · exact Or.inr (same ▸ tail)

@[spec_entry] theorem prepareInbox_notificationLive (state : State) (turn : Turn)
    (live : NotificationLive state) : NotificationLive (prepareInbox state turn).state := by
  intro active installed
  rcases prepareInbox_notification state turn with inactive | frame
  · rw [inactive] at installed
    contradiction
  · rw [frame.status, frame.fenced, frame.closing]
    exact live active (frame.notification.symm.trans installed)

@[spec_entry] theorem prepareInbox_notificationIsolated (state : State) (turn : Turn)
    (_live : NotificationLive state) (isolated : NotificationIsolated state) :
    NotificationIsolated (prepareInbox state turn).state := by
  intro active installed
  rcases prepareInbox_notification state turn with inactive | frame
  · rw [inactive] at installed
    contradiction
  · rw [frame.stopped, frame.awaiting]
    exact isolated active (frame.notification.symm.trans installed)

end Runner
