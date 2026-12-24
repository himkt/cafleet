import Spec.Runner.Message.Lineage
import Spec.Runner.Frame

namespace Runner

def MessageWriteOrder (state : State) : Prop :=
  ∀ record ∈ state.writes, ∀ part, record.request.target = .message part →
    record.request.attempt ≤ record.requestId.occurrence ∧ record.requestId.precedes state.nextId

def AwaitingMessageOrder (state : State) : Prop :=
  ∀ id write part, (id, Request.ptyWrite write) ∈ state.awaiting → write.target = .message part →
    write.attempt ≤ id.occurrence ∧ id.invocation = state.requestChannel ∧ id.occurrence < state.occurrence

theorem MessageLineage.writeOrder (lineage : MessageLineage state) : MessageWriteOrder state :=
  lineage.messageWriteOrder

theorem MessageWriteOrder.transport {before after : State} (ordered : MessageWriteOrder before)
    (writes : after.writes = before.writes)
    (progress : before.nextId = after.nextId ∨ before.nextId.precedes after.nextId) :
    MessageWriteOrder after := by
  intro record member part target
  rw [writes] at member
  obtain ⟨attempt, issued⟩ := ordered record member part target
  refine ⟨attempt, ?_⟩
  rcases progress with same | later
  · exact same ▸ issued
  · exact RequestId.precedes_trans issued later

