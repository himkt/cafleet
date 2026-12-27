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
      (queued : row.status = "queued") (unused : row.previewTotal = 0) :
      ValidInsertions recipient (rows ++ [row])

structure PassiveFields (recipient activeRecipient : Int)
    (account : Option Accounting) (writing : Option Notification) (plan : Option FrozenNotification)
    (queue : List Storage.MessageRow) (messages : List MessageMicrostep) : Prop where
  active : activeRecipient ≠ recipient
  pending : ∀ p, account = some p → p.reservation.recipient ≠ recipient
  notification : ∀ n, writing = some n → n.reservation.recipient ≠ recipient
  frozen : ∀ f, plan = some f → f.reservation.recipient ≠ recipient
  rows : queue.filter (·.recipient == recipient) = passiveRows recipient messages
  valid : ValidInsertions recipient (passiveRows recipient messages)

abbrev Passive (recipient : Int) (state : State) :=
  PassiveFields recipient state.scenario.recipient state.pending state.notification state.frozen
    state.queued state.messages

namespace Passive

variable {recipient : Int} {state : State} {turn : Turn}

theorem journal_passive {before after : State} {action : MessageAction}
    {rows : MessageRows before.queued action after.queued}
    (safe : Passive recipient after) (other : passiveInsert recipient action = none) :
    Passive recipient (journal before after turn action rows) := by
  refine ⟨safe.active, safe.pending, safe.notification, safe.frozen, ?_, ?_⟩
  all_goals simp only [journal, passiveRows, List.filterMap_append, List.filterMap_cons,
    messageMicrostep, other, List.filterMap_nil, List.append_nil]
  · exact safe.rows
  · exact safe.valid

theorem crash_passive {before after : State} {same : after.queued = before.queued}
    (safe : Passive recipient after) : Passive recipient (journalCrash before after turn same) :=
  journal_passive safe rfl

theorem created_passive (created : create scenario = .ok state)
    (different : state.scenario.recipient ≠ recipient) : Passive recipient state := by
  by_cases invalid : scenario.recipient ≤ 0
  · simp [create, invalid] at created
    contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause => simp [create, invalid, terminal] at created; contradiction
  | ok frame =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause => simp [create, invalid, terminal, outer] at created; contradiction
    | ok initial =>
      simp [create, invalid, terminal, outer] at created
      cases created
      exact ⟨different, by simp, by simp, by simp, rfl, .empty⟩

theorem insertMessage_passive (safe : Passive recipient state) :
    Passive recipient (insertMessage state turn row).1 := by
  have projection : (insertMessage state turn row).1.pending = state.pending ∧
      (insertMessage state turn row).1.notification = state.notification ∧
      (insertMessage state turn row).1.frozen = state.frozen := by
    unfold insertMessage
    split <;> exact ⟨rfl, rfl, rfl⟩
  obtain ⟨scenario, _, _, branches⟩ := insertMessage_journal state turn row
  unfold Passive
  rw [scenario, projection.1, projection.2.1, projection.2.2]
  rcases branches with ⟨messages, rows⟩ | ⟨entry, messages, action, _, _, _, rows, positive, queued, unused, fresh⟩
  · rw [messages, rows]
    exact safe
  rw [messages, rows]
  refine ⟨safe.active, safe.pending, safe.notification, safe.frozen, ?_, ?_⟩
  · by_cases own : row.recipient = recipient <;>
      simp [action, passiveRows, passiveInsert, own, List.filter_append, safe.rows]
  · by_cases own : row.recipient = recipient
    · have freshHere : ∀ previous ∈ passiveRows recipient state.messages, previous.id ≠ row.id := by
        rw [← safe.rows]
        exact fun previous kept => fresh previous (List.mem_filter.mp kept).1
      simpa [passiveRows, action, passiveInsert, own] using
        (ValidInsertions.snoc safe.valid own positive freshHere queued unused)
    · simpa [passiveRows, action, passiveInsert, own] using safe.valid


theorem human_passive (safe : Passive recipient state)
    (changed : humanWrite state count = .ok next) : Passive recipient next := by
  cases observed : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, observed, Bind.bind, Except.bind] at changed
  | ok view =>
    simp only [humanWrite, observed, Bind.bind, Except.bind, Pure.pure, Except.pure] at changed
    cases changed
    exact safe

theorem forwardHuman_passive (safe : Passive recipient state) :
    Passive recipient (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad, recordWrite]
  repeat' first
    | exact safe
    | (apply human_passive _ (by assumption); exact safe)
    | split

