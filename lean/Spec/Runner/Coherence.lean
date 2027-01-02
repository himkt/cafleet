import Spec.Runner.Message.Dispatch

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
    (rows : List Storage.MessageRow) (present : state.pending = some pending)
    (consistent : ReservationCoherent state)
    (committed : Queue.complete state.queued pending.reservation pending.completedAt = .ok rows) :
    let next := (applyAccounting state pending (.accounting (.committed true))).1
    next.pending = none ∧ next.notification = none ∧ next.frozen = none ∧
      next.occupied = state.occupied ∧ next.enter = state.enter := by
  simp only [applyAccounting, Response.accountingDecision, AccountingObservation.classify]
  split
  · rename_i cause rejected
    rw [committed] at rejected
    contradiction
  · simp [consistent.exclusive pending present]

@[spec_entry] theorem completion_coherent (state : State) (turn : Turn) (active : Notification)
    (target : MessageTarget) (backed : ∃ frozen, state.frozen = some frozen ∧ frozen.reservation = active.reservation) :
    ReservationCoherent (completeNotification state turn active target).1 := by
  obtain ⟨frozen, backing, same⟩ := backed
  unfold completeNotification
  dsimp only
  split
  · let pending : Accounting := ⟨state.scenario.owner, active.reservation, turn.previewCompletionStamp⟩
    let occupied : Occupied := { target }
    let enter := notificationEnterAuthority state active target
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
private theorem stop_fields (state : State) (turn : Turn) (active : Notification)
    (unknown : Bool) :
    let next := (stopNotification state turn active unknown).1
    (state.pending = none → next.pending = none) ∧ next.notification = none ∧ next.frozen = none := by
  dsimp only
  unfold stopNotification
  rw [Id.run]
  dsimp only
  by_cases lost : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left lost]
    exact ⟨fun _ => rfl, rfl, rfl⟩
  rw [ite_eq_right lost]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  by_cases missing : ((unknown || active.effective) && attempt.isNone) = true
  · rw [ite_eq_left missing]
    exact ⟨fun _ => rfl, rfl, rfl⟩
  rw [ite_eq_right missing]
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
      Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation, Queue.release state.queued active.reservation)
  let crashed := (request state turn planned.1).response == Response.processLost
  change let next := (if crashed then (_ : State × List Effect) else _).1
    (state.pending = none → next.pending = none) ∧ next.notification = none ∧ next.frozen = none
  split
  · exact ⟨fun _ => rfl, rfl, rfl⟩
  have finish (next : State) (success : List Effect) (failure : String → List Effect) (pending : state.pending = none → next.pending = none)
      (notification : next.notification = none) (frozen : next.frozen = none) :
      let closed := (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with closing }, success)
        | .error cause => (journalCrash next {next with status := .completed 1} turn, failure cause)).1
      (state.pending = none → closed.pending = none) ∧ closed.notification = none ∧ closed.frozen = none := by
    dsimp only
    split <;> exact ⟨pending, notification, frozen⟩
  apply finish
  all_goals
    simp only [journal]
    repeat' first
      | exact id
      | exact fun _ => rfl
      | rfl
      | (split <;> try dsimp only)

@[spec_entry] theorem stop_coherent (state : State) (turn : Turn) (active : Notification)
    (unknown : Bool) (idle : state.pending = none) :
    ReservationCoherent (stopNotification state turn active unknown).1 :=
  let fields := stop_fields state turn active unknown
  noOperations (fields.1 idle) fields.2.1

