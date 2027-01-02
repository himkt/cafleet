import Spec.Runner.Message.Lineage
import Spec.Runner.Frame

namespace Runner

theorem LineageFrame.same {before after : State}
    (owner : after.scenario.owner = before.scenario.owner) (recipient : after.scenario.recipient = before.scenario.recipient)
    (rows : after.queued = before.queued) (frozen : after.frozen = before.frozen)
    (pending : after.pending = before.pending) (notification : after.notification = before.notification)
    (closing : after.closing = before.closing) (enter : ∀ entry, after.enter = some entry → before.enter = some entry)
    (awaiting : after.awaiting = before.awaiting) (authorities : after.requestAuthorities = before.requestAuthorities)
    (channel : after.requestChannel = before.requestChannel) (occurrence : before.occurrence ≤ after.occurrence)
    (writes : after.writes = before.writes) : LineageFrame before after :=
  ⟨owner, recipient, rows, frozen, pending, notification, closing, enter,
    fun entry belongs => by simpa only [awaiting] using belongs, authorities, channel, occurrence,
    ⟨[], by simpa using writes, by simp⟩⟩

theorem recordHuman_lineage {id : RequestId} (safe : MessageLineage state)
    (human : write.target = .human) : MessageLineage (recordWrite state id write result).1 := by
  refine safe.reframe ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ installed => installed,
    fun _ present => present, rfl, rfl, Nat.le_refl _, ⟨[⟨id, write, result⟩], rfl, ?_⟩⟩
  intro record member notificationDestination target
  rw [List.mem_singleton.mp member] at target
  simp [human] at target

theorem humanWrite_lineage (safe : MessageLineage state)
    (changed : humanWrite state count = .ok next) : MessageLineage next := by
  cases forwarded : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause => simp [humanWrite, forwarded, Bind.bind, Except.bind] at changed
  | ok outer =>
    simp only [humanWrite, forwarded, Bind.bind, Except.bind, Pure.pure, Except.pure] at changed
    cases changed
    refine safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl ?_ rfl rfl rfl (Nat.le_refl _) rfl)
    intro authority installed
    change (if state.outer.pendingSubmits.length > outer.pendingSubmits.length then none
      else state.enter) = some authority at installed
    split at installed
    · contradiction
    · exact installed

theorem stoppedTransport_lineage (safe : MessageLineage state) :
    MessageLineage { state with transportStopped := true } :=
  safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl (fun _ installed => installed) rfl rfl rfl (Nat.le_refl _) rfl)

theorem ingest_messageLineage {state : State} (safe : MessageLineage state) (turn : Turn) :
    MessageLineage (ingest state turn).1 := safe.reframe
  (.same rfl rfl rfl rfl rfl rfl rfl (fun _ installed => by
    dsimp [ingest] at installed
    split at installed <;> first | contradiction | exact installed)
    rfl rfl rfl (Nat.le_refl _) rfl)

theorem serviceHousekeeping_messageLineage {state : State} (safe : MessageLineage state) (turn : Turn) :
    MessageLineage (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first
    | exact safe
    | exact safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl
        (fun _ installed => installed) rfl rfl rfl (Nat.le_refl _) rfl)
    | (dsimp only)
    | split

theorem serviceOrdinary_messageLineage {state : State} (safe : MessageLineage state) (turn : Turn)
    (editor : Editor.Inspection) (notificationOwns : Bool) :
    MessageLineage (serviceOrdinary state turn editor notificationOwns).1 := by
  have writes := Frame.serviceOrdinary_ordinary_suffix state turn editor notificationOwns
  have frameWrites : ∃ added, (serviceOrdinary state turn editor notificationOwns).1.writes = state.writes ++ added ∧
      ∀ record ∈ added, ∀ notificationDestination, record.request.target ≠ .message notificationDestination := by
    obtain ⟨added, appended, ordinary⟩ := writes
    refine ⟨added, appended, ?_⟩
    intro record member notificationDestination target
    have kind := ordinary record member
    simp [Frame.isOrdinary, target] at kind
  by_cases blocked : (state.scenario.role != .member || !turn.service || state.transportStopped || state.processLost) = true
  · simpa [serviceOrdinary, blocked] using safe
  · cases observed : InputService.service state.input (ordinaryContext state turn editor notificationOwns)
        (ordinaryRequestTurn (ordinaryContext state turn editor notificationOwns) turn) with
    | error cause => simpa [serviceOrdinary, blocked, observed] using safe
    | ok product =>
      obtain ⟨input, effects, logged⟩ := product
      simp only [serviceOrdinary, blocked, observed] at frameWrites ⊢
      exact safe.reframe ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ installed => installed,
        fun _ belongs => belongs, rfl, rfl, Nat.le_add_right .., frameWrites⟩

attribute [spec_entry] ingest_messageLineage serviceHousekeeping_messageLineage serviceOrdinary_messageLineage

end Runner
