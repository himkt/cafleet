import Spec.Runner.Frame
import Spec.Runner.Message.Dispatch
import Spec.Runner.Message.Lineage
import Spec.Runner.Message.TargetsCore

namespace Runner

theorem nextId_progress {before after : State}
    (channel : after.requestChannel = before.requestChannel)
    (occurrence : before.occurrence ≤ after.occurrence) :
    before.nextId = after.nextId ∨ before.nextId.precedes after.nextId := by
  rcases Nat.eq_or_lt_of_le occurrence with same | later
  · left
    simp only [State.nextId, channel, same]
  · exact .inr (.inr ⟨channel.symm, later⟩)

private theorem precedes_progress {id before after : RequestId}
    (issued : id.precedes before) (progress : before = after ∨ before.precedes after) :
    id.precedes after := by
  rcases progress with rfl | later
  · exact issued
  · exact RequestId.precedes_trans issued later

theorem MessageWriteOrder.transport {before after : State} (ordered : MessageWriteOrder before)
    (writes : after.writes = before.writes)
    (progress : before.nextId = after.nextId ∨ before.nextId.precedes after.nextId) :
    MessageWriteOrder after := by
  intro record member notificationDestination target
  rw [writes] at member
  obtain ⟨attempt, issued⟩ := ordered record member notificationDestination target
  exact ⟨attempt, precedes_progress issued progress⟩