theorem MessageWriteOrder.request {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (ordered : MessageWriteOrder state) : MessageWriteOrder (request state turn operation preview).state := by
  apply ordered.transport (after := (Runner.request state turn operation preview).state) rfl
  exact .inr (.inr ⟨rfl, Nat.lt_succ_self _⟩)

theorem MessageWriteOrder.record {id : RequestId} (ordered : MessageWriteOrder state)
    (issued : ∀ part, write.target = .message part →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageWriteOrder (recordWrite state id write result).1 := by
  intro record member part target
  simp only [recordWrite, List.mem_append, List.mem_singleton] at member
  rcases member with prior | rfl
  · exact ordered record prior part target
  · exact issued part target

theorem MessageWriteOrder.recordAwaited {id : RequestId} {write : WriteRequest}
    (ordered : MessageWriteOrder state) (awaiting : AwaitingMessageOrder state)
    (present : (id, Request.ptyWrite write) ∈ state.awaiting) :
    MessageWriteOrder (recordWrite state id write result).1 := by
  apply ordered.record
  intro part target
  obtain ⟨attempt, channel, occurrence⟩ := awaiting id write part present target
  exact ⟨attempt, .inr ⟨channel, occurrence⟩⟩

theorem MessageWriteOrder.recordAllocated {write : WriteRequest}
    {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (ordered : MessageWriteOrder state)
    (attempt : ∀ part, write.target = .message part → write.attempt ≤ state.occurrence) :
    let sent := Runner.request state turn (.ptyWrite write) preview
    MessageWriteOrder (recordWrite sent.state sent.id write result).1 := by
  apply (ordered.request (turn := turn) (operation := .ptyWrite write) (preview := preview)).record
  intro part target
  exact ⟨attempt part target, .inr ⟨rfl, Nat.lt_succ_self _⟩⟩

theorem MessageWriteOrder.freshPreview (ordered : MessageWriteOrder state) (part : MessagePart) :
    state.previewSeen part state.requestChannel state.occurrence = false := by
  unfold State.previewSeen
  apply messageAttemptSeen_fresh
  intro prior member target channel
  obtain ⟨attempt, issued⟩ := ordered prior member part target
  have earlier : prior.requestId.occurrence < state.occurrence := by
    change prior.requestId.invocation = state.requestChannel at channel
    rcases issued with previous | current
    · exact False.elim (Nat.ne_of_lt previous channel)
    · exact current.2
  exact Nat.lt_of_le_of_lt attempt earlier

structure MessageFresh (state : State) : Prop where
  writes : MessageWriteOrder state
  awaiting : AwaitingMessageOrder state
  active : ∀ active, state.notification = some active → active.write.attempt ≤ state.occurrence
  closing : ∀ closing, state.closing = some closing → closing.attempt ≤ state.occurrence
  enter : ∀ enter, state.enter = some enter → enter.attempt ≤ state.occurrence
  channel : state.requestChannel ≤ state.scenario.invocation

theorem MessageFresh.same {before after : State} (fresh : MessageFresh before)
    (writes : after.writes = before.writes) (awaiting : after.awaiting = before.awaiting)
    (notification : after.notification = before.notification) (closing : after.closing = before.closing)
    (enter : after.enter = before.enter) (channel : after.requestChannel = before.requestChannel)
    (occurrence : after.occurrence = before.occurrence)
    (invocation : before.scenario.invocation ≤ after.scenario.invocation) : MessageFresh after := by
  refine ⟨fresh.writes.transport writes (.inl ?_), ?_, ?_, ?_, ?_, ?_⟩
  · simp only [State.nextId, channel, occurrence]
  · simpa only [AwaitingMessageOrder, awaiting, channel, occurrence] using fresh.awaiting
  · simpa only [notification, occurrence] using fresh.active
  · simpa only [closing, occurrence] using fresh.closing
  · simpa only [enter, occurrence] using fresh.enter
  · rw [channel]
    exact Nat.le_trans fresh.channel invocation

theorem MessageFresh.request {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (fresh : MessageFresh state)
    (attempt : ∀ write part, operation = .ptyWrite write → write.target = .message part →
      write.attempt ≤ state.occurrence) :
    MessageFresh (request state turn operation preview).state := by
  refine ⟨fresh.writes.request, ?_, ?_, ?_, ?_, fresh.channel⟩
  · intro id write part member target
    let response := (turn.replies.find? (fun entry => entry.id == state.nextId &&
      entry.request == operation)).elim Response.noResponse (·.response)
    change (id, Request.ptyWrite write) ∈
      (if response == .outstanding then state.awaiting ++ [(state.nextId, operation)] else state.awaiting) at member
    have earlier (present : (id, Request.ptyWrite write) ∈ state.awaiting) :
        write.attempt ≤ id.occurrence ∧ id.invocation = state.requestChannel ∧
          id.occurrence < state.occurrence + 1 := by
      obtain ⟨stage, channel, issued⟩ := fresh.awaiting id write part present target
      exact ⟨stage, channel, Nat.lt_trans issued (Nat.lt_succ_self _)⟩
    split at member
    · simp only [List.mem_append, List.mem_singleton] at member
      rcases member with prior | allocated
      · exact earlier prior
      · obtain ⟨issued, sameRequest⟩ := Prod.mk.inj allocated
        subst id
        exact ⟨attempt write part sameRequest.symm target, rfl, Nat.lt_succ_self _⟩
    · exact earlier member
  · intro active found
    exact Nat.le_trans (fresh.active active found) (Nat.le_succ _)
  · intro closing found
    exact Nat.le_trans (fresh.closing closing found) (Nat.le_succ _)
  · intro enter found
    exact Nat.le_trans (fresh.enter enter found) (Nat.le_succ _)

theorem MessageFresh.record {id : RequestId} (fresh : MessageFresh state)
    (issued : ∀ part, write.target = .message part →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageFresh (recordWrite state id write result).1 :=
  ⟨fresh.writes.record issued, fresh.awaiting, fresh.active, fresh.closing, fresh.enter, fresh.channel⟩

theorem MessageFresh.stage {active : Notification} (fresh : MessageFresh state)
    (attempt : active.write.attempt = state.occurrence) :
    MessageFresh {state with notification := some active} := by
  refine ⟨fresh.writes, fresh.awaiting, ?_, fresh.closing, fresh.enter, fresh.channel⟩
  intro staged present
  change some active = some staged at present
  cases present
  exact Nat.le_of_eq attempt

theorem MessageFresh.stagePreview {active : Notification} (fresh : MessageFresh state)
    (attempt : active.write.attempt = state.occurrence) :
    MessageFresh {state with notification := some active} ∧
      state.previewSeen (state.previewPart active.reservation) state.requestChannel active.write.attempt = false := by
  exact ⟨fresh.stage attempt, attempt.symm ▸ fresh.writes.freshPreview _⟩

theorem MessageFresh.filterAwaiting (fresh : MessageFresh state) (keep : RequestId × Request → Bool) :
    MessageFresh {state with awaiting := state.awaiting.filter keep} := by
  refine ⟨fresh.writes, ?_, fresh.active, fresh.closing, fresh.enter, fresh.channel⟩
  intro id write part member target
  exact fresh.awaiting id write part (List.mem_filter.mp member).1 target

theorem MessageFresh.recordAwaited {state : State} {id : RequestId} {write : WriteRequest}
    (fresh : MessageFresh state) (present : (id, Request.ptyWrite write) ∈ state.awaiting) :
    MessageFresh (recordWrite
      {state with awaiting := state.awaiting.filter (· != (id, Request.ptyWrite write))}
      id write result).1 := by
  apply (fresh.filterAwaiting _).record
  intro part target
  obtain ⟨attempt, channel, occurrence⟩ := fresh.awaiting id write part present target
  exact ⟨attempt, .inr ⟨channel, occurrence⟩⟩

theorem MessageFresh.requestLiteral {active : ActiveWrite} {write : WriteRequest}
    {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (fresh : MessageFresh state) (attempt : active.attempt ≤ state.occurrence)
    (selected : active.request turn.now = some write) :
    MessageFresh (Runner.request state turn (.ptyWrite write) preview).state := by
  apply fresh.request
  intro candidate _ issued _
  have same : write = candidate := Request.ptyWrite.inj issued
  subst candidate
  let cutoff := match active.target with
    | .ordinary .. => literalCutoff active.deadline
    | _ => active.deadline
  change (if turn.now < cutoff && active.offset < active.literal.bytes.length then
    some ⟨active.target, .literal, active.attempt, active.offset, active.literal.bytes.drop active.offset⟩
    else none) = some write at selected
  split at selected
  · cases selected
    exact attempt
  · contradiction

theorem MessageFresh.requestClosing {closing : Closing} {write : WriteRequest}
    (fresh : MessageFresh state) (attempt : closing.attempt ≤ state.occurrence)
    (selected : closing.request turn.now = some write) :
    MessageFresh (Runner.request state turn (.ptyWrite write)).state := by
  apply fresh.request
  intro candidate _ issued _
  have same : write = candidate := Request.ptyWrite.inj issued
  subst candidate
  unfold Closing.request at selected
  split at selected
  · cases selected
    exact attempt
  · contradiction

theorem MessageFresh.created {state : State} (created : create scenario = .ok state) :
    MessageFresh state := by
  unfold create at created
  split at created
  · contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause => rw [terminal] at created; cases created
  | ok value =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause => rw [terminal, outer] at created; cases created
    | ok configured =>
      rw [terminal, outer] at created
      cases created
      constructor <;> simp [MessageWriteOrder, AwaitingMessageOrder]

private theorem abandonStepFresh {entry : RequestId × Request} (fresh : MessageFresh state)
    (issued : ∀ id write part, entry = (id, Request.ptyWrite write) → write.target = .message part →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageFresh (abandonOutstandingStep turn state entry) ∧
      (abandonOutstandingStep turn state entry).nextId = state.nextId := by
  rcases entry with ⟨id, operation⟩
  cases operation <;> try exact ⟨fresh, rfl⟩
  case ptyWrite write =>
    let logged := recordWrite state id write .possibleIO
    have recorded : MessageFresh logged.1 := fresh.record (issued id write · rfl)
    unfold abandonOutstandingStep
    dsimp only
    split <;> try exact ⟨recorded, rfl⟩
    refine ⟨⟨recorded.writes, recorded.awaiting, ?_, recorded.closing, recorded.enter, recorded.channel⟩, rfl⟩
    intro active present
    change state.notification.map _ = some active at present
    cases previous : state.notification with
    | none => simp [previous] at present
    | some old =>
      have oldAttempt := fresh.active old previous
      rw [previous] at present
      simp only [Option.map_some, Option.some.injEq] at present
      split at present <;> cases present <;> exact oldAttempt

theorem MessageFresh.abandon (fresh : MessageFresh state) :
    MessageFresh (abandonOutstanding state turn) ∧
      (abandonOutstanding state turn).nextId = state.nextId := by
  have loop (entries : List (RequestId × Request)) (before : State) (valid : MessageFresh before)
      (issued : ∀ id write part, (id, Request.ptyWrite write) ∈ entries → write.target = .message part →
        write.attempt ≤ id.occurrence ∧ id.precedes before.nextId) :
      MessageFresh (entries.foldl (abandonOutstandingStep turn) before) ∧
        (entries.foldl (abandonOutstandingStep turn) before).nextId = before.nextId := by
    induction entries generalizing before with
    | nil => exact ⟨valid, rfl⟩
    | cons entry rest ih =>
      have first := abandonStepFresh (turn := turn) valid (entry := entry) (by
        intro id write part same target
        exact issued id write part (List.mem_cons.mpr (.inl same.symm)) target)
      have remaining := ih _ first.1 (by
        intro id write part prior target
        rw [first.2]
        exact issued id write part (.tail _ prior) target)
      exact ⟨remaining.1, remaining.2.trans first.2⟩
  exact loop state.awaiting {state with awaiting := []}
    ⟨fresh.writes, by simp [AwaitingMessageOrder], fresh.active, fresh.closing, fresh.enter, fresh.channel⟩
    (fun id write part member target =>
      let ordered := fresh.awaiting id write part member target
      ⟨ordered.1, .inr ordered.2⟩)

private theorem reopenInvocation {scenario : Scenario}
    (allowed : entryAdmissible state turn = true) (opened : turn.reopen = some scenario) :
    state.scenario.invocation < scenario.invocation := by
  have eligible : canReopen state scenario turn = true := by
    simp only [entryAdmissible, opened, Bool.and_eq_true] at allowed
    exact allowed.1.1.1.1.1.1.1
  simp only [canReopen, Bool.and_eq_true, decide_eq_true_eq] at eligible
  exact eligible.1.2

theorem MessageFresh.reopen (fresh : MessageFresh state) (allowed : entryAdmissible state turn = true) :
    MessageFresh (reopen state turn).1 := by
  cases opened : turn.reopen with
  | none => simpa only [Runner.reopen, opened, Id.run, Pure.pure] using fresh
  | some scenario =>
    have later := reopenInvocation allowed opened
    have old := fresh.abandon (turn := turn)
    have advances : (abandonOutstanding state turn).nextId.precedes ⟨scenario.invocation, 0⟩ := by
      rw [old.2]
      exact .inl (Nat.lt_of_le_of_lt fresh.channel later)
    have keptChannel : (abandonOutstanding state turn).requestChannel ≤ scenario.invocation := by
      have same := congrArg RequestId.invocation old.2
      change (abandonOutstanding state turn).requestChannel = state.requestChannel at same
      rw [same]
      exact Nat.le_trans fresh.channel (Nat.le_of_lt later)
    have cleared (after : State)
        (writes : after.writes = (abandonOutstanding state turn).writes)
        (awaiting : after.awaiting = []) (active : after.notification = none)
        (closing : after.closing = none) (enter : after.enter = none)
        (channel : after.requestChannel ≤ after.scenario.invocation)
        (progress : (abandonOutstanding state turn).nextId = after.nextId ∨
          (abandonOutstanding state turn).nextId.precedes after.nextId) : MessageFresh after :=
      ⟨old.1.writes.transport writes progress, by simp [AwaitingMessageOrder, awaiting],
        by simp [active], by simp [closing], by simp [enter], channel⟩
    simp only [Runner.reopen, opened, Id.run, Pure.pure]
    split
    · split
      · exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_of_lt later)
      · repeat' first
          | exact old.1
          | exact cleared _ rfl rfl rfl rfl rfl keptChannel (.inl rfl)
          | split
    · split
      · exact cleared _ rfl rfl rfl rfl rfl (Nat.le_refl _) (.inr advances)
      · exact fresh
      · exact fresh

private theorem humanFresh {state next : State} {count : Nat}
    (fresh : MessageFresh state) (wrote : humanWrite state count = .ok next) : MessageFresh next := by
  unfold humanWrite at wrote
  dsimp only at wrote
  cases forwarded : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause => rw [forwarded] at wrote; cases wrote
  | ok outer =>
    rw [forwarded] at wrote
    cases wrote
    refine ⟨fresh.writes, fresh.awaiting, fresh.active, fresh.closing, ?_, fresh.channel⟩
    intro authority present
    change (if state.outer.pendingSubmits.length > outer.pendingSubmits.length then none else state.enter) =
      some authority at present
    split at present
    · contradiction
    · exact fresh.enter authority present

theorem MessageFresh.forwardHuman (fresh : MessageFresh state) :
    MessageFresh (Runner.forwardHuman state turn).1 := by
  unfold Runner.forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact fresh
  let write : WriteRequest := ⟨.human, .forward, state.occurrence, 0, state.outer.retained⟩
  let sent := Runner.request state turn (.ptyWrite write)
  have ready : MessageFresh sent.state := fresh.request (by
    intro other part issued target
    cases Request.ptyWrite.inj issued
    contradiction)
  have recorded (result : WriteResult) : MessageFresh (recordWrite sent.state sent.id write result).1 :=
    ready.record (by intro part impossible; contradiction)
  repeat' first
    | exact ready
    | exact recorded _
    | exact (recorded _).same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    | exact humanFresh (recorded _) (by assumption)
    | split

private theorem resumedAttempt {before after : Closing} {write : WriteRequest} {result : WriteResult}
    (observed : before.advance write result = .ok (.resume after)) : after.attempt = before.attempt := by
  unfold Closing.advance at observed
  repeat' first | contradiction | split at observed
  all_goals simp only [Pure.pure, Except.pure, Except.ok.injEq, CleanupOutcome.resume.injEq,
    reduceCtorEq] at observed <;> subst after <;> rfl

theorem MessageFresh.resolveClosing {id : RequestId} {closing : Closing} (fresh : MessageFresh state)
    (attempt : closing.attempt ≤ state.occurrence)
    (issued : ∀ part, write.target = .message part →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageFresh (Runner.resolveClosing state turn closing id write result).1 := by
  let logged := recordWrite state id write result
  have recorded : MessageFresh logged.1 := fresh.record issued
  unfold Runner.resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i next resumed
    refine ⟨recorded.writes, recorded.awaiting, recorded.active, ?_, recorded.enter, recorded.channel⟩
    intro closer present
    change some next = some closer at present
    cases present
    exact (resumedAttempt resumed).symm ▸ attempt
  all_goals exact
    ⟨recorded.writes, recorded.awaiting, recorded.active,
      (by intro _ impossible; cases impossible), recorded.enter, recorded.channel⟩

private theorem journalFresh {before after : State} {action : MessageAction}
    {rows : MessageRows before.queued action after.queued} (fresh : MessageFresh after) :
    MessageFresh (journal before after turn action rows) :=
  fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)

theorem MessageFresh.resolveEnter {id : RequestId} (fresh : MessageFresh state)
    (issued : ∀ part, write.target = .message part →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageFresh (Runner.resolveEnter state turn id write result) := by
  let logged := recordWrite state id write result
  have recorded : MessageFresh logged.1 := fresh.record issued
  unfold Runner.resolveEnter
  apply journalFresh
  dsimp only
  by_cases effective : logged.2.possiblyEffective = true
  · rw [ite_eq_left effective]
    exact ⟨recorded.writes, recorded.awaiting, recorded.active, recorded.closing, by simp, recorded.channel⟩
  · rw [ite_eq_right effective]
    refine ⟨recorded.writes, recorded.awaiting, recorded.active, recorded.closing, ?_, recorded.channel⟩
    intro authority present
    change (state.enter.bind fun old => if old.zeroAttempts ≥ 1 then none
      else some {old with zeroAttempts := old.zeroAttempts + 1, quiet := none}) = some authority at present
    cases previous : state.enter with
    | none => rw [previous] at present; cases present
    | some old =>
      rw [previous] at present
      dsimp only [Option.bind] at present
      split at present
      · contradiction
      · cases present
        exact fresh.enter old previous

private theorem fenceFresh (fresh : MessageFresh state) : MessageFresh (fence state owner).1 :=
  ⟨fresh.writes, fresh.awaiting, by simp [fence], fresh.closing, by simp [fence], fresh.channel⟩

private theorem accountFresh (fresh : MessageFresh state) :
    MessageFresh (applyAccounting state pending response).1 := by
  unfold applyAccounting
  have fenced := fenceFresh (owner := pending.owner) fresh
  repeat' first
    | exact fenced
    | exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    | (apply fenceFresh; exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
    | split

theorem MessageFresh.completeNotification {active : Notification} (fresh : MessageFresh state)
    (attempt : active.write.attempt ≤ state.occurrence) :
    MessageFresh (Runner.completeNotification state turn active part).1 := by
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.wallStamp⟩
  let sender := (state.queued.find? (·.id == part.message)).map (·.sender)
  let enter := sender.map fun sender =>
    {part, sender, attempt := active.write.attempt, literalBoundary := (snapshot state).screenSeq,
      bracketed := active.write.literal.bracketed : EnterAuthority}
  let installed := journal state
    {state with pending := some pending, notification := none, occupied := some {part}, enter}
    turn (.complete pending)
  have installedFresh : MessageFresh installed := by
    refine ⟨fresh.writes, fresh.awaiting, (by intro _ impossible; cases impossible),
      fresh.closing, ?_, fresh.channel⟩
    intro authority present
    change enter = some authority at present
    unfold enter at present
    cases observed : sender with
    | none => rw [observed] at present; cases present
    | some senderId => rw [observed] at present; cases present; exact attempt
  let sent := Runner.request installed turn (.account pending 0)
  have sentFresh : MessageFresh sent.state := installedFresh.request (by
    intro _ _ impossible _
    cases impossible)
  have accounted : MessageFresh (applyAccounting sent.state pending sent.response).1 :=
    accountFresh sentFresh
  unfold Runner.completeNotification
  dsimp only
  split
  · exact journalFresh accounted
  · exact installedFresh

private theorem interruptedAttempt {active : ActiveWrite} {closer : Closing}
    {now : Nat} {unknown : Bool}
    (built : closeInterrupted active now unknown = .ok (some closer)) :
    closer.attempt = active.attempt := by
  unfold closeInterrupted at built
  repeat' first
    | contradiction
    | exact (congrArg Closing.attempt built).symm
    | (simp [Pure.pure, Except.pure] at built <;> exact (congrArg Closing.attempt built).symm)
    | (split at built <;> try simp_all [Bind.bind, Except.bind, Pure.pure, Except.pure, throw])

set_option maxHeartbeats 800000 in
theorem MessageFresh.stopNotification {active : Notification} {unknown : Bool}
    (fresh : MessageFresh state) (bound : active.write.attempt ≤ state.occurrence) :
    MessageFresh (Runner.stopNotification state turn active unknown).1 := by
  unfold Runner.stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases unowned : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left unowned]
    exact journalFresh (fenceFresh (state := state) (owner := state.scenario.owner) fresh)
  rw [ite_eq_right unowned]
  by_cases retained : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
    exact ⟨fresh.writes, fresh.awaiting, by simp, fresh.closing, fresh.enter, fresh.channel⟩
  rw [ite_eq_right retained]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact journalFresh (fenceFresh (state := state) (owner := state.scenario.owner) fresh)
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := Runner.request state turn planned.1
  have sentFresh : MessageFresh sent.state := fresh.request (by
    intro _ _ impossible _
    unfold planned at impossible
    cases observed : attempt <;> simp [observed] at impossible)
  by_cases lost : (sent.response == .processLost) = true
  · dsimp only [sent, planned, attempt] at lost
    erw [ite_eq_left lost]
    exact journalFresh (fenceFresh (state := sent.state) (owner := state.scenario.owner) sentFresh)
  dsimp only [sent, planned, attempt] at lost
  erw [ite_eq_right lost]
  have sentBound : active.write.attempt ≤ sent.state.occurrence :=
    Nat.le_trans bound (Nat.le_succ _)
  let ready (next : State) := MessageFresh next ∧ active.write.attempt ≤ next.occurrence
  have occupiedStable (next : State) (valid : ready next) :
      ready (if unknown || active.effective then
        match active.write.target with
        | .message part => {next with occupied := some {part}, enter := none}
        | _ => next
        else next) := by
    split
    · split
      · exact ⟨⟨valid.1.writes, valid.1.awaiting, valid.1.active, valid.1.closing, by simp,
          valid.1.channel⟩, valid.2⟩
      · exact valid
    · exact valid
  have finish (next : State) (recorded : List Effect) (valid : ready next) :
      MessageFresh (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({next with closing}, sent.effect :: recorded)
        | .error cause => (journalCrash next {next with status := .completed 1} turn,
            sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · rename_i result accepted
      refine ⟨valid.1.writes, valid.1.awaiting, valid.1.active, ?_, valid.1.enter, valid.1.channel⟩
      intro closer present
      change result = some closer at present
      rw [present] at accepted
      exact (interruptedAttempt accepted).symm ▸ valid.2
    · exact valid.1.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
  have journalReady {before next : State} {action : MessageAction}
      {rows : MessageRows before.queued action next.queued} (valid : ready next) :
      ready (journal before next turn action rows) := ⟨journalFresh valid.1, valid.2⟩
  apply finish
  apply occupiedStable
  apply journalReady
  have released : ready {sent.state with notification := none, frozen := none} :=
    ⟨⟨sentFresh.writes, sentFresh.awaiting, by simp, sentFresh.closing, sentFresh.enter, sentFresh.channel⟩,
      sentBound⟩
  have fenced : ready (fence sent.state state.scenario.owner).1 := ⟨fenceFresh sentFresh, sentBound⟩
  repeat' first
    | exact ⟨released.1.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _), released.2⟩
    | exact ⟨fenced.1.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _), fenced.2⟩
    | (have next := released
       simp only [ready, sent, planned, attempt, *] at next
       exact ⟨next.1.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _), next.2⟩)
    | (have next := fenced
       simp only [ready, sent, planned, attempt, *] at next
       exact ⟨next.1.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _), next.2⟩)
    | split

private theorem pendingAttempt {active next : ActiveWrite} {write : WriteRequest} {result : WriteResult}
    (advanced : active.advance write result = .ok (.pending next)) : next.attempt = active.attempt := by
  unfold ActiveWrite.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals simp only [Pure.pure, Except.pure, Except.ok.injEq, WriteAdvance.pending.injEq,
    reduceCtorEq] at advanced <;> subst next <;> rfl

private theorem completedAttempt {active next : ActiveWrite} {write : WriteRequest} {result : WriteResult}
    (advanced : active.advance write result = .ok (.complete next)) : next.attempt = active.attempt := by
  unfold ActiveWrite.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals simp only [Pure.pure, Except.pure, Except.ok.injEq, WriteAdvance.complete.injEq,
    reduceCtorEq] at advanced <;> subst next <;> rfl

private theorem replaceNotificationFresh {active : Notification} (fresh : MessageFresh state)
    (attempt : active.write.attempt ≤ state.occurrence) :
    MessageFresh {state with notification := some active} := by
  refine ⟨fresh.writes, fresh.awaiting, ?_, fresh.closing, fresh.enter, fresh.channel⟩
  intro staged present
  change some active = some staged at present
  cases present
  exact attempt

theorem MessageFresh.resolveNotification {id : RequestId} {active : Notification}
    (fresh : MessageFresh state) (activeBound : active.write.attempt ≤ state.occurrence)
    (issued : ∀ part, write.target = .message part →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageFresh (resolveNotificationWrite state turn active id write result).1 := by
  let logged := recordWrite state id write result
  have recorded : MessageFresh logged.1 := fresh.record issued
  unfold resolveNotificationWrite
  split
  · rename_i next advanced
    let updated := {active with write := next, effective := active.effective || logged.2.possiblyEffective}
    have bound : updated.write.attempt ≤ logged.1.occurrence := (pendingAttempt advanced).symm ▸ activeBound
    exact journalFresh (replaceNotificationFresh (state := logged.1) recorded bound)
  · rename_i next advanced
    let updated := {active with write := next, effective := true}
    let staged := journal state {logged.1 with notification := some updated} turn (.write logged.2)
    have bound : updated.write.attempt ≤ staged.occurrence := (completedAttempt advanced).symm ▸ activeBound
    have ready : MessageFresh staged :=
      journalFresh (replaceNotificationFresh (state := logged.1) recorded bound)
    cases target : write.target
    case message part => exact ready.completeNotification bound
    all_goals exact ready
  · let updated := {active with effective := active.effective || logged.2.possiblyEffective}
    let staged := journal state {logged.1 with notification := some updated} turn (.write logged.2)
    have bound : updated.write.attempt ≤ staged.occurrence := activeBound
    have ready : MessageFresh staged :=
      journalFresh (replaceNotificationFresh (state := logged.1) recorded bound)
    exact ready.stopNotification bound
  · exact fresh.stopNotification activeBound

theorem MessageFresh.lateReply {reply : Reply} (fresh : MessageFresh state) :
    MessageFresh (Runner.lateReply state turn reply allowLiteralCompletion).1 := by
  unfold Runner.lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact fresh
  split
  · exact fresh
  rename_i absent
  have present : (reply.id, reply.request) ∈ state.awaiting := by simpa using absent
  let current := {state with awaiting := state.awaiting.filter (· != (reply.id, reply.request))}
  have filtered : MessageFresh current := fresh.filterAwaiting _
  split
  · have filteredLost : MessageFresh {current with processLost := true} :=
      filtered.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    exact (abandonStepFresh (turn := turn) (entry := (reply.id, reply.request)) filteredLost (by
      intro id write part issued target
      have member : (id, .ptyWrite write) ∈ state.awaiting := by simpa only [← issued] using present
      obtain ⟨attempt, channel, occurrence⟩ := fresh.awaiting id write part member target
      exact ⟨attempt, .inr ⟨channel, occurrence⟩⟩)).1
  split
  · rename_i write issued
    have earlier : ∀ part, write.target = .message part →
        write.attempt ≤ reply.id.occurrence ∧ reply.id.precedes current.nextId := by
      intro part target
      have member : (reply.id, .ptyWrite write) ∈ state.awaiting := by simpa only [issued] using present
      obtain ⟨attempt, channel, occurrence⟩ := fresh.awaiting reply.id write part member target
      exact ⟨attempt, .inr ⟨channel, occurrence⟩⟩
    have recorded (result : WriteResult) : MessageFresh (recordWrite current reply.id write result).1 :=
      filtered.record earlier
    repeat' first
      | exact fresh
      | exact filtered
      | exact filtered.resolveNotification (fresh.active _ (by assumption)) earlier
      | exact filtered.resolveClosing (fresh.closing _ (by assumption)) earlier
      | exact filtered.resolveEnter earlier
      | exact recorded _
      | exact (recorded _).same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
      | exact humanFresh (recorded _) (by assumption)
      | split
  · exact fresh

private theorem transportHousekeepingFresh (fresh : MessageFresh state) :
    MessageFresh (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _) | split

private theorem transportInsertFresh (fresh : MessageFresh state) :
    MessageFresh (insertMessage state turn row).1 := by
  unfold insertMessage
  split <;> exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)

private theorem transportFoldFresh {α : Type} (items : List α) (initial : State × List Effect)
    (perform : State → α → State × List Effect)
    (step : ∀ state item, MessageFresh state → MessageFresh (perform state item).1)
    (fresh : MessageFresh initial.1) :
    MessageFresh (items.foldl (fun acc item =>
      let emitted := perform acc.1 item
      (emitted.1, acc.2 ++ emitted.2)) initial).1 := by
  induction items generalizing initial with
  | nil => exact fresh
  | cons item rest ih => exact ih _ (step _ item fresh)

theorem MessageFresh.prepareTransport (fresh : MessageFresh state) (allowed : entryAdmissible state turn = true) :
    MessageFresh (Runner.prepareTransport state turn).1 := by
  unfold Runner.prepareTransport
  dsimp only
  split
  · exact fresh.reopen allowed
  apply transportFoldFresh _ _ (fun current reply => Runner.lateReply current turn reply _)
    (fun _ _ => MessageFresh.lateReply)
  apply transportFoldFresh _ _ (fun current row => insertMessage current turn row)
    (fun _ _ => transportInsertFresh)
  have prepared := transportHousekeepingFresh (turn := turn) (fresh.reopen allowed)
  split <;> exact prepared.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)

private theorem closingRequestAttempt {closing : Closing} {write : WriteRequest}
    (selected : closing.request now = some write) : write.attempt = closing.attempt := by
  unfold Closing.request at selected
  split at selected
  · cases selected; rfl
  · contradiction

theorem MessageFresh.serviceClosing (fresh : MessageFresh state) :
    MessageFresh (Runner.serviceClosing state turn).1 := by
  unfold Runner.serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i closing occupied
    have bound := fresh.closing closing occupied
    split
    · exact fresh
    split
    · exact fresh
    split
    · rename_i write selected
      let sent := Runner.request state turn (.ptyWrite write)
      have sentFresh : MessageFresh sent.state := fresh.requestClosing bound selected
      split
      · exact (abandonStepFresh (turn := turn) (entry := (sent.id, .ptyWrite write)) sentFresh (by
          intro id operation part issued target
          obtain ⟨rfl, same⟩ := Prod.mk.inj issued
          cases Request.ptyWrite.inj same
          exact ⟨Nat.le_trans (Nat.le_of_eq (closingRequestAttempt selected)) bound,
            .inr ⟨rfl, Nat.lt_succ_self _⟩⟩)).1
      split
      · rename_i result _
        exact sentFresh.resolveClosing (closing := closing) (id := sent.id) (write := write)
          (Nat.le_trans bound (Nat.le_succ _))
          (by intro _ _; exact ⟨Nat.le_trans (Nat.le_of_eq (closingRequestAttempt selected)) bound,
            .inr ⟨rfl, Nat.lt_succ_self _⟩⟩)
      · exact sentFresh
    · exact ⟨fresh.writes, fresh.awaiting, fresh.active, (by intro _ impossible; cases impossible),
        fresh.enter, fresh.channel⟩
  · exact fresh

theorem MessageFresh.drainTransport (fresh : MessageFresh state) :
    MessageFresh (Runner.drainTransport state turn).1 := by
  unfold Runner.drainTransport
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _) | split

theorem MessageFresh.drainInbox (fresh : MessageFresh state) :
    MessageFresh (Runner.drainInbox state turn).1 := by
  unfold Runner.drainInbox
  split
  · exact fresh
  · exact fresh.drainTransport

theorem MessageFresh.beginStatus (fresh : MessageFresh state) :
    MessageFresh (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    | exact ⟨fresh.writes, fresh.awaiting, fresh.active, fresh.closing,
        (by intro _ impossible; cases impossible), fresh.channel⟩
    | split

private theorem inspectFresh (fresh : MessageFresh state) :
    MessageFresh (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first
    | exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    | exact ⟨fresh.writes, fresh.awaiting, fresh.active, fresh.closing,
        (by intro _ impossible; cases impossible), fresh.channel⟩
    | split

theorem MessageFresh.prepareInbox (fresh : MessageFresh state) :
    MessageFresh (Runner.prepareInbox state turn).state := by
  unfold Runner.prepareInbox
  let closed := Runner.serviceClosing state turn
  let human := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost
    then Runner.forwardHuman closed.1 turn else (closed.1, [])
  have closedFresh : MessageFresh closed.1 := fresh.serviceClosing
  have humanFresh : MessageFresh human.1 := by
    unfold human
    split
    · exact closedFresh.forwardHuman
    · exact closedFresh
  let drained := Runner.drainInbox human.1 turn
  have drainedFresh : MessageFresh drained.1 := humanFresh.drainInbox
  let started := beginInboxStatus drained.1 turn
  have startedFresh : MessageFresh started.1 := by
    unfold started beginInboxStatus
    split
    · exact drainedFresh
    · exact drainedFresh.beginStatus
  let scheduled := schedule started.1.deadlines (started.1.occupied.map (·.part)) turn.now turn.service
  let prepared := {started.1 with deadlines := scheduled.2}
  let editor := inspectEditor prepared
  let inspected := inspectOccupied prepared scheduled.1 editor
  have inspectedFresh : MessageFresh inspected :=
    inspectFresh (startedFresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
  change MessageFresh (if ordinaryBarrierCleared inspected editor
    then {inspected with ordinaryBarrier := none} else inspected)
  split <;> exact inspectedFresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)

private theorem literalRequestAttempt {active : ActiveWrite} {write : WriteRequest}
    (selected : active.request now = some write) : write.attempt = active.attempt := by
  let cutoff := match active.target with
    | .ordinary .. => literalCutoff active.deadline
    | _ => active.deadline
  change (if now < cutoff && active.offset < active.literal.bytes.length then
    some ⟨active.target, .literal, active.attempt, active.offset, active.literal.bytes.drop active.offset⟩
    else none) = some write at selected
  split at selected
  · cases selected; rfl
  · contradiction

set_option maxHeartbeats 1200000 in
theorem MessageFresh.advanceNotification {active : Notification} (fresh : MessageFresh state)
    (bound : active.write.attempt ≤ state.occurrence) :
    MessageFresh (Runner.advanceNotification state turn active echoChecked).1 := by
  let original := Editor.inspect state.scenario.backend state.scenario.role active.initialFrame
  let echoed := original.continuationPrefix (inspectEditor state) active.insertion
      active.echoed (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
  have freshEcho {observed : Notification}
      (accepted : echoed.bind (fun echoed => some {active with echoed}) = some observed) :
      observed.write.attempt ≤ state.occurrence := by
    cases found : echoed with
    | none => rw [found] at accepted; cases accepted
    | some value => rw [found] at accepted; cases accepted; exact bound
  let updated (observed : Notification) :=
    if observed.attemptedAt.isSome then observed else {observed with attemptedAt := some turn.wallStamp}
  let staged (observed : Notification) :=
    let attemptEvidence := (updated observed).attemptedAt.map fun attemptedAt =>
      (⟨(updated observed).reservation, attemptedAt⟩ : Queue.Attempt)
    {state with notification := some (updated observed), attemptEvidence}
  let exchange (observed : Notification) (write : WriteRequest)
      (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked) :=
    Runner.request (staged observed) turn (.ptyWrite write) (some preview)
  have issued {observed : Notification} {write : WriteRequest}
      (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)
      (originalBound : observed.write.attempt ≤ state.occurrence)
      (selected : observed.write.request turn.now = some write) :
      let sent := exchange observed write preview
      MessageFresh sent.state ∧
        MessageFresh (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write)) ∧
        ∀ result, MessageFresh
          (resolveNotificationWrite sent.state turn (updated observed) sent.id write result).1 := by
    have updatedBound : (updated observed).write.attempt ≤ (staged observed).occurrence := by
      unfold updated
      split <;> exact originalBound
    have stagedFresh : MessageFresh (staged observed) :=
      (replaceNotificationFresh fresh updatedBound).same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    let sent := exchange observed write preview
    have sentFresh : MessageFresh sent.state := stagedFresh.request (by
      intro candidate _ requested _
      have same := Request.ptyWrite.inj requested
      subst candidate
      exact Nat.le_trans (Nat.le_of_eq (literalRequestAttempt selected)) originalBound)
    have ordered : write.attempt ≤ sent.id.occurrence ∧ sent.id.precedes sent.state.nextId :=
      ⟨Nat.le_trans (Nat.le_of_eq (literalRequestAttempt selected)) originalBound,
        .inr ⟨rfl, Nat.lt_succ_self _⟩⟩
    have abandoned := (abandonStepFresh (turn := turn) (entry := (sent.id, .ptyWrite write)) sentFresh (by
      intro id candidate part issued _
      obtain ⟨rfl, same⟩ := Prod.mk.inj issued
      cases Request.ptyWrite.inj same
      exact ordered)).1
    refine ⟨sentFresh, abandoned, ?_⟩
    intro result
    exact sentFresh.resolveNotification (active := updated observed)
      (Nat.le_trans updatedBound (Nat.le_succ _))
      (by intro _ _; exact ordered)
  unfold Runner.advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact fresh
  split
  · split
    · exact journalFresh (fenceFresh (state := state) (owner := state.scenario.owner) fresh)
    · exact fresh
  split
  · split
    · exact fresh.stopNotification bound
    · exact fresh
  split
  · exact journalFresh (fenceFresh (state := state) (owner := state.scenario.owner) fresh)
  · rename_i unready validated
    have verified : turn.owner = .verified state.scenario.owner := by
      have unowned : ¬(!state.owns turn) = true := by assumption
      by_cases different : turn.owner = .verified state.scenario.owner
      · exact different
      · exact False.elim (unowned (by simp [State.owns, different]))
    have exclusive : turn.paneLocked = true := by
      cases held : turn.paneLocked with
      | true => rfl
      | false => exact False.elim (unready (by simp [held]))
    let preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked :=
      ⟨active.reservation, state.queued, state.queueSnapshot, validated, verified, exclusive⟩
    split
    · split
      · rename_i write selected
        have sent := issued preview bound selected
        change MessageFresh
          (if (exchange active write preview).response == .processLost then (_ : State × List Effect) else _).1
        split
        · exact sent.2.1
        split
        · exact sent.2.2 _
        · exact sent.1
      · exact fresh.stopNotification bound
    · split
      · rename_i observed accepted
        have observedBound := freshEcho accepted
        split
        · rename_i write selected
          have sent := issued preview observedBound selected
          change MessageFresh
            (if (exchange observed write preview).response == .processLost then (_ : State × List Effect) else _).1
          split
          · exact sent.2.1
          split
          · exact sent.2.2 _
          · exact sent.1
        · exact fresh.stopNotification observedBound
      · exact fresh.stopNotification bound

private theorem startPartFresh {insertion : String} (fresh : MessageFresh state) :
    MessageFresh (startPart state turn frozen insertion).1 := by
  unfold startPart
  apply MessageFresh.advanceNotification
  · exact fresh.stage rfl
  · exact Nat.le_refl _

private theorem startNotificationFresh (fresh : MessageFresh state) :
    MessageFresh (startNotification state turn editor).1 := by
  have reserve (reservation : Queue.Reservation) :
      MessageFresh (Runner.request state turn (.reserve state.scenario.owner reservation)).state :=
    fresh.request (by intro _ _ impossible _; cases impossible)
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact fresh
    | exact startPartFresh fresh
    | exact reserve _
    | (apply startPartFresh; apply journalFresh
       exact (reserve _).same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
    | (apply journalFresh; apply fenceFresh
       exact (reserve _).same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
    | split

theorem MessageFresh.serviceOrdinary (fresh : MessageFresh state) :
    MessageFresh (Runner.serviceOrdinary state turn editor notificationOwns).1 := by
  by_cases blocked :
      (state.scenario.role != .member || !turn.service || state.transportStopped || state.processLost) = true
  · rw [Runner.serviceOrdinary, ite_eq_left blocked]
    exact fresh
  let context := ordinaryContext state turn editor notificationOwns
  cases observed : InputService.service state.input context (ordinaryRequestTurn context turn) with
  | error cause =>
    rw [Runner.serviceOrdinary, ite_eq_right blocked, observed]
    exact fresh
  | ok output =>
    obtain ⟨input, effects, writes⟩ := output
    rw [Runner.serviceOrdinary, ite_eq_right blocked, observed]
    have ordinary := List.filter_eq_self.mp (Frame.service_write_projection observed).1
    let count := effects.countP (fun effect => match effect with | .request .. => true | _ => false)
    have monotone : state.occurrence ≤ state.occurrence + count := Nat.le_add_right _ _
    refine ⟨?_, ?_, ?_, ?_, ?_, fresh.channel⟩
    · intro record member part target
      change record ∈ state.writes ++ writes at member
      rcases List.mem_append.mp member with earlier | appended
      · obtain ⟨attempt, issued⟩ := fresh.writes record earlier part target
        refine ⟨attempt, ?_⟩
        rcases issued with previous | current
        · exact .inl previous
        · exact .inr ⟨current.1, Nat.lt_of_lt_of_le current.2 monotone⟩
      · have addressed := ordinary record appended
        simp only [target, Frame.isOrdinary] at addressed
        contradiction
    · intro id write part member target
      obtain ⟨attempt, channel, issued⟩ := fresh.awaiting id write part member target
      exact ⟨attempt, channel, Nat.lt_of_lt_of_le issued monotone⟩
    · intro active present
      exact Nat.le_trans (fresh.active active present) monotone
    · intro closing present
      exact Nat.le_trans (fresh.closing closing present) monotone
    · intro authority present
      exact Nat.le_trans (fresh.enter authority present) monotone

theorem MessageFresh.serviceEnter (fresh : MessageFresh state) :
    MessageFresh (Runner.serviceEnter state turn due editor).1 := by
  unfold Runner.serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i authority present
    have attempt := fresh.enter authority present
    let role := if state.scenario.role == .member then Detector.Role.member else .director
    let submit := (Detector.submissionPlan state.scenario.backend role .prompt).submit
    let write : WriteRequest := ⟨.message authority.part, .submit, authority.attempt, 0, submit⟩
    let sent := Runner.request state turn (.ptyWrite write)
    have sentFresh : MessageFresh sent.state := fresh.request (by
      intro candidate _ issued _
      have same := Request.ptyWrite.inj issued
      subst candidate
      exact attempt)
    have recorded (result : WriteResult) : MessageFresh (Runner.resolveEnter sent.state turn sent.id write result) :=
      sentFresh.resolveEnter (id := sent.id) (by intro _ _; exact ⟨attempt, .inr ⟨rfl, Nat.lt_succ_self _⟩⟩)
    have updated (quiet : Option (QuietDraft × Nat)) :
        MessageFresh {state with enter := some {authority with quiet}} := by
      refine ⟨fresh.writes, fresh.awaiting, fresh.active, fresh.closing, ?_, fresh.channel⟩
      intro current found
      change some {authority with quiet} = some current at found
      cases found
      exact attempt
    have noEnter : MessageFresh {state with enter := none} :=
      ⟨fresh.writes, fresh.awaiting, fresh.active, fresh.closing, by simp, fresh.channel⟩
    repeat' first
      | exact fresh
      | exact updated _
      | exact noEnter
      | exact sentFresh
      | exact recorded _
      | split
  · exact fresh

private theorem pendingFresh (fresh : MessageFresh state) :
    MessageFresh (servicePending state turn due).1 := by
  have allocated {operation : Request} (issued : accountingRequest state turn due = some operation) :
      MessageFresh (Runner.request state turn operation).state := by
    apply fresh.request
    intro candidate _ requestType _
    rw [requestType] at issued
    unfold accountingRequest at issued
    cases prior : state.pending with
    | none => simp [prior] at issued
    | some pending =>
      rw [prior] at issued
      dsimp only [Bind.bind, Option.bind] at issued
      split at issued <;> cases issued
  unfold servicePending
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact fresh
    | exact journalFresh (fenceFresh (state := state) fresh)
    | exact journalFresh (accountFresh (allocated (by assumption)))
    | split

private theorem mandatoryFresh {prepared : PreparedInbox} (fresh : MessageFresh prepared.state) :
    MessageFresh (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  have sent : MessageFresh (Runner.request prepared.state turn (.account pending 0)).state :=
    fresh.request (by intro _ _ impossible _; cases impossible)
  exact (journalFresh (accountFresh sent)).serviceOrdinary

private theorem inboxFresh {prepared : PreparedInbox} (fresh : MessageFresh prepared.state) :
    MessageFresh (serviceInbox prepared turn).1 := by
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [serviceInbox, Id.run, Pure.pure]
  split
  · exact fresh
  split
  · exact (pendingFresh fresh).serviceOrdinary
  split
  · split
    · exact fresh.serviceOrdinary
    · exact fresh
  split
  · exact fresh.serviceOrdinary
  have entered := fresh.serviceEnter (turn := turn) (due := due) (editor := editor)
  split
  · exact entered
  have served := entered.serviceOrdinary (turn := turn) (editor := editor)
    (notificationOwns := (serviceEnter state turn due editor).1.notification.isSome ||
      (serviceEnter state turn due editor).1.occupied.isSome ||
      (serviceEnter state turn due editor).1.frozen.isSome)
  split
  · exact served
  split
  · rename_i active available
    exact served.advanceNotification (served.active active available)
  split
  · exact startNotificationFresh served
  · exact served

private theorem finishProcessLossFresh (fresh : MessageFresh state) :
    MessageFresh (finishProcessLoss state turn) := by
  have abandoned := (fresh.abandon (turn := turn)).1
  exact ⟨abandoned.writes, abandoned.awaiting, (by intro _ impossible; cases impossible),
    (by intro _ impossible; cases impossible), (by intro _ impossible; cases impossible), abandoned.channel⟩

private theorem shutdownFresh (fresh : MessageFresh state) :
    MessageFresh (shutdown state turn).1 := by
  let canceled := abandonOutstanding state turn
  let stopped := shutdownOrdinary canceled turn
  let updated := {canceled with input := stopped.input, occurrence := stopped.occurrence}
  have abandoned : MessageFresh canceled := (fresh.abandon (turn := turn)).1
  have monotone : canceled.occurrence ≤ updated.occurrence := shutdownOrdinary_occurrence canceled turn
  have ready : MessageFresh updated := by
    refine ⟨abandoned.writes.transport rfl ?_, ?_, ?_, ?_, ?_, abandoned.channel⟩
    · rcases Nat.eq_or_lt_of_le monotone with same | later
      · exact .inl (congrArg (RequestId.mk canceled.requestChannel) same)
      · exact .inr (.inr ⟨rfl, later⟩)
    · intro id write part present target
      obtain ⟨attempt, channel, issued⟩ := abandoned.awaiting id write part present target
      exact ⟨attempt, channel, Nat.lt_of_lt_of_le issued monotone⟩
    · intro active present
      exact Nat.le_trans (abandoned.active active present) monotone
    · intro closing present
      exact Nat.le_trans (abandoned.closing closing present) monotone
    · intro enter present
      exact Nat.le_trans (abandoned.enter enter present) monotone
  unfold shutdown
  dsimp only
  split
  · exact finishProcessLossFresh ready
  · exact ⟨ready.writes, ready.awaiting, (by intro _ impossible; cases impossible),
      (by intro _ impossible; cases impossible), (by intro _ impossible; cases impossible), ready.channel⟩

private theorem finishFresh (fresh : MessageFresh state) :
    MessageFresh (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishProcessLossFresh fresh
  split
  · have stopped := fresh.beginStatus (turn := {turn with shutdown := true})
    exact stopped.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
  · unfold finishDirectorStatus
    dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
    repeat' first | exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _) | split

theorem MessageFresh.service (fresh : MessageFresh state) (allowed : entryAdmissible state turn = true) :
    MessageFresh (Runner.service state turn).1 := by
  unfold Runner.service
  dsimp only
  have transported := fresh.prepareTransport allowed
  split
  · exact finishProcessLossFresh transported
  split
  · exact shutdownFresh transported.beginStatus
  have prepared := transported.prepareInbox (turn := turn)
  apply finishFresh
  split
  · exact mandatoryFresh prepared
  · exact inboxFresh prepared

theorem step_messageFresh {before after : State} {turn : Turn} {effects : List Effect}
    (fresh : MessageFresh before) (advanced : step before turn effects after) :
    MessageFresh after := by
  by_cases allowed : admissible before turn = true
  · have stepped : (Except.ok (service before turn) : Except String (State × List Effect)) =
        .ok (after, effects) := by
      simpa only [step, evaluate, allowed, ite_true] using advanced
    have admitted : entryAdmissible before turn = true := (Bool.and_eq_true_iff.mp allowed).1
    have target : (service before turn).1 = after := congrArg Prod.fst (Except.ok.inj stepped)
    exact target ▸ fresh.service admitted
  · simp [step, evaluate, allowed] at advanced

theorem Reachable.messageFresh (reached : Reachable turns effects state) : MessageFresh state := by
  induction reached with
  | initial created => exact MessageFresh.created created
  | extend _ advanced ih => exact step_messageFresh ih advanced

attribute [spec_entry] MessageWriteOrder MessageWriteOrder.freshPreview MessageFresh.stagePreview MessageFresh.reopen
  MessageFresh.prepareTransport MessageFresh.prepareInbox step_messageFresh Reachable.messageFresh

end Runner
