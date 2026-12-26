import Spec.Runner

namespace Runner

def State.recipientKey (state : State) : RecipientKey :=
  ⟨state.scenario.owner.database, state.scenario.recipient⟩

namespace Identity

theorem request_scenario (state : State) (turn : Turn) (operation : Request)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)) :
    (request state turn operation preview).state.scenario = state.scenario := rfl

theorem journal_scenario (before after : State) (turn : Turn) (action : MessageAction)
    (rows : MessageRows before.queued action after.queued) :
    (journal before after turn action rows).scenario = after.scenario := rfl

theorem accounting_scenario (state : State) (pending : Accounting) (reply : Response) :
    (applyAccounting state pending reply).1.scenario = state.scenario :=
  (applyAccounting_result state pending reply).2.2.1

theorem human_scenario {state next : State} {count : Nat}
    (written : humanWrite state count = .ok next) : next.scenario = state.scenario := by
  unfold humanWrite at written
  cases observed : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat <;> simp [observed] at written
  next => contradiction
  next outer =>
    change Except.ok _ = Except.ok next at written
    rw [← Except.ok.inj written]

theorem drainTransport_scenario (state : State) (turn : Turn) :
    (drainTransport state turn).1.scenario = state.scenario := by
  unfold drainTransport
  repeat' first | rfl | (dsimp only) | split

theorem serviceOrdinary_scenario (state : State) (turn : Turn) (editor : Editor.Inspection) (blocked : Bool) :
    (serviceOrdinary state turn editor blocked).1.scenario = state.scenario := by
  unfold serviceOrdinary
  repeat' first | rfl | (dsimp only) | split

theorem serviceHousekeeping_scenario (state : State) (turn : Turn) :
    (serviceHousekeeping state turn).1.scenario = state.scenario := by
  unfold serviceHousekeeping
  repeat' first | rfl | (dsimp only) | split

theorem beginDirectorStatus_scenario (state : State) (turn : Turn) :
    (beginDirectorStatus state turn).1.scenario = state.scenario := by
  unfold beginDirectorStatus
  repeat' first | rfl | (dsimp only) | split

theorem finishDirectorStatus_scenario (state : State) (current : State) (turn : Turn) (ready : Bool) :
    (finishDirectorStatus state current turn ready).1.scenario = current.scenario := by
  unfold finishDirectorStatus
  repeat' first | rfl | (dsimp only) | split

theorem completeNotification_scenario (state : State) (turn : Turn) (active : Notification)
    (part : MessagePart) : (completeNotification state turn active part).1.scenario = state.scenario := by
  unfold completeNotification
  dsimp only
  split
  · rw [journal_scenario, accounting_scenario]
    rfl
  · rfl

