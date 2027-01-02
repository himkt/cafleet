import Spec.Runner.Message.Dispatch
import Spec.Runner.Message.TargetsCore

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
  obtain ⟨_, _, rfl⟩ := create_eq result
  constructor <;> simp [State.closing, State.notification, DeliveryState.closing, DeliveryState.notification]

private theorem requestWithPreviewNonordinary {preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)}
    (safe : Nonordinary state) (permitted : NonordinaryRequest operation) :
    Nonordinary (request state turn operation preview).state := by
  exact ⟨request_preserves_awaiting safe.awaiting permitted ⟨false, false⟩,
    safe.closing, safe.notification⟩

theorem requestNonordinary (safe : Nonordinary state) (permitted : NonordinaryRequest operation) :
    Nonordinary (request state turn operation).state :=
  requestWithPreviewNonordinary safe permitted

private theorem withIdleDelivery (safe : Nonordinary state) :
    Nonordinary {state with delivery := .unreserved none} :=
  ⟨safe.awaiting, (by intro _ impossible; cases impossible), (by intro _ impossible; cases impossible)⟩

private theorem withNotification {active : Notification} (safe : Nonordinary state)
    (activeSafe : NonordinaryTarget active.write.target) :
    Nonordinary {state with delivery := .writing active} := by
  refine ⟨safe.awaiting, (by intro _ impossible; cases impossible), ?_⟩
  intro other eq
  have eq := Option.some.inj eq
  subst other
  exact activeSafe

private theorem withClosing {closer : Closing} (safe : Nonordinary state)
    (closedSafe : NonordinaryTarget closer.target) :
    Nonordinary {state with delivery := .unreserved (some closer)} := by
  refine ⟨safe.awaiting, ?_, (by intro _ impossible; cases impossible)⟩
  intro other eq
  have eq := Option.some.inj eq
  subst other
  exact closedSafe

private theorem fenceNonordinary (safe : Nonordinary state) :
    Nonordinary (fence state owner).1 :=
  ⟨safe.awaiting, safe.closing, (by intro _ impossible; cases impossible)⟩

