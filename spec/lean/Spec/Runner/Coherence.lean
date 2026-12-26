import Spec.Runner

namespace Runner

@[spec_entry] structure ReservationCoherent (state : State) : Prop where
  pendingFrozen : ∀ pending, state.pending = some pending →
    ∃ frozen, state.frozen = some frozen ∧ frozen.reservation = pending.reservation
  activeFrozen : ∀ active, state.notification = some active →
    ∃ frozen, state.frozen = some frozen ∧ frozen.reservation = active.reservation
  exclusive : ∀ pending, state.pending = some pending → state.notification = none

private theorem noOperations {state : State} (pending : state.pending = none)
    (active : state.notification = none) : ReservationCoherent state :=
  ⟨by simp [pending], by simp [active], by simp [pending]⟩

private theorem installedPending {state : State} {pending : Accounting}
    {frozen : FrozenNotification} (present : state.pending = some pending)
    (inactive : state.notification = none) (backed : state.frozen = some frozen)
    (same : frozen.reservation = pending.reservation) : ReservationCoherent state := by
  refine ⟨?_, by simp [inactive], fun _ _ => inactive⟩
  intro other found
  exact ⟨frozen, backed, same.trans (congrArg Accounting.reservation (Option.some.inj (present.symm.trans found)))⟩

private theorem installedActive {state : State} {active : Notification}
    {frozen : FrozenNotification} (present : state.notification = some active)
    (idle : state.pending = none) (backed : state.frozen = some frozen)
    (same : frozen.reservation = active.reservation) : ReservationCoherent state := by
  refine ⟨by simp [idle], ?_, by simp [idle]⟩
  intro other found
  exact ⟨frozen, backed, same.trans (congrArg Notification.reservation (Option.some.inj (present.symm.trans found)))⟩

private theorem ReservationCoherent.dropActive {state : State} (consistent : ReservationCoherent state) :
    ReservationCoherent { state with notification := none } :=
  ⟨consistent.pendingFrozen, by simp, fun _ _ => rfl⟩

private theorem ReservationCoherent.pendingOfActive {state : State} (consistent : ReservationCoherent state)
    (active : state.notification = some notification) : state.pending = none := by
  cases present : state.pending with
  | none => rfl
  | some pending => rw [consistent.exclusive pending present] at active; contradiction

@[spec_entry] theorem ReservationCoherent.pending_none_of_unfrozen {state : State}
    (consistent : ReservationCoherent state) (unfrozen : state.frozen = none) : state.pending = none := by
  cases present : state.pending with
  | none => rfl
  | some pending =>
    obtain ⟨frozen, backing, _⟩ := consistent.pendingFrozen pending present
    rw [unfrozen] at backing
    contradiction

@[spec_entry] theorem create_coherent (created : create scenario = .ok state) :
    ReservationCoherent state := by
  by_cases invalid : scenario.recipient ≤ 0
  · simp [create, invalid] at created
    contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause => simp [create, invalid, terminal] at created; contradiction
  | ok frame =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause => simp [create, invalid, terminal, outer] at created; contradiction
    | ok configured =>
      simp [create, invalid, terminal, outer] at created
      let expected : State :=
        { scenario
          terminal := frame
          outer := configured
          requestChannel := scenario.invocation
          queueSnapshot := fun _ => by
            constructor <;> simp [Messaging.sqlQueue] }
      change Except.ok expected = Except.ok state at created
      rw [← Except.ok.inj created]
      exact noOperations rfl rfl

@[spec_entry] theorem accounting_coherent (state : State) (pending : Accounting) (reply : Response)
    (consistent : ReservationCoherent state) (inactive : state.notification = none) :
    ReservationCoherent (applyAccounting state pending reply).1 := by
  unfold applyAccounting
  repeat' first
    | exact consistent
    | exact noOperations rfl rfl
    | exact noOperations rfl inactive
    | split

@[spec_entry] theorem accounting_committed_frozen (state : State) (pending : Accounting)
    (prior : FrozenNotification) (rows : List Storage.MessageRow)
    (present : state.pending = some pending) (frozen : state.frozen = some prior)
    (consistent : ReservationCoherent state)
    (committed : Queue.complete state.queued pending.reservation pending.completedAt = .ok rows) :
    let next := (applyAccounting state pending (.accounting (.committed true))).1
    next.pending = none ∧ next.notification = none ∧
      next.frozen = (if pending.reservation.written + 1 < pending.reservation.total then
        some { prior with reservation := { pending.reservation with written := pending.reservation.written + 1 } }
      else none) := by
  obtain ⟨actual, backing, agreement⟩ := consistent.pendingFrozen pending present
  have equal : actual = prior := Option.some.inj (backing.symm.trans frozen)
  subst actual
  simp only [applyAccounting, Response.accountingDecision, AccountingObservation.classify]
  split
  · rename_i cause rejected
    rw [committed] at rejected
    contradiction
  · simp [frozen, agreement, consistent.exclusive pending present]