set_option maxHeartbeats 1600000 in
theorem stopNotification_scenario (state : State) (turn : Turn) (active : Notification)
    (unknown : Bool) : (stopNotification state turn active unknown).1.scenario = state.scenario := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases unowned : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left unowned]
    rfl
  rw [ite_eq_right unowned]
  by_cases retained : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
  rw [ite_eq_right retained]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    rfl
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (Request.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  by_cases lost : ((request state turn planned.1).response == .processLost) = true
  · dsimp only [planned, attempt] at lost
    erw [ite_eq_left lost]
    rfl
  dsimp only [planned, attempt] at lost
  erw [ite_eq_right lost]
  have finish (next : State) (effect : Effect) (recorded : List Effect)
      (stable : next.scenario = state.scenario) :
      (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({next with closing}, effect :: recorded)
        | .error cause => (journalCrash next {next with status := .completed 1} turn,
            effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1.scenario = state.scenario := by
    split <;> exact stable
  have occupied (next : State) (stable : next.scenario = state.scenario) :
      (if unknown || active.effective then
        match active.write.target with
        | .message part => {next with occupied := some {part}, enter := none}
        | _ => next
        else next).scenario = state.scenario := by
    split
    · cases active.write.target <;> exact stable
    · exact stable
  apply finish
  apply occupied
  rw [journal_scenario]
  repeat' first | rfl | split

theorem resolveNotificationWrite_scenario (state : State) (turn : Turn) (active : Notification) (id : RequestId) (write : WriteRequest) (result : WriteResult) :
    (resolveNotificationWrite state turn active id write result).1.scenario = state.scenario := by
  unfold resolveNotificationWrite
  repeat' first | rfl | rw [completeNotification_scenario] | rw [stopNotification_scenario] | (dsimp only) | split

theorem advanceNotification_scenario (state : State) (turn : Turn) (active : Notification) (echo : Bool) :
    (advanceNotification state turn active echo).1.scenario = state.scenario := by
  have selected (guard : Bool) (yes no : State × List Effect)
      (onTrue : yes.1.scenario = state.scenario) (onFalse : no.1.scenario = state.scenario) :
      (if guard then yes else no).1.scenario = state.scenario := by
    split <;> assumption
  unfold advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | rfl | rw [stopNotification_scenario] | rw [abandonOutstandingStep_scenario] |
    rw [resolveNotificationWrite_scenario] | apply selected | (dsimp only) | split

theorem startPart_scenario (state : State) (turn : Turn) (frozen : FrozenNotification) (insertion : String) :
    (startPart state turn frozen insertion).1.scenario = state.scenario := by
  unfold startPart
  repeat' first | rfl | (rw [advanceNotification_scenario]) | (dsimp only) | split

theorem startNotification_scenario (state : State) (turn : Turn) (editor : Editor.Inspection) :
    (startNotification state turn editor).1.scenario = state.scenario := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | rfl | (rw [startPart_scenario]) | (dsimp only) | split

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

theorem forwardHuman_scenario (state : State) (turn : Turn) :
    (forwardHuman state turn).1.scenario = state.scenario := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | rfl | (dsimp only) | split
  all_goals
    rename_i written
    have same := human_scenario written
    exact same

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
    have same := human_scenario written
    exact same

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

theorem occupied_scenario (state : State) (due : Due) (editor : Editor.Inspection) :
    (inspectOccupied state due editor).scenario = state.scenario := by
  unfold inspectOccupied
  repeat' first | rfl | split

theorem prepared_scenario (state : State) (turn : Turn) :
    (prepareInbox state turn).state.scenario = state.scenario := by
  have drained (s : State) : (drainInbox s turn).1.scenario = s.scenario := by
    unfold drainInbox
    split
    · rfl
    · exact drainTransport_scenario _ _
  have started (s : State) : (beginInboxStatus s turn).1.scenario = s.scenario := by
    unfold beginInboxStatus
    split
    · rfl
    · exact beginDirectorStatus_scenario _ _
  unfold prepareInbox
  dsimp only
  repeat' first
    | exact serviceClosing_scenario _ _
    | rw [occupied_scenario]
    | rw [started]
    | rw [drained]
    | rw [forwardHuman_scenario]
    | dsimp only
    | split

theorem mandatory_scenario (prepared : PreparedInbox) (turn : Turn) (pending : Accounting) :
    (serviceMandatory prepared turn pending).1.scenario = prepared.state.scenario := by
  unfold serviceMandatory
  dsimp only
  rw [serviceOrdinary_scenario, journal_scenario, accounting_scenario]
  rfl

theorem inbox_scenario (prepared : PreparedInbox) (turn : Turn) :
    (serviceInbox prepared turn).1.scenario = prepared.state.scenario := by
  unfold serviceInbox
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | rfl
    | rw [serviceOrdinary_scenario]
    | rw [servicePending_scenario]
    | rw [serviceEnter_scenario]
    | rw [advanceNotification_scenario]
    | rw [startNotification_scenario]
    | dsimp only
    | split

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

attribute [guide_entry] Runner.State.recipientKey
