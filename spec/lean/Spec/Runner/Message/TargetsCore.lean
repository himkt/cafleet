import Spec.Runner

namespace Runner.Message.Targets

def TargetLocal (key : RecipientKey) : WriteTarget → Prop
  | .message part => part.recipient = key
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
  enter : ∀ authority, submit = some authority → authority.part.recipient = key
  occupied : ∀ current, slot = some current → current.part.recipient = key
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
  by_cases invalid : scenario.recipient ≤ 0
  · simp [create, invalid] at result
    contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause =>
    simp [create, invalid, terminal] at result
    contradiction
  | ok value =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause =>
      simp [create, invalid, terminal, outer] at result
      contradiction
    | ok initial =>
      simp [create, invalid, terminal, outer] at result
      cases result
      exact emptyLocal rfl rfl rfl rfl rfl rfl rfl

theorem requestLocal {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (safe : At key state) (permitted : RequestLocal key operation) :
    At key (request state turn operation preview).state := by
  refine ⟨?_, safe.closing, safe.notification, safe.enter, safe.occupied, safe.writes, safe.frozen⟩
  let reply := (turn.replies.find? (fun entry => entry.id == state.nextId &&
    entry.request == operation)).elim Response.noResponse (·.response)
  change ∀ entry ∈ (if reply == .outstanding then state.awaiting ++ [(state.nextId, operation)]
    else state.awaiting), RequestLocal key entry.2
  split
  · intro entry member
    simp only [List.mem_append, List.mem_singleton] at member
    rcases member with old | rfl
    · exact safe.awaiting entry old
    · exact permitted
  · exact safe.awaiting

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
    refine ⟨recorded.awaiting, recorded.closing, ?_, recorded.enter, recorded.occupied, recorded.writes,
      recorded.frozen⟩
    intro active present
    change (state.notification.map _) = some active at present
    cases previous : state.notification with
    | none => simp [previous] at present
    | some old =>
      have oldLocal := safe.notification old previous
      rw [previous] at present
      simp only [Option.map_some, Option.some.injEq] at present
      split at present <;> cases present <;> exact oldLocal

theorem journalLocal {rows : MessageRows before.queued action after.queued}
    (safe : At key after) : At key (journal before after turn action rows) := safe

theorem fenceLocal (safe : At key state) : At key (fence state owner).1 :=
  ⟨safe.awaiting, safe.closing, by simp [fence], by simp [fence], safe.occupied, safe.writes,
    by simp [fence]⟩

theorem accountLocal (safe : At key state) : At key (applyAccounting state pending reply).1 := by
  unfold applyAccounting
  have frozenLocal (current : FrozenNotification)
      (present : (state.frozen.bind fun prior =>
        let next := {prior.reservation with written := prior.reservation.written + 1}
        if next.written < next.total then some {prior with reservation := next} else none) = some current) :
      current.reservation.recipient = key.recipient := by
    cases prior : state.frozen with
    | none => simp [prior] at present
    | some old =>
      have recipient := safe.frozen old prior
      rw [prior] at present
      dsimp only [Option.bind] at present
      split at present
      · cases present
        exact recipient
      · contradiction
  repeat' first
    | exact safe
    | exact fenceLocal (state := state) (owner := pending.owner) safe
    | exact ⟨safe.awaiting, safe.closing, safe.notification, safe.enter, safe.occupied,
        safe.writes, frozenLocal⟩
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

theorem withOccupied {part : MessagePart} (safe : At key state) (target : part.recipient = key) :
    At key {state with occupied := some {part}, enter := none} := by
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
  unfold Closing.request at selected
  split at selected
  · cases selected
    exact safe
  · contradiction

theorem literalRequestLocal {active : ActiveWrite} (safe : TargetLocal key active.target)
    (selected : active.request now = some write) : RequestLocal key (.ptyWrite write) := by
  let cutoff := match active.target with
    | .ordinary .. => literalCutoff active.deadline
    | _ => active.deadline
  change (if now < cutoff && active.offset < active.literal.bytes.length then
    some ⟨active.target, .literal, active.attempt, active.offset, active.literal.bytes.drop active.offset⟩
    else none) = some write at selected
  split at selected
  · simp only [Option.some.injEq] at selected
    subst write
    exact safe
  · contradiction

private theorem closeAdvanceLocal {closer next : Closing}
    (safe : TargetLocal key closer.target)
    (advanced : closer.advance write result = .ok (.resume next)) : TargetLocal key next.target := by
  unfold Closing.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, CleanupOutcome.resume.injEq, reduceCtorEq] at advanced <;>
      subst next <;> first | exact safe | trivial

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
      (closeAdvanceLocal closerSafe advanced)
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
      else some {authority with zeroAttempts := authority.zeroAttempts + 1, quiet := none}) = some active at present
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
