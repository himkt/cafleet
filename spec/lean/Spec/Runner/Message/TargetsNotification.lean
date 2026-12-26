import Spec.Runner.Message.TargetsCore

namespace Runner.Message.Targets

theorem completeLocal {active : Notification} {part : MessagePart} {state : State}
    {key : RecipientKey} {turn : Turn} (safe : At key state) (recipient : part.recipient = key) :
    At key (completeNotification state turn active part).1 := by
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
  let sender := (state.queued.find? (·.id == part.message)).map (·.sender)
  let enter := sender.map fun sender =>
    {part, sender, attempt := active.write.attempt, literalBoundary := (snapshot state).screenSeq,
      bracketed := active.write.literal.bracketed : EnterAuthority}
  let installed := journal state
    {state with pending := some pending, notification := none, occupied := some {part}, enter}
    turn (.complete pending)
  have installedLocal : At key installed := by
    refine ⟨safe.awaiting, safe.closing, (by intro _ impossible; cases impossible), ?_, ?_,
      safe.writes, safe.frozen⟩
    · intro authority present
      change enter = some authority at present
      unfold enter at present
      cases observed : sender with
      | none =>
        rw [observed] at present
        cases present
      | some senderId =>
        rw [observed] at present
        cases present
        exact recipient
    · intro partInSlot present
      change some ({part} : Occupied) = some partInSlot at present
      cases present
      exact recipient
  let sent := request installed turn (.account pending 0)
  have accounted : At key (applyAccounting sent.state pending sent.response).1 :=
    accountLocal (requestLocal installedLocal trivial)
  unfold completeNotification
  dsimp only
  split
  · exact accounted
  · exact installedLocal

private theorem interruptedTarget {active : ActiveWrite} {closer : Closing}
    {now : Nat} {unknown : Bool}
    (built : closeInterrupted active now unknown = .ok (some closer)) :
    closer.target = active.target := by
  unfold closeInterrupted at built
  repeat' first
    | contradiction
    | exact (congrArg Closing.target built).symm
    | (simp [Pure.pure, Except.pure] at built <;> exact (congrArg Closing.target built).symm)
    | (split at built <;> try simp_all [Bind.bind, Except.bind, Pure.pure, Except.pure, throw])

set_option maxHeartbeats 800000 in
theorem stopLocal {active : Notification} {state : State} {key : RecipientKey}
    {turn : Turn} {unknown : Bool} (safe : At key state)
    (activeSafe : TargetLocal key active.write.target) :
    At key (stopNotification state turn active unknown).1 := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases unowned : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left unowned]
    exact fenceLocal (state := state) (owner := state.scenario.owner) safe
  rw [ite_eq_right unowned]
  by_cases retained : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
    exact withNoNotification safe
  rw [ite_eq_right retained]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact fenceLocal (state := state) (owner := state.scenario.owner) safe
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  have operationSafe : RequestLocal key planned.1 := by
    unfold planned
    cases attempt <;> trivial
  let sent := request state turn planned.1
  have sentLocal : At key sent.state := requestLocal safe operationSafe
  by_cases lost : (sent.response == .processLost) = true
  · dsimp only [sent, planned, attempt] at lost
    erw [ite_eq_left lost]
    exact fenceLocal (state := sent.state) (owner := state.scenario.owner) sentLocal
  dsimp only [sent, planned, attempt] at lost
  erw [ite_eq_right lost]
  have occupiedStable (next : State) (stable : At key next) :
      At key (if unknown || active.effective then
        match active.write.target with
        | .message part => {next with occupied := some {part}, enter := none}
        | _ => next
        else next) := by
    split
    · split
      · rename_i part target
        exact withOccupied stable (by simpa only [target, TargetLocal] using activeSafe)
      · exact stable
    · exact stable
  have finish (next : State) (recorded : List Effect) (stable : At key next) :
      At key (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({next with closing}, sent.effect :: recorded)
        | .error cause => (journalCrash next {next with status := .completed 1} turn,
            sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · rename_i result accepted
      cases result with
      | none => exact withNoClosing stable
      | some closer => exact withClosing stable (by rwa [interruptedTarget accepted])
    · exact stable
  apply finish
  apply occupiedStable
  apply journalLocal
  have released : At key {sent.state with notification := none, frozen := none} :=
    ⟨sentLocal.awaiting, sentLocal.closing, by simp, sentLocal.enter, sentLocal.occupied,
      sentLocal.writes, by simp⟩
  repeat' first
    | exact released
    | exact fenceLocal (state := sent.state) (owner := state.scenario.owner) sentLocal
    | (have next := released
       simp only [sent, planned, attempt, *] at next
       exact next)
    | (have next := fenceLocal (state := sent.state) (owner := state.scenario.owner) sentLocal
       simp only [sent, planned, attempt, *] at next
       exact next)
    | split

private theorem pendingTarget {active next : ActiveWrite} {write : WriteRequest} {result : WriteResult}
    (advanced : active.advance write result = .ok (.pending next)) : next.target = active.target := by
  unfold ActiveWrite.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, WriteAdvance.pending.injEq, reduceCtorEq] at advanced <;>
      subst next <;> rfl

private theorem completedTarget {active next : ActiveWrite} {write : WriteRequest} {result : WriteResult}
    (advanced : active.advance write result = .ok (.complete next)) : next.target = active.target := by
  unfold ActiveWrite.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, WriteAdvance.complete.injEq, reduceCtorEq] at advanced <;>
      subst next <;> rfl

theorem resolveNotificationLocal {key : RecipientKey} {state : State} {turn : Turn}
    {active : Notification} {id : RequestId} {write : WriteRequest} {result : WriteResult}
    (safe : At key state) (activeSafe : TargetLocal key active.write.target)
    (writeSafe : TargetLocal key write.target) :
    At key (resolveNotificationWrite state turn active id write result).1 := by
  let logged := recordWrite state id write result
  have written : At key logged.1 := recordWriteLocal safe writeSafe
  unfold resolveNotificationWrite
  split
  · rename_i next advanced
    let updated := {active with write := next, effective := active.effective || logged.2.possiblyEffective}
    have nextSafe : TargetLocal key updated.write.target := by
      change TargetLocal key next.target
      rwa [pendingTarget advanced]
    exact journalLocal (withNotification (state := logged.1) (active := updated) written nextSafe)
  · rename_i next advanced
    let updated := {active with write := next, effective := true}
    let staged := journal state {logged.1 with notification := some updated} turn (.write logged.2)
    have nextSafe : TargetLocal key updated.write.target := by
      change TargetLocal key next.target
      rwa [completedTarget advanced]
    have preserved : At key staged :=
      journalLocal (withNotification (state := logged.1) (active := updated) written nextSafe)
    cases target : write.target
    case message part =>
      exact completeLocal (state := staged) preserved (by simpa only [target, TargetLocal] using writeSafe)
    all_goals exact preserved
  · let updated := {active with effective := active.effective || logged.2.possiblyEffective}
    let staged := journal state {logged.1 with notification := some updated} turn (.write logged.2)
    have preserved : At key staged :=
      journalLocal (withNotification (state := logged.1) (active := updated) written activeSafe)
    exact stopLocal (state := staged) (active := updated) preserved activeSafe
  · exact stopLocal safe activeSafe

attribute [spec_entry] completeLocal stopLocal resolveNotificationLocal

end Runner.Message.Targets

attribute [guide_entry] Runner.Message.Targets.resolveNotificationLocal
