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
    | (apply resolveNotificationWrite_passive; exact safe; exact notification_other safe _ (by assumption))
    | exact resolveClosing_passive safe
    | exact resolveEnter_passive safe
    | (apply abandonOutstandingStep_passive; exact safe)
    | dsimp only
    | split
  all_goals
    rename_i changed
    apply human_passive (changed := changed)
    exact safe

theorem prepareTransport_passive (safe : Passive recipient state)
    (admitted : entryAdmissible state turn = true) :
    Passive recipient (prepareTransport state turn).1 :=
  JournalTraversal.prepareTransport ofFields
    (reopen_passive safe admitted) insertMessage_passive lateReply_passive

theorem prepareInbox_passive (safe : Passive recipient state) :
    Passive recipient (prepareInbox state turn).state :=
  JournalTraversal.prepareInbox ofFields
    serviceClosing_passive safe

theorem serviceMandatory_passive {prepared : PreparedInbox} {pending : Accounting}
    (safe : Passive recipient prepared.state) (different : pending.reservation.recipient ≠ recipient) :
    Passive recipient (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  apply ofFields JournalFields.ordinary
  refine journal_passive ?_ rfl (accounting_key _ _ _)
  exact applyAccounting_passive safe different

theorem serviceInbox_passive {prepared : PreparedInbox} (safe : Passive recipient prepared.state) :
    Passive recipient (serviceInbox prepared turn).1 :=
  JournalTraversal.serviceInbox ofFields servicePending_passive serviceEnter_passive
    (fun safe found => advanceNotification_passive safe (notification_other safe _ found)) startNotification_passive safe

theorem finishPrepared_passive {before : State} {drainedAtDecision : Bool}
    (safe : Passive recipient state) :
    Passive recipient (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishProcessLoss_passive safe
  split
  · have started : Passive recipient (beginDirectorStatus state {turn with shutdown := true}).1 :=
      ofFields JournalFields.beginStatus safe
    apply crash_passive <;> first | exact started | rfl
  · exact ofFields JournalFields.finishStatus safe

private theorem accountingRequest_pending {due : Due} {pending : Accounting} {wait : Nat}
    (chosen : accountingRequest state turn due = some (.account pending wait)) :
    state.pending = some pending := by
  cases waiting : state.pending with
  | none => simp [accountingRequest, waiting] at chosen
  | some _ =>
    simp only [accountingRequest, waiting, Bind.bind, Option.bind] at chosen
    split at chosen
    · cases chosen; rfl
    · contradiction

theorem service_passive (safe : Passive recipient state) (admitted : entryAdmissible state turn = true) :
    Passive recipient (service state turn).1 := by
  have transported := prepareTransport_passive safe admitted
  unfold service
  dsimp only
  split
  · exact finishProcessLoss_passive transported
  split
  · exact shutdown_passive (ofFields JournalFields.beginStatus transported)
  · apply finishPrepared_passive
    have prepared := prepareInbox_passive (turn := turn) transported
    by_cases dead : (prepareInbox (prepareTransport state turn).1 turn).state.processLost = true
    · rw [ite_eq_left dead]
      exact serviceInbox_passive prepared
    rw [ite_eq_right dead]
    split
    · apply serviceMandatory_passive prepared
      apply pending_other safe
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

theorem Reachable.message_keys_local (history : Reachable turns effects state) :
    ∀ entry ∈ state.messages, (⟨entry.owner.database, entry.recipient⟩ : RecipientKey) = state.recipientKey :=
  (history.passive (recipient := state.scenario.recipient + 1) (by omega)).entries

attribute [spec_entry] Reachable.passive Reachable.message_keys_local

#print axioms Reachable.passive

end Runner
