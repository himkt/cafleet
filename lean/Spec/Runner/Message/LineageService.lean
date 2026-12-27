import Spec.Runner.Coherence
import Spec.Runner.Message.LineageAccount
import Spec.Runner.Message.LineageAdmin
import Spec.Runner.Message.LineageKeys
import Spec.Runner.Message.LineageStop

namespace Runner

theorem serviceMandatory_messageLineage (prepared : PreparedInbox) (turn : Turn) (pending : Accounting)
    (safe : MessageLineage prepared.state) (inactive : prepared.state.notification = none)
    (matching : ∀ frozen, prepared.state.frozen = some frozen → frozen.reservation = pending.reservation) :
    MessageLineage (serviceMandatory prepared turn pending).1 := by
  exact serviceOrdinary_messageLineage
    (journalAccount_messageLineage prepared.state turn pending 0 safe inactive matching)
    turn prepared.editor true

def inboxAfterOrdinary (prepared : PreparedInbox) (turn : Turn) : State :=
  let entered := (serviceEnter prepared.state turn prepared.due prepared.editor).1
  let notificationOwns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
  (serviceOrdinary entered turn prepared.editor notificationOwns).1

structure InboxNotificationLineage (prepared : PreparedInbox) (turn : Turn) : Prop where
  advance : let ordinary := inboxAfterOrdinary prepared turn
    MessageLineage ordinary → ReservationCoherent ordinary → ordinary.pending = none →
      ∀ active, ordinary.notification = some active →
        MessageLineage (advanceNotification ordinary turn active false).1
  start : let ordinary := inboxAfterOrdinary prepared turn
    MessageLineage ordinary → ReservationCoherent ordinary → ordinary.pending = none →
      ordinary.notification = none → MessageLineage (startNotification ordinary turn prepared.editor).1

theorem serviceInbox_messageLineage (prepared : PreparedInbox) (turn : Turn)
    (safe : MessageLineage prepared.state) (consistent : ReservationCoherent prepared.state)
    (notification : InboxNotificationLineage prepared turn) :
    MessageLineage (serviceInbox prepared turn).1 := by
  unfold serviceInbox
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  split
  · have matching (pending : Accounting) (frozen : FrozenNotification)
        (waiting : prepared.state.pending = some pending) (found : prepared.state.frozen = some frozen) :
        frozen.reservation = pending.reservation := by
      obtain ⟨backed, present, agrees⟩ := consistent.pendingFrozen pending waiting
      exact (congrArg FrozenNotification.reservation (Option.some.inj (found.symm.trans present))).trans agrees
    exact serviceOrdinary_messageLineage
      (servicePending_messageLineage prepared.state turn { prepared.due with regular := false }
        safe consistent.exclusive matching) turn prepared.editor true
  rename_i waiting
  have idle : prepared.state.pending = none := by simpa using waiting
  split
  · split
    · exact serviceOrdinary_messageLineage safe turn prepared.editor _
    · exact safe
  split
  · exact serviceOrdinary_messageLineage safe turn prepared.editor _
  let entered := (serviceEnter prepared.state turn prepared.due prepared.editor).1
  have entering : MessageLineage entered := serviceEnter_lineage safe turn prepared.due prepared.editor
  split
  · exact entering
  let owns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
  have served : MessageLineage (inboxAfterOrdinary prepared turn) :=
    serviceOrdinary_messageLineage entering turn prepared.editor owns
  have fields := (enter_fields prepared.state turn prepared.due prepared.editor).trans
    (ordinary_fields entered turn prepared.editor owns)
  have stillIdle : (inboxAfterOrdinary prepared turn).pending = none := fields.pending.trans idle
  have stillConsistent : ReservationCoherent (inboxAfterOrdinary prepared turn) := fields.coherent consistent
  split
  · exact served
  split
  next active present => exact notification.advance served stillConsistent stillIdle active present
  next absent =>
    split
    · exact notification.start served stillConsistent stillIdle (Option.eq_none_iff_forall_ne_some.mpr absent)
    · exact served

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
    | simp [AwaitingMessageOrder, finishProcessLoss, journalCrash, journal, abandonOutstanding_awaiting]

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

theorem service_messageLineage (before : State) (turn : Turn)
    (transport : MessageLineage (prepareTransport before turn).1)
    (prepare : let transported := (prepareTransport before turn).1
      MessageLineage transported → MessageLineage (prepareInbox transported turn).state)
    (consistent : ReservationCoherent (prepareInbox (prepareTransport before turn).1 turn).state)
    (mandatory : let prepared := prepareInbox (prepareTransport before turn).1 turn
      ∀ pending budget, accountingRequest before turn (entryDue before turn) = some (.account pending budget) →
        prepared.state.notification = none ∧
          ∀ frozen, prepared.state.frozen = some frozen → frozen.reservation = pending.reservation)
    (notification : InboxNotificationLineage (prepareInbox (prepareTransport before turn).1 turn) turn)
    (stop : let begun := (beginDirectorStatus (prepareTransport before turn).1 turn).1
      turn.shutdown = true → MessageLineage begun → MessageLineage (shutdown begun turn).1) :
    MessageLineage (service before turn).1 := by
  unfold service
  dsimp only
  split
  · exact finishProcessLoss_messageLineage _ turn transport
  split
  · rename_i ending
    exact stop ending (beginDirectorStatus_messageLineage transport turn)
  · apply finishPrepared_messageLineage
    have ready := prepare transport
    by_cases dead : (prepareInbox (prepareTransport before turn).1 turn).state.processLost = true
    · rw [ite_eq_left dead]
      exact serviceInbox_messageLineage _ turn ready consistent notification
    rw [ite_eq_right dead]
    split
    · rename_i pending budget selected
      obtain ⟨inactive, matching⟩ := mandatory pending budget selected
      exact serviceMandatory_messageLineage _ turn pending ready inactive matching
    · exact serviceInbox_messageLineage _ turn ready consistent notification

attribute [spec_entry] inboxAfterOrdinary InboxNotificationLineage serviceMandatory_messageLineage
  serviceInbox_messageLineage beginDirectorStatus_messageLineage finishPrepared_messageLineage service_messageLineage

#print axioms service_messageLineage

end Runner
