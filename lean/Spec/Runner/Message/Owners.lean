import Spec.Runner.Message.Identity

namespace Runner

structure JournalFields where
  scenario : Scenario
  pending : Option Accounting
  notification : Option Notification
  frozen : Option FrozenNotification
  queued : List Storage.MessageRow
  messages : List MessageMicrostep

def journalFields (s : State) : JournalFields :=
  ⟨s.scenario, s.pending, s.notification, s.frozen, s.queued, s.messages⟩

namespace JournalFields

variable {state : State} {turn : Turn}

theorem human (changed : humanWrite state count = .ok next) :
    journalFields state = journalFields next := by
  cases observed : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, observed, Bind.bind, Except.bind] at changed
  | ok view =>
    simp only [humanWrite, observed, Bind.bind, Except.bind, Pure.pure, Except.pure] at changed
    cases changed
    rfl

theorem forward : journalFields state = journalFields (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad, recordWrite]
  repeat' first | rfl | split
  rename_i changed
  have unchanged := human changed
  exact unchanged

theorem housekeeping : journalFields state = journalFields (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | rfl | dsimp only | split

theorem occupied : journalFields state = journalFields (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | rfl | dsimp only | split

theorem drain : journalFields state = journalFields (drainTransport state turn).1 := by
  unfold drainTransport
  repeat' first | rfl | dsimp only | split

theorem beginStatus : journalFields state = journalFields (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  repeat' first | rfl | dsimp only | split

theorem finishStatus : journalFields state = journalFields (finishDirectorStatus before state turn ready).1 := by
  unfold finishDirectorStatus
  repeat' first | rfl | dsimp only | split

theorem ordinary : journalFields state = journalFields (serviceOrdinary state turn editor owns).1 := by
  unfold serviceOrdinary
  repeat' first | rfl | dsimp only | split

end JournalFields

structure LocalEntries (key : RecipientKey) (scenario : Scenario) (messages : List MessageMicrostep) : Prop where
  current : (⟨scenario.owner.database, scenario.recipient⟩ : RecipientKey) = key
  entries : ∀ entry ∈ messages, (⟨entry.owner.database, entry.recipient⟩ : RecipientKey) = key

abbrev LocalJournal (key : RecipientKey) (state : State) : Prop :=
  LocalEntries key state.scenario state.messages

namespace LocalJournal

variable {state : State} {key : RecipientKey} {turn : Turn}

theorem append {before after : State} {action : MessageAction}
    {rows : MessageRows before.queued action after.queued}
    (source : LocalJournal key before) (target : LocalJournal key after) :
    LocalJournal key (journal before after turn action rows) := by
  refine ⟨target.current, ?_⟩
  intro entry member
  simp only [journal, List.mem_append, List.mem_singleton] at member
  rcases member with prior | rfl
  · exact target.entries _ prior
  · exact source.current

theorem crash {before after : State} {same : after.queued = before.queued}
    (source : LocalJournal key before) (target : LocalJournal key after) :
    LocalJournal key (journalCrash before after turn same) :=
  append source target

theorem ofFields {after : State} (same : journalFields state = journalFields after)
    (safe : LocalJournal key state) : LocalJournal key after :=
  Eq.mp (congrArg (fun fields => LocalEntries key fields.scenario fields.messages) same) safe

theorem human_local (safe : LocalJournal key state)
    (changed : humanWrite state count = .ok next) : LocalJournal key next :=
  ofFields (JournalFields.human changed) safe

theorem applyAccounting_local (safe : LocalJournal key state) :
    LocalJournal key (applyAccounting state pending reply).1 := by
  unfold applyAccounting
  repeat' first | exact safe | dsimp only | split

theorem servicePending_local (safe : LocalJournal key state) :
    LocalJournal key (servicePending state turn due).1 := by
  unfold servicePending
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (apply append <;> first | exact safe | (apply applyAccounting_local; exact safe))
    | split

theorem request_local {operation : Request}
    {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (safe : LocalJournal key state) : LocalJournal key (request state turn operation preview).state := safe

theorem abandon_step_local {entry : RequestId × Request} (safe : LocalJournal key state) :
    LocalJournal key (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try exact safe
  next write =>
    cases target : write.target <;> simp only [abandonOutstandingStep, target]
    all_goals first | exact safe | (apply append <;> exact safe)

theorem completeNotification_local (safe : LocalJournal key state) :
    LocalJournal key (completeNotification state turn active part).1 := by
  unfold completeNotification
  dsimp only
  split
  · apply append
    · apply request_local
      apply append <;> exact safe
    · apply applyAccounting_local
      apply request_local
      apply append <;> exact safe
  · exact append safe safe

set_option maxHeartbeats 1600000 in
theorem stopNotification_local (safe : LocalJournal key state) :
    LocalJournal key (stopNotification state turn active ambiguous).1 := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases unowned : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left unowned]
    exact append safe safe
  rw [ite_eq_right unowned]
  by_cases retained : (!(ambiguous || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
    exact safe
  rw [ite_eq_right retained]
  by_cases missing : ((ambiguous || active.effective) &&
      (if ambiguous || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact append safe safe
  rw [ite_eq_right missing]
  let attempt := if ambiguous || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (Request.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  by_cases lost : ((request state turn planned.1).response == .processLost) = true
  · dsimp only [planned, attempt] at lost
    erw [ite_eq_left lost]
    apply append <;> exact safe
  dsimp only [planned, attempt] at lost
  erw [ite_eq_right lost]
  have finish (next : State) (effect : Effect) (recorded : List Effect)
      (stable : LocalJournal key next) :
      LocalJournal key (match closeInterrupted active.write turn.now ambiguous with
        | .ok closing => ({next with closing}, effect :: recorded)
        | .error cause => (journalCrash next {next with status := .completed 1} turn,
            effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · exact stable
    · apply crash <;> first | exact stable | rfl
  have occupied (next : State) (stable : LocalJournal key next) :
      LocalJournal key (if ambiguous || active.effective then
        match active.write.target with
        | .message part => {next with occupied := some {part}, enter := none}
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact stable
    · exact stable
  apply finish
  apply occupied
  apply append
  · exact safe
  repeat' first | exact safe | split

theorem resolveNotificationWrite_local (safe : LocalJournal key state) :
    LocalJournal key (resolveNotificationWrite state turn active requestId write result).1 := by
  unfold resolveNotificationWrite
  repeat' first
    | exact safe
    | (apply append <;> exact safe)
    | apply completeNotification_local
    | apply stopNotification_local
    | dsimp only
    | split

theorem advanceNotification_local (safe : LocalJournal key state) :
    LocalJournal key (advanceNotification state turn active echoChecked).1 := by
  have selected (guard : Bool) (yes no : State × List Effect)
      (onTrue : LocalJournal key yes.1) (onFalse : LocalJournal key no.1) :
      LocalJournal key (if guard then yes else no).1 := by
    split <;> assumption
  unfold advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (apply append <;> exact safe)
    | (apply resolveNotificationWrite_local; exact safe)
    | (apply stopNotification_local; exact safe)
    | (apply abandon_step_local; exact safe)
    | apply selected
    | split

theorem startPart_local (safe : LocalJournal key state) :
    LocalJournal key (startPart state turn frozen text).1 := by
  unfold startPart
  apply advanceNotification_local
  exact safe

theorem startNotification_local (safe : LocalJournal key state) :
    LocalJournal key (startNotification state turn editor).1 := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (apply append <;> exact safe)
    | apply startPart_local
    | split

theorem resolveClosing_local (safe : LocalJournal key state) :
    LocalJournal key (resolveClosing state turn closing requestId write result).1 := by
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have logged : LocalJournal key (journal state (recordWrite state requestId write result).1 turn
      (.write (recordWrite state requestId write result).2)) := by
    apply append <;> exact safe
  split <;> first | exact logged | (apply crash <;> first | exact logged | rfl)

theorem serviceClosing_local (safe : LocalJournal key state) :
    LocalJournal key (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact safe | (apply crash <;> first | exact safe | rfl) |
    (apply abandon_step_local; exact safe) | apply resolveClosing_local | split

theorem resolveEnter_local (safe : LocalJournal key state) :
    LocalJournal key (resolveEnter state turn requestId write result) := by
  unfold resolveEnter
  apply append
  · exact safe
  dsimp only
  split <;> exact safe

theorem serviceEnter_local (safe : LocalJournal key state) :
    LocalJournal key (serviceEnter state turn due editor).1 := by
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact safe | (apply resolveEnter_local; exact safe) |
    (apply abandon_step_local; exact safe) | split

end LocalJournal

attribute [spec_entry] LocalEntries LocalJournal LocalJournal.append LocalJournal.stopNotification_local
  LocalJournal.advanceNotification_local LocalJournal.serviceEnter_local

end Runner

attribute [guide_entry] Runner.LocalEntries
