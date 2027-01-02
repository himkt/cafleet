import Spec.Runner.Message.Active
import Spec.Runner.Message.ActiveRestart
import Spec.Runner.Message.Identity
import Spec.Runner.Message.LineageAdmin
import Spec.Runner.Message.LineageInsert
import Spec.Runner.Message.LineageKeys
import Spec.Runner.Message.LineageReplyFold
import Spec.Runner.Message.LineageRestart
import Spec.Runner.Message.NotificationClearing
import Spec.Runner.Message.PendingClosing
import Spec.Runner.Message.Reachable

namespace Runner

@[spec_entry] abbrev NotificationLive :=
  NotificationCondition (fun status fenced closing => status = .running ∧ fenced = false ∧ closing = none)

theorem NotificationCondition.empty (empty : state.notification = none) : NotificationCondition P state := by
  intro active installed
  rw [empty] at installed
  contradiction

theorem NotificationCondition.frame {before after : State} (live : NotificationCondition P before)
    (notification : after.notification = before.notification)
    (status : after.status = before.status) (fenced : after.fenced = before.fenced)
    (closing : after.closing = before.closing) : NotificationCondition P after := by
  intro active installed
  rw [status, fenced, closing]
  exact live active (notification ▸ installed)

theorem stopNotification_notificationLive (state : State) (turn : Turn)
    (active : Notification) (unknown : Bool) : NotificationLive (stopNotification state turn active unknown).1 :=
  NotificationCondition.empty (stop_notification_none state turn active unknown)

theorem abandonOutstandingStep_notificationLive (state : State) (turn : Turn)
    (entry : RequestId × Request) (live : NotificationCondition P state) :
    NotificationCondition P (abandonOutstandingStep turn state entry) := by
  rcases entry with ⟨id, operation⟩
  unfold abandonOutstandingStep
  split
  · rename_i write
    cases write.target <;> try exact live.frame rfl rfl rfl rfl
    case message notificationDestination =>
      intro active installed
      have noClosing := State.notification_noClosing installed
      simp only [journal, recordWrite, State.notification, DeliveryState.abandon_notification] at installed
      change (state.notification.map _) = some active at installed
      cases saved : state.notification with
      | none => simp [saved] at installed
      | some previous =>
        rw [noClosing, ← State.notification_noClosing saved]
        exact live previous saved
  · exact live

theorem resolve_notification_live {id : RequestId} (live : NotificationCondition P state)
    (installed : state.notification = some active) :
    NotificationCondition P (resolveNotificationWrite state turn active id write result).1 := by
  have ready := live active installed
  rw [State.notification_noClosing installed] at ready
  unfold resolveNotificationWrite
  split
  · exact fun _ _ => ready
  · cases write.target
    all_goals first
      | exact NotificationCondition.empty complete_notification_none
      | exact fun _ _ => ready
  · exact NotificationCondition.empty (stop_notification_none _ _ _ _)
  · exact NotificationCondition.empty (stop_notification_none _ _ _ _)

private theorem resolve_closing_live {id : RequestId} :
    NotificationCondition P (resolveClosing state turn closing id write result).1 := by
  apply NotificationCondition.empty
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split <;> rfl

private theorem resolve_enter_live {id : RequestId} (live : NotificationCondition P state) :
    NotificationCondition P (resolveEnter state turn id write result) := by
  unfold resolveEnter
  dsimp only
  split <;> exact live.frame rfl rfl rfl rfl

private theorem human_live (live : NotificationCondition P state) (written : humanWrite state count = .ok after) :
    NotificationCondition P after := by
  cases forwarded : OuterInput.forward state.outer count (snapshot state).screenSeq
    (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, forwarded, Bind.bind, Except.bind] at written
  | ok outer =>
    simp only [humanWrite, forwarded, Bind.bind, Except.bind, Pure.pure, Except.pure] at written
    cases written
    exact live.frame rfl rfl rfl rfl

private theorem late_reply_live (state : State) (turn : Turn) (reply : Reply) (allow : Bool)
    (live : NotificationCondition P state) : NotificationCondition P (lateReply state turn reply allow).1 := by
  have abandoned : NotificationCondition P (abandonOutstandingStep turn
      { state with processLost := true, awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
      (reply.id, reply.request)) :=
    abandonOutstandingStep_notificationLive _ turn _ (live.frame rfl rfl rfl rfl)
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad, recordWrite]
  repeat' first
    | exact live.frame rfl rfl rfl rfl
    | exact abandoned
    | (apply resolve_notification_live
       · exact live.frame rfl rfl rfl rfl
       · assumption)
    | exact resolve_closing_live
    | exact resolve_enter_live (live.frame rfl rfl rfl rfl)
    | (apply human_live (P := P) _ (by assumption); exact live.frame rfl rfl rfl rfl)
    | split

