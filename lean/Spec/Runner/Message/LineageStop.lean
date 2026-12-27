import Spec.Runner.Message.Abandon
import Spec.Runner.Message.Lineage

namespace Runner

private theorem interrupted_close_lineage {active : ActiveWrite} {closer : Closing}
    {now : Nat} {unknown : Bool}
    (built : closeInterrupted active now unknown = .ok (some closer)) :
    closer.target = active.target ∧ closer.attempt = active.attempt ∧ 0 < active.offset := by
  by_cases empty : active.offset = 0
  · cases framed : active.literal.bracketed <;> cases known : unknown <;>
      simp [closeInterrupted, framed, empty, known, Bind.bind, Except.bind, Pure.pure, Except.pure, throw] at built
  have positive := Nat.pos_of_ne_zero empty
  unfold closeInterrupted at built
  repeat' first
    | contradiction
    | exact ⟨(congrArg Closing.target built).symm, (congrArg Closing.attempt built).symm, positive⟩
    | (simp [Pure.pure, Except.pure] at built
       exact ⟨(congrArg Closing.target built).symm, (congrArg Closing.attempt built).symm, positive⟩)
    | (split at built <;> try simp_all [Bind.bind, Except.bind, Pure.pure, Except.pure, throw])
  all_goals subst closer <;> exact ⟨rfl, rfl⟩

private def NoAwaitedLiteral (state : State) : Prop :=
  ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ state.awaiting →
    write.target = .message notificationDestination → write.stage ≠ .literal

private theorem stop_frame {before after : State} (lineage : MessageLineage before)
    (unawaited : NoAwaitedLiteral before)
    (scenario : after.scenario = before.scenario) (channel : after.requestChannel = before.requestChannel)
    (writes : after.writes = before.writes) (occurrence : before.occurrence ≤ after.occurrence)
    (removed : after.notification = none)
    (frozen : ∀ pin, after.frozen = some pin → before.frozen = some pin ∧ after.queued = before.queued)
    (pending : ∀ item, after.pending = some item → before.pending = some item)
    (closing : ∀ item, after.closing = some item → before.closing = some item)
    (enter : ∀ item, after.enter = some item → before.enter = some item)
    (awaiting : ∀ id write, (id, Request.ptyWrite write) ∈ after.awaiting →
      (id, Request.ptyWrite write) ∈ before.awaiting) : MessageLineage after := by
  have sameSeen (notificationDestination channel attempt) : after.previewSeen notificationDestination channel attempt =
      before.previewSeen notificationDestination channel attempt := by simp [State.previewSeen, writes]
  constructor
  · intro pin installed
    obtain ⟨previous, rows⟩ := frozen pin installed
    rw [scenario, rows]
    exact lineage.frozenValid pin previous
  · intro item installed
    rw [scenario]
    exact lineage.pendingOwner item (pending item installed)
  · simp [removed]
  · simp [removed]
  · simp [removed]
  · intro id write notificationDestination found target stage
    exact False.elim (unawaited id write notificationDestination (awaiting id write found) target stage)
  · intro id write notificationDestination found target stage
    rw [sameSeen]
    exact lineage.awaitingKey id write notificationDestination (awaiting id write found) target stage
  · intro item notificationDestination installed target
    rw [channel, sameSeen]
    exact lineage.closingSeen item notificationDestination (closing item installed) target
  · intro item installed
    rw [channel, sameSeen]
    exact lineage.enterSeen item (enter item installed)
  · intro id write notificationDestination found target
    obtain ⟨attempt, invocation, earlier⟩ := lineage.awaitingOrder id write notificationDestination (awaiting id write found) target
    exact ⟨attempt, invocation.trans channel.symm, Nat.lt_of_lt_of_le earlier occurrence⟩
  · intro id write notificationDestination found target
    exact lineage.awaitingStage id write notificationDestination (awaiting id write found) target
  · intro id first otherId other firstDestination otherDestination firstMem otherMem firstTarget otherTarget firstStage otherStage
    exact lineage.singleLiteral id first otherId other firstDestination otherDestination (awaiting id first firstMem)
      (awaiting otherId other otherMem) firstTarget otherTarget firstStage otherStage
  · intro record member notificationDestination target
    rw [writes] at member
    simp only [RequestId.precedes, State.nextId]
    rw [channel]
    obtain ⟨attempt, previous | current⟩ := lineage.messageWriteOrder record member notificationDestination target
    · exact ⟨attempt, .inl previous⟩
    · exact ⟨attempt, .inr ⟨current.1, Nat.lt_of_lt_of_le current.2 occurrence⟩⟩