theorem serviceHousekeeping_passive (safe : Passive recipient state) :
    Passive recipient (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact safe | dsimp only | split

theorem inspectOccupied_passive (safe : Passive recipient state) :
    Passive recipient (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | exact safe | dsimp only | split

theorem drainTransport_passive (safe : Passive recipient state) :
    Passive recipient (drainTransport state turn).1 := by
  unfold drainTransport
  repeat' first | exact safe | dsimp only | split

theorem beginDirectorStatus_passive (safe : Passive recipient state) :
    Passive recipient (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  repeat' first | exact safe | dsimp only | split

theorem finishDirectorStatus_passive (safe : Passive recipient state) :
    Passive recipient (finishDirectorStatus before state turn ready).1 := by
  unfold finishDirectorStatus
  repeat' first | exact safe | dsimp only | split

theorem serviceOrdinary_passive (safe : Passive recipient state) :
    Passive recipient (serviceOrdinary state turn editor owns).1 := by
  unfold serviceOrdinary
  repeat' first | exact safe | dsimp only | split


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
  refine ⟨?_, ?_, ?_, ?_, filtered, ?_⟩
  · rw [rows.2.2.1]
    exact safe.active
  · unfold applyAccounting
    repeat' first | exact safe.pending | (intro p h; contradiction) | split
  · unfold applyAccounting
    repeat' first | exact safe.notification | (intro n h; contradiction) | split
  · intro f member
    unfold applyAccounting at member
    repeat' first | exact safe.frozen f member | contradiction | split at member
    all_goals
      simp only [Option.bind_eq_some_iff] at member
      obtain ⟨prior, present, kept⟩ := member
      split at kept
      · cases kept
        exact safe.frozen prior present
      · contradiction

  · rw [rows.1]
    exact safe.valid

theorem servicePending_passive (safe : Passive recipient state) :
    Passive recipient (servicePending state turn due).1 := by
  unfold servicePending
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i pending found
    split
    · apply journal_passive
      · exact ⟨safe.active, by simp [fence], by simp [fence], by simp [fence], safe.rows, safe.valid⟩
      · rfl
    split
    · apply journal_passive
      · apply applyAccounting_passive _ (safe.pending _ found)
        exact safe
      · rfl
    · exact safe
  · exact safe

theorem completeNotification_passive (safe : Passive recipient state)
    (different : active.reservation.recipient ≠ recipient) :
    Passive recipient (completeNotification state turn active part).1 := by
  have installed (enter : Option EnterAuthority) :
      Passive recipient (journal state { state with
        pending := some ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
        notification := none
        occupied := some { part }
        enter }
        turn (.complete ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩)) := by
    apply journal_passive
    · refine ⟨safe.active, ?_, by simp, safe.frozen, safe.rows, safe.valid⟩
      intro p member
      cases member
      exact different
    · rfl
  unfold completeNotification
  dsimp only
  split
  · apply journal_passive
    · apply applyAccounting_passive
      · exact installed _
      · exact different
    · rfl
  · exact installed _

theorem resolveClosing_passive (safe : Passive recipient state) :
    Passive recipient (resolveClosing state turn closing requestId write result).1 := by
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have logged : Passive recipient (journal state (recordWrite state requestId write result).1 turn
      (.write (recordWrite state requestId write result).2)) := by
    apply journal_passive <;> first | exact safe | rfl
  split <;> first | exact logged | (apply crash_passive <;> first | exact logged | rfl)

theorem abandonOutstandingStep_passive {entry : RequestId × Request}
    (safe : Passive recipient state) : Passive recipient (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try exact safe
  next write =>
    cases target : write.target <;>
      try simpa only [abandonOutstandingStep, target, recordWrite] using safe
    simp only [abandonOutstandingStep, target, recordWrite]
    apply journal_passive _ rfl
    refine ⟨safe.active, safe.pending, ?_, safe.frozen, safe.rows, safe.valid⟩
    intro n present
    obtain ⟨prior, saved, equal⟩ := Option.map_eq_some_iff.mp present
    have compatible := safe.notification prior saved
    split at equal <;> cases equal <;> exact compatible

theorem serviceClosing_passive (safe : Passive recipient state) :
    Passive recipient (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (apply crash_passive <;> first | exact safe | rfl)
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

theorem serviceEnter_passive (safe : Passive recipient state) :
    Passive recipient (serviceEnter state turn due editor).1 := by
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact safe | (apply resolveEnter_passive; exact safe) | split


end Passive

attribute [spec_entry] ValidInsertions passiveInsert passiveRows PassiveFields Passive Passive.applyAccounting_passive
  Passive.completeNotification_passive Passive.insertMessage_passive

end Runner
