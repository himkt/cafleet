import Spec.Runner.Coherence
import Spec.Runner.Message.Identity

namespace Runner

def passiveInsert (recipient : Int) (action : MessageAction) : Option Storage.MessageRow :=
  match action with
  | .insert row => if row.recipient = recipient then some row else none
  | _ => none

def passiveRows (recipient : Int) (messages : List MessageMicrostep) : List Storage.MessageRow :=
  messages.filterMap (fun entry => passiveInsert recipient entry.action)

inductive ValidInsertions (recipient : Int) : List Storage.MessageRow → Prop
  | empty : ValidInsertions recipient []
  | snoc {rows : List Storage.MessageRow} {row : Storage.MessageRow}
      (prior : ValidInsertions recipient rows)
      (own : row.recipient = recipient) (positive : 0 < row.id)
      (fresh : ∀ previous ∈ rows, previous.id ≠ row.id)
      (queued : row.status = "queued") (unused : row.previewReservedAt = none) :
      ValidInsertions recipient (rows ++ [row])

def JournalLocal (key : RecipientKey) (messages : List MessageMicrostep) : Prop :=
  ∀ entry ∈ messages, (⟨entry.owner.database, entry.recipient⟩ : RecipientKey) = key

structure PassiveFields (recipient : Int) (key : RecipientKey) (plan : Option FrozenNotification)
    (queue : List Storage.MessageRow) (messages : List MessageMicrostep) : Prop where
  active : key.recipient ≠ recipient
  frozen : ∀ f, plan = some f → f.reservation.recipient ≠ recipient
  rows : queue.filter (·.recipient == recipient) = passiveRows recipient messages
  valid : ValidInsertions recipient (passiveRows recipient messages)
  entries : JournalLocal key messages

abbrev Passive (recipient : Int) (state : State) :=
  PassiveFields recipient state.recipientKey state.frozen state.queued state.messages

namespace Passive

variable {recipient : Int} {state : State} {turn : Turn}

theorem pending_other (safe : Passive recipient state) (p : Accounting) (found : state.pending = some p) :
    p.reservation.recipient ≠ recipient := by
  obtain ⟨f, present, same⟩ := state.reservation_coherent.pendingFrozen p found
  rw [← same]
  exact safe.frozen f present

theorem notification_other (safe : Passive recipient state) (n : Notification) (found : state.notification = some n) :
    n.reservation.recipient ≠ recipient := by
  obtain ⟨f, present, same⟩ := state.reservation_coherent.activeFrozen n found
  rw [← same]
  exact safe.frozen f present

theorem unreserved_passive (safe : Passive recipient state) (closing : Option Closing) :
    Passive recipient { state with delivery := .unreserved closing } :=
  ⟨safe.active, by simp [State.frozen, DeliveryState.frozen], safe.rows, safe.valid, safe.entries⟩

theorem journal_local {before after : State} {action : MessageAction}
    {rows : MessageRows before.queued action after.queued}
    (prior : JournalLocal after.recipientKey after.messages) (key : after.recipientKey = before.recipientKey) :
    JournalLocal after.recipientKey (journal before after turn action rows).messages := by
  intro entry member
  simp only [journal, List.mem_append, List.mem_singleton] at member
  rcases member with old | rfl
  · exact prior _ old
  · exact key.symm

theorem journal_passive {before after : State} {action : MessageAction}
    {rows : MessageRows before.queued action after.queued}
    (safe : Passive recipient after) (other : passiveInsert recipient action = none)
    (key : after.recipientKey = before.recipientKey) :
    Passive recipient (journal before after turn action rows) := by
  refine ⟨safe.active, safe.frozen, ?_, ?_, journal_local safe.entries key⟩
  all_goals simp only [journal, passiveRows, List.filterMap_append, List.filterMap_cons,
    messageMicrostep, other, List.filterMap_nil, List.append_nil]
  · exact safe.rows
  · exact safe.valid

theorem crash_passive {before after : State} {same : after.queued = before.queued}
    (safe : Passive recipient after) (key : after.recipientKey = before.recipientKey) :
    Passive recipient (journalCrash before after turn same) :=
  journal_passive safe rfl key

theorem created_passive (created : create scenario = .ok state)
    (different : state.scenario.recipient ≠ recipient) : Passive recipient state := by
  obtain ⟨_, _, rfl⟩ := create_eq created
  exact ⟨different, by simp [State.frozen, DeliveryState.frozen], rfl, .empty, by simp [JournalLocal]⟩

theorem insertMessage_passive (safe : Passive recipient state) :
    Passive recipient (insertMessage state turn row).1 := by
  let next := (insertMessage state turn row).1
  have frame : next.recipientKey = state.recipientKey ∧ next.frozen = state.frozen ∧
      JournalLocal state.recipientKey next.messages := by
    unfold next insertMessage
    split
    · exact ⟨rfl, rfl, safe.entries⟩
    · exact ⟨rfl, rfl, journal_local safe.entries rfl⟩
  obtain ⟨_, _, _, branches⟩ := insertMessage_journal state turn row
  unfold Passive
  rw [frame.1, frame.2.1]
  refine ⟨safe.active, safe.frozen, ?_, ?_, frame.2.2⟩
  · rcases branches with ⟨messages, rows⟩ | ⟨entry, messages, action, _, _, _, rows, _⟩
    · rw [messages, rows]
      exact safe.rows
    rw [messages, rows]
    by_cases own : row.recipient = recipient <;>
      simp [action, passiveRows, passiveInsert, own, List.filter_append, safe.rows]
  · rcases branches with ⟨messages, _⟩ | ⟨entry, messages, action, _, _, _, _, positive, queued, unused, fresh⟩
    · rw [messages]
      exact safe.valid
    rw [messages]
    by_cases own : row.recipient = recipient
    · have freshHere : ∀ previous ∈ passiveRows recipient state.messages, previous.id ≠ row.id := by
        rw [← safe.rows]
        exact fun previous kept => fresh previous (List.mem_filter.mp kept).1
      simpa [passiveRows, action, passiveInsert, own] using
        (ValidInsertions.snoc safe.valid own positive freshHere queued unused)
    · simpa [passiveRows, action, passiveInsert, own] using safe.valid

