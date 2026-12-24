import Spec.Runner

namespace Runner.Frame

def NonordinaryTarget : WriteTarget → Prop
  | .ordinary .. => False
  | _ => True

def NonordinaryRequest : Request → Prop
  | .ptyWrite write => NonordinaryTarget write.target
  | _ => True

structure NonordinaryFields (requests : List (RequestId × Request)) (closer : Option Closing)
    (preview : Option Notification) : Prop where
  awaiting : ∀ entry ∈ requests, NonordinaryRequest entry.2
  closing : ∀ closing, closer = some closing → NonordinaryTarget closing.target
  notification : ∀ active, preview = some active → NonordinaryTarget active.write.target

abbrev Nonordinary (state : State) : Prop :=
  NonordinaryFields state.awaiting state.closing state.notification

theorem Nonordinary.awaitingWrite {id : RequestId} (safe : Nonordinary state)
    (present : (id, .ptyWrite write) ∈ state.awaiting) : NonordinaryTarget write.target :=
  safe.awaiting (id, .ptyWrite write) present

private theorem createdNonordinary (result : create scenario = .ok state) : Nonordinary state := by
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
      exact ⟨by simp, by simp, by simp⟩

private theorem requestWithPreviewNonordinary {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (safe : Nonordinary state) (permitted : NonordinaryRequest operation) :
    Nonordinary (request state turn operation preview).state := by
  refine ⟨?_, safe.closing, safe.notification⟩
  let reply := (turn.replies.find? (fun entry => entry.id == state.nextId &&
    entry.request == operation)).elim Response.noResponse (·.response)
  change ∀ entry ∈ (if reply == .outstanding then state.awaiting ++ [(state.nextId, operation)]
    else state.awaiting), NonordinaryRequest entry.2
  split
  · intro entry member
    simp only [List.mem_append, List.mem_singleton] at member
    rcases member with old | rfl
    · exact safe.awaiting entry old
    · exact permitted
  · exact safe.awaiting

theorem requestNonordinary (safe : Nonordinary state) (permitted : NonordinaryRequest operation) :
    Nonordinary (request state turn operation).state :=
  requestWithPreviewNonordinary safe permitted

private theorem withNoNotification (safe : Nonordinary state) :
    Nonordinary {state with notification := none} :=
  ⟨safe.awaiting, safe.closing, by simp⟩

private theorem withNoClosing (safe : Nonordinary state) :
    Nonordinary {state with closing := none} :=
  ⟨safe.awaiting, by simp, safe.notification⟩

private theorem withNotification {active : Notification} (safe : Nonordinary state)
    (activeSafe : NonordinaryTarget active.write.target) :
    Nonordinary {state with notification := some active} := by
  refine ⟨safe.awaiting, safe.closing, ?_⟩
  intro other eq
  have eq := Option.some.inj eq
  subst other
  exact activeSafe

private theorem withClosing {closer : Closing} (safe : Nonordinary state)
    (closedSafe : NonordinaryTarget closer.target) :
    Nonordinary {state with closing := some closer} := by
  refine ⟨safe.awaiting, ?_, safe.notification⟩
  intro other eq
  have eq := Option.some.inj eq
  subst other
  exact closedSafe

private theorem fenceNonordinary (safe : Nonordinary state) :
    Nonordinary (fence state owner).1 :=
  ⟨safe.awaiting, safe.closing, by simp [fence]⟩

private theorem abandonStepNonordinary (safe : Nonordinary state) :
    Nonordinary (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  unfold abandonOutstandingStep
  split
  · rename_i write
    cases write.target
    all_goals try exact safe
    · refine ⟨safe.awaiting, safe.closing, ?_⟩
      intro active present
      change (state.notification.map _) = some active at present
      cases previous : state.notification with
      | none => simp [previous] at present
      | some old =>
        have oldSafe := safe.notification old previous
        rw [previous] at present
        simp only [Option.map_some, Option.some.injEq] at present
        split at present <;> cases present <;> exact oldSafe
  · exact safe

private theorem abandonNonordinary (safe : Nonordinary state) :
    Nonordinary (abandonOutstanding state turn) := by
  have fold (entries : List (RequestId × Request)) (current : State)
      (currentSafe : Nonordinary current) :
      Nonordinary (entries.foldl (abandonOutstandingStep turn) current) := by
    induction entries generalizing current with
    | nil => exact currentSafe
    | cons item rest ih => exact ih _ (abandonStepNonordinary currentSafe)
  exact fold state.awaiting {state with awaiting := []} ⟨by simp, safe.closing, safe.notification⟩

private theorem finishProcessLossNonordinary (safe : Nonordinary state) :
    Nonordinary (finishProcessLoss state turn) :=
  ⟨(abandonNonordinary (turn := turn) safe).awaiting,
    by simp [finishProcessLoss, journalCrash, journal], by simp [finishProcessLoss, journalCrash, journal]⟩

private theorem journalNonordinary {rows : MessageRows before.queued action after.queued}
    (safe : Nonordinary after) : Nonordinary (journal before after turn action rows) := safe

private theorem chooseNonordinary {condition : Prop} [Decidable condition]
    {selected fallback : State × List Effect}
    (valid : Nonordinary selected.1) (otherwise : Nonordinary fallback.1) :
    Nonordinary (if condition then selected else fallback).1 := by
  split <;> assumption

private theorem accountNonordinary (safe : Nonordinary state) :
    Nonordinary (applyAccounting state pending reply).1 := by
  unfold applyAccounting
  repeat' first
    | exact fenceNonordinary (state := state) (owner := pending.owner) safe
    | exact fenceNonordinary ⟨safe.awaiting, safe.closing, safe.notification⟩
    | exact ⟨safe.awaiting, safe.closing, safe.notification⟩
    | split

theorem serviceOrdinaryNonordinary (safe : Nonordinary state) :
    Nonordinary (serviceOrdinary state turn editor notificationOwns).1 := by
  by_cases blocked : (state.scenario.role != .member || !turn.service || state.transportStopped ||
    state.processLost) = true
  · simpa [serviceOrdinary, blocked] using safe
  · let context := ordinaryContext state turn editor notificationOwns
    cases reported : InputService.service state.input context (ordinaryRequestTurn context turn) with
    | error cause =>
      rw [serviceOrdinary, ite_eq_right blocked, reported]
      exact safe
    | ok result =>
      rcases result with ⟨input, effects, writes⟩
      rw [serviceOrdinary, ite_eq_right blocked, reported]
      exact ⟨safe.awaiting, safe.closing, safe.notification⟩

private theorem humanWriteNonordinary (safe : Nonordinary state)
    (changed : humanWrite state accepted = .ok after) : Nonordinary after := by
  cases observed : OuterInput.forward state.outer accepted (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, observed, Bind.bind, Except.bind] at changed
  | ok view =>
    simp only [humanWrite, observed, Bind.bind, Except.bind, Pure.pure, Except.pure] at changed
    cases changed
    exact safe

private theorem forwardNonordinary (safe : Nonordinary state) :
    Nonordinary (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  let write : WriteRequest := ⟨.human, .forward, state.occurrence, 0, state.outer.retained⟩
  let sent := request state turn (.ptyWrite write)
  have sentSafe : Nonordinary sent.state := requestNonordinary (safe := safe) (permitted := trivial)
  dsimp only [recordWrite, Prod.fst, Prod.snd]
  repeat' first
    | exact sentSafe
    | (apply humanWriteNonordinary _ (by assumption); exact sentSafe)
    | split

private theorem closeBuiltNonordinary {active : ActiveWrite} {closer : Closing}
    (safe : NonordinaryTarget active.target)
    (built : closeInterrupted active now unknown = .ok (some closer)) :
    NonordinaryTarget closer.target := by
  unfold closeInterrupted at built
  have notOrdinary (key id) (target : active.target = .ordinary key id) : False := by
    simp [target, NonordinaryTarget] at safe
  repeat' first
    | contradiction
    | exact False.elim (notOrdinary _ _ (by assumption))
    | split at built
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, Option.some.injEq, reduceCtorEq] at built <;>
      subst closer <;> trivial

private theorem requestCloseNonordinary {closer : Closing} (safe : NonordinaryTarget closer.target)
    (selected : closer.request now = some write) : NonordinaryRequest (.ptyWrite write) := by
  unfold Closing.request at selected
  split at selected
  · cases selected
    exact safe
  · contradiction

private theorem requestLiteralNonordinary {active : ActiveWrite} (safe : NonordinaryTarget active.target)
    (selected : active.request now = some write) : NonordinaryRequest (.ptyWrite write) := by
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

private theorem closeAdvanceNonordinary {closer next : Closing}
    (safe : NonordinaryTarget closer.target)
    (advanced : closer.advance write result = .ok (.resume next)) : NonordinaryTarget next.target := by
  unfold Closing.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, CleanupOutcome.resume.injEq, reduceCtorEq] at advanced <;>
      subst next <;> first | exact safe | trivial

private theorem resolveClosingNonordinary {closer : Closing} {id : RequestId} (safe : Nonordinary state)
    (closerSafe : NonordinaryTarget closer.target) :
    Nonordinary (resolveClosing state turn closer id write result).1 := by
  unfold resolveClosing
  simp only [Id.run]
  split
  · rename_i next advanced
    apply withClosing ⟨safe.awaiting, safe.closing, safe.notification⟩
    exact closeAdvanceNonordinary closerSafe advanced
  all_goals exact ⟨safe.awaiting, by simp [journalCrash, journal], safe.notification⟩

theorem serviceClosingNonordinary (safe : Nonordinary state) :
    Nonordinary (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i closer selected
    have closerSafe := safe.closing closer selected
    repeat' first
      | exact safe
      | exact withNoClosing (state := state) safe
      | (apply requestNonordinary safe; exact requestCloseNonordinary closerSafe (by assumption))
      | (apply resolveClosingNonordinary _ closerSafe
         apply requestNonordinary safe
         exact requestCloseNonordinary closerSafe (by assumption))
      | (apply abandonStepNonordinary
         apply requestNonordinary safe
         exact requestCloseNonordinary closerSafe (by assumption))
      | split
  · exact safe

private theorem drainedNonordinary (safe : Nonordinary state) :
    Nonordinary (drainTransport state turn).1 := by
  unfold drainTransport
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact safe | split

private theorem inspectedNonordinary (safe : Nonordinary state) :
    Nonordinary (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | exact ⟨safe.awaiting, safe.closing, safe.notification⟩ | split

private theorem beginDirectorNonordinary (safe : Nonordinary state) :
    Nonordinary (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  simp only [Id.run]
  repeat' first | exact ⟨safe.awaiting, safe.closing, safe.notification⟩ | split

private theorem finishDirectorNonordinary (safe : Nonordinary state) :
    Nonordinary (finishDirectorStatus before state turn drainedAtDecision).1 := by
  unfold finishDirectorStatus
  simp only [Id.run]
  repeat' first | exact ⟨safe.awaiting, safe.closing, safe.notification⟩ | split

private theorem finishPreparedNonordinary (safe : Nonordinary state) :
    Nonordinary (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishProcessLossNonordinary safe
  split
  · exact beginDirectorNonordinary (turn := {turn with shutdown := true}) safe
  · exact finishDirectorNonordinary safe

theorem prepareInboxNonordinary (safe : Nonordinary state) :
    Nonordinary (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := serviceClosing state turn
  have first : Nonordinary closed.1 := serviceClosingNonordinary safe
  let forwarded := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  have second : Nonordinary forwarded.1 := by
    unfold forwarded
    split
    · exact forwardNonordinary first
    · exact first
  let drained := drainInbox forwarded.1 turn
  have third : Nonordinary drained.1 := by
    unfold drained drainInbox
    split
    · exact second
    · exact drainedNonordinary second
  let status := beginInboxStatus drained.1 turn
  have ready : Nonordinary status.1 := by
    unfold status beginInboxStatus
    split
    · exact third
    · exact beginDirectorNonordinary third
  let deadlines := (schedule status.1.deadlines (status.1.occupied.map (·.part)) turn.now turn.service)
  let scheduled := {status.1 with deadlines := deadlines.2}
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled deadlines.1 editor
  have fourth : Nonordinary inspected := inspectedNonordinary ⟨ready.awaiting, ready.closing, ready.notification⟩
  change Nonordinary (if ordinaryBarrierCleared inspected editor
    then {inspected with ordinaryBarrier := none} else inspected)
  split <;> exact ⟨fourth.awaiting, fourth.closing, fourth.notification⟩

private theorem completeNonordinary (safe : Nonordinary state) :
    Nonordinary (completeNotification state turn active part).1 := by
  unfold completeNotification
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.wallStamp⟩
  let sender := (state.queued.find? (·.id == part.message)).map (·.sender)
  let enter := sender.map fun sender =>
    {part, sender, attempt := active.write.attempt,
      literalBoundary := (snapshot state).screenSeq,
      bracketed := active.write.literal.bracketed : EnterAuthority}
  let installed := journal state
    {state with pending := some pending, notification := none, occupied := some {part}, enter}
    turn (.complete pending)
  have installedSafe : Nonordinary installed := ⟨safe.awaiting, safe.closing, by simp [installed, journal]⟩
  let sent := request installed turn (.account pending 0)
  have sentSafe : Nonordinary sent.state := requestNonordinary (safe := installedSafe) (permitted := trivial)
  have final := accountNonordinary (pending := pending) (reply := sent.response) sentSafe
  dsimp only
  split
  · exact ⟨final.awaiting, final.closing, final.notification⟩
  · exact installedSafe

private theorem stopNonordinary {active : Notification}
    (safe : Nonordinary state) (activeSafe : NonordinaryTarget active.write.target) :
    Nonordinary (stopNotification state turn active unknown).1 := by
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases unowned : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left unowned]
    exact fenceNonordinary (state := state) (owner := state.scenario.owner) safe
  rw [ite_eq_right unowned]
  by_cases retained : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left retained]
    exact withNoNotification (state := state) safe
  rw [ite_eq_right retained]
  by_cases missing : ((unknown || active.effective) &&
      (if unknown || active.effective then active.attemptedAt else none).isNone) = true
  · rw [ite_eq_left missing]
    exact fenceNonordinary (state := state) (owner := state.scenario.owner) safe
  rw [ite_eq_right missing]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  have operationSafe : NonordinaryRequest planned.1 := by
    unfold planned
    cases attempt <;> trivial
  let sent := request state turn planned.1
  have sentSafe : Nonordinary sent.state := requestNonordinary safe operationSafe
  by_cases interrupted : (sent.response == .processLost) = true
  · dsimp only [sent, planned, attempt] at interrupted
    erw [ite_eq_left interrupted]
    exact fenceNonordinary (state := sent.state) (owner := state.scenario.owner) sentSafe
  dsimp only [sent, planned, attempt] at interrupted
  erw [ite_eq_right interrupted]
  have occupiedStable (next : State) (stable : Nonordinary next) :
      Nonordinary (if unknown || active.effective then
        match active.write.target with
        | .message part => {next with occupied := some {part}, enter := none}
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact stable
    · exact stable
  have finish (next : State) (recorded : List Effect) (stable : Nonordinary next) :
      Nonordinary (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({next with closing}, sent.effect :: recorded)
        | .error cause => (journalCrash next {next with status := .completed 1} turn,
            sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · rename_i result accepted
      cases result with
      | none => exact withNoClosing stable
      | some closer => exact withClosing stable (closeBuiltNonordinary activeSafe accepted)
    · exact ⟨stable.awaiting, stable.closing, stable.notification⟩
  apply finish
  apply occupiedStable
  apply journalNonordinary
  repeat' first
    | (have next := withNoNotification sentSafe
       exact next)
    | (have next := withNoNotification sentSafe
       simp only [sent, planned, attempt, *] at next
       exact next)
    | split

private theorem activeAdvancePending {active next : ActiveWrite}
    (advanced : active.advance write result = .ok (.pending next)) :
    next.target = active.target := by
  unfold ActiveWrite.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, WriteAdvance.pending.injEq, reduceCtorEq] at advanced <;>
      subst next <;> rfl

private theorem activeAdvanceComplete {active next : ActiveWrite}
    (advanced : active.advance write result = .ok (.complete next)) :
    next.target = active.target := by
  unfold ActiveWrite.advance at advanced
  repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, WriteAdvance.complete.injEq, reduceCtorEq] at advanced <;>
      subst next <;> rfl

private theorem resolveNotificationNonordinary {active : Notification} {id : RequestId} (safe : Nonordinary state)
    (activeSafe : NonordinaryTarget active.write.target) :
    Nonordinary (resolveNotificationWrite state turn active id write result).1 := by
  unfold resolveNotificationWrite
  split
  · rename_i next advanced
    refine ⟨safe.awaiting, safe.closing, ?_⟩
    intro other eq
    have same := Option.some.inj eq
    subst other
    show NonordinaryTarget next.target
    rwa [activeAdvancePending advanced]
  · rename_i next advanced
    have target : NonordinaryTarget next.target := by rwa [activeAdvanceComplete advanced]
    have preserved : Nonordinary
        (journal state {(recordWrite state id write result).1 with
          notification := some {active with write := next, effective := true}}
          turn (.write (recordWrite state id write result).2)) := by
      refine ⟨safe.awaiting, safe.closing, ?_⟩
      intro other eq
      have same := Option.some.inj eq
      subst other
      exact target
    cases write.target
    all_goals first | exact preserved | exact completeNonordinary preserved
  · exact stopNonordinary (withNotification (state := (recordWrite state id write result).1) safe
      (active := {active with effective :=
        active.effective || (recordWrite state id write result).2.possiblyEffective}) activeSafe) activeSafe
  · exact stopNonordinary safe activeSafe

private theorem advanceNonordinary {active : Notification} (safe : Nonordinary state)
    (activeSafe : NonordinaryTarget active.write.target) :
    Nonordinary (advanceNotification state turn active echoChecked).1 := by
  unfold advanceNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  split
  · split
    · exact fenceNonordinary (state := state) (owner := state.scenario.owner) safe
    · exact safe
  split
  · split
    · exact stopNonordinary safe activeSafe
    · exact safe
  split
  · exact fenceNonordinary (state := state) (owner := state.scenario.owner) safe
  ·
    let echoed := (Editor.inspect state.scenario.backend state.scenario.role active.initialFrame).continuationPrefix
      (inspectEditor state) active.insertion active.echoed
      (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0)
    have echoedWrite {next : Notification} (observed :
        echoed.bind (fun count => some {active with echoed := count}) = some next) :
        next.write = active.write := by
      cases echo : echoed with
      | none => simp [echo] at observed
      | some count =>
        simp [echo] at observed
        subst next
        rfl
    have stampedWrite (next : Notification) :
        (if next.attemptedAt.isSome then next else {next with attemptedAt := some turn.wallStamp}).write =
          next.write := by
      split <;> rfl
    have targetSafe {next : Notification} (same : next.write = active.write) :
        NonordinaryTarget next.write.target := by rwa [same]
    have queued {next : Notification} (same : next.write = active.write) :
        Nonordinary {state with notification := some next} := withNotification safe (targetSafe same)
    have abandoned {current : State} {write : WriteRequest}
        {preview : Option (ValidatedPreview current.scenario.owner turn.owner turn.paneLocked)}
        (prepared : Nonordinary current) (legal : NonordinaryRequest (.ptyWrite write)) :
        Nonordinary (abandonOutstandingStep turn (request current turn (.ptyWrite write) preview).state
          ((request current turn (.ptyWrite write) preview).id, .ptyWrite write)) :=
      abandonStepNonordinary (requestWithPreviewNonordinary prepared legal)
    repeat' first
      | exact stopNonordinary safe (targetSafe rfl)
      | exact stopNonordinary safe (targetSafe (echoedWrite (by assumption)))
      | (apply requestWithPreviewNonordinary
         · first
           | exact queued ((stampedWrite _).trans (echoedWrite (by assumption)))
           | exact queued (stampedWrite active)
           | exact queued (echoedWrite (by assumption))
           | exact queued rfl
         · apply requestLiteralNonordinary _ (by assumption)
           first | exact activeSafe | exact targetSafe (echoedWrite (by assumption)))
      | (apply resolveNotificationNonordinary
         · apply requestWithPreviewNonordinary
           · first
             | exact queued ((stampedWrite _).trans (echoedWrite (by assumption)))
             | exact queued (stampedWrite active)
             | exact queued (echoedWrite (by assumption))
             | exact queued rfl
           · apply requestLiteralNonordinary _ (by assumption)
             first | exact activeSafe | exact targetSafe (echoedWrite (by assumption))
         · first
           | exact targetSafe ((stampedWrite _).trans (echoedWrite (by assumption)))
           | exact targetSafe (stampedWrite active)
           | exact targetSafe (echoedWrite (by assumption))
           | exact activeSafe)
      | (apply abandoned
         · first
           | exact queued ((stampedWrite _).trans (echoedWrite (by assumption)))
           | exact queued (stampedWrite active)
           | exact queued (echoedWrite (by assumption))
           | exact queued rfl
         · apply requestLiteralNonordinary _ (by assumption)
           first | exact activeSafe | exact targetSafe (echoedWrite (by assumption)))
      | apply chooseNonordinary
      | split

private theorem startPartNonordinary {insertion : String} (safe : Nonordinary state) :
    Nonordinary (startPart state turn frozen insertion).1 := by
  unfold startPart
  apply advanceNonordinary
  · exact withNotification safe trivial
  · trivial

private theorem reserveRequestNonordinary (safe : Nonordinary state) :
    Nonordinary (request state turn (.reserve owner reservation)).state :=
  requestNonordinary (safe := safe) (permitted := trivial)

private theorem startNonordinary (safe : Nonordinary state) :
    Nonordinary (startNotification state turn editor).1 := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have reserved (reservation : Queue.Reservation) :
      Nonordinary (request state turn (.reserve state.scenario.owner reservation)).state :=
    reserveRequestNonordinary safe
  have fenced (reservation : Queue.Reservation) :
      Nonordinary (fence (request state turn (.reserve state.scenario.owner reservation)).state
        state.scenario.owner).1 :=
    fenceNonordinary (state := (request state turn (.reserve state.scenario.owner reservation)).state)
      (owner := state.scenario.owner) (reserved reservation)
  repeat' first
    | exact safe
    | exact startPartNonordinary safe
    | exact reserveRequestNonordinary safe
    | exact startPartNonordinary ⟨(reserveRequestNonordinary safe).awaiting,
        (reserveRequestNonordinary safe).closing, (reserveRequestNonordinary safe).notification⟩
    | (apply startPartNonordinary
       apply journalNonordinary
       exact reserved _)
    | (apply journalNonordinary
       exact fenced _)
    | split

private theorem enterResultNonordinary {id : RequestId} (safe : Nonordinary state) :
    Nonordinary (resolveEnter state turn id write result) := by
  unfold resolveEnter
  dsimp only [recordWrite, Prod.fst, Prod.snd]
  repeat' first | exact ⟨safe.awaiting, safe.closing, safe.notification⟩ | split

private theorem enterRequestNonordinary {write : WriteRequest} (safe : Nonordinary state)
    (target : write.target = .message part) : Nonordinary (request state turn (.ptyWrite write)).state :=
  requestNonordinary (safe := safe) (permitted := by simp [NonordinaryRequest, NonordinaryTarget, target])

theorem enterNonordinary (safe : Nonordinary state) :
    Nonordinary (serviceEnter state turn due editor).1 := by
  unfold serviceEnter
  simp only [Id.run]
  repeat' first
    | exact ⟨safe.awaiting, safe.closing, safe.notification⟩
    | exact enterRequestNonordinary safe rfl
    | exact enterResultNonordinary (enterRequestNonordinary safe rfl)
    | split

private theorem filterNonordinary (safe : Nonordinary state) :
    Nonordinary {state with awaiting := state.awaiting.filter keep} :=
  ⟨fun entry member => safe.awaiting entry (List.mem_filter.mp member).1, safe.closing, safe.notification⟩

theorem lateNonordinary (safe : Nonordinary state) :
    Nonordinary (lateReply state turn reply allowLiteralCompletion).1 := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  have filtered : Nonordinary
      {state with awaiting := state.awaiting.filter (· != (reply.id, reply.request))} :=
    filterNonordinary safe
  repeat' first
    | exact safe
    | exact ⟨filtered.awaiting, filtered.closing, filtered.notification⟩
    | exact enterResultNonordinary filtered
    | apply resolveNotificationNonordinary filtered
      exact safe.notification _ (by assumption)
    | apply resolveClosingNonordinary filtered
      exact safe.closing _ (by assumption)
    | exact abandonStepNonordinary filtered
    | (apply humanWriteNonordinary _ (by assumption); exact filtered)
    | split

private theorem shutdownNonordinary (safe : Nonordinary state) :
    Nonordinary (shutdown state turn).1 := by
  let abandoned := abandonOutstanding state turn
  have unchanged : Nonordinary abandoned := abandonNonordinary safe
  unfold shutdown
  dsimp only
  split
  · exact finishProcessLossNonordinary unchanged
  repeat' first
    | exact ⟨unchanged.awaiting, by simp [journal], by simp [journal]⟩
    | split

theorem reopenNonordinary (safe : Nonordinary state) :
    Nonordinary (reopen state turn).1 := by
  unfold reopen
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have abandoned := abandonNonordinary (turn := turn) safe
  have cleared (next : State) (empty : next.awaiting = []) (closed : next.closing = none)
      (idle : next.notification = none) : Nonordinary next := by
    constructor <;> simp [empty, closed, idle]
  repeat' first
    | exact ⟨safe.awaiting, safe.closing, safe.notification⟩
    | exact ⟨abandoned.awaiting, abandoned.closing, abandoned.notification⟩
    | exact cleared _ rfl rfl rfl
    | split

private theorem houseNonordinary (safe : Nonordinary state) :
    Nonordinary (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact ⟨safe.awaiting, safe.closing, safe.notification⟩ | split

private theorem insertNonordinary (safe : Nonordinary state) :
    Nonordinary (insertMessage state turn row).1 := by
  unfold insertMessage
  repeat' first | exact ⟨safe.awaiting, safe.closing, safe.notification⟩ | split

private theorem insertAllNonordinary (rows : List Storage.MessageRow) (turn : Turn)
    (previous : State × List Effect) (safe : Nonordinary previous.1) :
    Nonordinary (rows.foldl (fun (accumulated : State × List Effect) row =>
      let emitted := insertMessage accumulated.1 turn row
      (emitted.1, accumulated.2 ++ emitted.2)) previous).1 := by
  induction rows generalizing previous with
  | nil => exact safe
  | cons row rest ih =>
    apply ih
    exact insertNonordinary safe

private theorem replyAllNonordinary (replies : List Reply) (turn : Turn)
    (allowCompletion : Bool) (previous : State × List Effect) (safe : Nonordinary previous.1) :
    Nonordinary (replies.foldl (fun (accumulated : State × List Effect) reply =>
      let emitted := lateReply accumulated.1 turn reply allowCompletion
      (emitted.1, accumulated.2 ++ emitted.2)) previous).1 := by
  induction replies generalizing previous with
  | nil => exact safe
  | cons reply rest ih =>
    apply ih
    exact lateNonordinary safe

theorem prepareTransportNonordinary (safe : Nonordinary state) :
    Nonordinary (prepareTransport state turn).1 := by
  unfold prepareTransport
  dsimp only
  split
  · exact reopenNonordinary safe
  apply replyAllNonordinary
  apply insertAllNonordinary
  have incoming := houseNonordinary (turn := turn) (reopenNonordinary (turn := turn) safe)
  split <;> exact ⟨incoming.awaiting, incoming.closing, incoming.notification⟩

private theorem pendingNonordinary (safe : Nonordinary state) :
    Nonordinary (servicePending state turn due).1 := by
  unfold servicePending
  simp only [Id.run]
  split
  next waiting isPending =>
    split
    · exact ⟨safe.awaiting, safe.closing, by simp [journal, fence]⟩
    · split
      · rename_i operation present
        have legal : NonordinaryRequest operation := by
          cases actual : state.pending with
          | none => simp [accountingRequest, actual] at present
          | some waiting =>
            simp only [accountingRequest, actual, Bind.bind, Option.bind] at present
            split at present
            · cases present; trivial
            · contradiction
        have sent := requestNonordinary (turn := turn) (safe := safe) (permitted := legal)
        have next := accountNonordinary (pending := waiting)
          (reply := (request state turn operation).response) sent
        exact ⟨next.awaiting, next.closing, next.notification⟩
      · exact safe
  · exact safe

theorem mandatoryNonordinary {prepared : PreparedInbox} (safe : Nonordinary prepared.state) :
    Nonordinary (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  have sent := requestNonordinary (turn := turn) (operation := .account pending 0) (safe := safe)
    (permitted := trivial)
  have next := accountNonordinary (pending := pending)
    (reply := (request prepared.state turn (.account pending 0)).response) sent
  exact serviceOrdinaryNonordinary ⟨next.awaiting, next.closing, next.notification⟩

theorem serviceInboxNonordinary {prepared : PreparedInbox} (safe : Nonordinary prepared.state) :
    Nonordinary (serviceInbox prepared turn).1 := by
  unfold serviceInbox
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [Id.run]
  split
  · exact safe
  split
  · exact serviceOrdinaryNonordinary (pendingNonordinary safe)
  split
  · split
    · exact serviceOrdinaryNonordinary safe
    · exact safe
  split
  · exact serviceOrdinaryNonordinary safe
  have entered := enterNonordinary (turn := turn) (due := due) (editor := editor) safe
  split
  · exact entered
  have served := serviceOrdinaryNonordinary (turn := turn) (editor := editor)
    (notificationOwns := (serviceEnter state turn due editor).1.notification.isSome ||
      (serviceEnter state turn due editor).1.occupied.isSome ||
      (serviceEnter state turn due editor).1.frozen.isSome) entered
  split
  · exact served
  split
  · rename_i active present
    exact advanceNonordinary served (served.notification active present)
  split
  · exact startNonordinary served
  · exact served

theorem serviceNonordinary (safe : Nonordinary state) :
    Nonordinary (service state turn).1 := by
  unfold service
  dsimp only
  have transported := prepareTransportNonordinary (turn := turn) safe
  split
  · exact finishProcessLossNonordinary transported
  split
  · exact shutdownNonordinary (beginDirectorNonordinary transported)
  have prepared := prepareInboxNonordinary (turn := turn) transported
  apply finishPreparedNonordinary
  split
  · exact mandatoryNonordinary prepared
  · exact serviceInboxNonordinary prepared

theorem reachableNonordinary (reached : Reachable turns effects state) : Nonordinary state := by
  induction reached with
  | initial created => exact createdNonordinary created
  | @extend previousTurns previousEffects before turn emitted after prior advanced ih =>
    by_cases allowed : admissible before turn = true
    · have advanced : (Except.ok (service before turn) : Except String (State × List Effect)) =
          .ok (after, emitted) := by
        simpa only [step, evaluate, allowed, ite_true] using advanced
      have same := Except.ok.inj advanced
      have target : (service before turn).1 = after := congrArg Prod.fst same
      simpa only [target] using serviceNonordinary (turn := turn) ih
    · simp [step, evaluate, allowed] at advanced

attribute [spec_entry] NonordinaryTarget NonordinaryRequest Nonordinary requestNonordinary
  serviceOrdinaryNonordinary prepareInboxNonordinary prepareTransportNonordinary serviceNonordinary
  reachableNonordinary

end Runner.Frame