@[spec_entry] theorem completion_coherent (state : State) (turn : Turn) (active : Notification)
    (part : MessagePart) (backed : ∃ frozen, state.frozen = some frozen ∧ frozen.reservation = active.reservation) :
    ReservationCoherent (completeNotification state turn active part).1 := by
  obtain ⟨frozen, backing, same⟩ := backed
  unfold completeNotification
  dsimp only
  split
  · let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
    let occupied : Occupied := { part }
    let enter := ((state.queued.find? (·.id == part.message)).map (·.sender)).map fun sender =>
      { part
        sender
        attempt := active.write.attempt
        literalBoundary := (Terminal.snapshot state.terminal).screenSeq
        bracketed := active.write.literal.bracketed : EnterAuthority }
    let installed :=
      journal state { state with notification := none, pending := some pending, occupied := some occupied, enter } turn
        (.complete pending)
    have coherent : ReservationCoherent installed := installedPending rfl rfl backing same
    let sent := request installed turn (.account pending 0)
    have sentCoherent : ReservationCoherent sent.state :=
      ⟨coherent.pendingFrozen, coherent.activeFrozen, coherent.exclusive⟩
    have next := accounting_coherent sent.state pending sent.response sentCoherent rfl
    exact ⟨next.pendingFrozen, next.activeFrozen, next.exclusive⟩
  · exact installedPending rfl rfl backing same

private theorem mapActive_coherent (state : State) (consistent : ReservationCoherent state)
    (transform : Notification → Notification) (keeps : ∀ active, (transform active).reservation = active.reservation) :
    ReservationCoherent {state with notification := state.notification.map transform} := by
  refine ⟨consistent.pendingFrozen, ?_, ?_⟩
  · intro active candidate
    change state.notification.map transform = some active at candidate
    cases present : state.notification with
    | none => simp [present] at candidate
    | some original =>
      simp only [present, Option.map_some, Option.some.injEq] at candidate
      subst active
      obtain ⟨frozen, backed, same⟩ := consistent.activeFrozen original present
      exact ⟨frozen, backed, same.trans (keeps original).symm⟩
  · intro pending present
    change state.notification.map transform = none
    rw [consistent.exclusive pending present]
    rfl

private theorem abandoned_step (state : State) (turn : Turn) (entry : RequestId × Request)
    (consistent : ReservationCoherent state) :
    ReservationCoherent (abandonOutstandingStep turn state entry) ∧
      (state.notification = none → (abandonOutstandingStep turn state entry).notification = none) := by
  obtain ⟨id, request⟩ := entry
  unfold abandonOutstandingStep
  split
  · rename_i write
    dsimp only
    split
    · let transform := fun (active : Notification) =>
        if write.stage == .literal && active.write.target == write.target then
          { active with effective := true } else active
      have keeps (active : Notification) : (transform active).reservation = active.reservation := by
        unfold transform
        split <;> rfl
      have coherent := mapActive_coherent state consistent transform keeps
      refine ⟨⟨coherent.pendingFrozen, coherent.activeFrozen, coherent.exclusive⟩, ?_⟩
      intro inactive
      change state.notification.map transform = none
      simp [inactive]
    · exact ⟨⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩, fun inactive => inactive⟩
  · exact ⟨consistent, fun inactive => inactive⟩

set_option maxRecDepth 4096 in
set_option maxHeartbeats 2000000 in
@[spec_entry] theorem stop_coherent (state : State) (turn : Turn) (active : Notification)
    (unknown : Bool) (consistent : ReservationCoherent state) (idle : state.pending = none) :
    ReservationCoherent (stopNotification state turn active unknown).1 := by
  unfold stopNotification
  rw [Id.run]
  dsimp only
  by_cases lost : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left lost]
    exact noOperations rfl rfl
  rw [ite_eq_right lost]
  by_cases partialKnown : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left partialKnown]
    exact consistent.dropActive
  rw [ite_eq_right partialKnown]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  by_cases missing : ((unknown || active.effective) && attempt.isNone) = true
  · rw [ite_eq_left missing]
    exact noOperations rfl rfl
  rw [ite_eq_right missing]
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
      Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation, Queue.release state.queued active.reservation)
  let crashed := (request state turn planned.1).response == Response.processLost
  change ReservationCoherent (if crashed then (_ : State × List Effect) else _).1
  split
  · exact noOperations rfl rfl
  have finish (next : State) (success : List Effect) (failure : String → List Effect) (pending : next.pending = none)
      (notification : next.notification = none) :
      ReservationCoherent (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with closing }, success)
        | .error cause => (journalCrash next {next with status := .completed 1} turn, failure cause)).1 := by
    split <;> exact noOperations pending notification
  apply finish
  all_goals
    simp only [journal]
    repeat' first
      | exact idle
      | rfl
      | (split <;> try dsimp only)

