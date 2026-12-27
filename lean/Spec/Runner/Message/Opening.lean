import Spec.Runner.Message.Owners

namespace Runner.LocalJournal

variable {key : RecipientKey} {state : State} {turn : Turn}

theorem insertMessage_local {row : Storage.MessageRow} (safe : LocalJournal key state) :
    LocalJournal key (insertMessage state turn row).1 := by
  unfold insertMessage
  split
  · exact safe
  · exact append safe safe

theorem lateReply_local {reply : Reply} {allowLiteralCompletion : Bool}
    (safe : LocalJournal key state) : LocalJournal key (lateReply state turn reply allowLiteralCompletion).1 := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (apply abandon_step_local; exact safe)
    | exact resolveNotificationWrite_local safe
    | exact resolveClosing_local safe
    | exact resolveEnter_local safe
    | dsimp only
    | split
  all_goals
    rename_i changed
    apply human_local (changed := changed)
    exact safe

theorem abandonOutstanding_local (safe : LocalJournal key state) :
    LocalJournal key (abandonOutstanding state turn) := by
  unfold abandonOutstanding
  apply List.foldlRecOn (motive := LocalJournal key)
  · exact safe
  · intro _ preserved _ _
    exact abandon_step_local preserved

theorem finishProcessLoss_local (safe : LocalJournal key state) :
    LocalJournal key (finishProcessLoss state turn) := by
  have observed := abandonOutstanding_local (turn := turn) safe
  unfold finishProcessLoss
  exact crash observed observed

theorem shutdown_local (safe : LocalJournal key state) :
    LocalJournal key (shutdown state turn).1 := by
  have base := abandonOutstanding_local (turn := turn) safe
  unfold shutdown
  dsimp only
  split
  · exact finishProcessLoss_local base
  · split <;> exact append base base

private theorem appendPreservingHistory {before after : State} {action : MessageAction}
    {rows : MessageRows before.queued action after.queued}
    (source : LocalJournal key before)
    (current : (⟨after.scenario.owner.database, after.scenario.recipient⟩ : RecipientKey) = key)
    (history : after.messages = before.messages) :
    LocalJournal key (journal before after turn action rows) :=
  append source ⟨current, history.symm ▸ source.entries⟩

theorem reopen_local (safe : LocalJournal key state) (admitted : entryAdmissible state turn = true) :
    LocalJournal key (reopen state turn).1 := by
  cases opened : turn.reopen with
  | none =>
    unfold reopen
    simpa only [opened, Id.run, Pure.pure] using safe
  | some scenario =>
    have current := (Identity.canReopen_key state turn scenario admitted opened).trans safe.current
    have base := abandonOutstanding_local (turn := turn) safe
    unfold reopen
    simp only [opened, Id.run, Pure.pure]
    split
    · split
      · exact ⟨current, safe.entries⟩
      · split
        · split
          · exact base
          · refine appendPreservingHistory ?_ current rfl
            exact append base base
        · exact appendPreservingHistory base current rfl
    · split
      · refine appendPreservingHistory ?_ current rfl
        exact append base base
      · exact safe
      · exact safe

attribute [spec_entry] reopen_local

end Runner.LocalJournal