@[spec_entry] theorem resolve_literal_coherent (state : State) (turn : Turn) (active : Notification)
    (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (idle : state.pending = none)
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
  · exact stop_coherent _ _ _ _ idle
  · exact stop_coherent _ _ _ _ idle

@[spec_entry] theorem advance_literal_coherent (state : State) (turn : Turn) (active : Notification)
    (echoChecked : Bool) (consistent : ReservationCoherent state) (idle : state.pending = none)
    (backed : ∃ frozen, state.frozen = some frozen ∧ frozen.reservation = active.reservation) :
    ReservationCoherent (advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_preserves state turn active echoChecked ReservationCoherent consistent
  · exact noOperations rfl rfl
  · exact stop_coherent _ _ _ _ idle
  · intro stamped write preview reservation _ _ evidence sent
    obtain ⟨frozen, backing, same⟩ := backed
    have matchesStamp := same.trans reservation.symm
    have next : ReservationCoherent sent.state := installedActive rfl idle backing matchesStamp
    exact ⟨next, (abandoned_step sent.state turn (sent.id, .ptyWrite write) next).1,
      fun _ => resolve_literal_coherent _ _ _ _ _ _ idle ⟨frozen, backing, matchesStamp⟩⟩

@[spec_entry] theorem start_literal_coherent (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) (idle : state.pending = none) (backing : state.frozen = some frozen) :
    ReservationCoherent (startLiteral state turn frozen insertion).1 := by
  unfold startLiteral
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
    | apply start_literal_coherent
      · exact idle
      · rfl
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

private structure ReservationFrame (before after : State) : Prop extends SameReservationFields before after where
  noClosing : before.closing = none → after.closing = none

private theorem ReservationFrame.trans (first : ReservationFrame before middle)
    (second : ReservationFrame middle after) : ReservationFrame before after :=
  ⟨first.toSameReservationFields.trans second.toSameReservationFields,
    fun absent => second.noClosing (first.noClosing absent)⟩

private theorem humanWrite_fields (changed : humanWrite state accepted = .ok after) :
    ReservationFrame state after := by
  unfold humanWrite at changed
  dsimp only at changed
  generalize observed : OuterInput.forward state.outer accepted _ _ = result at changed
  cases result with
  | error cause => simp [Bind.bind, Except.bind] at changed
  | ok outer =>
    simp only [Bind.bind, Except.bind] at changed
    rw [← Except.ok.inj changed]
    exact ⟨⟨rfl, rfl, rfl⟩, id⟩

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
    ReservationFrame state (serviceClosing state turn).1 := by
  cases current : state.closing with
  | none =>
    simp only [serviceClosing, Id.run, current]
    exact ⟨⟨rfl, rfl, rfl⟩, id⟩
  | some closer =>
    have frame (same : SameReservationFields state (serviceClosing state turn).1) :
        ReservationFrame state (serviceClosing state turn).1 :=
      ⟨same, fun absent => by rw [current] at absent; cases absent⟩
    apply frame
    unfold serviceClosing
    rw [Id.run, current]
    dsimp only [Id.run, Pure.pure, Bind.bind]
    repeat' first
      | exact ⟨rfl, rfl, rfl⟩
      | exact ⟨(closingReply_fields _ _ _ _ _ _).pending, (closingReply_fields _ _ _ _ _ _).active,
          (closingReply_fields _ _ _ _ _ _).frozen⟩
      | (dsimp only)
      | split
    rename_i write issued crashed
    let sent := request state turn (.ptyWrite write)
    have abandoned := abandoningNonliteral_fields sent.state turn sent.id write (closing_request_nonliteral issued)
    exact ⟨abandoned.pending, abandoned.active, abandoned.frozen⟩

private theorem forwarding_fields (state : State) (turn : Turn) :
    ReservationFrame state (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Pure.pure, Bind.bind]
  have human (current after : State) (count : Nat) (changed : humanWrite current count = .ok after)
      (same : ReservationFrame state current) : ReservationFrame state after :=
    same.trans (humanWrite_fields changed)
  repeat' first
    | exact ⟨⟨rfl, rfl, rfl⟩, id⟩
    | apply human
      · assumption
      · exact ⟨⟨rfl, rfl, rfl⟩, id⟩
    | (dsimp only)
    | split

private theorem draining_fields (state : State) (turn : Turn) :
    ReservationFrame state (drainTransport state turn).1 := by
  unfold drainTransport
  simp only [Id.run]
  repeat' first | exact ⟨⟨rfl, rfl, rfl⟩, id⟩ | split


private theorem director_begin_fields (state : State) (turn : Turn) :
    ReservationFrame state (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  simp only [Id.run]
  repeat' first | exact ⟨⟨rfl, rfl, rfl⟩, id⟩ | split

private theorem director_finish_fields (before state : State) (turn : Turn) (drained : Bool) :
    ReservationFrame state (finishDirectorStatus before state turn drained).1 := by
  unfold finishDirectorStatus
  simp only [Id.run]
  repeat' first | exact ⟨⟨rfl, rfl, rfl⟩, id⟩ | split

private theorem occupied_fields (state : State) (due : Due) (editor : Editor.Inspection) :
    ReservationFrame state (inspectOccupied state due editor) := by
  unfold inspectOccupied
  repeat' first | exact ⟨⟨rfl, rfl, rfl⟩, id⟩ | split

private theorem enter_frame (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    ReservationFrame state (serviceEnter state turn due editor).1 := by
  unfold serviceEnter
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first
    | exact ⟨⟨rfl, rfl, rfl⟩, id⟩
    | (unfold resolveEnter; dsimp only; split <;> exact ⟨⟨rfl, rfl, rfl⟩, id⟩)
    | (dsimp only)
    | split

private theorem ordinary_frame (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) : ReservationFrame state (serviceOrdinary state turn editor notificationOwns).1 := by
  unfold serviceOrdinary
  repeat' first | exact ⟨⟨rfl, rfl, rfl⟩, id⟩ | (dsimp only) | split

private theorem prepared_frame (state : State) (turn : Turn) :
    ReservationFrame state (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := (serviceClosing state turn).1
  let forwarded := if closed.status == .running && !closed.transportStopped && !closed.processLost then
    forwardHuman closed turn else (closed, [])
  let human := forwarded.1
  have forward : ReservationFrame closed human := by
    dsimp only [human, forwarded]
    split
    · exact forwarding_fields closed turn
    · exact ⟨⟨rfl, rfl, rfl⟩, id⟩
  let drained := (drainInbox human turn).1
  have drain : ReservationFrame human drained := by
    unfold drained drainInbox
    split
    · exact ⟨⟨rfl, rfl, rfl⟩, id⟩
    · exact draining_fields human turn
  let surfaced := (beginInboxStatus drained turn).1
  have surface : ReservationFrame drained surfaced := by
    unfold surfaced beginInboxStatus
    split
    · exact ⟨⟨rfl, rfl, rfl⟩, id⟩
    · exact director_begin_fields drained turn
  have reached := (closing_fields state turn).trans
    (forward.trans (drain.trans surface))
  let scheduled := { surfaced with deadlines :=
    (schedule surfaced.deadlines (surfaced.occupied.map (fun row : Occupied => row.target)) turn.now turn.service).2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled
    (schedule surfaced.deadlines (surfaced.occupied.map (fun row : Occupied => row.target)) turn.now turn.service).1 editor
  have middle : ReservationFrame state scheduled := ⟨⟨reached.pending, reached.active, reached.frozen⟩, reached.noClosing⟩
  have settled : ReservationFrame state inspected := middle.trans (occupied_fields _ _ _)
  change ReservationFrame state (if ordinaryBarrierCleared inspected editor
    then { inspected with ordinaryBarrier := none } else inspected)
  split <;> exact ⟨⟨settled.pending, settled.active, settled.frozen⟩, settled.noClosing⟩

theorem enter_fields (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    SameReservationFields state (serviceEnter state turn due editor).1 :=
  (enter_frame state turn due editor).toSameReservationFields

theorem ordinary_fields (state : State) (turn : Turn) (editor : Editor.Inspection)
    (notificationOwns : Bool) : SameReservationFields state (serviceOrdinary state turn editor notificationOwns).1 :=
  (ordinary_frame state turn editor notificationOwns).toSameReservationFields

@[spec_entry] theorem prepared_fields (state : State) (turn : Turn) :
    SameReservationFields state (prepareInbox state turn).state :=
  (prepared_frame state turn).toSameReservationFields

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
    ReservationFrame state (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact ⟨⟨rfl, rfl, rfl⟩, id⟩ | split

private theorem insert_fields (state : State) (turn : Turn) (row : Storage.MessageRow) :
    ReservationFrame state (insertMessage state turn row).1 := by
  unfold insertMessage
  repeat' first | exact ⟨⟨rfl, rfl, rfl⟩, id⟩ | split

private theorem insertAll_fields (rows : List Storage.MessageRow) (turn : Turn)
    (previous : State × List Effect) :
    ReservationFrame previous.1 (rows.foldl (fun (accumulated : State × List Effect) row =>
      let emitted := insertMessage accumulated.1 turn row
      (emitted.1, accumulated.2 ++ emitted.2)) previous).1 := by
  induction rows generalizing previous with
  | nil => exact ⟨⟨rfl, rfl, rfl⟩, id⟩
  | cons row rest ih =>
    let first := insertMessage previous.1 turn row
    exact (insert_fields previous.1 turn row).trans (ih (first.1, previous.2 ++ first.2))

private def transportReplyInput (state : State) (turn : Turn) : State :=
  let opened := (reopen state turn).1
  let housed := (serviceHousekeeping opened turn).1
  let output := (ingest housed turn).1
  let ready := if observedLost output turn then {output with input := InputService.retire output.input}
    else output
  (turn.inserts.foldl (fun (accumulated : State × List Effect) row =>
    let emitted := insertMessage accumulated.1 turn row
    (emitted.1, accumulated.2 ++ emitted.2)) (ready, [])).1

private theorem transportInput_frame (state : State) (turn : Turn) :
    ReservationFrame (reopen state turn).1 (transportReplyInput state turn) := by
  unfold transportReplyInput
  let opening := (reopen state turn).1
  let housed := (serviceHousekeeping opening turn).1
  let output := (ingest housed turn).1
  let continued := if observedLost output turn then {output with input := InputService.retire output.input}
    else output
  have ingestFields : ReservationFrame housed output := ⟨⟨rfl, rfl, rfl⟩, id⟩
  have continuedFields : ReservationFrame output continued := by
    dsimp only [continued]
    split <;> exact ⟨⟨rfl, rfl, rfl⟩, id⟩
  have fixed := (house_fields opening turn).trans (ingestFields.trans continuedFields)
  exact fixed.trans (insertAll_fields turn.inserts turn (continued, []))

private theorem transport_preserves (state : State) (turn : Turn) (invariant : State → Prop)
    (frame : ∀ {before after}, ReservationFrame before after → invariant before → invariant after)
    (opened : invariant (reopen state turn).1)
    (reply : ∀ current item, invariant current →
      invariant (lateReply current turn item state.pending.isNone).1) :
    invariant (prepareTransport state turn).1 := by
  have fold (items : List Reply) (current : State × List Effect) (valid : invariant current.1) :
      invariant (items.foldl (fun accumulated item =>
        let handled := lateReply accumulated.1 turn item state.pending.isNone
        (handled.1, accumulated.2 ++ handled.2)) current).1 := by
    induction items generalizing current with
    | nil => exact valid
    | cons item rest ih => exact ih _ (reply current.1 item valid)
  have ready := frame (transportInput_frame state turn) opened
  unfold prepareTransport
  dsimp only
  split
  · exact opened
  · exact fold turn.replies (transportReplyInput state turn, []) ready

@[spec_entry] theorem transport_coherent (state : State) (turn : Turn) (consistent : ReservationCoherent state) :
    ReservationCoherent (prepareTransport state turn).1 ∧
      (state.notification = none → (prepareTransport state turn).1.notification = none) := by
  apply transport_preserves state turn
    (fun current => ReservationCoherent current ∧ (state.notification = none → current.notification = none))
  · intro before after frame prior
    exact ⟨frame.toSameReservationFields.coherent prior.1, fun inactive => frame.active.trans (prior.2 inactive)⟩
  · exact reopen_coherent state turn consistent
  · intro current reply prior
    exact ⟨late_reply_coherent current turn reply state.pending.isNone prior.1,
      fun inactive => noNewLateActive current turn reply state.pending.isNone prior.1 (prior.2 inactive)⟩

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
    let owns := entered.notificationOwns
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

private def ClosingSeparate (state : State) : Prop :=
  state.closing = none ∨ state.frozen = none

private theorem ReservationFrame.closingSeparate (frame : ReservationFrame before after)
    (safe : ClosingSeparate before) : ClosingSeparate after :=
  safe.elim (fun absent => .inl (frame.noClosing absent))
    (fun empty => .inr (frame.frozen.trans empty))

private theorem account_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (applyAccounting state pending reply).1 := by
  unfold applyAccounting
  repeat' first | exact safe | exact Or.inr rfl | split

private theorem complete_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (completeNotification state turn active target).1 := by
  unfold completeNotification
  dsimp only
  split
  · exact account_closingSeparate safe
  · exact safe

private theorem abandonStep_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, request⟩ := entry
  unfold abandonOutstandingStep
  dsimp only
  split <;> try exact safe
  split <;> exact safe

private theorem stop_closingSeparate (state : State) (turn : Turn) (active : Notification) (unknown : Bool) :
    ClosingSeparate (stopNotification state turn active unknown).1 :=
  .inr (stop_fields state turn active unknown).2.2

private theorem resolveLiteral_closingSeparate {id : RequestId} (safe : ClosingSeparate state) :
    ClosingSeparate (resolveNotificationWrite state turn active id write result).1 := by
  unfold resolveNotificationWrite
  split
  · exact safe
  · dsimp only
    split
    · exact complete_closingSeparate safe
    · exact safe
  · exact stop_closingSeparate _ _ _ _
  · exact stop_closingSeparate _ _ _ _

private theorem advance_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_preserves state turn active echoChecked ClosingSeparate safe
  · exact .inr rfl
  · exact stop_closingSeparate _ _ _ _
  · intro stamped write preview _ _ _ _ sent
    have next : ClosingSeparate sent.state := safe
    exact ⟨next, abandonStep_closingSeparate next, fun _ => resolveLiteral_closingSeparate next⟩

private theorem start_closingSeparate (absent : state.closing = none) :
    ClosingSeparate (startNotification state turn editor).1 := by
  unfold startNotification
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first
    | exact Or.inl absent
    | exact Or.inr rfl
    | (unfold startLiteral; exact advance_closingSeparate (.inl absent))
    | split

private theorem abandon_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (abandonOutstanding state turn) := by
  have fold (items : List (RequestId × Request)) (current : State) (valid : ClosingSeparate current) :
      ClosingSeparate (items.foldl (abandonOutstandingStep turn) current) := by
    induction items generalizing current with
    | nil => exact valid
    | cons item rest ih => exact ih _ (abandonStep_closingSeparate valid)
  exact fold state.awaiting {state with awaiting := []} safe

private theorem reopen_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (reopen state turn).1 := by
  have abandoned := abandon_closingSeparate (turn := turn) safe
  unfold reopen
  simp only [Id.run]
  repeat' first | exact safe | exact abandoned | exact Or.inr rfl | split

private theorem closingReply_closingSeparate {id : RequestId} (safe : ClosingSeparate state)
    (installed : state.closing = some closing) :
    ClosingSeparate (resolveClosing state turn closing id write result).1 := by
  have empty : state.frozen = none :=
    safe.resolve_left (by simp [installed])
  exact .inr ((closingReply_fields _ _ _ _ _ _).frozen.trans empty)

private theorem late_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (lateReply state turn reply allowCompletion).1 := by
  unfold lateReply
  dsimp only [Id.run, Pure.pure, Bind.bind]
  let filtered := {state with awaiting := state.awaiting.filter (· != (reply.id, reply.request))}
  have filteredSafe : ClosingSeparate filtered := safe
  repeat' first
    | exact safe
    | exact abandonStep_closingSeparate safe
    | exact resolveLiteral_closingSeparate safe
    | exact closingReply_closingSeparate (state := filtered) filteredSafe (by assumption)
    | (apply ReservationFrame.closingSeparate (humanWrite_fields (by assumption)); exact safe)
    | (unfold resolveEnter; dsimp only; split <;> exact safe)
    | (dsimp only)
    | split

private theorem transport_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (prepareTransport state turn).1 :=
  transport_preserves state turn ClosingSeparate ReservationFrame.closingSeparate
    (reopen_closingSeparate safe) (fun _ _ prior => late_closingSeparate prior)

private theorem pending_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (servicePending state turn due).1 := by
  unfold servicePending
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first | exact safe | exact Or.inr rfl | exact account_closingSeparate safe | split

private theorem mandatory_closingSeparate {prepared : PreparedInbox} (safe : ClosingSeparate prepared.state) :
    ClosingSeparate (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  exact (ordinary_frame _ _ _ _).closingSeparate (account_closingSeparate safe)

private theorem inbox_closingSeparate {prepared : PreparedInbox} (safe : ClosingSeparate prepared.state) :
    ClosingSeparate (serviceInbox prepared turn).1 := by
  unfold serviceInbox
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  dsimp only [Id.run, Pure.pure, Bind.bind, Id.instMonad]
  split
  · exact safe
  split
  · exact (ordinary_frame _ _ _ _).closingSeparate (pending_closingSeparate safe)
  split
  · split
    · exact (ordinary_frame _ _ _ _).closingSeparate safe
    · exact safe
  rename_i ready
  have noCloser : state.closing = none := by
    cases held : state.closing with
    | none => rfl
    | some closer => simp [held] at ready
  split
  · exact (ordinary_frame _ _ _ _).closingSeparate safe
  let entered := (serviceEnter state turn due editor).1
  have entering := enter_frame state turn due editor
  have enteredSafe : ClosingSeparate entered := entering.closingSeparate safe
  split
  · exact enteredSafe
  let served := (serviceOrdinary entered turn editor entered.notificationOwns).1
  have fields := entering.trans (ordinary_frame entered turn editor entered.notificationOwns)
  have servedSafe : ClosingSeparate served := fields.closingSeparate safe
  split
  · exact servedSafe
  split
  · exact advance_closingSeparate servedSafe
  split
  · exact start_closingSeparate (fields.noClosing noCloser)
  · exact servedSafe

private theorem finish_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (finishPrepared before state turn drained).1 := by
  unfold finishPrepared
  split
  · exact .inr rfl
  split
  · exact (director_begin_fields state {turn with shutdown := true}).closingSeparate safe
  · exact (director_finish_fields before state turn drained).closingSeparate safe

private theorem shutdown_closingSeparate (state : State) (turn : Turn) :
    ClosingSeparate (shutdown state turn).1 := by
  unfold shutdown
  dsimp only
  repeat' first | exact Or.inr rfl | split

private theorem service_closingSeparate (safe : ClosingSeparate state) :
    ClosingSeparate (service state turn).1 := by
  unfold service
  dsimp only
  have transported := transport_closingSeparate (turn := turn) safe
  split
  · exact .inr rfl
  split
  · exact shutdown_closingSeparate _ _
  have prepared := (prepared_frame _ turn).closingSeparate transported
  apply finish_closingSeparate
  split
  · exact mandatory_closingSeparate prepared
  · exact inbox_closingSeparate prepared

private theorem reachable_reservation_invariants (history : Reachable turns effects state) :
    ReservationCoherent state ∧ ClosingSeparate state := by
  induction history with
  | initial created =>
    obtain ⟨_, _, rfl⟩ := create_eq created
    exact ⟨noOperations rfl rfl, .inl rfl⟩
  | @extend priorTurns priorEffects before turn emitted after prior advanced ih =>
    by_cases allowed : admissible before turn = true
    · have success : (Except.ok (service before turn) : Except String (State × List Effect)) =
          .ok (after, emitted) := by
        simpa only [step, evaluate, allowed, ite_true] using advanced
      have same : (service before turn).1 = after := congrArg Prod.fst (Except.ok.inj success)
      rw [← same]
      exact ⟨service_reservation_coherent before turn ih.1, service_closingSeparate ih.2⟩
    · simp [step, evaluate, allowed] at advanced

@[spec_entry] theorem Reachable.reservation_coherent (reached : Reachable turns effects state) :
    ReservationCoherent state :=
  (reachable_reservation_invariants reached).1

theorem Reachable.closing_or_frozen_none (history : Reachable turns effects state) :
    state.closing = none ∨ state.frozen = none :=
  (reachable_reservation_invariants history).2

end Runner
