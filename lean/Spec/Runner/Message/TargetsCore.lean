import Spec.Runner

namespace Runner

theorem request_preserves_awaiting {Accept : Request → Prop}
    {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (prior : ∀ entry ∈ state.awaiting, Accept entry.2) (permitted : Accept operation) (due : Due) :
    ∀ entry ∈ (request state turn operation preview (due := due)).state.awaiting, Accept entry.2 := by
  let reply := (turn.replies.find? (fun entry => entry.id == state.nextId &&
    entry.request == operation)).elim Response.noResponse (·.response)
  change ∀ entry ∈ (if reply == .outstanding then state.awaiting ++ [(state.nextId, operation)]
    else state.awaiting), Accept entry.2
  split
  · intro entry member
    simp only [List.mem_append, List.mem_singleton] at member
    rcases member with old | rfl
    · exact prior entry old
    · exact permitted
  · exact prior

theorem Closing.request_target {closer : Closing} {write : WriteRequest} {now : Nat}
    (selected : closer.request now = some write) : write.target = closer.target := by
  unfold Closing.request at selected
  split at selected
  · cases selected
    rfl
  · contradiction

theorem Closing.advance_target {closer next : Closing}
    (advanced : closer.advance write result = .ok (.resume next)) : next.target = closer.target := by
  unfold Closing.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, CleanupOutcome.resume.injEq, reduceCtorEq] at advanced <;>
      subst next <;> rfl

theorem closeInterrupted_target {active : ActiveWrite} {closer : Closing}
    {now : Nat} {unknown : Bool}
    (built : closeInterrupted active now unknown = .ok (some closer)) :
    closer.target = active.target := by
  unfold closeInterrupted at built
  repeat' first
    | contradiction
    | exact (congrArg Closing.target built).symm
    | (simp [Pure.pure, Except.pure] at built <;> exact (congrArg Closing.target built).symm)
    | (split at built <;> try simp_all [Bind.bind, Except.bind, Pure.pure, Except.pure, throw])

theorem markEffective_preserves_target {Accept : WriteTarget → Prop}
    {notification : Option Notification} {mark : Notification → Bool}
    (prior : ∀ active, notification = some active → Accept active.write.target)
    (present : notification.map (fun active =>
      if mark active then {active with effective := true} else active) = some next) :
    Accept next.write.target := by
  obtain ⟨old, found, updated⟩ := Option.map_eq_some_iff.mp present
  have valid := prior old found
  split at updated <;> cases updated <;> exact valid