private theorem abandonStepNonordinary (safe : Nonordinary state) :
    Nonordinary (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  unfold abandonOutstandingStep
  split
  · rename_i write
    cases write.target
    all_goals try exact safe
    · refine ⟨safe.awaiting, ?_, ?_⟩
      · simpa [journal, recordWrite, State.closing] using safe.closing
      · intro next present
        simp only [journal, recordWrite, State.notification, DeliveryState.abandon_notification] at present
        exact markEffective_preserves_target safe.notification present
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
    (by intro _ impossible; cases impossible), (by intro _ impossible; cases impossible)⟩

private theorem journalNonordinary {rows : MessageRows before.queued action after.queued}
    (safe : Nonordinary after) : Nonordinary (journal before after turn action rows) := safe

private theorem accountNonordinary (safe : Nonordinary state) :
    Nonordinary (applyAccounting state pending reply).1 := by
  unfold applyAccounting
  repeat' first
    | exact fenceNonordinary (state := state) (owner := pending.owner) safe
    | exact fenceNonordinary ⟨safe.awaiting, (by intro _ impossible; cases impossible),
        (by intro _ impossible; cases impossible)⟩
    | exact ⟨safe.awaiting, (by intro _ impossible; cases impossible),
        (by intro _ impossible; cases impossible)⟩
    | exact safe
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

private theorem requestCloseNonordinary {closer : Closing} (safe : NonordinaryTarget closer.target)
    (selected : closer.request now = some write) : NonordinaryRequest (.ptyWrite write) := by
  show NonordinaryTarget write.target
  rwa [Closing.request_target selected]

private theorem requestLiteralNonordinary {active : ActiveWrite} (safe : NonordinaryTarget active.target)
    (selected : active.request now = some write) : NonordinaryRequest (.ptyWrite write) := by
  change NonordinaryTarget write.target
  rwa [(ActiveWrite.request_matches selected).1]

private theorem resolveClosingNonordinary {closer : Closing} {id : RequestId} (safe : Nonordinary state)
    (closerSafe : NonordinaryTarget closer.target) :
    Nonordinary (resolveClosing state turn closer id write result).1 := by
  unfold resolveClosing
  simp only [Id.run]
  split
  · rename_i next advanced
    apply withClosing ⟨safe.awaiting, safe.closing, safe.notification⟩
    rwa [Closing.advance_target advanced]
  all_goals exact withIdleDelivery (state := (recordWrite state id write result).1) safe

theorem serviceClosingNonordinary (safe : Nonordinary state) :
    Nonordinary (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i closer selected
    have closerSafe := safe.closing closer selected
    repeat' first
      | exact safe
      | exact withIdleDelivery (state := state) safe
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
  exact prepareInbox_preserves Nonordinary safe (fun _ => serviceClosingNonordinary)
    (fun _ => forwardNonordinary) (fun _ => drainedNonordinary) (fun _ => beginDirectorNonordinary)
    (fun _ _ valid => valid) (fun _ _ _ => inspectedNonordinary) (fun _ valid => valid)

private theorem completeNonordinary (safe : Nonordinary state) :
    Nonordinary (completeNotification state turn active target).1 := by
  unfold completeNotification
  let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
  let enter := notificationEnterAuthority state active target
  let installed := journal state
    {state with delivery := .accounting pending active.plan, occupied := some {target}, enter}
    turn (.complete pending)
  have installedSafe : Nonordinary installed :=
    ⟨safe.awaiting, (by intro _ impossible; cases impossible), (by intro _ impossible; cases impossible)⟩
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
        | .message target => {next with occupied := some {target}, enter := none}
        | _ => next
        else next) := by
    split
    · cases active.write.target <;> exact stable
    · exact stable
  have finish (next : State) (recorded : List Effect) (stable : Nonordinary next) :
      Nonordinary (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({next with delivery := .unreserved closing }, sent.effect :: recorded)
        | .error cause => (journalCrash next {next with status := .completed 1} turn,
            sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    split
    · rename_i result accepted
      cases result with
      | none => exact withIdleDelivery stable
      | some closer => exact withClosing stable (by rwa [closeInterrupted_target accepted])
    · exact ⟨stable.awaiting, stable.closing, stable.notification⟩
  apply finish
  apply occupiedStable
  apply journalNonordinary
  have released := withIdleDelivery sentSafe
  have fenced := fenceNonordinary (state := sent.state) (owner := state.scenario.owner) sentSafe
  repeat' first
    | exact released
    | exact fenced
    | (have next := released
       simp only [sent, planned, attempt, *] at next
       exact next)
    | (have next := fenced
       simp only [sent, planned, attempt, *] at next
       exact next)
    | split

private theorem resolveNotificationNonordinary {active : Notification} {id : RequestId} (safe : Nonordinary state)
    (activeSafe : NonordinaryTarget active.write.target) :
    Nonordinary (resolveNotificationWrite state turn active id write result).1 := by
  unfold resolveNotificationWrite
  split
  · rename_i next advanced
    apply withNotification (state := (recordWrite state id write result).1) safe
    show NonordinaryTarget next.target
    rwa [(ActiveWrite.advance_fields advanced).1]
  · rename_i next advanced
    have target : NonordinaryTarget next.target := by rwa [(ActiveWrite.advance_fields advanced).1]
    have preserved : Nonordinary
        (journal state {(recordWrite state id write result).1 with
          delivery := .writing {active with write := next, effective := true}}
          turn (.write (recordWrite state id write result).2)) :=
      withNotification (state := (recordWrite state id write result).1) safe target
    cases write.target
    all_goals first | exact preserved | exact completeNonordinary preserved
  · exact stopNonordinary (withNotification (state := (recordWrite state id write result).1) safe
      (active := {active with effective :=
        active.effective || (recordWrite state id write result).2.possiblyEffective}) activeSafe) activeSafe
  · exact stopNonordinary safe activeSafe

private theorem advanceNonordinary {active : Notification} (safe : Nonordinary state)
    (activeSafe : NonordinaryTarget active.write.target) :
    Nonordinary (advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_preserves state turn active echoChecked Nonordinary safe
  · exact fenceNonordinary (state := state) (owner := state.scenario.owner) safe
  · exact stopNonordinary safe activeSafe
  · intro stamped write preview _ same selected evidence sent
    have target : NonordinaryTarget stamped.write.target := by rwa [same]
    have next : Nonordinary sent.state :=
      requestWithPreviewNonordinary (withNotification safe target) (requestLiteralNonordinary activeSafe selected)
    exact ⟨next, abandonStepNonordinary next, fun _ => resolveNotificationNonordinary next target⟩

private theorem startLiteralNonordinary {insertion : String} (safe : Nonordinary state) :
    Nonordinary (startLiteral state turn frozen insertion).1 := by
  unfold startLiteral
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
  repeat' first
    | exact safe
    | exact reserveRequestNonordinary safe
    | (apply startLiteralNonordinary
       apply journalNonordinary
       exact ⟨(reserved _).awaiting, (by intro _ impossible; cases impossible),
         (by intro _ impossible; cases impossible)⟩)
    | (apply journalNonordinary
       apply fenceNonordinary
       exact ⟨(reserved _).awaiting, (by intro _ impossible; cases impossible),
         (by intro _ impossible; cases impossible)⟩)
    | split

private theorem enterResultNonordinary {id : RequestId} (safe : Nonordinary state) :
    Nonordinary (resolveEnter state turn id write result) := by
  unfold resolveEnter
  dsimp only [recordWrite, Prod.fst, Prod.snd]
  repeat' first | exact ⟨safe.awaiting, safe.closing, safe.notification⟩ | split

private theorem enterRequestNonordinary {write : WriteRequest} (safe : Nonordinary state)
    (targetEq : write.target = .message target) : Nonordinary (request state turn (.ptyWrite write)).state :=
  requestNonordinary (safe := safe) (permitted := by simp [NonordinaryRequest, NonordinaryTarget, targetEq])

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
    | exact withIdleDelivery (state := abandoned) unchanged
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

theorem prepareTransportNonordinary (safe : Nonordinary state) :
    Nonordinary (prepareTransport state turn).1 := by
  exact prepareTransport_preserves Nonordinary (reopenNonordinary safe) (fun _ => houseNonordinary)
    (fun _ valid => ⟨valid.awaiting, valid.closing, valid.notification⟩)
    (fun _ valid => valid) (fun _ _ => insertNonordinary) (fun _ _ => lateNonordinary)

private theorem pendingNonordinary (safe : Nonordinary state) :
    Nonordinary (servicePending state turn due).1 := by
  unfold servicePending
  simp only [Id.run]
  split
  next waiting isPending =>
    split
    · exact fenceNonordinary (state := state) (owner := waiting.owner) safe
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
    (notificationOwns := (serviceEnter state turn due editor).1.notificationOwns) entered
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
    obtain ⟨_, advanced⟩ := step_service_eq advanced
    have target : (service before turn).1 = after := congrArg Prod.fst advanced
    simpa only [target] using serviceNonordinary (turn := turn) ih

attribute [spec_entry] NonordinaryTarget NonordinaryRequest Nonordinary requestNonordinary
  serviceOrdinaryNonordinary prepareInboxNonordinary prepareTransportNonordinary serviceNonordinary
  reachableNonordinary

end Runner.Frame
