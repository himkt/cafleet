import Spec.Runner.Message.Dispatch
import Spec.Runner.Message.JournalTraversal
import Spec.Runner.Message.NotificationClearing

namespace Runner

def State.recipientKey (state : State) : RecipientKey :=
  ⟨state.scenario.owner.database, state.scenario.recipient⟩

namespace Identity

theorem journal_scenario (before after : State) (turn : Turn) (action : MessageAction)
    (rows : MessageRows before.queued action after.queued) :
    (journal before after turn action rows).scenario = after.scenario := rfl

theorem accounting_scenario (state : State) (pending : Accounting) (reply : Response) :
    (applyAccounting state pending reply).1.scenario = state.scenario :=
  (applyAccounting_result state pending reply).2.2.1

private theorem ofFields {before after : State} {scenario : Scenario}
    (fields : journalFields before = journalFields after) (same : before.scenario = scenario) :
    after.scenario = scenario :=
  (congrArg JournalFields.scenario fields.symm).trans same

theorem serviceOrdinary_scenario (state : State) (turn : Turn) (editor : Editor.Inspection) (blocked : Bool) :
    (serviceOrdinary state turn editor blocked).1.scenario = state.scenario := by
  exact ofFields JournalFields.ordinary rfl

theorem serviceHousekeeping_scenario (state : State) (turn : Turn) :
    (serviceHousekeeping state turn).1.scenario = state.scenario := by
  exact ofFields JournalFields.housekeeping rfl

theorem beginDirectorStatus_scenario (state : State) (turn : Turn) :
    (beginDirectorStatus state turn).1.scenario = state.scenario := by
  exact ofFields JournalFields.beginStatus rfl

theorem finishDirectorStatus_scenario (state : State) (current : State) (turn : Turn) (ready : Bool) :
    (finishDirectorStatus state current turn ready).1.scenario = current.scenario := by
  exact ofFields JournalFields.finishStatus rfl

theorem completeNotification_scenario (state : State) (turn : Turn) (active : Notification)
    (notificationDestination : MessageTarget) : (completeNotification state turn active notificationDestination).1.scenario = state.scenario := by
  unfold completeNotification
  dsimp only
  split
  · rw [journal_scenario, accounting_scenario]
    rfl
  · rfl

theorem stopNotification_scenario (state : State) (turn : Turn) (active : Notification)
    (unknown : Bool) : (stopNotification state turn active unknown).1.scenario = state.scenario :=
  (stop_notification_cleared state turn active unknown).1

theorem resolveNotificationWrite_scenario (state : State) (turn : Turn) (active : Notification) (id : RequestId) (write : WriteRequest) (result : WriteResult) :
    (resolveNotificationWrite state turn active id write result).1.scenario = state.scenario := by
  unfold resolveNotificationWrite
  repeat' first | rfl | rw [completeNotification_scenario] | rw [stopNotification_scenario] | (dsimp only) | split

theorem advanceNotification_scenario (state : State) (turn : Turn) (active : Notification) (echo : Bool) :
    (advanceNotification state turn active echo).1.scenario = state.scenario := by
  apply advanceNotification_preserves state turn active echo (fun next => next.scenario = state.scenario)
  · rfl
  · rfl
  · exact stopNotification_scenario _ _ _ _
  · intro stamped write preview _ _ _ evidence sent
    exact ⟨rfl, abandonOutstandingStep_scenario turn sent.state _,
      fun result => resolveNotificationWrite_scenario sent.state turn stamped sent.id write result⟩

theorem startLiteral_scenario (state : State) (turn : Turn) (frozen : FrozenNotification) (insertion : String) :
    (startLiteral state turn frozen insertion).1.scenario = state.scenario := by
  unfold startLiteral
  repeat' first | rfl | (rw [advanceNotification_scenario]) | (dsimp only) | split

theorem startNotification_scenario (state : State) (turn : Turn) (editor : Editor.Inspection) :
    (startNotification state turn editor).1.scenario = state.scenario := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | rfl | (rw [startLiteral_scenario]) | (dsimp only) | split

theorem resolveClosing_scenario (state : State) (turn : Turn) (closing : Closing) (id : RequestId) (write : WriteRequest) (result : WriteResult) :
    (resolveClosing state turn closing id write result).1.scenario = state.scenario := by
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | rfl | (dsimp only) | split

theorem serviceClosing_scenario (state : State) (turn : Turn) :
    (serviceClosing state turn).1.scenario = state.scenario := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | rfl | rw [abandonOutstandingStep_scenario] | (rw [resolveClosing_scenario]) | (dsimp only) | split

theorem servicePending_scenario (state : State) (turn : Turn) (due : Due) :
    (servicePending state turn due).1.scenario = state.scenario := by
  unfold servicePending
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | rfl | (dsimp only) | (rw [journal_scenario, accounting_scenario]; rfl) | split

theorem resolveEnter_scenario (state : State) (turn : Turn) (id : RequestId) (write : WriteRequest)
    (result : WriteResult) : (resolveEnter state turn id write result).scenario = state.scenario := by
  unfold resolveEnter
  rw [journal_scenario]
  dsimp only
  split <;> rfl