private theorem request_storage_awaiting (state : State) (turn : Turn) (operation : Request)
    (storage : ∀ write, operation ≠ .ptyWrite write) (id : RequestId) (write : WriteRequest)
    (found : (id, Request.ptyWrite write) ∈ (request state turn operation).state.awaiting) :
    (id, Request.ptyWrite write) ∈ state.awaiting := by
  change (id, Request.ptyWrite write) ∈ (if (request state turn operation).response == .outstanding
    then state.awaiting ++ [(state.nextId, operation)] else state.awaiting) at found
  split at found
  · rcases List.mem_append.mp found with earlier | new
    · exact earlier
    · have same := List.mem_singleton.mp new
      exact False.elim (storage write (congrArg Prod.snd same).symm)
  · exact found

theorem stopNotification_lineage {state : State} {turn : Turn} {active : Notification} {unknown : Bool}
    (lineage : MessageLineage state) (installed : state.notification = some active)
    (unawaited : ∀ id write notificationDestination, (id, Request.ptyWrite write) ∈ state.awaiting →
      write.target = .message notificationDestination → write.stage ≠ .literal) :
    MessageLineage (stopNotification state turn active unknown).1 := by
  have fenced : MessageLineage (fence state state.scenario.owner).1 :=
    stop_frame lineage unawaited rfl rfl rfl (Nat.le_refl _) rfl
      (by simp [fence]) (by simp [fence]) (fun _ found => found)
      (by simp [fence]) (fun _ _ found => found)
  unfold stopNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  by_cases blocked : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left blocked]
    exact { fenced with frozenValid := fenced.frozenValid }
  rw [ite_eq_right blocked]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  by_cases missing : ((unknown || active.effective) && attempt.isNone) = true
  · rw [ite_eq_left missing]
    exact { fenced with frozenValid := fenced.frozenValid }
  rw [ite_eq_right missing]
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
        Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation,
        Queue.release state.queued active.reservation)
  let sent := request state turn planned.1
  have storage (write) : planned.1 ≠ .ptyWrite write := by
    unfold planned
    cases attempt <;> simp
  let crashed := sent.response == Response.processLost
  change MessageLineage (if crashed then (_ : State × List Effect) else _).1
  split
  ·
    exact stop_frame lineage unawaited rfl rfl rfl (Nat.le_succ _) rfl
      (by simp [journal, fence]) (by simp [journal, fence]) (fun _ found => found)
      (by simp [journal, fence]) (request_storage_awaiting state turn planned.1 storage)
  let stable := fun next : State =>
    MessageLineage next ∧ next.writes = state.writes ∧ next.requestChannel = state.requestChannel
  have finish (next : State) (recorded : List Effect) (backed : stable next) :
      MessageLineage (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with closing }, sent.effect :: recorded)
        | .error cause => (journalCrash next { next with status := .completed 1 } turn,
            sent.effect :: recorded ++ [Effect.diagnostic cause, Effect.exit 1])).1 := by
    obtain ⟨before, writes, channel⟩ := backed
    split
    · rename_i result built
      refine { before with closingSeen := ?_ }
      intro closer notificationDestination actual target
      have selected : result = some closer := actual
      have facts := interrupted_close_lineage (selected ▸ built)
      have addressed : notificationDestination = state.previewTarget active.reservation := by
        exact WriteTarget.message.inj (target.symm.trans (facts.1.trans (lineage.activeTarget active installed)))
      change next.previewSeen notificationDestination next.requestChannel closer.attempt = true
      rw [addressed, channel, facts.2.1]
      unfold State.previewSeen
      rw [writes]
      exact (lineage.activeEffect active installed).symm.trans (lineage.activeProgress active installed facts.2.2)
    · exact { before with frozenValid := before.frozenValid }
  have occupy (next : State) (backed : stable next) :
      stable (if unknown || active.effective then
        match active.write.target with
        | .message notificationDestination => { next with occupied := some { target := notificationDestination }, enter := none }
        | _ => next
        else next) := by
    split
    · split
      · exact ⟨{ backed.1 with enterSeen := by simp }, backed.2⟩
      · exact backed
    · exact backed
  have logged (before after : State) (action : MessageAction)
      (effect : MessageRows before.queued action after.queued) (backed : stable after) :
      stable (journal before after turn action effect) :=
    ⟨{ backed.1 with frozenValid := backed.1.frozenValid }, backed.2⟩
  have committed (rows : List Storage.MessageRow) (snapshot : ∀ key, Queue.Snapshot rows key) :
      stable { sent.state with queued := rows, queueSnapshot := snapshot, notification := none, frozen := none } :=
    ⟨stop_frame lineage unawaited rfl rfl rfl (Nat.le_succ _) rfl
      (by simp) (fun _ found => found) (fun _ found => found) (fun _ found => found)
      (request_storage_awaiting state turn planned.1 storage), rfl, rfl⟩
  have refused (rows : List Storage.MessageRow) (snapshot : ∀ key, Queue.Snapshot rows key) :
      stable (fence { sent.state with queued := rows, queueSnapshot := snapshot } state.scenario.owner).1 :=
    ⟨stop_frame lineage unawaited rfl rfl rfl (Nat.le_succ _) rfl
      (by simp [fence]) (by simp [fence]) (fun _ found => found) (by simp [fence])
      (request_storage_awaiting state turn planned.1 storage), rfl, rfl⟩
  apply finish
  apply occupy
  apply logged
  repeat' first
    | exact committed _ _
    | exact refused _ _
    | exact refused sent.state.queued sent.state.queueSnapshot
    | (have candidate := committed
       simp only [sent, planned, attempt, *] at candidate
       exact candidate _ _)
    | (have candidate := refused
       simp only [sent, planned, attempt, *] at candidate
       exact candidate _ _)
    | (have candidate := refused sent.state.queued sent.state.queueSnapshot
       simp only [sent, planned, attempt, *] at candidate
       exact candidate)
    | split

