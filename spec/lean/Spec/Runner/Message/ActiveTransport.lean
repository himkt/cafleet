import Spec.Runner.Message.Active
import Spec.Runner.Message.ActiveRestart
import Spec.Runner.Message.Identity
import Spec.Runner.Message.LineageAdmin
import Spec.Runner.Message.LineageInsert
import Spec.Runner.Message.LineageKeys
import Spec.Runner.Message.LineageReplyFold
import Spec.Runner.Message.LineageRestart
import Spec.Runner.Message.NotificationClearing
import Spec.Runner.Message.Reachable

namespace Runner

@[spec_entry] def NotificationLive (state : State) : Prop :=
  ∀ active, state.notification = some active →
    state.status = .running ∧ state.fenced = false ∧ state.closing = none

theorem NotificationLive.empty (empty : state.notification = none) : NotificationLive state := by
  intro active installed
  rw [empty] at installed
  contradiction

theorem NotificationLive.frame {before after : State} (live : NotificationLive before)
    (notification : after.notification = before.notification)
    (status : after.status = before.status) (fenced : after.fenced = before.fenced)
    (closing : after.closing = before.closing) : NotificationLive after := by
  intro active installed
  rw [status, fenced, closing]
  exact live active (notification ▸ installed)

theorem resolve_notification_live {id : RequestId} (live : NotificationLive state)
    (installed : state.notification = some active) :
    NotificationLive (resolveNotificationWrite state turn active id write result).1 := by
  have ready := live active installed
  unfold resolveNotificationWrite
  split
  · intro next present
    exact ready
  · cases write.target
    all_goals first
      | exact NotificationLive.empty complete_notification_none
      | (intro next present; exact ready)
  · exact NotificationLive.empty (stop_notification_none _ _ _ _)
  · exact NotificationLive.empty (stop_notification_none _ _ _ _)

private theorem resolve_closing_live {id : RequestId} (live : NotificationLive state)
    (installed : state.closing = some closing) :
    NotificationLive (resolveClosing state turn closing id write result).1 := by
  have empty : state.notification = none := by
    cases present : state.notification with
    | none => rfl
    | some active => rw [(live active present).2.2] at installed; contradiction
  apply NotificationLive.empty
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split <;> exact empty

private theorem resolve_enter_live {id : RequestId} (live : NotificationLive state) :
    NotificationLive (resolveEnter state turn id write result) := by
  unfold resolveEnter
  dsimp only
  split <;> exact live.frame rfl rfl rfl rfl

private theorem human_live (live : NotificationLive state) (written : humanWrite state count = .ok after) :
    NotificationLive after := by
  cases forwarded : OuterInput.forward state.outer count (snapshot state).screenSeq
    (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, forwarded, Bind.bind, Except.bind] at written
  | ok outer =>
    simp only [humanWrite, forwarded, Bind.bind, Except.bind, Pure.pure, Except.pure] at written
    cases written
    exact live.frame rfl rfl rfl rfl

private theorem late_reply_live (state : State) (turn : Turn) (reply : Reply) (allow : Bool)
    (live : NotificationLive state) : NotificationLive (lateReply state turn reply allow).1 := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad, recordWrite]
  repeat' first
    | exact live.frame rfl rfl rfl rfl
    | (apply resolve_notification_live
       · exact live.frame rfl rfl rfl rfl
       · assumption)
    | (apply resolve_closing_live
       · exact live.frame rfl rfl rfl rfl
       · assumption)
    | exact resolve_enter_live (live.frame rfl rfl rfl rfl)
    | (apply human_live _ (by assumption); exact live.frame rfl rfl rfl rfl)
    | split