theorem serviceEnter_scenario (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    (serviceEnter state turn due editor).1.scenario = state.scenario := by
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | rfl | (dsimp only) | rw [abandonOutstandingStep_scenario] | rw [resolveEnter_scenario] | split

theorem lateReply_scenario (state : State) (turn : Turn) (reply : Reply) (allow : Bool) :
    (lateReply state turn reply allow).1.scenario = state.scenario := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | rfl | (dsimp only) | rw [abandonOutstandingStep_scenario] | rw [resolveEnter_scenario] |
    rw [resolveClosing_scenario] | rw [resolveNotificationWrite_scenario] | split
  all_goals
    rename_i written
    exact ofFields (JournalFields.human written) rfl

theorem abandon_scenario (state : State) (turn : Turn) :
    (abandonOutstanding state turn).scenario = state.scenario :=
  abandonOutstanding_scenario state turn

theorem shutdown_scenario (state : State) (turn : Turn) :
    (shutdown state turn).1.scenario = state.scenario := by
  unfold shutdown
  dsimp only
  split
  · rw [finishProcessLoss_scenario]
    exact abandon_scenario state turn
  · exact abandon_scenario state turn

theorem canReopen_key (state : State) (turn : Turn) (scenario : Scenario)
    (admitted : entryAdmissible state turn = true) (opened : turn.reopen = some scenario) :
    (⟨scenario.owner.database, scenario.recipient⟩ : RecipientKey) = state.recipientKey := by
  delta entryAdmissible at admitted
  simp only [opened] at admitted
  delta canReopen at admitted
  simp only [Bool.and_eq_true, beq_iff_eq] at admitted
  simp only [State.recipientKey, RecipientKey.mk.injEq]
  grind only

theorem reopen_key (state : State) (turn : Turn) (admitted : entryAdmissible state turn = true) :
    (reopen state turn).1.recipientKey = state.recipientKey := by
  delta reopen
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  cases opened : turn.reopen with
  | none => rfl
  | some scenario =>
    have same := canReopen_key state turn scenario admitted opened
    have previous : (abandonOutstanding state turn).recipientKey = state.recipientKey := by
      simp only [State.recipientKey, abandon_scenario]
    repeat' first | exact same | exact previous | rfl | (dsimp only) | split

theorem fold_scenario {α : Type} (rows : List α) (state : State) (effects : List Effect)
    (emit : State → α → State × List Effect)
    (same : ∀ s row, (emit s row).1.scenario = s.scenario) :
    (rows.foldl (fun acc row => ((emit acc.1 row).1, acc.2 ++ (emit acc.1 row).2))
      (state, effects)).1.scenario = state.scenario := by
  induction rows generalizing state effects with
  | nil => rfl
  | cons row rows ih => rw [List.foldl_cons, ih, same]

theorem transport_scenario (state : State) (turn : Turn) :
    (prepareTransport state turn).1.scenario = (reopen state turn).1.scenario := by
  unfold prepareTransport
  dsimp only
  split
  · rfl
  rw [fold_scenario _ _ _ (fun s r => lateReply s turn r state.pending.isNone)
    (fun s r => lateReply_scenario s turn r _)]
  rw [fold_scenario _ _ _ (fun s r => insertMessage s turn r)
    (fun s r => (insertMessage_journal s turn r).1)]
  split <;> exact serviceHousekeeping_scenario _ _

theorem prepared_scenario (state : State) (turn : Turn) :
    (prepareInbox state turn).state.scenario = state.scenario :=
  JournalTraversal.prepareInbox (P := fun s => s.scenario = state.scenario) ofFields
    (fun same => (serviceClosing_scenario _ _).trans same) rfl

theorem mandatory_scenario (prepared : PreparedInbox) (turn : Turn) (pending : Accounting) :
    (serviceMandatory prepared turn pending).1.scenario = prepared.state.scenario := by
  unfold serviceMandatory
  dsimp only
  rw [serviceOrdinary_scenario, journal_scenario, accounting_scenario]
  rfl

theorem inbox_scenario (prepared : PreparedInbox) (turn : Turn) :
    (serviceInbox prepared turn).1.scenario = prepared.state.scenario := by
  exact JournalTraversal.serviceInbox (P := fun s => s.scenario = prepared.state.scenario) ofFields
    (fun same => (servicePending_scenario _ _ _).trans same)
    (fun same => (serviceEnter_scenario _ _ _ _).trans same)
    (fun same _ => (advanceNotification_scenario _ _ _ _).trans same)
    (fun same => (startNotification_scenario _ _ _).trans same) rfl

theorem finish_scenario (before state : State) (turn : Turn) (ready : Bool) :
    (finishPrepared before state turn ready).1.scenario = state.scenario := by
  unfold finishPrepared
  split
  · exact finishProcessLoss_scenario _ _
  split
  · exact beginDirectorStatus_scenario _ _
  · exact finishDirectorStatus_scenario _ _ _ _

theorem service_scenario (state : State) (turn : Turn) :
    (service state turn).1.scenario = (reopen state turn).1.scenario := by
  unfold service
  dsimp only
  split
  · rw [finishProcessLoss_scenario, transport_scenario]
  split
  · rw [shutdown_scenario, beginDirectorStatus_scenario, transport_scenario]
  · rw [finish_scenario]
    split <;> simp only [mandatory_scenario, inbox_scenario, prepared_scenario, transport_scenario]

end Identity

theorem step_recipientKey {before after : State} {turn : Turn} {effects : List Effect}
    (transition : step before turn effects after) : after.recipientKey = before.recipientKey := by
  unfold step evaluate at transition
  split at transition
  · rename_i valid
    have same := Identity.service_scenario before turn
    rw [Except.ok.inj transition] at same
    have opened := Identity.reopen_key before turn (Bool.and_eq_true_iff.mp valid).1
    simpa only [State.recipientKey, ← same] using opened
  · contradiction

attribute [spec_entry] State.recipientKey step_recipientKey

#print axioms step_recipientKey

end Runner