theorem MessageWriteOrder.record {id : RequestId} (ordered : MessageWriteOrder state)
    (issued : ∀ notificationDestination, write.target = .message notificationDestination →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageWriteOrder (recordWrite state id write result).1 := by
  intro record member notificationDestination target
  simp only [recordWrite, List.mem_append, List.mem_singleton] at member
  rcases member with prior | rfl
  · exact ordered record prior notificationDestination target
  · exact issued notificationDestination target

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

private theorem MessageFresh.advanceOccurrence {before after : State} (fresh : MessageFresh before)
    (writes : ∀ record ∈ after.writes, (∃ key, record.request.target = .message key) →
      record ∈ before.writes)
    (awaiting : after.awaiting = before.awaiting) (notification : after.notification = before.notification)
    (closing : after.closing = before.closing) (enter : after.enter = before.enter)
    (channel : after.requestChannel = before.requestChannel)
    (occurrence : before.occurrence ≤ after.occurrence)
    (invocation : before.scenario.invocation ≤ after.scenario.invocation) : MessageFresh after := by
  refine ⟨?_, ?_, ?_, ?_, ?_, channel ▸ Nat.le_trans fresh.channel invocation⟩
  · intro record member key target
    obtain ⟨attempt, issued⟩ := fresh.writes record (writes record member ⟨key, target⟩) key target
    exact ⟨attempt, precedes_progress issued (nextId_progress channel occurrence)⟩
  · intro id write key member target
    obtain ⟨attempt, sameChannel, issued⟩ := fresh.awaiting id write key (awaiting ▸ member) target
    exact ⟨attempt, sameChannel.trans channel.symm, Nat.lt_of_lt_of_le issued occurrence⟩
  · intro active found
    exact Nat.le_trans (fresh.active active (notification ▸ found)) occurrence
  · intro closer found
    exact Nat.le_trans (fresh.closing closer (closing ▸ found)) occurrence
  · intro authority found
    exact Nat.le_trans (fresh.enter authority (enter ▸ found)) occurrence

private theorem MessageFresh.requestWithDue
    {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (fresh : MessageFresh state)
    (attempt : ∀ write notificationDestination, operation = .ptyWrite write → write.target = .message notificationDestination →
      write.attempt ≤ state.occurrence) (due : Due) :
    MessageFresh (request state turn operation preview (due := due)).state := by
  have ordered : MessageWriteOrder (request state turn operation preview (due := due)).state :=
    fresh.writes.transport rfl (.inr (.inr ⟨rfl, Nat.lt_succ_self _⟩))
  refine ⟨ordered, ?_, ?_, ?_, ?_, fresh.channel⟩
  · intro id write notificationDestination member target
    let response := (turn.replies.find? (fun entry => entry.id == state.nextId &&
      entry.request == operation)).elim Response.noResponse (·.response)
    change (id, Request.ptyWrite write) ∈
      (if response == .outstanding then state.awaiting ++ [(state.nextId, operation)] else state.awaiting) at member
    have earlier (present : (id, Request.ptyWrite write) ∈ state.awaiting) :
        write.attempt ≤ id.occurrence ∧ id.invocation = state.requestChannel ∧
          id.occurrence < state.occurrence + 1 := by
      obtain ⟨stage, channel, issued⟩ := fresh.awaiting id write notificationDestination present target
      exact ⟨stage, channel, Nat.lt_trans issued (Nat.lt_succ_self _)⟩
    split at member
    · simp only [List.mem_append, List.mem_singleton] at member
      rcases member with prior | allocated
      · exact earlier prior
      · obtain ⟨issued, sameRequest⟩ := Prod.mk.inj allocated
        subst id
        exact ⟨attempt write notificationDestination sameRequest.symm target, rfl, Nat.lt_succ_self _⟩
    · exact earlier member
  · intro active found
    exact Nat.le_trans (fresh.active active found) (Nat.le_succ _)
  · intro closing found
    exact Nat.le_trans (fresh.closing closing found) (Nat.le_succ _)
  · intro enter found
    exact Nat.le_trans (fresh.enter enter found) (Nat.le_succ _)

theorem MessageFresh.request {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (fresh : MessageFresh state)
    (attempt : ∀ write notificationDestination, operation = .ptyWrite write → write.target = .message notificationDestination →
      write.attempt ≤ state.occurrence) :
    MessageFresh (request state turn operation preview).state :=
  fresh.requestWithDue attempt ⟨false, false⟩

theorem MessageFresh.record {id : RequestId} (fresh : MessageFresh state)
    (issued : ∀ notificationDestination, write.target = .message notificationDestination →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageFresh (recordWrite state id write result).1 :=
  ⟨fresh.writes.record issued, fresh.awaiting, fresh.active, fresh.closing, fresh.enter, fresh.channel⟩

private theorem replaceNotificationFresh {active : Notification} (fresh : MessageFresh state)
    (attempt : active.write.attempt ≤ state.occurrence) :
    MessageFresh {state with delivery := .writing active} := by
  exact ⟨fresh.writes, fresh.awaiting,
    by simpa [State.notification, DeliveryState.notification] using attempt,
    (by intro _ impossible; cases impossible), fresh.enter, fresh.channel⟩

private theorem MessageFresh.replaceInactive {delivery : DeliveryState} (fresh : MessageFresh state)
    (inactive : delivery.notification = none) (noClosing : delivery.closing = none) :
    MessageFresh {state with delivery} :=
  ⟨fresh.writes, fresh.awaiting, by simp [State.notification, inactive],
    by simp [State.closing, noClosing], fresh.enter, fresh.channel⟩

private theorem MessageFresh.clearEnter (fresh : MessageFresh state) :
    MessageFresh {state with enter := none} :=
  ⟨fresh.writes, fresh.awaiting, fresh.active, fresh.closing, by simp, fresh.channel⟩

theorem MessageFresh.filterAwaiting (fresh : MessageFresh state) (keep : RequestId × Request → Bool) :
    MessageFresh {state with awaiting := state.awaiting.filter keep} := by
  refine ⟨fresh.writes, ?_, fresh.active, fresh.closing, fresh.enter, fresh.channel⟩
  intro id write notificationDestination member target
  exact fresh.awaiting id write notificationDestination (List.mem_filter.mp member).1 target

theorem MessageFresh.requestLiteral {active : ActiveWrite} {write : WriteRequest}
    {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (fresh : MessageFresh state) (attempt : active.attempt ≤ state.occurrence)
    (selected : active.request turn.now = some write) :
    MessageFresh (Runner.request state turn (.ptyWrite write) preview).state := by
  apply fresh.request
  intro candidate _ issued _
  have same : write = candidate := Request.ptyWrite.inj issued
  subst candidate
  rwa [(ActiveWrite.request_matches selected).2.2.1]

private theorem closingRequestAttempt {closing : Closing} {write : WriteRequest}
    (selected : closing.request now = some write) : write.attempt = closing.attempt := by
  unfold Closing.request at selected
  split at selected
  · cases selected; rfl
  · contradiction

theorem MessageFresh.requestClosing {closing : Closing} {write : WriteRequest}
    (fresh : MessageFresh state) (attempt : closing.attempt ≤ state.occurrence)
    (selected : closing.request turn.now = some write) :
    MessageFresh (Runner.request state turn (.ptyWrite write)).state := by
  apply fresh.request
  intro candidate _ issued _
  have same : write = candidate := Request.ptyWrite.inj issued
  subst candidate
  rwa [closingRequestAttempt selected]

theorem MessageFresh.created {state : State} (created : create scenario = .ok state) :
    MessageFresh state := by
  obtain ⟨_, _, rfl⟩ := create_eq created
  refine ⟨by simp [MessageWriteOrder], by simp [AwaitingMessageOrder], ?_, ?_, ?_, Nat.le_refl _⟩
  all_goals (intro _ impossible; cases impossible)

private theorem abandonStepFresh {entry : RequestId × Request} (fresh : MessageFresh state)
    (issued : ∀ id write notificationDestination, entry = (id, Request.ptyWrite write) → write.target = .message notificationDestination →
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
    refine ⟨⟨recorded.writes, recorded.awaiting, ?_, ?_, recorded.enter, recorded.channel⟩, rfl⟩
    · intro active present
      change (state.delivery.abandon write).notification = some active at present
      rw [DeliveryState.abandon_notification] at present
      change state.notification.map _ = some active at present
      cases previous : state.notification with
      | none => simp [previous] at present
      | some old =>
        have oldAttempt := fresh.active old previous
        rw [previous] at present
        simp only [Option.map_some, Option.some.injEq] at present
        split at present <;> cases present <;> exact oldAttempt
    · intro closing present
      change (state.delivery.abandon write).closing = some closing at present
      rw [DeliveryState.abandon_closing] at present
      exact fresh.closing closing present

theorem MessageFresh.abandon (fresh : MessageFresh state) :
    MessageFresh (abandonOutstanding state turn) ∧
      (abandonOutstanding state turn).nextId = state.nextId := by
  have loop (entries : List (RequestId × Request)) (before : State) (valid : MessageFresh before)
      (issued : ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ entries → write.target = .message notificationDestination →
        write.attempt ≤ id.occurrence ∧ id.precedes before.nextId) :
      MessageFresh (entries.foldl (abandonOutstandingStep turn) before) ∧
        (entries.foldl (abandonOutstandingStep turn) before).nextId = before.nextId := by
    induction entries generalizing before with
    | nil => exact ⟨valid, rfl⟩
    | cons entry rest ih =>
      have first := abandonStepFresh (turn := turn) valid (entry := entry) (by
        intro id write notificationDestination same target
        exact issued id write notificationDestination (List.mem_cons.mpr (.inl same.symm)) target)
      have remaining := ih _ first.1 (by
        intro id write notificationDestination prior target
        rw [first.2]
        exact issued id write notificationDestination (.tail _ prior) target)
      exact ⟨remaining.1, remaining.2.trans first.2⟩
  exact loop state.awaiting {state with awaiting := []}
    ⟨fresh.writes, by simp [AwaitingMessageOrder], fresh.active, fresh.closing, fresh.enter, fresh.channel⟩
    (fun id write notificationDestination member target =>
      let ordered := fresh.awaiting id write notificationDestination member target
      ⟨ordered.1, .inr ordered.2⟩)

theorem entryAdmissible_reopenInvocation {scenario : Scenario}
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
    have later := entryAdmissible_reopenInvocation allowed opened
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
    intro other notificationDestination issued target
    cases Request.ptyWrite.inj issued
    contradiction)
  have recorded (result : WriteResult) : MessageFresh (recordWrite sent.state sent.id write result).1 :=
    ready.record (by intro notificationDestination impossible; contradiction)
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
    (issued : ∀ notificationDestination, write.target = .message notificationDestination →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageFresh (Runner.resolveClosing state turn closing id write result).1 := by
  let logged := recordWrite state id write result
  have recorded : MessageFresh logged.1 := fresh.record issued
  unfold Runner.resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i next resumed
    refine ⟨recorded.writes, recorded.awaiting, (by intro _ impossible; cases impossible),
      ?_, recorded.enter, recorded.channel⟩
    intro closer present
    change some next = some closer at present
    cases present
    exact (resumedAttempt resumed).symm ▸ attempt
  all_goals exact
    ⟨recorded.writes, recorded.awaiting, (by intro _ impossible; cases impossible),
      (by intro _ impossible; cases impossible), recorded.enter, recorded.channel⟩

private theorem journalFresh {before after : State} {action : MessageAction}
    {rows : MessageRows before.queued action after.queued} (fresh : MessageFresh after) :
    MessageFresh (journal before after turn action rows) :=
  fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)

theorem MessageFresh.resolveEnter {id : RequestId} (fresh : MessageFresh state)
    (issued : ∀ notificationDestination, write.target = .message notificationDestination →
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
      else some {old with zeroAttempts := old.zeroAttempts + 1}) = some authority at present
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
  ⟨fresh.writes, fresh.awaiting, (by intro _ impossible; cases impossible), fresh.closing,
    by simp [fence], fresh.channel⟩

private theorem accountFresh (fresh : MessageFresh state) :
    MessageFresh (applyAccounting state pending response).1 := by
  unfold applyAccounting
  have fenced := fenceFresh (owner := pending.owner) fresh
  have cleared := fresh.replaceInactive (delivery := .unreserved none) rfl rfl
  repeat' first
    | exact fenced
    | exact fresh
    | exact cleared.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    | (apply fenceFresh; exact cleared.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
    | split

theorem MessageFresh.completeNotification {active : Notification} (fresh : MessageFresh state)
    (attempt : active.write.attempt ≤ state.occurrence) :
    MessageFresh (Runner.completeNotification state turn active notificationDestination).1 := by
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
  let enter := notificationEnterAuthority state active notificationDestination
  let installed := journal state
    {state with delivery := .accounting pending active.plan, occupied := some { target := notificationDestination }, enter}
    turn (.complete pending)
  have installedFresh : MessageFresh installed := by
    refine ⟨fresh.writes, fresh.awaiting, (by intro _ impossible; cases impossible),
      (by intro _ impossible; cases impossible), ?_, fresh.channel⟩
    intro authority present
    change enter = some authority at present
    rw [(notificationEnterAuthority_fields present).2]
    exact attempt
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
        | .message notificationDestination => {next with occupied := some { target := notificationDestination }, enter := none}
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
        | .ok closing => ({next with delivery := .unreserved closing }, sent.effect :: recorded)
        | .error cause => (journalCrash next {next with status := .completed 1} turn,
            sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · rename_i result accepted
      refine ⟨valid.1.writes, valid.1.awaiting, (by intro _ impossible; cases impossible),
        ?_, valid.1.enter, valid.1.channel⟩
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
  have released : ready {sent.state with delivery := .unreserved none} :=
    ⟨sentFresh.replaceInactive rfl rfl, sentBound⟩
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

theorem MessageFresh.resolveNotification {id : RequestId} {active : Notification}
    (fresh : MessageFresh state) (activeBound : active.write.attempt ≤ state.occurrence)
    (issued : ∀ notificationDestination, write.target = .message notificationDestination →
      write.attempt ≤ id.occurrence ∧ id.precedes state.nextId) :
    MessageFresh (resolveNotificationWrite state turn active id write result).1 := by
  let logged := recordWrite state id write result
  have recorded : MessageFresh logged.1 := fresh.record issued
  unfold resolveNotificationWrite
  split
  · rename_i next advanced
    let updated := {active with write := next, effective := active.effective || logged.2.possiblyEffective}
    have same : next.attempt = active.write.attempt := (ActiveWrite.advance_fields advanced).2.1
    have bound : updated.write.attempt ≤ logged.1.occurrence := same.symm ▸ activeBound
    exact journalFresh (replaceNotificationFresh (state := logged.1) recorded bound)
  · rename_i next advanced
    let updated := {active with write := next, effective := true}
    let staged := journal state {logged.1 with delivery := .writing updated} turn (.write logged.2)
    have same : next.attempt = active.write.attempt := (ActiveWrite.advance_fields advanced).2.1
    have bound : updated.write.attempt ≤ staged.occurrence := same.symm ▸ activeBound
    have ready : MessageFresh staged :=
      journalFresh (replaceNotificationFresh (state := logged.1) recorded bound)
    cases target : write.target
    case message notificationDestination => exact ready.completeNotification bound
    all_goals exact ready
  · let updated := {active with effective := active.effective || logged.2.possiblyEffective}
    let staged := journal state {logged.1 with delivery := .writing updated} turn (.write logged.2)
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
      intro id write notificationDestination issued target
      have member : (id, .ptyWrite write) ∈ state.awaiting := by simpa only [← issued] using present
      obtain ⟨attempt, channel, occurrence⟩ := fresh.awaiting id write notificationDestination member target
      exact ⟨attempt, .inr ⟨channel, occurrence⟩⟩)).1
  split
  · rename_i write issued
    have earlier : ∀ notificationDestination, write.target = .message notificationDestination →
        write.attempt ≤ reply.id.occurrence ∧ reply.id.precedes current.nextId := by
      intro notificationDestination target
      have member : (reply.id, .ptyWrite write) ∈ state.awaiting := by simpa only [issued] using present
      obtain ⟨attempt, channel, occurrence⟩ := fresh.awaiting reply.id write notificationDestination member target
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

private theorem ingestFresh (fresh : MessageFresh state) : MessageFresh (ingest state turn).1 := by
  refine ⟨fresh.writes, fresh.awaiting, fresh.active, fresh.closing, ?_, fresh.channel⟩
  intro authority installed
  dsimp [ingest] at installed
  split at installed <;> first | contradiction | exact fresh.enter authority installed

theorem MessageFresh.prepareTransport (fresh : MessageFresh state) (allowed : entryAdmissible state turn = true) :
    MessageFresh (Runner.prepareTransport state turn).1 :=
  prepareTransport_preserves MessageFresh (fresh.reopen allowed)
    (fun _ => transportHousekeepingFresh) (fun _ => ingestFresh)
    (fun _ valid => valid.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
    (fun _ _ => transportInsertFresh) (fun _ _ => MessageFresh.lateReply)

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
          intro id operation notificationDestination issued target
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
    · exact (fresh.replaceInactive (delivery := .unreserved none) rfl rfl).same
        rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
  · exact fresh

theorem MessageFresh.drainTransport (fresh : MessageFresh state) :
    MessageFresh (Runner.drainTransport state turn).1 := by
  unfold Runner.drainTransport
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact fresh
    | (refine ⟨fresh.writes, fresh.awaiting, fresh.active, fresh.closing, ?_, fresh.channel⟩
       intro authority installed
       dsimp only at installed
       split at installed <;> first | contradiction | exact fresh.enter authority installed)
    | split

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
    | exact fresh.clearEnter.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    | split

private theorem inspectFresh (fresh : MessageFresh state) :
    MessageFresh (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first
    | exact fresh.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    | exact fresh.clearEnter.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    | split

theorem MessageFresh.prepareInbox (fresh : MessageFresh state) :
    MessageFresh (Runner.prepareInbox state turn).state :=
  prepareInbox_preserves MessageFresh fresh (fun _ => MessageFresh.serviceClosing)
    (fun _ => MessageFresh.forwardHuman) (fun _ => MessageFresh.drainTransport)
    (fun _ => MessageFresh.beginStatus) (fun _ _ valid => valid.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
    (fun _ _ _ => inspectFresh) (fun _ valid => valid.same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))

theorem MessageFresh.advanceNotification {active : Notification} (fresh : MessageFresh state)
    (bound : active.write.attempt ≤ state.occurrence) :
    MessageFresh (Runner.advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_preserves state turn active echoChecked MessageFresh fresh
  · exact journalFresh (fenceFresh (state := state) (owner := state.scenario.owner) fresh)
  · exact fresh.stopNotification bound
  · intro stamped write preview _ same selected evidence sent
    have stampedBound : stamped.write.attempt ≤ state.occurrence := by rwa [same]
    have staged : MessageFresh { state with delivery := .writing stamped, attemptEvidence := evidence } :=
      (replaceNotificationFresh fresh stampedBound).same rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _)
    have next : MessageFresh sent.state := staged.requestLiteral bound selected
    have ordered : write.attempt ≤ sent.id.occurrence ∧ sent.id.precedes sent.state.nextId :=
      ⟨Nat.le_trans (Nat.le_of_eq (ActiveWrite.request_matches selected).2.2.1) bound,
        .inr ⟨rfl, Nat.lt_succ_self _⟩⟩
    refine ⟨next, ?_, fun _ => next.resolveNotification (Nat.le_trans stampedBound (Nat.le_succ _))
      (fun _ _ => ordered)⟩
    apply (abandonStepFresh (turn := turn) (entry := (sent.id, .ptyWrite write)) next ?_).1
    intro id candidate _ issued _
    obtain ⟨rfl, sameRequest⟩ := Prod.mk.inj issued
    cases Request.ptyWrite.inj sameRequest
    exact ordered

private theorem startLiteralFresh {insertion : String} (fresh : MessageFresh state) :
    MessageFresh (startLiteral state turn frozen insertion).1 := by
  unfold startLiteral
  apply MessageFresh.advanceNotification
  · exact replaceNotificationFresh fresh (Nat.le_refl _)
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
    | exact startLiteralFresh fresh
    | exact reserve _
    | (apply startLiteralFresh; apply journalFresh
       exact ((reserve _).replaceInactive (delivery := .reserved _) rfl rfl).same
         rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
    | (apply journalFresh; apply fenceFresh
       exact ((reserve _).replaceInactive (delivery := .reserved _) rfl rfl).same
         rfl rfl rfl rfl rfl rfl rfl (Nat.le_refl _))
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
    refine fresh.advanceOccurrence ?_ rfl rfl rfl rfl rfl (Nat.le_add_right _ _) (Nat.le_refl _)
    intro record member ⟨key, target⟩
    rcases List.mem_append.mp member with earlier | appended
    · exact earlier
    · have addressed := ordinary record appended
      simp only [target, Frame.isOrdinary] at addressed
      contradiction

theorem MessageFresh.serviceEnter (fresh : MessageFresh state) :
    MessageFresh (Runner.serviceEnter state turn due editor).1 := by
  unfold Runner.serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i authority present
    have attempt := fresh.enter authority present
    let role := if state.scenario.role == .member then Detector.Role.member else .director
    let submit := (Detector.submissionPlan state.scenario.backend role .prompt).submit
    let write : WriteRequest := ⟨.message authority.target, .submit, authority.attempt, 0, submit⟩
    let sent := Runner.request state turn (.ptyWrite write) (due := due)
    have sentFresh : MessageFresh sent.state := fresh.requestWithDue (due := due) (by
      intro candidate _ issued _
      have same := Request.ptyWrite.inj issued
      subst candidate
      exact attempt)
    have recorded (result : WriteResult) : MessageFresh (Runner.resolveEnter sent.state turn sent.id write result) :=
      sentFresh.resolveEnter (id := sent.id) (by intro _ _; exact ⟨attempt, .inr ⟨rfl, Nat.lt_succ_self _⟩⟩)
    repeat' first
      | exact fresh
      | exact fresh.clearEnter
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

theorem serviceInbox_preserves {prepared : PreparedInbox} (invariant : State → Prop)
    (pending : ∀ current due, invariant current → invariant (servicePending current turn due).1)
    (ordinary : ∀ current editor owns, invariant current → invariant (Runner.serviceOrdinary current turn editor owns).1)
    (enter : ∀ current due editor, invariant current → invariant (Runner.serviceEnter current turn due editor).1)
    (advance : ∀ current active, current.notification = some active → invariant current →
      invariant (Runner.advanceNotification current turn active false).1)
    (start : ∀ current editor, invariant current → invariant (startNotification current turn editor).1)
    (valid : invariant prepared.state) : invariant (serviceInbox prepared turn).1 := by
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [serviceInbox, Id.run, Pure.pure]
  split
  · exact valid
  split
  · exact ordinary _ _ _ (pending _ _ valid)
  split
  · split
    · exact ordinary _ _ _ valid
    · exact valid
  split
  · exact ordinary _ _ _ valid
  have entered := enter state due editor valid
  split
  · exact entered
  have served := ordinary (Runner.serviceEnter state turn due editor).1 editor
    (Runner.serviceEnter state turn due editor).1.notificationOwns entered
  split
  · exact served
  split
  · rename_i active available
    exact advance _ active available served
  split
  · exact start _ _ served
  · exact served

private theorem inboxFresh {prepared : PreparedInbox} (fresh : MessageFresh prepared.state) :
    MessageFresh (serviceInbox prepared turn).1 :=
  serviceInbox_preserves MessageFresh (fun _ _ => pendingFresh) (fun _ _ _ => MessageFresh.serviceOrdinary)
    (fun _ _ _ => MessageFresh.serviceEnter) (fun _ active available valid =>
      valid.advanceNotification (valid.active active available)) (fun _ _ => startNotificationFresh) fresh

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
  have ready : MessageFresh updated :=
    abandoned.advanceOccurrence (fun _ present _ => present) rfl rfl rfl rfl rfl monotone (Nat.le_refl _)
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
  obtain ⟨admitted, result⟩ := step_service_eq advanced
  have target : (service before turn).1 = after := congrArg Prod.fst result
  exact target ▸ fresh.service (Bool.and_eq_true_iff.mp admitted).1

attribute [spec_entry] MessageFresh.reopen
  MessageFresh.prepareTransport MessageFresh.prepareInbox step_messageFresh

end Runner