theorem ofFields {after : State} (same : journalFields state = journalFields after)
    (safe : Passive recipient state) : Passive recipient after :=
  Eq.mp (congrArg (fun fields => PassiveFields recipient
    ⟨fields.scenario.owner.database, fields.scenario.recipient⟩ fields.frozen fields.queued fields.messages) same) safe

theorem accounting_key (state : State) (pending : Accounting) (reply : Response) :
    (applyAccounting state pending reply).1.recipientKey = state.recipientKey := by
  simp only [State.recipientKey, Identity.accounting_scenario]

theorem human_passive (safe : Passive recipient state)
    (changed : humanWrite state count = .ok next) : Passive recipient next :=
  ofFields (JournalFields.human changed) safe

theorem applyAccounting_passive (safe : Passive recipient state)
    (different : pending.reservation.recipient ≠ recipient) :
    Passive recipient (applyAccounting state pending reply).1 := by
  have rows := applyAccounting_result state pending reply
  have filtered :
      (applyAccounting state pending reply).1.queued.filter (·.recipient == recipient) =
        passiveRows recipient (applyAccounting state pending reply).1.messages := by
    rw [rows.1, ← safe.rows]
    rcases rows.2.2.2 with same | ⟨_, committed⟩
    · rw [same]
    · exact Queue.complete_preserves_other _ _ (state.queueSnapshot _) different committed
  refine ⟨?_, ?_, filtered, ?_, ?_⟩
  · rw [accounting_key]
    exact safe.active
  · unfold applyAccounting
    repeat' first | exact safe.frozen | (solve | simp [fence, State.frozen, DeliveryState.frozen]) | split
  · rw [rows.1]
    exact safe.valid
  · rw [accounting_key, rows.1]
    exact safe.entries

theorem servicePending_passive (safe : Passive recipient state) :
    Passive recipient (servicePending state turn due).1 := by
  unfold servicePending
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i pending found
    split
    · apply journal_passive
      · exact unreserved_passive safe state.closing
      · rfl
      · rfl
    split
    · apply journal_passive
      · apply applyAccounting_passive _ (pending_other safe _ found)
        exact safe
      · rfl
      · exact accounting_key _ _ _
    · exact safe
  · exact safe

theorem completeNotification_passive (safe : Passive recipient state)
    (different : active.reservation.recipient ≠ recipient) :
    Passive recipient (completeNotification state turn active notificationDestination).1 := by
  have installed (enter : Option EnterAuthority) :
      Passive recipient (journal state { state with
        delivery := .accounting ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩ active.plan
        occupied := some { target := notificationDestination }
        enter }
        turn (.complete ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩)) := by
    apply journal_passive
    · refine ⟨safe.active, ?_, safe.rows, safe.valid, safe.entries⟩
      intro f member
      cases member
      exact different
    · rfl
    · rfl
  unfold completeNotification
  dsimp only
  split
  · apply journal_passive
    · apply applyAccounting_passive
      · exact installed _
      · exact different
    · rfl
    · exact accounting_key _ _ _
  · exact installed _

theorem resolveClosing_passive (safe : Passive recipient state) :
    Passive recipient (resolveClosing state turn closing requestId write result).1 := by
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have logged : Passive recipient (journal state (recordWrite state requestId write result).1 turn
      (.write (recordWrite state requestId write result).2)) := by
    apply journal_passive <;> first | exact safe | rfl
  split <;>
    first | exact unreserved_passive logged _ | (apply crash_passive <;> first | exact unreserved_passive logged none | rfl)

theorem abandonOutstandingStep_passive {entry : RequestId × Request}
    (safe : Passive recipient state) : Passive recipient (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  unfold abandonOutstandingStep
  dsimp only
  split
  · rename_i write
    cases write.target <;> try exact safe
    refine journal_passive ⟨safe.active, ?_, safe.rows, safe.valid, safe.entries⟩ rfl rfl
    change ∀ f, (state.delivery.abandon write).frozen = some f → _
    rw [DeliveryState.abandon_frozen]
    exact safe.frozen
  · exact safe

theorem serviceClosing_passive (safe : Passive recipient state) :
    Passive recipient (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (apply crash_passive <;> first | exact unreserved_passive safe none | rfl)
    | (apply abandonOutstandingStep_passive; exact safe)
    | apply resolveClosing_passive
    | split

theorem resolveEnter_passive (safe : Passive recipient state) :
    Passive recipient (resolveEnter state turn requestId write result) := by
  unfold resolveEnter
  apply journal_passive
  · dsimp only
    split <;> exact safe
  · rfl
  · dsimp only
    split <;> rfl

theorem serviceEnter_passive (safe : Passive recipient state) :
    Passive recipient (serviceEnter state turn due editor).1 := by
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact safe | (apply resolveEnter_passive; exact safe) | split


end Passive

attribute [spec_entry] ValidInsertions passiveInsert passiveRows PassiveFields Passive Passive.applyAccounting_passive
  Passive.completeNotification_passive Passive.insertMessage_passive

end Runner