private theorem activeLateReply (projection : MessageProjection) (state : State) (turn : Turn)
    (reply : Reply) (allow : Bool) (safe : MessageLineage state) (coherent : ReservationCoherent state)
    (live : NotificationLive state) (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (valid : turn.validReplySupply = true) (member : reply ∈ turn.replies)
    (covered : RecipientCreationCovered projection.key.recipient projection.creationTimestamps state.queued) :
    projection.Advance state (lateReply state turn reply allow).1 := by
  by_cases waiting : (reply.id, reply.request) ∈ state.awaiting
  · apply lateReply_advance projection state turn reply allow
    dsimp only
    intro write result operation observed part target
    let filtered := { state with awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
    have outstanding : (reply.id, .ptyWrite write) ∈ state.awaiting := by simpa only [operation] using waiting
    have key (stage : write.stage = .closePaste ∨ write.stage = .submit) :
        KeyReplyLineage filtered reply.id write := by
      have validKey := safe.keyReply outstanding stage
      exact ⟨validKey.seen, validKey.ordered⟩
    refine ⟨?_, ?_, ?_⟩
    · intro active stage allowed installed
      obtain ⟨running, unfenced, _⟩ := live active installed
      have timestamps : ∀ row ∈ Messaging.sqlQueue state.scenario.recipient state.queued,
          row.createdAt ∈ projection.creationTimestamps := by
        simpa only [recipient] using covered
      obtain ⟨recorded, present, next⟩ := lateLiteral_advance projection state turn reply write result part
        safe coherent running unfenced database recipient operation waiting target stage observed valid member timestamps
      have same := Option.some.inj (present.symm.trans installed)
      subst recorded
      exact next
    · intro closing stage installed
      exact resolveClosing_lineage_advance projection (key (.inl stage)) turn result database stage
    · intro stage
      exact resolveEnter_lineage_advance projection (key (.inr stage)) turn result stage
  · rw [lateReply_unawaited state turn reply allow waiting]
    exact .refl projection state

private theorem replyFold_live (turn : Turn) (allow : Bool) (replies : List Reply)
    (initial : State × List Effect) (live : NotificationLive initial.1) :
    NotificationLive (replies.foldl (replyFoldStep turn allow) initial).1 := by
  induction replies generalizing initial with
  | nil => exact live
  | cons reply rest ih =>
    exact ih (replyFoldStep turn allow initial reply) (late_reply_live initial.1 turn reply allow live)

private theorem beforeReplies_scenario (state : State) (turn : Turn) :
    (beforeTransportReplies state turn).scenario = (reopen state turn).1.scenario := by
  unfold beforeTransportReplies
  dsimp only
  rw [Identity.fold_scenario _ _ _ (fun current row => insertMessage current turn row)
    (fun current row => (insertMessage_journal current turn row).1)]
  split <;> exact Identity.serviceHousekeeping_scenario _ _

private theorem housekeeping_operational (state : State) (turn : Turn)
    (live : NotificationLive state) (coherent : ReservationCoherent state) :
    NotificationLive (serviceHousekeeping state turn).1 ∧
      ReservationCoherent (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first
    | exact ⟨live.frame rfl rfl rfl rfl, ⟨coherent.pendingFrozen, coherent.activeFrozen, coherent.exclusive⟩⟩
    | (dsimp only)
    | split

private theorem inserted_operational (state : State) (turn : Turn) (row : Storage.MessageRow)
    (live : NotificationLive state) (coherent : ReservationCoherent state) :
    NotificationLive (insertMessage state turn row).1 ∧ ReservationCoherent (insertMessage state turn row).1 := by
  unfold insertMessage
  split <;> exact ⟨live.frame rfl rfl rfl rfl, ⟨coherent.pendingFrozen, coherent.activeFrozen, coherent.exclusive⟩⟩

private theorem beforeReplies_operational (state : State) (turn : Turn)
    (live : NotificationLive (reopen state turn).1) (coherent : ReservationCoherent (reopen state turn).1) :
    NotificationLive (beforeTransportReplies state turn) ∧
      ReservationCoherent (beforeTransportReplies state turn) := by
  have fold (rows : List Storage.MessageRow) (initial : State × List Effect)
      (live : NotificationLive initial.1) (coherent : ReservationCoherent initial.1) :
      let after := (rows.foldl (fun (acc : State × List Effect) row =>
        let emitted := insertMessage acc.1 turn row
        (emitted.1, acc.2 ++ emitted.2)) initial).1
      NotificationLive after ∧ ReservationCoherent after := by
    induction rows generalizing initial with
    | nil => exact ⟨live, coherent⟩
    | cons row rest ih =>
      obtain ⟨ready, valid⟩ := inserted_operational initial.1 turn row live coherent
      exact ih _ ready valid
  unfold beforeTransportReplies
  obtain ⟨housedLive, housedCoherent⟩ := housekeeping_operational (reopen state turn).1 turn live coherent
  apply fold
  · split <;> exact housedLive.frame rfl rfl rfl rfl
  · split <;> exact ⟨housedCoherent.pendingFrozen, housedCoherent.activeFrozen, housedCoherent.exclusive⟩

private theorem beforeReplies_lineage (state : State) (turn : Turn) (safe : MessageLineage (reopen state turn).1) :
    MessageLineage (beforeTransportReplies state turn) := by
  unfold beforeTransportReplies
  apply foldl_insertMessage_lineage
  have ingested := ingest_messageLineage (serviceHousekeeping_messageLineage safe turn) turn
  split
  · exact ingested.reframe (.same rfl rfl rfl rfl rfl rfl rfl (fun _ installed => installed)
      rfl rfl rfl (Nat.le_refl _) rfl)
  · exact ingested

private theorem beforeReplies_live (state : State) (turn : Turn)
    (live : NotificationLive (reopen state turn).1) : NotificationLive (beforeTransportReplies state turn) := by
  have fold (rows : List Storage.MessageRow) (initial : State × List Effect)
      (valid : NotificationLive initial.1) :
      NotificationLive (rows.foldl (fun (acc : State × List Effect) row =>
        let emitted := insertMessage acc.1 turn row
        (emitted.1, acc.2 ++ emitted.2)) initial).1 := by
    induction rows generalizing initial with
    | nil => exact valid
    | cons row rows ih =>
      have inserted : NotificationLive (insertMessage initial.1 turn row).1 := by
        unfold insertMessage
        split <;> exact valid.frame rfl rfl rfl rfl
      exact ih _ inserted
  have housed : NotificationLive (serviceHousekeeping (reopen state turn).1 turn).1 := by
    unfold serviceHousekeeping
    repeat' first | exact live.frame rfl rfl rfl rfl | (dsimp only) | split
  unfold beforeTransportReplies
  apply fold
  split <;> exact housed.frame rfl rfl rfl rfl

@[spec_entry] theorem prepareTransport_notificationLive (state : State) (turn : Turn)
    (live : NotificationLive state) : NotificationLive (prepareTransport state turn).1 := by
  rw [prepareTransport_replyFold]
  exact replyFold_live turn state.pending.isNone turn.replies (beforeTransportReplies state turn, [])
    (beforeReplies_live state turn (reopen_active_live state turn live))

@[spec_entry] theorem activeTransport (projection : MessageProjection) (before : State) (turn : Turn)
    (admitted : Admissible before turn) (lineage : MessageLineage before) (coherent : ReservationCoherent before)
    (fresh : MessageFresh before) (database : projection.key.database = before.scenario.owner.database)
    (recipient : projection.key.recipient = before.scenario.recipient)
    (covered : RecipientCreationCovered projection.key.recipient projection.creationTimestamps before.queued)
    (incoming : RecipientCreationCovered projection.key.recipient projection.creationTimestamps turn.inserts)
    (live : NotificationLive before) :
    let transported := (prepareTransport before turn).1
    projection.Advance before transported ∧ MessageLineage transported ∧
      RecipientCreationCovered projection.key.recipient projection.creationTimestamps transported.queued ∧
      NotificationLive transported := by
  have entry : entryAdmissible before turn = true := (Bool.and_eq_true_iff.mp admitted).1
  have valid : turn.validReplySupply = true := by
    simp only [entryAdmissible, Bool.and_eq_true] at entry
    exact entry.1.1.1.2
  have reopened := reopen_active_advance projection before turn lineage coherent admitted database recipient
    (fun active installed => ⟨(live active installed).1, (live active installed).2.1⟩) covered
  have openedKey := Identity.reopen_key before turn entry
  have openedDatabase : projection.key.database = (reopen before turn).1.scenario.owner.database :=
    database.trans (congrArg RecipientKey.database openedKey).symm
  have openedRecipient : projection.key.recipient = (reopen before turn).1.scenario.recipient :=
    recipient.trans (congrArg RecipientKey.recipient openedKey).symm
  let initial := beforeTransportReplies before turn
  let allow := before.pending.isNone
  have initialSafe : MessageLineage initial := beforeReplies_lineage before turn (reopen_lineage before turn lineage fresh entry)
  obtain ⟨initialLive, initialCoherent⟩ := beforeReplies_operational before turn
    (reopen_active_live before turn live) (reopen_active_coherent before turn coherent)
  have initialCovered : RecipientCreationCovered projection.key.recipient projection.creationTimestamps initial.queued :=
    prepareTransport_beforeReplies_creationCoveredRecipient before turn covered incoming
  have replies := replyFold_projection projection turn allow (initial, []) initialSafe initialCoherent valid
    (fun processed reply remaining chronological currentSafe currentCoherent => by
      let current := (processed.foldl (replyFoldStep turn allow) (initial, [])).1
      have member : reply ∈ turn.replies := by
        rw [chronological]
        exact List.mem_append_right _ List.mem_cons_self
      have same : current.scenario = (reopen before turn).1.scenario := by
        exact (Identity.fold_scenario processed initial [] (fun s r => lateReply s turn r allow)
          (fun s r => Identity.lateReply_scenario s turn r allow)).trans (beforeReplies_scenario before turn)
      have currentDatabase := openedDatabase.trans (congrArg (fun scenario : Scenario => scenario.owner.database) same).symm
      have currentRecipient := openedRecipient.trans (congrArg Scenario.recipient same).symm
      exact activeLateReply projection current turn reply allow currentSafe currentCoherent
        (replyFold_live turn allow processed (initial, []) initialLive)
        currentDatabase currentRecipient valid member
        (replyFold_prefix_creationCoveredRecipient turn allow processed (initial, []) initialCovered))
  exact ⟨prepareTransport_advance projection before turn reopened openedDatabase replies,
    (prepareTransport_replyLineage before turn initialSafe initialCoherent valid).1,
    prepareTransport_creationCoveredRecipient before turn covered incoming, by
      rw [prepareTransport_replyFold]
      exact replyFold_live turn allow turn.replies (initial, []) initialLive⟩

end Runner
