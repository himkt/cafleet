import Spec.Runner.Coherence
import Spec.Runner.Message.LineageAccount
import Spec.Runner.Message.LineageAdmin
import Spec.Runner.Message.LineageKeys
import Spec.Runner.Message.LineageStop

namespace Runner

theorem serviceMandatory_messageLineage (prepared : PreparedInbox) (turn : Turn) (pending : Accounting)
    (safe : MessageLineage prepared.state) (waiting : prepared.state.pending = some pending) :
    MessageLineage (serviceMandatory prepared turn pending).1 := by
  exact serviceOrdinary_messageLineage
    (journalAccount_messageLineage prepared.state turn pending 0 safe
      (prepared.state.reservation_coherent.exclusive pending waiting))
    turn prepared.editor true

theorem beginDirectorStatus_messageLineage {state : State} (safe : MessageLineage state) (turn : Turn) :
    MessageLineage (beginDirectorStatus state turn).1 := by
  unfold beginDirectorStatus
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | (refine safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl ?_ rfl rfl rfl (Nat.le_refl _) rfl)
       intro entry installed
       first | exact installed | (split at installed <;> first | exact installed | contradiction))
    | split

private theorem finishProcessLoss_messageLineage (state : State) (turn : Turn)
    (safe : MessageLineage state) : MessageLineage (finishProcessLoss state turn) := by
  have recorded := abandonOutstanding_lineage state turn safe
  constructor <;> first
    | exact recorded.messageWriteOrder
    | simp [AwaitingMessageOrder, finishProcessLoss, journalCrash, journal, abandonOutstanding_awaiting,
        State.frozen, State.pending, State.notification, State.closing, DeliveryState.frozen,
        DeliveryState.pending, DeliveryState.notification, DeliveryState.closing]

theorem finishPrepared_messageLineage (before state : State) (turn : Turn) (drainedAtDecision : Bool)
    (safe : MessageLineage state) : MessageLineage (finishPrepared before state turn drainedAtDecision).1 := by
  unfold finishPrepared
  split
  · exact finishProcessLoss_messageLineage state turn safe
  split
  · exact (beginDirectorStatus_messageLineage safe { turn with shutdown := true }).reframe
      (.same rfl rfl rfl rfl rfl rfl rfl (fun _ installed => installed) rfl rfl rfl (Nat.le_refl _) rfl)
  · unfold finishDirectorStatus
    repeat' first
      | exact safe
      | exact safe.reframe (.same rfl rfl rfl rfl rfl rfl rfl (fun _ installed => installed)
          rfl rfl rfl (Nat.le_refl _) rfl)
      | dsimp only
      | split

attribute [spec_entry] serviceMandatory_messageLineage
  beginDirectorStatus_messageLineage finishPrepared_messageLineage

end Runner