theorem prepareInbox_preserves (Invariant : State → Prop) (safe : Invariant state)
    (close : ∀ current, Invariant current → Invariant (serviceClosing current turn).1)
    (forward : ∀ current, Invariant current → Invariant (forwardHuman current turn).1)
    (drain : ∀ current, Invariant current → Invariant (drainTransport current turn).1)
    (begin : ∀ current, Invariant current → Invariant (beginDirectorStatus current turn).1)
    (scheduleUpdate : ∀ current deadlines, Invariant current → Invariant {current with deadlines})
    (inspect : ∀ current due editor, Invariant current → Invariant (inspectOccupied current due editor))
    (barrierCleared : ∀ current, Invariant current → Invariant {current with ordinaryBarrier := none}) :
    Invariant (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := serviceClosing state turn
  have first : Invariant closed.1 := close _ safe
  let forwarded := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  have second : Invariant forwarded.1 := by
    unfold forwarded
    split
    · exact forward _ first
    · exact first
  let drained := drainInbox forwarded.1 turn
  have third : Invariant drained.1 := by
    unfold drained drainInbox
    split
    · exact second
    · exact drain _ second
  let status := beginInboxStatus drained.1 turn
  have ready : Invariant status.1 := by
    unfold status beginInboxStatus
    split
    · exact third
    · exact begin _ third
  let deadlines := (schedule status.1.deadlines (status.1.occupied.map (·.target)) turn.now turn.service)
  let scheduled := {status.1 with deadlines := deadlines.2}
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled deadlines.1 editor
  have fourth : Invariant inspected := inspect _ _ _ (scheduleUpdate _ _ ready)
  change Invariant (if ordinaryBarrierCleared inspected editor
    then {inspected with ordinaryBarrier := none} else inspected)
  split
  · exact barrierCleared _ fourth
  · exact fourth

private theorem foldEffects_preserves {α : Type} (Invariant : State → Prop)
    (items : List α) (initial : State × List Effect) (emit : State → α → State × List Effect)
    (preserves : ∀ state item, Invariant state → Invariant (emit state item).1)
    (safe : Invariant initial.1) :
    Invariant (items.foldl (fun accumulated item =>
      let emitted := emit accumulated.1 item
      (emitted.1, accumulated.2 ++ emitted.2)) initial).1 := by
  induction items generalizing initial with
  | nil => exact safe
  | cons item rest ih => exact ih _ (preserves _ item safe)

theorem prepareTransport_preserves (Invariant : State → Prop)
    (openedSafe : Invariant (reopen state turn).1)
    (housekeeping : ∀ current, Invariant current → Invariant (serviceHousekeeping current turn).1)
    (readOutput : ∀ current, Invariant current → Invariant (ingest current turn).1)
    (retire : ∀ current, Invariant current → Invariant {current with input := InputService.retire current.input})
    (insert : ∀ current row, Invariant current → Invariant (insertMessage current turn row).1)
    (reply : ∀ current entry, Invariant current → Invariant (lateReply current turn entry state.pending.isNone).1) :
    Invariant (prepareTransport state turn).1 := by
  unfold prepareTransport
  dsimp only
  split
  · exact openedSafe
  let opened := reopen state turn
  let handled := serviceHousekeeping opened.1 turn
  let output := ingest handled.1 turn
  let initial := if observedLost output.1 turn then
    {output.1 with input := InputService.retire output.1.input} else output.1
  have outputSafe : Invariant output.1 := readOutput _ (housekeeping _ openedSafe)
  have initialSafe : Invariant initial := by
    unfold initial
    split
    · exact retire _ outputSafe
    · exact outputSafe
  let inserted := turn.inserts.foldl (fun acc row =>
    let emitted := insertMessage acc.1 turn row
    (emitted.1, acc.2 ++ emitted.2)) (initial, [])
  have insertedSafe : Invariant inserted.1 :=
    foldEffects_preserves Invariant turn.inserts (initial, []) (fun current row =>
      insertMessage current turn row) insert initialSafe
  exact foldEffects_preserves Invariant turn.replies (inserted.1, []) (fun current entry =>
    lateReply current turn entry state.pending.isNone) reply insertedSafe

theorem step_service_eq (advanced : step before turn emitted after) :
    admissible before turn = true ∧ service before turn = (after, emitted) := by
  refine ⟨?_, evaluate_service advanced⟩
  by_cases admitted : admissible before turn = true
  · exact admitted
  · simp [step, evaluate, admitted] at advanced

end Runner

namespace Runner.Message.Targets

def TargetLocal (key : RecipientKey) : WriteTarget → Prop
  | .message notificationDestination => notificationDestination.key = key
  | _ => True

def RequestLocal (key : RecipientKey) : Request → Prop
  | .ptyWrite write => TargetLocal key write.target
  | _ => True

structure Fields (key : RecipientKey) (requests : List (RequestId × Request))
    (closer : Option Closing) (preview : Option Notification) (submit : Option EnterAuthority)
    (slot : Option Occupied) (log : List WriteRecord) (plan : Option FrozenNotification) : Prop where
  awaiting : ∀ entry ∈ requests, RequestLocal key entry.2
  closing : ∀ closing, closer = some closing → TargetLocal key closing.target
  notification : ∀ active, preview = some active → TargetLocal key active.write.target
  enter : ∀ authority, submit = some authority → authority.target.key = key
  occupied : ∀ current, slot = some current → current.target.key = key
  writes : ∀ record ∈ log, TargetLocal key record.request.target
  frozen : ∀ current, plan = some current → current.reservation.recipient = key.recipient

abbrev At (key : RecipientKey) (state : State) : Prop :=
  Fields key state.awaiting state.closing state.notification state.enter state.occupied state.writes state.frozen

theorem emptyLocal {key : RecipientKey} {state : State}
    (awaiting : state.awaiting = []) (closing : state.closing = none)
    (notification : state.notification = none) (enter : state.enter = none)
    (occupied : state.occupied = none) (writes : state.writes = [])
    (frozen : state.frozen = none) : At key state := by
  constructor <;> simp [awaiting, closing, notification, enter, occupied, writes, frozen]

theorem createdLocal (result : create scenario = .ok state) : At key state := by
  obtain ⟨_, _, rfl⟩ := create_eq result
  exact emptyLocal rfl rfl rfl rfl rfl rfl rfl

theorem requestLocalWithDue {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (safe : At key state) (permitted : RequestLocal key operation) (due : Due) :
    At key (request state turn operation preview (due := due)).state := by
  exact ⟨request_preserves_awaiting safe.awaiting permitted due, safe.closing, safe.notification,
    safe.enter, safe.occupied, safe.writes, safe.frozen⟩

theorem requestLocal {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (safe : At key state) (permitted : RequestLocal key operation) :
    At key (request state turn operation preview).state :=
  requestLocalWithDue safe permitted ⟨false, false⟩

theorem recordWriteLocal {id : RequestId} (safe : At key state) (target : TargetLocal key write.target) :
    At key (recordWrite state id write result).1 := by
  refine ⟨safe.awaiting, safe.closing, safe.notification, safe.enter, safe.occupied, ?_, safe.frozen⟩
  intro record member
  simp only [recordWrite, List.mem_append, List.mem_singleton] at member
  rcases member with prior | rfl
  · exact safe.writes record prior
  · exact target

theorem abandonOutstandingStepLocal {key : RecipientKey} {state : State}
    {turn : Turn} {entry : RequestId × Request}
    (safe : At key state) (entryLocal : RequestLocal key entry.2) :
    At key (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try exact safe
  case ptyWrite write =>
    have recorded : At key (recordWrite state id write .possibleIO).1 :=
      recordWriteLocal safe entryLocal
    unfold abandonOutstandingStep
    dsimp only
    split <;> try exact recorded
    exact ⟨recorded.awaiting, recorded.closing,
      fun _ => markEffective_preserves_target safe.notification,
      recorded.enter, recorded.occupied, recorded.writes, recorded.frozen⟩

theorem journalLocal {rows : MessageRows before.queued action after.queued}
    (safe : At key after) : At key (journal before after turn action rows) := safe

theorem fenceLocal (safe : At key state) : At key (fence state owner).1 :=
  ⟨safe.awaiting, safe.closing, by simp [fence], by simp [fence], safe.occupied, safe.writes,
    by simp [fence]⟩

theorem accountLocal (safe : At key state) : At key (applyAccounting state pending reply).1 := by
  unfold applyAccounting
  repeat' first
    | exact safe
    | exact fenceLocal (state := state) (owner := pending.owner) safe
    | exact ⟨safe.awaiting, safe.closing, safe.notification, safe.enter, safe.occupied,
        safe.writes, by simp⟩
    | split

theorem withNoNotification (safe : At key state) :
    At key {state with notification := none} :=
  ⟨safe.awaiting, safe.closing, by simp, safe.enter, safe.occupied, safe.writes, safe.frozen⟩

theorem withNoClosing (safe : At key state) :
    At key {state with closing := none} :=
  ⟨safe.awaiting, by simp, safe.notification, safe.enter, safe.occupied, safe.writes, safe.frozen⟩

theorem withNotification {active : Notification} (safe : At key state)
    (target : TargetLocal key active.write.target) :
    At key {state with notification := some active} := by
  refine ⟨safe.awaiting, safe.closing, ?_, safe.enter, safe.occupied, safe.writes, safe.frozen⟩
  intro other eq
  have same := Option.some.inj eq
  subst other
  exact target

theorem withClosing {closer : Closing} (safe : At key state) (target : TargetLocal key closer.target) :
    At key {state with closing := some closer} := by
  refine ⟨safe.awaiting, ?_, safe.notification, safe.enter, safe.occupied, safe.writes, safe.frozen⟩
  intro other eq
  have same := Option.some.inj eq
  subst other
  exact target

theorem withOccupied {notificationDestination : MessageTarget} (safe : At key state) (target : notificationDestination.key = key) :
    At key {state with occupied := some { target := notificationDestination }, enter := none} := by
  refine ⟨safe.awaiting, safe.closing, safe.notification, by simp, ?_, safe.writes, safe.frozen⟩
  intro other eq
  have same := Option.some.inj eq
  subst other
  exact target

theorem humanWriteLocal (safe : At key state) (changed : humanWrite state accepted = .ok after) :
    At key after := by
  cases observed : OuterInput.forward state.outer accepted (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, observed, Bind.bind, Except.bind] at changed
  | ok view =>
    simp only [humanWrite, observed, Bind.bind, Except.bind, Pure.pure, Except.pure] at changed
    cases changed
    refine ⟨safe.awaiting, safe.closing, safe.notification, ?_, ?_, safe.writes, safe.frozen⟩
    · intro authority present
      change (if state.outer.pendingSubmits.length > view.pendingSubmits.length then none
        else state.enter) = some authority at present
      split at present
      · contradiction
      · exact safe.enter authority present
    · intro current present
      cases prior : state.occupied with
      | none => simp [prior] at present
      | some old =>
        have oldLocal := safe.occupied old prior
        simp only [prior, Option.map_some, Option.some.injEq] at present
        split at present <;> cases present <;> exact oldLocal

theorem closeRequestLocal {closer : Closing} (safe : TargetLocal key closer.target)
    (selected : closer.request now = some write) : RequestLocal key (.ptyWrite write) := by
  show TargetLocal key write.target
  rwa [Closing.request_target selected]

theorem literalRequestLocal {active : ActiveWrite} (safe : TargetLocal key active.target)
    (selected : active.request now = some write) : RequestLocal key (.ptyWrite write) := by
  change TargetLocal key write.target
  rwa [(ActiveWrite.request_matches selected).1]

theorem resolveClosingLocal {closer : Closing} {id : RequestId}
    (safe : At key state) (closerSafe : TargetLocal key closer.target)
    (writeSafe : TargetLocal key write.target) :
    At key (resolveClosing state turn closer id write result).1 := by
  have written := recordWriteLocal (id := id) (result := result) safe writeSafe
  unfold resolveClosing
  simp only [Id.run]
  split
  · rename_i next advanced
    exact withClosing (state := (recordWrite state id write result).1) written
      (by rwa [Closing.advance_target advanced])
  all_goals exact withNoClosing (state := (recordWrite state id write result).1) written

theorem resolveEnterLocal {id : RequestId} (safe : At key state)
    (writeSafe : TargetLocal key write.target) :
    At key (resolveEnter state turn id write result) := by
  have written := recordWriteLocal (id := id) (result := result) safe writeSafe
  unfold resolveEnter
  apply journalLocal
  dsimp only
  by_cases effective : (recordWrite state id write result).2.possiblyEffective = true
  · rw [ite_eq_left effective]
    refine ⟨written.awaiting, written.closing, written.notification, ?_, ?_, written.writes,
      written.frozen⟩
    · intro authority impossible
      cases impossible
    ·
      intro current present
      change state.occupied.map (fun old => {old with submittedAt := some (snapshot state).screenSeq}) =
        some current at present
      cases prior : state.occupied with
      | none => simp [prior] at present
      | some old =>
        have oldLocal := safe.occupied old prior
        simp only [prior, Option.map_some, Option.some.injEq] at present
        cases present
        exact oldLocal
  · rw [ite_eq_right effective]
    refine ⟨written.awaiting, written.closing, written.notification, ?_, written.occupied,
      written.writes, written.frozen⟩
    intro active present
    change (state.enter.bind fun authority =>
      if authority.zeroAttempts ≥ 1 then none
      else some {authority with zeroAttempts := authority.zeroAttempts + 1}) = some active at present
    cases prior : state.enter with
    | none => simp [prior] at present
    | some old =>
      have oldLocal := safe.enter old prior
      rw [prior] at present
      dsimp only [Option.bind] at present
      split at present
      · contradiction
      · cases present
        exact oldLocal

attribute [spec_entry] TargetLocal At recordWriteLocal

end Runner.Message.Targets