private theorem preview_seen_record (state : State) (id : RequestId) (write : WriteRequest)
    (notificationDestination : MessageTarget) (channel attempt : Nat) :
    (recordWrite state id write .possibleIO).1.previewSeen notificationDestination channel attempt =
      (state.previewSeen notificationDestination channel attempt ||
        (write.target == .message notificationDestination && id.invocation == channel && write.attempt == attempt)) := by
  let evidence (entry : WriteRecord) : Option (Nat × Nat) :=
    if messageTarget notificationDestination.key notificationDestination.id entry.request.target && entry.possiblyEffective
    then some (entry.requestId.invocation, entry.request.attempt) else none
  change ((state.writes ++ [(⟨id, write, .possibleIO⟩ : WriteRecord)]).filterMap evidence).contains (channel, attempt) =
    ((state.writes.filterMap evidence).contains (channel, attempt) ||
      (write.target == .message notificationDestination && id.invocation == channel && write.attempt == attempt))
  rw [List.filterMap_append, List.contains_append]
  by_cases target : write.target = .message notificationDestination
  · have accepted : messageTarget notificationDestination.key notificationDestination.id (.message notificationDestination) = true := by
      cases notificationDestination <;> simp [messageTarget]
    by_cases sameChannel : id.invocation = channel <;> by_cases sameAttempt : write.attempt = attempt <;>
      simp [evidence, accepted, target, WriteRecord.possiblyEffective, sameChannel, sameAttempt]
    · simp [Ne.symm sameAttempt] <;> intro impossible <;> exact False.elim (sameAttempt impossible)
    · simp [Ne.symm sameChannel] <;> intro impossible <;> exact False.elim (sameChannel impossible)
    · simp [Ne.symm sameChannel, Ne.symm sameAttempt] <;> intro impossible <;> exact False.elim (sameChannel impossible)
  · have ignored : messageTarget notificationDestination.key notificationDestination.id write.target = false := by
      cases notificationDestination
      cases actual : write.target <;> simp [messageTarget, actual] at target ⊢
      exact target
    simp [evidence, ignored, target]