@[spec_entry] theorem resolve_literal_coherent (state : State) (turn : Turn) (active : Notification)
    (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (consistent : ReservationCoherent state) (idle : state.pending = none)
    (backed : ∃ frozen, state.frozen = some frozen ∧ frozen.reservation = active.reservation) :
    ReservationCoherent (resolveNotificationWrite state turn active id write result).1 := by
  obtain ⟨frozen, backing, same⟩ := backed
  unfold resolveNotificationWrite
  split
  · exact installedActive rfl idle backing same
  · dsimp only
    split
    · exact completion_coherent _ _ _ _ ⟨frozen, backing, same⟩
    · exact installedActive rfl idle backing same
  · exact stop_coherent _ _ _ _ (installedActive rfl idle backing same) idle
  · exact stop_coherent _ _ _ _ consistent idle

@[spec_entry] theorem advance_literal_coherent (state : State) (turn : Turn) (active : Notification)
    (echoChecked : Bool) (consistent : ReservationCoherent state) (idle : state.pending = none)
    (backed : ∃ frozen, state.frozen = some frozen ∧ frozen.reservation = active.reservation) :
    ReservationCoherent (advanceNotification state turn active echoChecked).1 := by
  obtain ⟨frozen, backing, same⟩ := backed
  have issue (updated : Notification) (matching : frozen.reservation = updated.reservation)
      (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked) :
      ReservationCoherent (match updated.write.request turn.now with
        | some write =>
          let stamped := if updated.attemptedAt.isSome then updated
            else { updated with attemptedAt := some turn.previewAttemptStamp }
          let evidence := stamped.attemptedAt.map fun attemptedAt =>
            (⟨stamped.reservation, attemptedAt⟩ : Queue.Attempt)
          let sent := request { state with notification := some stamped, attemptEvidence := evidence }
            turn (.ptyWrite write) (some preview)
          if sent.response == Response.processLost then
            (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
          else match writeResult sent.response with
          | some result =>
            let outcome := resolveNotificationWrite sent.state turn stamped sent.id write result
            (outcome.1, sent.effect :: outcome.2)
          | _ => (sent.state, [sent.effect])
        | _ => stopNotification state turn updated false).1 := by
    split
    next write issued =>
      let stamped := if updated.attemptedAt.isSome then updated
        else { updated with attemptedAt := some turn.previewAttemptStamp }
      have sameStamp : frozen.reservation = stamped.reservation := by
        unfold stamped
        split <;> exact matching
      let evidence := stamped.attemptedAt.map fun attemptedAt =>
        (⟨stamped.reservation, attemptedAt⟩ : Queue.Attempt)
      let sent := request { state with notification := some stamped, attemptEvidence := evidence }
        turn (.ptyWrite write) (some preview)
      have next : ReservationCoherent sent.state := installedActive rfl idle backing sameStamp
      change ReservationCoherent (if sent.response == Response.processLost then
        (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
        else match writeResult sent.response with
        | some result =>
          let outcome := resolveNotificationWrite sent.state turn stamped sent.id write result
          (outcome.1, sent.effect :: outcome.2)
        | _ => (sent.state, [sent.effect])).1
      split
      · exact (abandoned_step sent.state turn (sent.id, .ptyWrite write) next).1
      split
      · exact resolve_literal_coherent _ _ _ _ _ _ next idle ⟨frozen, backing, sameStamp⟩
      · exact next
    · exact stop_coherent _ _ _ _ consistent idle
  unfold advanceNotification
  dsimp only [Id.run, Pure.pure, Bind.bind]
  split
  · exact consistent
  split
  · split
    · exact noOperations rfl rfl
    · exact consistent
  split
  · split
    · exact stop_coherent _ _ _ _ consistent idle
    · exact consistent
  split
  · exact noOperations rfl rfl
  split
  · exact issue active same _
  · generalize echoed : Editor.Inspection.continuationPrefix
        (Editor.inspect state.scenario.backend state.scenario.role active.initialFrame)
        (inspectEditor state) active.insertion active.echoed
          (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0) = kept
    cases kept with
    | none => exact stop_coherent _ _ _ _ consistent idle
    | some count =>
      dsimp only [Option.bind]
      exact issue { active with echoed := count } same _

@[spec_entry] theorem start_part_coherent (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) (idle : state.pending = none) (backing : state.frozen = some frozen) :
    ReservationCoherent (startPart state turn frozen insertion).1 := by
  unfold startPart
  apply advance_literal_coherent
  · exact installedActive rfl idle backing rfl
  · exact idle
  · exact ⟨frozen, backing, rfl⟩

@[spec_entry] theorem start_notification_coherent (state : State) (turn : Turn) (editor : Editor.Inspection)
    (consistent : ReservationCoherent state) (idle : state.pending = none) :
    ReservationCoherent (startNotification state turn editor).1 := by
  unfold startNotification
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first
    | exact consistent
    | exact ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩
    | exact noOperations rfl rfl
    | apply start_part_coherent
      · exact idle
      · first | rfl | assumption
    | split

theorem service_pending_coherent (state : State) (turn : Turn) (due : Due)
    (consistent : ReservationCoherent state) : ReservationCoherent (servicePending state turn due).1 := by
  unfold servicePending
  dsimp only [Id.run, Pure.pure, Bind.bind]
  split
  · rename_i pending waiting
    split
    · exact noOperations rfl rfl
    split
    · rename_i operation selected
      have inactive := consistent.exclusive pending waiting
      let sent := request state turn operation
      have coherent : ReservationCoherent sent.state :=
        ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩
      have next := accounting_coherent sent.state pending sent.response coherent inactive
      exact ⟨next.pendingFrozen, next.activeFrozen, next.exclusive⟩
    · exact consistent
  · exact consistent

private theorem resolvedEnter_coherent {requestId : RequestId} (consistent : ReservationCoherent state) :
    ReservationCoherent (resolveEnter state turn requestId write result) := by
  unfold resolveEnter
  dsimp only
  split <;> exact ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩

private theorem humanWrite_coherent (consistent : ReservationCoherent state)
    (changed : humanWrite state accepted = .ok after) : ReservationCoherent after := by
  unfold humanWrite at changed
  dsimp only at changed
  generalize observed : OuterInput.forward state.outer accepted _ _ = outcome at changed
  cases outcome with
  | error cause => simp [Bind.bind, Except.bind] at changed
  | ok outer =>
    simp only [Bind.bind, Except.bind] at changed
    have same := Except.ok.inj changed
    rw [← same]
    exact ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩

theorem late_reply_coherent (state : State) (turn : Turn) (reply : Reply)
    (allowCompletion : Bool) (consistent : ReservationCoherent state) :
    ReservationCoherent (lateReply state turn reply allowCompletion).1 := by
  unfold lateReply
  dsimp only [Id.run, Pure.pure, Bind.bind]
  let filtered := {state with awaiting := state.awaiting.filter (· != (reply.id, reply.request))}
  have coherent : ReservationCoherent filtered :=
    ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩
  let stopped := { filtered with processLost := true }
  have stoppedCoherent : ReservationCoherent stopped :=
    ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩
  repeat' first
    | exact coherent
    | exact (abandoned_step stopped turn (reply.id, reply.request) stoppedCoherent).1
    | exact resolvedEnter_coherent coherent
    | apply resolve_literal_coherent
      · exact coherent
      · exact coherent.pendingOfActive (by assumption)
      · exact coherent.activeFrozen _ (by assumption)
    | apply humanWrite_coherent (state := (recordWrite filtered _ _ _).1)
      · exact ⟨coherent.pendingFrozen, coherent.activeFrozen, coherent.exclusive⟩
      · assumption
    | (unfold resolveClosing; dsimp only [Id.run, Pure.pure]; split <;>
        exact ⟨coherent.pendingFrozen, coherent.activeFrozen, coherent.exclusive⟩)
    | (dsimp only)
    | split
    | exact ⟨coherent.pendingFrozen, coherent.activeFrozen, coherent.exclusive⟩

theorem service_ordinary_coherent (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) (consistent : ReservationCoherent state) :
    ReservationCoherent (serviceOrdinary state turn editor notificationOwns).1 := by
  unfold serviceOrdinary
  repeat' first
    | exact ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩
    | (dsimp only)
    | split

@[spec_entry] structure SameReservationFields (before after : State) : Prop where
  pending : after.pending = before.pending
  active : after.notification = before.notification
  frozen : after.frozen = before.frozen

theorem SameReservationFields.coherent (frame : SameReservationFields before after)
    (consistent : ReservationCoherent before) : ReservationCoherent after := by
  have pending := frame.pending
  have active := frame.active
  have frozen := frame.frozen
  refine ⟨?_, ?_, ?_⟩
  · simpa only [pending, frozen] using consistent.pendingFrozen
  · simpa only [active, frozen] using consistent.activeFrozen
  · simpa only [pending, active] using consistent.exclusive

theorem SameReservationFields.trans (first : SameReservationFields before middle)
    (second : SameReservationFields middle after) : SameReservationFields before after :=
  ⟨second.pending.trans first.pending, second.active.trans first.active, second.frozen.trans first.frozen⟩

private theorem humanWrite_fields (changed : humanWrite state accepted = .ok after) :
    SameReservationFields state after := by
  unfold humanWrite at changed
  dsimp only at changed
  generalize observed : OuterInput.forward state.outer accepted _ _ = result at changed
  cases result with
  | error cause => simp [Bind.bind, Except.bind] at changed
  | ok outer =>
    simp only [Bind.bind, Except.bind] at changed
    rw [← Except.ok.inj changed]
    exact ⟨rfl, rfl, rfl⟩

private theorem closingReply_fields (state : State) (turn : Turn) (closing : Closing) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) :
    SameReservationFields state (resolveClosing state turn closing id write result).1 := by
  unfold resolveClosing
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | (dsimp only) | split

private theorem abandoningNonliteral_fields (state : State) (turn : Turn) (id : RequestId)
    (write : WriteRequest) (stage : write.stage ≠ .literal) :
    SameReservationFields state (abandonOutstandingStep turn state (id, .ptyWrite write)) := by
  unfold abandonOutstandingStep
  dsimp only
  split
  · refine ⟨rfl, ?_, rfl⟩
    change (state.notification.map fun active =>
      if write.stage == .literal && active.write.target == write.target then
        { active with effective := true } else active) = state.notification
    simp [stage]
  · exact ⟨rfl, rfl, rfl⟩

private theorem closing_request_nonliteral {closing : Closing} {now : Nat} {write : WriteRequest}
    (issued : closing.request now = some write) : write.stage ≠ .literal := by
  unfold Closing.request at issued
  split at issued
  · cases issued
    intro same
    cases same
  · cases issued

private theorem closing_fields (state : State) (turn : Turn) :
    SameReservationFields state (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first
    | exact ⟨rfl, rfl, rfl⟩
    | exact ⟨(closingReply_fields _ _ _ _ _ _).pending, (closingReply_fields _ _ _ _ _ _).active,
        (closingReply_fields _ _ _ _ _ _).frozen⟩
    | (dsimp only)
    | split
  rename_i write issued crashed
  let sent := request state turn (.ptyWrite write)
  have frame := abandoningNonliteral_fields sent.state turn sent.id write (closing_request_nonliteral issued)
  exact ⟨frame.pending, frame.active, frame.frozen⟩

private theorem forwarding_fields (state : State) (turn : Turn) :
    SameReservationFields state (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Pure.pure, Bind.bind]
  have human (current after : State) (count : Nat) (changed : humanWrite current count = .ok after)
      (same : SameReservationFields state current) : SameReservationFields state after :=
    same.trans (humanWrite_fields changed)
  repeat' first
    | exact ⟨rfl, rfl, rfl⟩
    | apply human
      · assumption
      · exact ⟨rfl, rfl, rfl⟩
    | (dsimp only)
    | split

private theorem draining_fields (state : State) (turn : Turn) :
    SameReservationFields state (drainTransport state turn).1 := by
  unfold drainTransport
  simp only [Id.run]
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | split


private theorem director_begin_fields (state : State) (turn : Turn) :
    SameReservationFields state (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  simp only [Id.run]
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | split

private theorem director_finish_fields (before state : State) (turn : Turn) (drained : Bool) :
    SameReservationFields state (finishDirectorStatus before state turn drained).1 := by
  unfold finishDirectorStatus
  simp only [Id.run]
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | split

private theorem occupied_fields (state : State) (due : Due) (editor : Editor.Inspection) :
    SameReservationFields state (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | split

theorem enter_fields (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    SameReservationFields state (serviceEnter state turn due editor).1 := by
  unfold serviceEnter
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first
    | exact ⟨rfl, rfl, rfl⟩
    | (unfold resolveEnter; dsimp only; split <;> exact ⟨rfl, rfl, rfl⟩)
    | (dsimp only)
    | split

theorem ordinary_fields (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) : SameReservationFields state (serviceOrdinary state turn editor notificationOwns).1 := by
  unfold serviceOrdinary
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | (dsimp only) | split

@[spec_entry] theorem prepared_fields (state : State) (turn : Turn) :
    SameReservationFields state (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := (serviceClosing state turn).1
  let forwarded := if closed.status == .running && !closed.transportStopped && !closed.processLost then
    forwardHuman closed turn else (closed, [])
  let human := forwarded.1
  have forward : SameReservationFields closed human := by
    dsimp only [human, forwarded]
    split
    · exact forwarding_fields closed turn
    · exact ⟨rfl, rfl, rfl⟩
  let drained := (drainInbox human turn).1
  have drain : SameReservationFields human drained := by
    unfold drained drainInbox
    split
    · exact ⟨rfl, rfl, rfl⟩
    · exact draining_fields human turn
  let surfaced := (beginInboxStatus drained turn).1
  have surface : SameReservationFields drained surfaced := by
    unfold surfaced beginInboxStatus
    split
    · exact ⟨rfl, rfl, rfl⟩
    · exact director_begin_fields drained turn
  have reached := (closing_fields state turn).trans
    (forward.trans (drain.trans surface))
  let scheduled := { surfaced with deadlines :=
    (schedule surfaced.deadlines (surfaced.occupied.map (fun row : Occupied => row.part)) turn.now turn.service).2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled
    (schedule surfaced.deadlines (surfaced.occupied.map (fun row : Occupied => row.part)) turn.now turn.service).1 editor
  have middle : SameReservationFields state scheduled := ⟨reached.pending, reached.active, reached.frozen⟩
  have settled : SameReservationFields state inspected := middle.trans (occupied_fields _ _ _)
  change SameReservationFields state (if ordinaryBarrierCleared inspected editor
    then { inspected with ordinaryBarrier := none } else inspected)
  split <;> exact ⟨settled.pending, settled.active, settled.frozen⟩

private theorem noNewLateActive (state : State) (turn : Turn) (reply : Reply) (allowCompletion : Bool)
    (consistent : ReservationCoherent state)
    (inactive : state.notification = none) : (lateReply state turn reply allowCompletion).1.notification = none := by
  unfold lateReply
  dsimp only [Id.run, Pure.pure, Bind.bind]
  let stopped := { state with processLost := true, awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
  have stoppedCoherent : ReservationCoherent stopped :=
    ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩
  have enter (current : State) (nothing : current.notification = none) (id : RequestId)
      (write : WriteRequest) (result : WriteResult) :
      (resolveEnter current turn id write result).notification = none := by
    unfold resolveEnter
    dsimp only
    split <;> exact nothing
  have human (current after : State) (count : Nat) (changed : humanWrite current count = .ok after)
      (nothing : current.notification = none) : after.notification = none :=
    (humanWrite_fields changed).active.trans nothing
  repeat' first
    | exact inactive
    | exact (abandoned_step stopped turn (reply.id, reply.request) stoppedCoherent).2 inactive
    | exact (closingReply_fields _ _ _ _ _ _).active.trans inactive
    | (apply enter; exact inactive)
    | (apply human <;> first | assumption | exact inactive)
    | (simp [inactive] at *; done)
    | (dsimp only)
    | split


private theorem abandoned_fields (state : State) (turn : Turn) (consistent : ReservationCoherent state) :
    ReservationCoherent (abandonOutstanding state turn) ∧
      (state.notification = none → (abandonOutstanding state turn).notification = none) := by
  have fold (entries : List (RequestId × Request)) (current : State) (valid : ReservationCoherent current) :
      ReservationCoherent (entries.foldl (abandonOutstandingStep turn) current) ∧
      (current.notification = none → (entries.foldl (abandonOutstandingStep turn) current).notification = none) := by
    induction entries generalizing current with
    | nil => exact ⟨valid, fun inactive => inactive⟩
    | cons item rest ih =>
      have first := abandoned_step current turn item valid
      have next := ih _ first.1
      exact ⟨next.1, fun inactive => next.2 (first.2 inactive)⟩
  exact fold state.awaiting {state with awaiting := []}
    ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩

private theorem reopen_coherent (state : State) (turn : Turn) (consistent : ReservationCoherent state) :
    ReservationCoherent (reopen state turn).1 ∧
      (state.notification = none → (reopen state turn).1.notification = none) := by
  have related := abandoned_fields state turn consistent
  unfold reopen
  simp only [Id.run]
  repeat' first
    | exact ⟨consistent, fun inactive => inactive⟩
    | exact ⟨⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩, fun inactive => inactive⟩
    | exact ⟨⟨related.1.pendingFrozen, related.1.activeFrozen, related.1.exclusive⟩, related.2⟩
    | exact ⟨noOperations rfl rfl, fun _ => rfl⟩
    | split

private theorem house_fields (state : State) (turn : Turn) :
    SameReservationFields state (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | split

private theorem inset_fields (state : State) (turn : Turn) (row : Storage.MessageRow) :
    SameReservationFields state (insertMessage state turn row).1 := by
  unfold insertMessage
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | split

private theorem insertAll_fields (rows : List Storage.MessageRow) (turn : Turn)
    (previous : State × List Effect) :
    SameReservationFields previous.1 (rows.foldl (fun (accumulated : State × List Effect) row =>
      let emitted := insertMessage accumulated.1 turn row
      (emitted.1, accumulated.2 ++ emitted.2)) previous).1 := by
  induction rows generalizing previous with
  | nil => exact ⟨rfl, rfl, rfl⟩
  | cons row rest ih =>
    let first := insertMessage previous.1 turn row
    exact (inset_fields previous.1 turn row).trans (ih (first.1, previous.2 ++ first.2))

private theorem replyAll_coherent (replies : List Reply) (turn : Turn) (allowCompletion : Bool)
    (previous : State × List Effect) (consistent : ReservationCoherent previous.1) :
    let after := (replies.foldl (fun (accumulated : State × List Effect) reply =>
      let emitted := lateReply accumulated.1 turn reply allowCompletion
      (emitted.1, accumulated.2 ++ emitted.2)) previous).1
    ReservationCoherent after ∧ (previous.1.notification = none → after.notification = none) := by
  induction replies generalizing previous with
  | nil => exact ⟨consistent, fun inactive => inactive⟩
  | cons item rest ih =>
    let next := lateReply previous.1 turn item allowCompletion
    have onwards := ih (next.1, previous.2 ++ next.2)
      (late_reply_coherent previous.1 turn item allowCompletion consistent)
    exact ⟨onwards.1, fun inactive => onwards.2 (noNewLateActive previous.1 turn item allowCompletion consistent inactive)⟩

@[spec_entry] theorem transport_coherent (state : State) (turn : Turn) (consistent : ReservationCoherent state) :
    ReservationCoherent (prepareTransport state turn).1 ∧
      (state.notification = none → (prepareTransport state turn).1.notification = none) := by
  let opening := (reopen state turn).1
  have first := reopen_coherent state turn consistent
  let housed := (serviceHousekeeping opening turn).1
  let output := (ingest housed turn).1
  let continued := if observedLost output turn then {output with input := InputService.retire output.input}
    else output
  have ingestFields : SameReservationFields housed output := ⟨rfl, rfl, rfl⟩
  have continuedFields : SameReservationFields output continued := by
    dsimp only [continued]
    split <;> exact ⟨rfl, rfl, rfl⟩
  have fixed := (house_fields opening turn).trans (ingestFields.trans continuedFields)
  let inserted := turn.inserts.foldl (fun (accumulated : State × List Effect) row =>
    let emitted := insertMessage accumulated.1 turn row
    (emitted.1, accumulated.2 ++ emitted.2)) (continued, [])
  have ingested : SameReservationFields opening inserted.1 :=
    fixed.trans (insertAll_fields turn.inserts turn (continued, []))
  have final := replyAll_coherent turn.replies turn state.pending.isNone (inserted.1, [])
    (ingested.coherent first.1)
  unfold prepareTransport
  dsimp only
  split
  · exact first
  · exact ⟨final.1, fun inactive => final.2 (ingested.active.trans (first.2 inactive))⟩

private theorem shutdown_coherent (state : State) (turn : Turn) :
    ReservationCoherent (shutdown state turn).1 := by
  unfold shutdown
  dsimp only
  repeat' first | exact noOperations rfl rfl | split

@[spec_entry] theorem mandatory_coherent (prepared : PreparedInbox) (turn : Turn) (pending : Accounting)
    (consistent : ReservationCoherent prepared.state) (inactive : prepared.state.notification = none) :
    ReservationCoherent (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  let sent := request prepared.state turn (.account pending 0)
  have sentCoherent : ReservationCoherent sent.state :=
    ⟨consistent.pendingFrozen, consistent.activeFrozen, consistent.exclusive⟩
  have next := accounting_coherent sent.state pending sent.response sentCoherent inactive
  exact service_ordinary_coherent _ _ _ _ ⟨next.pendingFrozen, next.activeFrozen, next.exclusive⟩

theorem mandatory_coherent_of_pending (prepared : PreparedInbox) (turn : Turn) (pending : Accounting)
    (consistent : ReservationCoherent prepared.state) (present : prepared.state.pending = some pending) :
    ReservationCoherent (serviceMandatory prepared turn pending).1 :=
  mandatory_coherent prepared turn pending consistent (consistent.exclusive pending present)

@[spec_entry] theorem inbox_coherent (prepared : PreparedInbox) (turn : Turn)
    (consistent : ReservationCoherent prepared.state) : ReservationCoherent (serviceInbox prepared turn).1 := by
  unfold serviceInbox
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [Id.run]
  split
  · exact consistent
  split
  · exact service_ordinary_coherent _ _ _ _ (service_pending_coherent _ _ _ consistent)
  · rename_i waiting
    have idle : state.pending = none := by simpa using waiting
    split
    · split
      · exact service_ordinary_coherent _ _ _ _ consistent
      · exact consistent
    split
    · exact service_ordinary_coherent _ _ _ _ consistent
    let entered := (serviceEnter state turn due editor).1
    have entering := enter_fields state turn due editor
    have enteredCoherent : ReservationCoherent entered := entering.coherent consistent
    split
    · exact enteredCoherent
    let owns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
    let served := (serviceOrdinary entered turn editor owns).1
    have fields := entering.trans (ordinary_fields entered turn editor owns)
    have servedCoherent : ReservationCoherent served := fields.coherent consistent
    have stillIdle := fields.pending.trans idle
    split
    · exact servedCoherent
    split
    · rename_i active present
      exact advance_literal_coherent served turn active false servedCoherent stillIdle
        (servedCoherent.activeFrozen active present)
    split
    · exact start_notification_coherent served turn editor servedCoherent stillIdle
    · exact servedCoherent

private theorem finish_prepared_coherent (before state : State) (turn : Turn) (drainReady : Bool)
    (consistent : ReservationCoherent state) :
    ReservationCoherent (finishPrepared before state turn drainReady).1 := by
  unfold finishPrepared
  split
  · exact noOperations rfl rfl
  split
  · have next := (director_begin_fields state { turn with shutdown := true }).coherent consistent
    exact ⟨next.pendingFrozen, next.activeFrozen, next.exclusive⟩
  · exact (director_finish_fields before state turn drainReady).coherent consistent

@[spec_entry] theorem service_reservation_coherent (state : State) (turn : Turn)
    (consistent : ReservationCoherent state) : ReservationCoherent (service state turn).1 := by
  unfold service
  dsimp only
  let transported := (prepareTransport state turn).1
  have prior := transport_coherent state turn consistent
  split
  · exact noOperations rfl rfl
  split
  · exact shutdown_coherent _ _
  let prepared := prepareInbox transported turn
  have fields := prepared_fields transported turn
  have ready : ReservationCoherent prepared.state := fields.coherent prior.1
  apply finish_prepared_coherent
  split
  · rename_i pending budget selected
    have inactive : state.notification = none := by
      cases present : state.pending with
      | none => simp [accountingRequest, present] at selected
      | some waiting => exact consistent.exclusive waiting present
    exact mandatory_coherent prepared turn pending ready (fields.active.trans (prior.2 inactive))
  · exact inbox_coherent prepared turn ready

@[spec_entry] theorem Reachable.reservation_coherent (reached : Reachable turns effects state) :
    ReservationCoherent state := by
  induction reached with
  | initial created => exact create_coherent created
  | @extend previousTurns previousEffects before turn emitted after prior advanced ih =>
    by_cases allowed : admissible before turn = true
    · have evaluated : Except.ok (ε := String) (service before turn) = .ok (after, emitted) := by
        simpa only [step, evaluate, allowed, ite_true] using advanced
      have equal : (service before turn).1 = after := congrArg Prod.fst (Except.ok.inj evaluated)
      rw [← equal]
      exact service_reservation_coherent before turn ih
    · simp [step, evaluate, allowed] at advanced

end Runner

attribute [guide_entry] Runner.resolve_literal_coherent Runner.Reachable.reservation_coherent