private theorem activeLateReply (projection : MessageProjection) (state : State) (turn : Turn)
    (reply : Reply) (allow : Bool) (safe : MessageLineage state)
    (live : NotificationLive state) (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (valid : turn.validReplySupply = true) (member : reply ∈ turn.replies) :
    projection.Advance state (lateReply state turn reply allow).1 := by
  by_cases stopped : state.processLost = true
  · simpa [lateReply, stopped] using MessageProjection.Advance.refl projection state
  have running : state.processLost = false := Bool.eq_false_iff.mpr stopped
  by_cases waiting : (reply.id, reply.request) ∈ state.awaiting
  · by_cases lost : reply.response = .processLost
    · have context (active : Notification) (installed : state.notification = some active) :
          state.status = .running ∧ state.fenced = false ∧ state.pending = none ∧
            active.reservation.recipient = projection.key.recipient := by
        obtain ⟨runningStatus, unfenced, _⟩ := live active installed
        have delivery := State.delivery_eq_writing installed
        have present : state.frozen = some ⟨active.reservation, active.plan⟩ := by
          simp [State.frozen, delivery, DeliveryState.frozen]
        have idle : state.pending = none := by
          simp [State.pending, delivery, DeliveryState.pending]
        exact ⟨runningStatus, unfenced, idle, (safe.frozenValid _ present).1.trans recipient.symm⟩
      have advance := abandonOutstandingStep_advance projection state turn (reply.id, reply.request)
        (AbandonEntryProvenance.of_lineage projection safe waiting database recipient context)
      rw [lateReply_processLost state turn reply allow running waiting lost]
      exact advance.trans (.frame projection rfl rfl rfl rfl rfl)
    apply lateReply_advance projection state turn reply allow running lost
    dsimp only
    intro write result operation observed notificationDestination target
    let filtered := { state with awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
    have outstanding : (reply.id, .ptyWrite write) ∈ state.awaiting := by simpa only [operation] using waiting
    have key (stage : write.stage = .closePaste ∨ write.stage = .submit) :
        KeyReplyLineage filtered reply.id write := by
      have validKey := safe.keyReply outstanding stage
      exact ⟨validKey.seen, validKey.ordered⟩
    refine ⟨?_, ?_, ?_⟩
    · intro active stage allowed installed
      obtain ⟨running, unfenced, _⟩ := live active installed
      obtain ⟨recorded, present, next⟩ := lateLiteral_advance projection state turn reply write result notificationDestination
        safe running unfenced database recipient operation waiting target stage observed valid member
      have same := Option.some.inj (present.symm.trans installed)
      simpa only [same] using next
    · intro closing stage installed
      exact resolveClosing_lineage_advance projection (key (.inl stage)) turn result database stage installed
    · intro stage
      exact resolveEnter_lineage_advance projection (key (.inr stage)) turn result stage
  · rw [lateReply_unawaited state turn reply allow waiting]
    exact .refl projection state

private theorem replyFold_live (turn : Turn) (allow : Bool) (replies : List Reply)
    (initial : State × List Effect) (live : NotificationCondition P initial.1) :
    NotificationCondition P (replies.foldl (replyFoldStep turn allow) initial).1 := by
  induction replies generalizing initial with
  | nil => exact live
  | cons reply rest ih =>
    exact ih (replyFoldStep turn allow initial reply) (late_reply_live initial.1 turn reply allow live)

private theorem beforeReplies_scenario (state : State) (turn : Turn) :
    (beforeTransportReplies state turn).scenario = (reopen state turn).1.scenario := by
  unfold beforeTransportReplies
  dsimp only
  split
  · rfl
  rw [Identity.fold_scenario _ _ _ (fun current row => insertMessage current turn row)
    (fun current row => (insertMessage_journal current turn row).1)]
  split <;> exact Identity.serviceHousekeeping_scenario _ _

private theorem beforeReplies_lineage (state : State) (turn : Turn) (safe : MessageLineage (reopen state turn).1) :
    MessageLineage (beforeTransportReplies state turn) := by
  unfold beforeTransportReplies
  dsimp only
  split
  · exact safe
  apply foldl_insertMessage_lineage
  have ingested := ingest_messageLineage (serviceHousekeeping_messageLineage safe turn) turn
  split
  · exact ingested.reframe (.same rfl rfl rfl rfl rfl rfl rfl (fun _ installed => installed)
      rfl rfl rfl (Nat.le_refl _) rfl)
  · exact ingested

private theorem beforeReplies_live (state : State) (turn : Turn)
    (live : NotificationCondition P (reopen state turn).1) : NotificationCondition P (beforeTransportReplies state turn) := by
  have fold (rows : List Storage.MessageRow) (initial : State × List Effect)
      (valid : NotificationCondition P initial.1) :
      NotificationCondition P (rows.foldl (fun (acc : State × List Effect) row =>
        let emitted := insertMessage acc.1 turn row
        (emitted.1, acc.2 ++ emitted.2)) initial).1 := by
    induction rows generalizing initial with
    | nil => exact valid
    | cons row rows ih =>
      have inserted : NotificationCondition P (insertMessage initial.1 turn row).1 := by
        unfold insertMessage
        split <;> exact valid.frame rfl rfl rfl rfl
      exact ih _ inserted
  have housed : NotificationCondition P (serviceHousekeeping (reopen state turn).1 turn).1 := by
    unfold serviceHousekeeping
    repeat' first | exact live.frame rfl rfl rfl rfl | (dsimp only) | split
  unfold beforeTransportReplies
  dsimp only
  split
  · exact live
  apply fold
  split <;> exact housed.frame rfl rfl rfl rfl

@[spec_entry] theorem prepareTransport_notificationLive (state : State) (turn : Turn)
    (live : NotificationCondition P state) : NotificationCondition P (prepareTransport state turn).1 := by
  rw [prepareTransport_replyFold]
  exact replyFold_live turn state.pending.isNone turn.replies (beforeTransportReplies state turn, [])
    (beforeReplies_live state turn (reopen_active_live state turn live))

@[spec_entry] theorem prepareTransport_notification_none (state : State) (turn : Turn)
    (inactive : state.notification = none) : (prepareTransport state turn).1.notification = none := by
  have absent : NotificationCondition (fun _ _ _ => False) state := NotificationCondition.empty inactive
  exact Option.eq_none_iff_forall_ne_some.mpr (prepareTransport_notificationLive state turn absent)

@[spec_entry] theorem activeTransport (projection : MessageProjection) (before : State) (turn : Turn)
    (admitted : Admissible before turn) (lineage : MessageLineage before)
    (fresh : MessageFresh before) (database : projection.key.database = before.scenario.owner.database)
    (recipient : projection.key.recipient = before.scenario.recipient)
    (live : NotificationLive before) :
    let transported := (prepareTransport before turn).1
    projection.Advance before transported ∧ MessageLineage transported ∧
      NotificationLive transported := by
  have entry : entryAdmissible before turn = true := (Bool.and_eq_true_iff.mp admitted).1
  have valid : turn.validReplySupply = true := by
    delta entryAdmissible at entry
    simp only [Bool.and_eq_true] at entry
    exact entry.1.1.1.2
  have reopened := reopen_active_advance projection before turn lineage admitted database recipient
    (fun active installed => ⟨(live active installed).1, (live active installed).2.1⟩)
  have openedKey := Identity.reopen_key before turn entry
  have openedDatabase : projection.key.database = (reopen before turn).1.scenario.owner.database :=
    database.trans (congrArg RecipientKey.database openedKey).symm
  have openedRecipient : projection.key.recipient = (reopen before turn).1.scenario.recipient :=
    recipient.trans (congrArg RecipientKey.recipient openedKey).symm
  let initial := beforeTransportReplies before turn
  let allow := before.pending.isNone
  have initialSafe : MessageLineage initial := beforeReplies_lineage before turn (reopen_lineage before turn lineage fresh entry)
  have initialLive := beforeReplies_live before turn (reopen_active_live before turn live)
  have replies := replyFold_projection projection turn allow (initial, []) initialSafe valid
    (fun processed reply remaining chronological currentSafe => by
      let current := (processed.foldl (replyFoldStep turn allow) (initial, [])).1
      have member : reply ∈ turn.replies := by
        rw [chronological]
        exact List.mem_append_right _ List.mem_cons_self
      have same : current.scenario = (reopen before turn).1.scenario := by
        exact (Identity.fold_scenario processed initial [] (fun s r => lateReply s turn r allow)
          (fun s r => Identity.lateReply_scenario s turn r allow)).trans (beforeReplies_scenario before turn)
      have currentDatabase := openedDatabase.trans (congrArg (fun scenario : Scenario => scenario.owner.database) same).symm
      have currentRecipient := openedRecipient.trans (congrArg Scenario.recipient same).symm
      exact activeLateReply projection current turn reply allow currentSafe
        (replyFold_live turn allow processed (initial, []) initialLive)
        currentDatabase currentRecipient valid member)
  have projected : projection.Advance before (prepareTransport before turn).1 := by
    by_cases stopped : (reopen before turn).1.processLost = true
    · simpa [prepareTransport, stopped] using reopened
    · apply prepareTransport_advance projection before turn reopened openedDatabase
      have step : (fun (acc : State × List Effect) (reply : Reply) =>
          let emitted := lateReply acc.1 turn reply before.pending.isNone
          (emitted.1, acc.2 ++ emitted.2)) = replyFoldStep turn before.pending.isNone := rfl
      dsimp only
      rw [step]
      simpa only [initial, allow, beforeTransportReplies, stopped, Bool.false_eq_true, ite_false] using replies
  exact ⟨projected,
    prepareTransport_replyLineage before turn initialSafe valid,
    by
      rw [prepareTransport_replyFold]
      exact replyFold_live turn allow turn.replies (initial, []) initialLive⟩

end Runner