private def abandonedActive (write : WriteRequest) (active : Notification) : Notification :=
  if write.stage == .literal && active.write.target == write.target then { active with effective := true }
  else active

private theorem abandonedActive_write (write : WriteRequest) (active : Notification) :
    (abandonedActive write active).write = active.write := by
  unfold abandonedActive
  split <;> rfl

private theorem abandonedActive_reservation (write : WriteRequest) (active : Notification) :
    (abandonedActive write active).reservation = active.reservation := by
  unfold abandonedActive
  split <;> rfl

private theorem abandonedActive_progress (write : WriteRequest) (active : Notification)
    (effective : active.effective = true) : (abandonedActive write active).effective = true := by
  unfold abandonedActive
  split
  · rfl
  · exact effective

private theorem abandoned_literal_authority (state : State) (issued recorded : RequestId) (write : WriteRequest)
    {active : Notification} (authority : state.literalAuthority issued active) :
    (recordWrite state recorded write .possibleIO).1.literalAuthority issued (abandonedActive write active) := by
  simpa [State.literalAuthority, State.authorityFor, recordWrite, abandonedActive_reservation] using authority

private theorem abandoned_active_effect {state : State} (lineage : MessageLineage state)
    (id : RequestId) (write : WriteRequest) (member : (id, Request.ptyWrite write) ∈ state.awaiting)
    (active : Notification) (installed : state.notification = some active) :
    (abandonedActive write active).effective =
      (recordWrite state id write .possibleIO).1.previewSeen
        (state.previewTarget active.reservation) state.requestChannel active.write.attempt := by
  let notificationDestination := state.previewTarget active.reservation
  have addressed : active.write.target = .message notificationDestination := lineage.activeTarget active installed
  have history : active.effective = state.previewSeen notificationDestination state.requestChannel active.write.attempt :=
    lineage.activeEffect active installed
  change (abandonedActive write active).effective =
    (recordWrite state id write .possibleIO).1.previewSeen notificationDestination state.requestChannel active.write.attempt
  rw [preview_seen_record]
  by_cases target : write.target = .message notificationDestination
  · have channel := (lineage.awaitingOrder id write notificationDestination member target).2.1
    by_cases stage : write.stage = .literal
    · obtain ⟨original, bound, _, _, pin⟩ := lineage.awaitingLiteral id write notificationDestination member target stage
      have originalActive : original = active := Option.some.inj (bound.symm.trans installed)
      subst original
      simp [abandonedActive, target, addressed, stage, channel, pin.attempt]
    · have phases := lineage.awaitingStage id write notificationDestination member target
      have seen := lineage.awaitingKey id write notificationDestination member target (phases.resolve_left stage)
      by_cases attempt : write.attempt = active.write.attempt
      · rw [channel, attempt] at seen
        simp [abandonedActive, stage, target, channel, attempt, history, seen]
      · simp [abandonedActive, stage, target, channel, attempt, history]
  · have reverse : .message notificationDestination ≠ write.target := Ne.symm target
    simp [abandonedActive, addressed, target, reverse, history]

