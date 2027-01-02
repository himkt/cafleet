import Spec.Runner.Message.Opening

namespace Runner

namespace LocalJournal

variable {key : RecipientKey} {state : State} {turn : Turn}

theorem prepareTransport_local (safe : LocalJournal key state)
    (admitted : entryAdmissible state turn = true) :
    LocalJournal key (prepareTransport state turn).1 :=
  JournalTraversal.prepareTransport ofFields
    (reopen_local safe admitted) insertMessage_local lateReply_local

theorem prepareInbox_local (safe : LocalJournal key state) :
    LocalJournal key (prepareInbox state turn).state :=
  JournalTraversal.prepareInbox ofFields
    serviceClosing_local safe

theorem serviceMandatory_local {prepared : PreparedInbox} {pending : Accounting}
    (safe : LocalJournal key prepared.state) :
    LocalJournal key (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  apply ofFields JournalFields.ordinary
  exact append safe (applyAccounting_local safe)

theorem serviceInbox_local {prepared : PreparedInbox} (safe : LocalJournal key prepared.state) :
    LocalJournal key (serviceInbox prepared turn).1 :=
  JournalTraversal.serviceInbox ofFields servicePending_local serviceEnter_local
    (fun safe _ => advanceNotification_local safe) startNotification_local safe

theorem finishPrepared_local {before : State} {drainedAtDecision : Bool}
    (safe : LocalJournal key state) :
    LocalJournal key (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishProcessLoss_local safe
  split
  · have started : LocalJournal key (beginDirectorStatus state {turn with shutdown := true}).1 :=
      ofFields JournalFields.beginStatus safe
    apply crash <;> first | exact started | rfl
  · exact ofFields JournalFields.finishStatus safe

theorem service_local (safe : LocalJournal key state) (admitted : entryAdmissible state turn = true) :
    LocalJournal key (service state turn).1 := by
  have transported := prepareTransport_local safe admitted
  unfold service
  dsimp only
  split
  · exact finishProcessLoss_local transported
  split
  · exact shutdown_local (ofFields JournalFields.beginStatus transported)
  · apply finishPrepared_local
    have prepared := prepareInbox_local (turn := turn) transported
    split
    · exact serviceMandatory_local prepared
    · exact serviceInbox_local prepared

end LocalJournal

theorem Reachable.message_keys_local (history : Reachable turns effects state) :
    ∀ entry ∈ state.messages, (⟨entry.owner.database, entry.recipient⟩ : RecipientKey) = state.recipientKey := by
  have localJournal {turns effects state} (trace : Reachable turns effects state) :
      LocalJournal state.recipientKey state := by
    induction trace with
    | initial created =>
      obtain ⟨_, _, rfl⟩ := create_eq created
      exact ⟨rfl, by simp⟩
    | extend previous advanced ih =>
      have key := step_recipientKey advanced
      unfold step evaluate at advanced
      split at advanced
      · rename_i valid
        have safe := LocalJournal.service_local ih (Bool.and_eq_true_iff.mp valid).1
        rw [Except.ok.inj advanced] at safe
        rwa [key]
      · contradiction
  exact (localJournal history).entries

attribute [spec_entry] Reachable.message_keys_local

#print axioms Reachable.message_keys_local

end Runner
