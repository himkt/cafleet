import Spec.Runner.Message.TargetsTransport

namespace Runner.Message.Targets

private theorem withNoEnter (safe : At key state) : At key {state with enter := none} :=
  ⟨safe.awaiting, safe.closing, safe.notification, by simp, safe.occupied, safe.writes, safe.frozen⟩

theorem beginDirectorLocal (safe : At key state) : At key (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  simp only [Id.run]
  repeat' first | exact safe | exact withNoEnter (state := state) safe | split

private theorem finishDirectorLocal (safe : At key state) :
    At key (finishDirectorStatus before state turn drainedAtDecision).1 := by
  unfold finishDirectorStatus
  simp only [Id.run]
  repeat' first | exact safe | split

theorem finishProcessLossLocal (safe : At key state) : At key (finishProcessLoss state turn) := by
  have abandoned := abandonOutstandingLocal (turn := turn) safe
  refine ⟨abandoned.awaiting, ?_, ?_, ?_, abandoned.occupied, abandoned.writes, ?_⟩ <;>
    intro _ impossible <;> cases impossible

theorem finishPreparedLocal (safe : At key state) :
    At key (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishProcessLossLocal safe
  split
  · exact beginDirectorLocal (turn := {turn with shutdown := true}) safe
  · exact finishDirectorLocal safe

theorem ordinaryLocal (safe : At key state) :
    At key (serviceOrdinary state turn editor notificationOwns).1 := by
  by_cases blocked : (state.scenario.role != .member || !turn.service || state.transportStopped ||
    state.processLost) = true
  · simpa [serviceOrdinary, blocked] using safe
  · let context := ordinaryContext state turn editor notificationOwns
    cases observed : InputService.service state.input context (ordinaryRequestTurn context turn) with
    | error cause =>
      rw [serviceOrdinary, ite_eq_right blocked, observed]
      exact safe
    | ok reply =>
      rcases reply with ⟨input, effects, writes⟩
      rw [serviceOrdinary, ite_eq_right blocked, observed]
      refine ⟨safe.awaiting, safe.closing, safe.notification, safe.enter, safe.occupied, ?_, safe.frozen⟩
      intro record present
      rcases List.mem_append.mp present with prior | emitted
      · exact safe.writes record prior
      · have member : (record.requestId, record.request) ∈
            effects.filterMap InputService.writeRequestOfEffect := by
          rw [InputService.service_write_requests observed]
          exact List.mem_map.mpr ⟨record, emitted, rfl⟩
        obtain ⟨effect, present, response⟩ := List.mem_filterMap.mp member
        have addressed : effect = .request record.requestId (.ptyWrite record.request) := by
          cases effect <;> try contradiction
          rename_i id request
          cases request <;> try contradiction
          cases response
          rfl
        rw [addressed] at present
        obtain ⟨entry, _, target, _⟩ := InputService.service_write_authorized observed present
        simp [TargetLocal, target]

private theorem closeLocal (safe : At key state) : At key (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i closer selected
    have closerSafe := safe.closing closer selected
    repeat' first
      | exact safe
      | exact withNoClosing (state := state) safe
      | (apply requestLocal safe; exact closeRequestLocal closerSafe (by assumption))
      | split
    all_goals
      have permitted := closeRequestLocal closerSafe (now := turn.now) (by assumption)
      have sent : At key (request state turn (.ptyWrite _)).state := requestLocal safe permitted
      first
      | exact resolveClosingLocal sent closerSafe permitted
      | exact abandonOutstandingStepLocal sent permitted
  · exact safe

private theorem forwardLocal (safe : At key state) : At key (forwardHuman state turn).1 := by
  unfold forwardHuman
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  let write : WriteRequest := ⟨.human, .forward, state.occurrence, 0, state.outer.retained⟩
  let sent := request state turn (.ptyWrite write)
  have sentSafe : At key sent.state := requestLocal safe trivial
  have logged (result : WriteResult) : At key (recordWrite sent.state sent.id write result).1 :=
    recordWriteLocal sentSafe trivial
  dsimp only [recordWrite, Prod.fst, Prod.snd]
  repeat' first
    | exact sentSafe
    | exact logged _
    | (apply humanWriteLocal _ (by assumption); exact logged _)
    | split

private theorem drainedLocal (safe : At key state) : At key (drainTransport state turn).1 := by
  unfold drainTransport
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (refine ⟨safe.awaiting, safe.closing, safe.notification, ?_, safe.occupied, safe.writes, safe.frozen⟩
       intro authority installed
       dsimp only at installed
       split at installed <;> first | contradiction | exact safe.enter authority installed)
    | split

private theorem inspectedLocal (safe : At key state) : At key (inspectOccupied state due editor) := by
  unfold inspectOccupied
  split
  · rename_i current present
    have recipient := safe.occupied current present
    have cleared : At key {state with occupied := none, enter := none} :=
      ⟨safe.awaiting, safe.closing, safe.notification, by simp, by simp, safe.writes, safe.frozen⟩
    have saved : At key {state with occupied := some {current with savedClear := true}} := by
      refine ⟨safe.awaiting, safe.closing, safe.notification, safe.enter, ?_, safe.writes, safe.frozen⟩
      intro next observed
      have same := Option.some.inj observed
      subst next
      exact recipient
    have disarmed : At key {state with enter := none} :=
      ⟨safe.awaiting, safe.closing, safe.notification, by simp, safe.occupied, safe.writes, safe.frozen⟩
    repeat' first | exact safe | exact cleared | exact saved | exact disarmed | split
  · exact safe

theorem prepareInboxLocal (safe : At key state) : At key (prepareInbox state turn).state := by
  unfold prepareInbox
  let closed := serviceClosing state turn
  have first : At key closed.1 := closeLocal safe
  let forwarded := if closed.1.status == .running && !closed.1.transportStopped && !closed.1.processLost then
    forwardHuman closed.1 turn else (closed.1, [])
  have second : At key forwarded.1 := by
    unfold forwarded
    split
    · exact forwardLocal first
    · exact first
  let drained := drainInbox forwarded.1 turn
  have third : At key drained.1 := by
    unfold drained drainInbox
    split
    · exact second
    · exact drainedLocal second
  let status := beginInboxStatus drained.1 turn
  have ready : At key status.1 := by
    unfold status beginInboxStatus
    split
    · exact third
    · exact beginDirectorLocal third
  let deadlines := schedule status.1.deadlines (status.1.occupied.map (·.part)) turn.now turn.service
  let scheduled := {status.1 with deadlines := deadlines.2}
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled deadlines.1 editor
  have fourth : At key inspected := inspectedLocal ready
  change At key (if ordinaryBarrierCleared inspected editor
    then {inspected with ordinaryBarrier := none} else inspected)
  split <;> exact fourth

private theorem withEnter {entry : EnterAuthority} (safe : At key state)
    (recipient : entry.part.recipient = key) : At key {state with enter := some entry} := by
  refine ⟨safe.awaiting, safe.closing, safe.notification, ?_, safe.occupied, safe.writes, safe.frozen⟩
  intro authority present
  have same := Option.some.inj present
  subst authority
  exact recipient

theorem serviceEnterLocal (safe : At key state) : At key (serviceEnter state turn due editor).1 := by
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i authority present
    have recipient := safe.enter authority present
    have sent {write : WriteRequest} (target : write.target = .message authority.part) :
        At key (request state turn (.ptyWrite write) (due := due)).state := by
      apply requestLocalWithDue (turn := turn) (operation := .ptyWrite write) (preview := none) safe _ due
      simpa only [RequestLocal, TargetLocal, target] using recipient
    repeat' first
      | exact safe
      | exact withNoEnter (state := state) safe
      | exact withEnter (state := state) safe recipient
      | exact sent rfl
      | (apply resolveEnterLocal
         · exact sent rfl
         · exact recipient)
      | split
  · exact safe

theorem pendingLocal (safe : At key state) : At key (servicePending state turn due).1 := by
  unfold servicePending
  simp only [Id.run]
  split
  next waiting isPending =>
    split
    · exact fenceLocal (state := state) (owner := waiting.owner) safe
    · split
      · rename_i operation present
        have legal : RequestLocal key operation := by
          rw [accountingRequest, isPending] at present
          simp only [Bind.bind, Option.bind] at present
          split at present
          · cases present; trivial
          · contradiction
        have sent : At key (request state turn operation).state := requestLocal safe legal
        have next := accountLocal (pending := waiting)
          (reply := (request state turn operation).response) sent
        exact next
      · exact safe
  · exact safe

theorem mandatoryLocal {prepared : PreparedInbox} (safe : At key prepared.state) :
    At key (serviceMandatory prepared turn pending).1 := by
  unfold serviceMandatory
  have sent : At key (request prepared.state turn (.account pending 0)).state := requestLocal safe trivial
  have next := accountLocal (pending := pending)
    (reply := (request prepared.state turn (.account pending 0)).response) sent
  exact ordinaryLocal next

attribute [spec_entry] prepareInboxLocal

end Runner.Message.Targets