private theorem abandon_record_lineage {state : State} (lineage : MessageLineage state)
    (id : RequestId) (write : WriteRequest) (member : (id, Request.ptyWrite write) ∈ state.awaiting) :
    MessageLineage { (recordWrite state id write .possibleIO).1 with
      notification := state.notification.map (abandonedActive write) } := by
  let next := { (recordWrite state id write .possibleIO).1 with
    notification := state.notification.map (abandonedActive write) }
  have priorSeen (notificationDestination channel attempt) (seen : state.previewSeen notificationDestination channel attempt = true) :
      next.previewSeen notificationDestination channel attempt = true := by
    change (recordWrite state id write .possibleIO).1.previewSeen notificationDestination channel attempt = true
    rw [preview_seen_record, seen]
    rfl
  have previous (active : Notification) (installed : next.notification = some active) :
      ∃ original, state.notification = some original ∧ abandonedActive write original = active := by
    exact Option.map_eq_some_iff.mp installed
  refine {
    lineage with
    activeTarget := ?_
    activeEffect := ?_
    activeProgress := ?_
    awaitingLiteral := ?_
    awaitingKey := ?_
    closingSeen := ?_
    enterSeen := ?_
    messageWriteOrder := ?_ }
  · intro active installed
    obtain ⟨original, selected, rfl⟩ := previous active installed
    simpa only [abandonedActive_write, abandonedActive_reservation, State.previewTarget, recordWrite] using
      lineage.activeTarget original selected
  · intro active installed
    obtain ⟨original, selected, rfl⟩ := previous active installed
    simpa only [abandonedActive_write, abandonedActive_reservation, State.previewTarget, State.previewSeen, recordWrite] using
      abandoned_active_effect lineage id write member original selected
  · intro active installed progress
    obtain ⟨original, selected, rfl⟩ := previous active installed
    exact abandonedActive_progress write original
      (lineage.activeProgress original selected (by simpa only [abandonedActive_write] using progress))
  · intro issued literal notificationDestination found target stage
    obtain ⟨original, selected, authority, invocation, pin⟩ := lineage.awaitingLiteral issued literal notificationDestination found target stage
    refine ⟨abandonedActive write original, ?_, abandoned_literal_authority state issued id write authority,
      invocation, ?_⟩
    · change Option.map (abandonedActive write) state.notification = _
      rw [selected]
      rfl
    · exact ⟨by simpa only [abandonedActive_write] using pin.target, pin.stage,
        by simpa only [abandonedActive_write] using pin.attempt,
        by simpa only [abandonedActive_write] using pin.offset,
        by simpa only [abandonedActive_write] using pin.bytes⟩
  · intro issued operation notificationDestination found target stage
    exact priorSeen notificationDestination issued.invocation operation.attempt (lineage.awaitingKey issued operation notificationDestination found target stage)
  · intro closer notificationDestination selected target
    exact priorSeen notificationDestination state.requestChannel closer.attempt (lineage.closingSeen closer notificationDestination selected target)
  · intro enter selected
    exact priorSeen enter.target state.requestChannel enter.attempt (lineage.enterSeen enter selected)
  · intro record recorded notificationDestination target
    change record ∈ state.writes ++ [⟨id, write, .possibleIO⟩] at recorded
    rcases List.mem_append.mp recorded with earlier | last
    · exact lineage.messageWriteOrder record earlier notificationDestination target
    · have logged := List.mem_singleton.mp last
      subst record
      obtain ⟨attempt, channel, occurrence⟩ := lineage.awaitingOrder id write notificationDestination member target
      exact ⟨attempt, .inr ⟨channel, occurrence⟩⟩

private theorem journal_write_lineage {before after : State} {turn : Turn} {record : WriteRecord}
    {effect : MessageRows before.queued (.write record) after.queued} (lineage : MessageLineage after) :
    MessageLineage (journal before after turn (.write record) effect) :=
  { lineage with frozenValid := lineage.frozenValid }

