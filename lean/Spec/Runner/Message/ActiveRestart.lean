import Spec.Runner.Coherence
import Spec.Runner.Message.LineageStop
import Spec.Runner.Message.Restart

namespace Runner

private theorem abandonOutstanding_active_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state) (coherent : ReservationCoherent state)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (live : ∀ active, state.notification = some active → state.status = .running ∧ state.fenced = false)
    (covered : ∀ row ∈ Messaging.sqlQueue projection.key.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance state (abandonOutstanding state turn) := by
  apply abandonOutstanding_advance projection state turn
  apply abandonOutstanding_active_provenance projection state turn lineage database recipient _ covered
  intro active installed
  obtain ⟨running, unfenced⟩ := live active installed
  obtain ⟨frozen, present, same⟩ := coherent.activeFrozen active installed
  have associated : active.reservation.recipient = projection.key.recipient := by
    rw [← same, recipient]
    exact (lineage.frozenValid frozen present).1
  have idle : state.pending = none := by
    cases saved : state.pending with
    | none => rfl
    | some pending => rw [coherent.exclusive pending saved] at installed; contradiction
  exact ⟨running, unfenced, idle, associated⟩

@[spec_entry] theorem shutdown_active_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state) (coherent : ReservationCoherent state)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (live : ∀ active, state.notification = some active → state.status = .running ∧ state.fenced = false)
    (covered : ∀ row ∈ Messaging.sqlQueue projection.key.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance state (shutdown state turn).1 :=
  shutdown_advance projection state turn database.symm
    (abandonOutstanding_active_advance projection state turn lineage coherent database recipient live covered)

@[spec_entry] theorem reopen_active_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state) (coherent : ReservationCoherent state)
    (admitted : Admissible state turn)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (live : ∀ active, state.notification = some active → state.status = .running ∧ state.fenced = false)
    (covered : ∀ row ∈ Messaging.sqlQueue projection.key.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance state (reopen state turn).1 :=
  reopen_advance projection state turn database.symm admitted
    (abandonOutstanding_active_advance projection state turn lineage coherent database recipient live covered)

@[spec_entry] theorem finishProcessLoss_active_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (lineage : MessageLineage state) (coherent : ReservationCoherent state)
    (database : projection.key.database = state.scenario.owner.database)
    (recipient : projection.key.recipient = state.scenario.recipient)
    (live : ∀ active, state.notification = some active → state.status = .running ∧ state.fenced = false)
    (covered : ∀ row ∈ Messaging.sqlQueue projection.key.recipient state.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance state (finishProcessLoss state turn) :=
  finishProcessLoss_advance projection state turn database.symm
    (abandonOutstanding_active_advance projection state turn lineage coherent database recipient live covered)

@[spec_entry] theorem beginDirectorStatus_shutdown_active_advance
    (projection : MessageProjection) (transported : State) (turn : Turn)
    (lineage : MessageLineage transported) (coherent : ReservationCoherent transported)
    (database : projection.key.database = transported.scenario.owner.database)
    (recipient : projection.key.recipient = transported.scenario.recipient)
    (live : ∀ active, transported.notification = some active →
      transported.status = .running ∧ transported.fenced = false)
    (covered : ∀ row ∈ Messaging.sqlQueue projection.key.recipient transported.queued,
      row.createdAt ∈ projection.creationTimestamps) :
    projection.Advance transported (shutdown (beginDirectorStatus transported turn).1 turn).1 := by
  have finish {next : State} (frame : LineageFrame transported next)
      (status : next.status = transported.status) (fenced : next.fenced = transported.fenced)
      (advanced : projection.Advance transported next) :
      projection.Advance transported (shutdown next turn).1 := by
    apply advanced.trans
    apply shutdown_active_advance projection next turn (lineage.reframe frame)
    · exact ⟨by simpa only [frame.pending, frame.frozen] using coherent.pendingFrozen,
        by simpa only [frame.notification, frame.frozen] using coherent.activeFrozen,
        by simpa only [frame.pending, frame.notification] using coherent.exclusive⟩
    · rw [frame.owner]
      exact database
    · rw [frame.recipient]
      exact recipient
    · simpa only [frame.notification, status, fenced] using live
    · simpa only [frame.queued] using covered
  unfold beginDirectorStatus
  repeat' first
    | exact shutdown_active_advance projection transported turn lineage coherent database recipient live covered
    | exact finish ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, (fun _ installed => installed),
        (fun _ member => member), rfl, rfl, Nat.le_refl _, ⟨[], by simp, by simp⟩⟩
        rfl rfl (.frame projection rfl rfl rfl rfl rfl)
    | exact finish ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl,
        (fun _ installed => by split at installed <;> first | cases installed | exact installed),
        (fun _ member => member), rfl, rfl, Nat.le_refl _, ⟨[], by simp, by simp⟩⟩
        rfl rfl (.frame projection rfl rfl rfl rfl rfl)
    | dsimp only
    | split

private theorem abandon_frozen_closing (state : State) (turn : Turn) :
    (abandonOutstanding state turn).frozen = state.frozen ∧
    (abandonOutstanding state turn).closing = state.closing := by
  have loop (entries : List (RequestId × Request)) (before : State) :
      let next := entries.foldl (abandonOutstandingStep turn) before
      next.frozen = before.frozen ∧ next.closing = before.closing := by
    induction entries generalizing before with
    | nil => exact ⟨rfl, rfl⟩
    | cons entry rest ih =>
      obtain ⟨frozen, closing⟩ := ih (abandonOutstandingStep turn before entry)
      refine ⟨frozen.trans ?_, closing.trans ?_⟩ <;>
        obtain ⟨id, operation⟩ := entry <;>
        cases operation <;> try rfl
      all_goals
        rename_i write
        cases target : write.target <;> simp [abandonOutstandingStep, target, recordWrite, journal]
  exact loop state.awaiting { state with awaiting := [] }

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
    obtain ⟨running, unfenced, noClosing⟩ := live prior present
    exact ⟨context.1.trans running, context.2.1.trans unfenced,
      (abandon_frozen_closing state turn).2.trans noClosing⟩
  unfold reopen
  simp only [Id.run]
  repeat' first | exact live | exact old | (intro active installed; cases installed; done) | split

@[spec_entry] theorem reopen_active_coherent (state : State) (turn : Turn)
    (coherent : ReservationCoherent state) : ReservationCoherent (reopen state turn).1 := by
  let abandoned := abandonOutstanding state turn
  have pending : abandoned.pending = state.pending :=
    (abandon_fold_context turn state.awaiting {state with awaiting := []}).2.2.1
  have frozen : abandoned.frozen = state.frozen := (abandon_frozen_closing state turn).1
  have prior : ReservationCoherent abandoned := by
    constructor
    · simpa only [pending, frozen] using coherent.pendingFrozen
    · intro active installed
      obtain ⟨original, saved, same⟩ := abandon_active_origin installed
      obtain ⟨pin, present, backed⟩ := coherent.activeFrozen original saved
      exact ⟨pin, frozen.trans present, backed.trans same⟩
    · intro item waiting
      cases found : abandoned.notification with
      | none => rfl
      | some active =>
        obtain ⟨original, saved, _⟩ := abandon_active_origin found
        rw [coherent.exclusive item (pending.symm.trans waiting)] at saved
        contradiction
  have cleared {next : State} (idle : next.pending = none) (inactive : next.notification = none) :
      ReservationCoherent next := ⟨by simp [idle], by simp [inactive], by simp [idle]⟩
  unfold reopen
  simp only [Id.run]
  repeat' first
    | exact coherent
    | exact prior
    | exact ⟨coherent.pendingFrozen, coherent.activeFrozen, coherent.exclusive⟩
    | exact ⟨prior.pendingFrozen, prior.activeFrozen, prior.exclusive⟩
    | exact cleared rfl rfl
    | split

end Runner
