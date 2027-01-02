import Spec.Runner.Message.Active
import Spec.Runner.Message.LineageStop
import Spec.Runner.Message.PendingClosing
import Spec.Runner.Message.Restart

namespace Runner

private theorem abandonOutstanding_active_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (live : ∀ active, state.notification = some active → state.status = .running ∧ state.fenced = false) :
    projection.Advance state (abandonOutstanding state turn) := by
  apply abandonOutstanding_advance projection state turn
  apply abandonOutstanding_active_provenance projection state turn lineage database recipient _
  intro active installed
  obtain ⟨running, unfenced⟩ := live active installed
  have delivery := State.delivery_eq_writing installed
  have present : state.frozen = some ⟨active.reservation, active.plan⟩ := by
    simp [State.frozen, delivery, DeliveryState.frozen]
  have associated := (lineage.frozenValid _ present).1.trans recipient.symm
  have idle : state.pending = none := by
    simp [State.pending, delivery, DeliveryState.pending]
  exact ⟨running, unfenced, idle, associated⟩

@[spec_entry] theorem shutdown_active_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (live : ∀ active, state.notification = some active → state.status = .running ∧ state.fenced = false) :
    projection.Advance state (shutdown state turn).1 :=
  shutdown_advance projection state turn database.symm
    (abandonOutstanding_active_advance projection state turn lineage database recipient live)

@[spec_entry] theorem reopen_active_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state)
    (admitted : Admissible state turn)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (live : ∀ active, state.notification = some active → state.status = .running ∧ state.fenced = false) :
    projection.Advance state (reopen state turn).1 :=
  reopen_advance projection state turn database.symm admitted
    (abandonOutstanding_active_advance projection state turn lineage database recipient live)

@[spec_entry] theorem finishProcessLoss_active_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (live : ∀ active, state.notification = some active → state.status = .running ∧ state.fenced = false) :
    projection.Advance state (finishProcessLoss state turn) :=
  finishProcessLoss_advance projection state turn database.symm
    (abandonOutstanding_active_advance projection state turn lineage database recipient live)

@[spec_entry] theorem beginDirectorStatus_shutdown_active_advance
    (projection : MessageProjection) (transported : State) (turn : Turn)
    (lineage : MessageLineage transported)
    (database : projection.key.database = transported.scenario.owner.database)
    (recipient : projection.key.recipient = transported.scenario.recipient)
    (live : ∀ active, transported.notification = some active →
      transported.status = .running ∧ transported.fenced = false) :
    projection.Advance transported (shutdown (beginDirectorStatus transported turn).1 turn).1 := by
  have finish {next : State} (frame : LineageFrame transported next)
      (status : next.status = transported.status) (fenced : next.fenced = transported.fenced)
      (advanced : projection.Advance transported next) :
      projection.Advance transported (shutdown next turn).1 := by
    apply advanced.trans
    apply shutdown_active_advance projection next turn (lineage.reframe frame)
    · rw [frame.owner]
      exact database
    · rw [frame.recipient]
      exact recipient
    · simpa only [frame.notification, status, fenced] using live
  unfold beginDirectorStatus
  repeat' first
    | exact shutdown_active_advance projection transported turn lineage database recipient live
    | exact finish ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, (fun _ installed => installed),
        (fun _ member => member), rfl, rfl, Nat.le_refl _, ⟨[], by simp, by simp⟩⟩
        rfl rfl (.frame projection rfl rfl rfl rfl rfl)
    | exact finish ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl,
        (fun _ installed => by split at installed <;> first | cases installed | exact installed),
        (fun _ member => member), rfl, rfl, Nat.le_refl _, ⟨[], by simp, by simp⟩⟩
        rfl rfl (.frame projection rfl rfl rfl rfl rfl)
    | dsimp only
    | split

private theorem abandon_active_origin {state : State} {turn : Turn} {active : Notification}
    (installed : (abandonOutstanding state turn).notification = some active) :
    ∃ prior, state.notification = some prior ∧ prior.reservation = active.reservation := by
  have retained := (abandon_fold_context turn state.awaiting {state with awaiting := []}).2.2.2.2.2.2
  change (abandonOutstanding state turn).notification.map (·.reservation) = state.notification.map (·.reservation)
    at retained
  rw [installed] at retained
  exact Option.map_eq_some_iff.mp retained.symm

@[spec_entry] theorem reopen_active_live (state : State) (turn : Turn)
    (live : ∀ active, state.notification = some active →
      state.status = .running ∧ state.fenced = false ∧ state.closing = none) :
    ∀ active, (reopen state turn).1.notification = some active →
      (reopen state turn).1.status = .running ∧ (reopen state turn).1.fenced = false ∧
        (reopen state turn).1.closing = none := by
  have context := abandon_fold_context turn state.awaiting {state with awaiting := []}
  have old (active : Notification) (installed : (abandonOutstanding state turn).notification = some active) :
      (abandonOutstanding state turn).status = .running ∧ (abandonOutstanding state turn).fenced = false ∧
        (abandonOutstanding state turn).closing = none := by
    obtain ⟨prior, present, _⟩ := abandon_active_origin installed
    obtain ⟨running, unfenced, _⟩ := live prior present
    exact ⟨context.1.trans running, context.2.1.trans unfenced,
      State.notification_noClosing installed⟩
  unfold reopen
  simp only [Id.run]
  repeat' first | exact live | exact old | (intro active installed; cases installed; done) | split

end Runner