theorem abandonOutstandingStep_lineage {state : State} {turn : Turn} {entry : RequestId × Request}
    (lineage : MessageLineage state) (member : entry ∈ state.awaiting) :
    MessageLineage (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, request⟩ := entry
  cases request <;> try exact lineage
  case ptyWrite write =>
    have recorded := abandon_record_lineage lineage id write member
    cases target : write.target with
    | message notificationDestination =>
      simp only [abandonOutstandingStep, target]
      apply journal_write_lineage
      have update : (fun active : Notification =>
          if write.stage == .literal && active.write.target == .message notificationDestination then { active with effective := true }
          else active) = abandonedActive write := by
        funext active
        unfold abandonedActive
        rw [target]
      rw [update]
      exact recorded
    | ordinary _ _ | permission _ _ | human =>
      have inactive : state.notification.map (abandonedActive write) = state.notification := by
        cases installed : state.notification with
        | none => rfl
        | some active =>
          have addressed := lineage.activeTarget active installed
          simp [abandonedActive, addressed, target]
      simp only [abandonOutstandingStep, target]
      simpa only [recordWrite, inactive] using recorded

private theorem abandon_step_awaiting (turn : Turn) (state : State) (entry : RequestId × Request) :
    (abandonOutstandingStep turn state entry).awaiting = state.awaiting := by
  obtain ⟨id, request⟩ := entry
  cases request <;> try rfl
  case ptyWrite write =>
    cases target : write.target <;> simp [abandonOutstandingStep, target, recordWrite, journal]

private theorem abandon_fold_lineage (turn : Turn) (entries : List (RequestId × Request))
    (state : State) (lineage : MessageLineage state)
    (included : ∀ entry ∈ entries, entry ∈ state.awaiting) :
    MessageLineage (entries.foldl (abandonOutstandingStep turn) state) := by
  induction entries generalizing state with
  | nil => exact lineage
  | cons entry rest ih =>
    have step := abandonOutstandingStep_lineage (turn := turn) lineage (included entry List.mem_cons_self)
    apply ih _ step
    intro later found
    rw [abandon_step_awaiting]
    exact included later (List.mem_cons_of_mem _ found)

private theorem abandon_fold_clear (turn : Turn) (entries : List (RequestId × Request)) (state : State) :
    entries.foldl (abandonOutstandingStep turn) { state with awaiting := [] } =
      { entries.foldl (abandonOutstandingStep turn) state with awaiting := [] } := by
  have step (current : State) (entry : RequestId × Request) :
      abandonOutstandingStep turn { current with awaiting := [] } entry =
        { abandonOutstandingStep turn current entry with awaiting := [] } := by
    obtain ⟨id, request⟩ := entry
    cases request <;> try rfl
    case ptyWrite write =>
      cases target : write.target <;> simp [abandonOutstandingStep, target, recordWrite, journal,
        messageMicrostep, State.messagePhase]
  induction entries generalizing state with
  | nil => rfl
  | cons entry rest ih =>
    simp only [List.foldl_cons, step, ih]

theorem abandonOutstanding_lineage (state : State) (turn : Turn) (lineage : MessageLineage state) :
    MessageLineage (abandonOutstanding state turn) := by
  unfold abandonOutstanding
  rw [abandon_fold_clear]
  let next := state.awaiting.foldl (abandonOutstandingStep turn) state
  have backed : MessageLineage next := abandon_fold_lineage turn _ state lineage (fun _ member => member)
  exact {
    backed with
    awaitingLiteral := by simp
    awaitingKey := by simp
    awaitingOrder := by simp [AwaitingMessageOrder]
    awaitingStage := by simp
    singleLiteral := by simp }

theorem AbandonEntryProvenance.of_lineage (projection : MessageProjection)
    {state : State} {entry : RequestId × Request} (lineage : MessageLineage state)
    (member : entry ∈ state.awaiting)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (context : ∀ active, state.notification = some active →
      state.status = .running ∧ state.fenced = false ∧ state.pending = none ∧
        active.reservation.recipient = projection.key.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue projection.key.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    AbandonEntryProvenance projection state entry := by
  obtain ⟨id, request⟩ := entry
  cases request <;> try trivial
  case ptyWrite write =>
    cases target : write.target <;> simp only [AbandonEntryProvenance, target]
    case message notificationDestination =>
      by_cases literal : write.stage = .literal
      · rw [ite_eq_left literal]
        obtain ⟨active, installed, authority, channel, pin⟩ := lineage.awaitingLiteral id write notificationDestination member target literal
        obtain ⟨running, unfenced, noPending, localRecipient⟩ := context active installed
        have certified := authority
        obtain ⟨cert, checked, _, _, same, _, _⟩ := certified
        obtain ⟨row, found, matched⟩ := Queue.validated_reservation checked.validated
        have positive := (checked.snapshot checked.reservation.recipient).generated row found
        have rowId : row.id = checked.reservation.id := by
          have exactFields : row.id = checked.reservation.id ∧ row.recipient = checked.reservation.recipient ∧
              row.previewReservedAt = some checked.reservation.reservedAt := by
            simpa [Queue.matchesReservation, and_assoc] using matched
          exact exactFields.1
        rw [rowId, same] at positive
        have native : notificationDestination = state.previewTarget active.reservation :=
          WriteTarget.message.inj (target.symm.trans (pin.target.trans (lineage.activeTarget active installed)))
        have pinned : notificationDestination = ⟨projection.key, active.reservation.id⟩ := by
          simp [native, State.previewTarget, ← database, localRecipient]
        refine ⟨active, running, unfenced, noPending, installed, database, recipient, authority,
          localRecipient, positive, ?_, pinned, pin.target.symm.trans target, ?_⟩
        · simpa only [localRecipient] using covered
        · rw [lineage.activeEffect active installed, ← native]
          unfold State.previewSeen
          exact (messageAttemptSeen_reissue notificationDestination state.writes
            ⟨⟨state.requestChannel, 0⟩, ⟨.message notificationDestination, .literal, active.write.attempt, 0, []⟩, .noIO⟩
            ⟨id, write, .possibleIO⟩ channel pin.attempt).symm
      · rw [ite_eq_right literal]
        have stage := (lineage.awaitingStage id write notificationDestination member target).resolve_left literal
        have seen := lineage.awaitingKey id write notificationDestination member target stage
        exact (messageAttemptSeen_reissue notificationDestination state.writes
          ⟨⟨id.invocation, 0⟩, ⟨.message notificationDestination, .literal, write.attempt, 0, []⟩, .noIO⟩
          ⟨id, write, .possibleIO⟩ rfl rfl).trans seen

theorem abandon_fold_context (turn : Turn) (entries : List (RequestId × Request)) (state : State) :
    let next := entries.foldl (abandonOutstandingStep turn) state
    next.status = state.status ∧ next.fenced = state.fenced ∧ next.pending = state.pending ∧
      next.scenario = state.scenario ∧ next.queued = state.queued ∧ next.awaiting = state.awaiting ∧
      next.notification.map (·.reservation) = state.notification.map (·.reservation) := by
  have step (current : State) (entry : RequestId × Request) :
      let next := abandonOutstandingStep turn current entry
      next.status = current.status ∧ next.fenced = current.fenced ∧ next.pending = current.pending ∧
        next.scenario = current.scenario ∧ next.queued = current.queued ∧ next.awaiting = current.awaiting ∧
        next.notification.map (·.reservation) = current.notification.map (·.reservation) := by
    obtain ⟨id, request⟩ := entry
    cases request <;> try exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
    case ptyWrite write =>
      cases target : write.target <;> simp only [abandonOutstandingStep, target, recordWrite, journal, true_and]
      case message notificationDestination =>
        cases installed : current.notification with
        | none => rfl
        | some active =>
          rw [← target]
          change some (abandonedActive write active).reservation = some active.reservation
          rw [abandonedActive_reservation]
  induction entries generalizing state with
  | nil => exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
  | cons entry rest ih =>
    let next := abandonOutstandingStep turn state entry
    obtain ⟨status, fenced, pending, scenario, queued, awaiting, notification⟩ := step state entry
    obtain ⟨lastStatus, lastFenced, lastPending, lastScenario, lastRows, lastAwaiting, lastNotification⟩ := ih next
    exact ⟨lastStatus.trans status, lastFenced.trans fenced, lastPending.trans pending,
      lastScenario.trans scenario, lastRows.trans queued, lastAwaiting.trans awaiting, lastNotification.trans notification⟩

theorem abandonOutstanding_active_provenance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (context : ∀ active, state.notification = some active →
      state.status = .running ∧ state.fenced = false ∧ state.pending = none ∧
        active.reservation.recipient = projection.key.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue projection.key.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (prior : List (RequestId × Request)) (entry : RequestId × Request) (later : List (RequestId × Request))
    (split : state.awaiting = prior ++ entry :: later) :
    AbandonEntryProvenance projection
      (prior.foldl (abandonOutstandingStep turn) { state with awaiting := [] }) entry := by
  rw [abandon_fold_clear]
  let next := prior.foldl (abandonOutstandingStep turn) state
  obtain ⟨status, fence, pending, scenario, rows, awaiting, reservations⟩ := abandon_fold_context turn prior state
  have contained : ∀ older ∈ prior, older ∈ state.awaiting := by
    intro older found
    rw [split]
    exact List.mem_append_left _ found
  have member : entry ∈ next.awaiting := by
    rw [show next.awaiting = _ from awaiting, split]
    exact List.mem_append_right _ List.mem_cons_self
  have pinned (active : Notification) (installed : next.notification = some active) :
      next.status = .running ∧ next.fenced = false ∧ next.pending = none ∧
        active.reservation.recipient = projection.key.recipient := by
    have pin : some active.reservation = state.notification.map (·.reservation) := by
      have mapped : next.notification.map (·.reservation) = some active.reservation := by rw [installed]; rfl
      exact mapped.symm.trans reservations
    cases saved : state.notification with
    | none => simp [saved] at pin
    | some original =>
      have same : active.reservation = original.reservation := by simpa [saved] using pin
      obtain ⟨running, unfenced, noPending, localRecipient⟩ := context original saved
      exact ⟨status.trans running, fence.trans unfenced, pending.trans noPending,
        congrArg Queue.Reservation.recipient same |>.trans localRecipient⟩
  have backed := AbandonEntryProvenance.of_lineage projection
    (abandon_fold_lineage turn prior state lineage contained) member (scenario ▸ database) (scenario ▸ recipient)
    pinned (fun row member => covered row (rows ▸ member))
  obtain ⟨id, request⟩ := entry
  cases request <;> try trivial
  case ptyWrite write =>
    cases target : write.target <;> simp only [AbandonEntryProvenance, target] at backed ⊢
    case message notificationDestination =>
      by_cases stage : write.stage = .literal
      · rw [ite_eq_left stage] at backed ⊢
        obtain ⟨active, literal⟩ := backed
        exact ⟨active, { literal with running := literal.running }⟩
      · rw [ite_eq_right stage] at backed ⊢
        exact backed

theorem abandonOutstanding_provenance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state)
    (running : state.status = .running) (unfenced : state.fenced = false) (noPending : state.pending = none)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (localReservation : ∀ active, state.notification = some active →
      active.reservation.recipient = projection.key.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue projection.key.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps)
    (prior : List (RequestId × Request)) (entry : RequestId × Request) (later : List (RequestId × Request))
    (split : state.awaiting = prior ++ entry :: later) :
    AbandonEntryProvenance projection
      (prior.foldl (abandonOutstandingStep turn) { state with awaiting := [] }) entry :=
  abandonOutstanding_active_provenance projection state turn lineage database recipient
    (fun active installed => ⟨running, unfenced, noPending, localReservation active installed⟩)
    covered prior entry later split

attribute [spec_entry] stopNotification_lineage abandonOutstanding_lineage AbandonEntryProvenance.of_lineage
  abandonOutstanding_active_provenance abandonOutstanding_provenance

end Runner
