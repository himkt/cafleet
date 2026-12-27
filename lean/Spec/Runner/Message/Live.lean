import Spec.Runner.Message.LiveFinish
import Spec.Runner.Message.LiveNotification
import Spec.Runner.Message.LiveNotificationIsolation
import Spec.Runner.Message.LivePrepare
import Spec.Runner.Message.LiveTransport

namespace Runner

private def NotificationOperational (state : State) : Prop :=
  NotificationLive state ∧ NotificationIsolated state

private theorem operational_empty {state : State} (empty : state.notification = none) :
    NotificationOperational state :=
  ⟨NotificationLive.empty empty, NotificationIsolated.empty empty⟩

private theorem operational_frame {before after : State} (operational : NotificationOperational before)
    (notification : after.notification = before.notification)
    (status : after.status = before.status) (fenced : after.fenced = before.fenced)
    (closing : after.closing = before.closing) (stopped : after.transportStopped = before.transportStopped)
    (awaiting : ∀ entry ∈ after.awaiting, entry ∈ before.awaiting) : NotificationOperational after :=
  ⟨operational.1.frame notification status fenced closing,
    operational.2.frame notification stopped awaiting⟩

private theorem request_operational {state : State} (operational : NotificationOperational state)
    (turn : Turn) (operation : Request) (due : Due)
    (nonhuman : ∀ write, write.target = .human → operation ≠ .ptyWrite write) :
    NotificationOperational (request state turn operation (due := due)).state := by
  refine ⟨operational.1.frame rfl rfl rfl rfl, ?_⟩
  intro active installed
  obtain ⟨available, target, excluded⟩ := operational.2 active installed
  refine ⟨available, target, ?_⟩
  intro id write human found
  change (id, Request.ptyWrite write) ∈ (if (request state turn operation (due := due)).response == .outstanding then
    state.awaiting ++ [(state.nextId, operation)] else state.awaiting) at found
  split at found
  · rcases List.mem_append.mp found with earlier | added
    · exact excluded id write human earlier
    · exact nonhuman write human (congrArg Prod.snd (List.mem_singleton.mp added)).symm
  · exact excluded id write human found

private theorem ordinary_operational {state : State} (operational : NotificationOperational state)
    (turn : Turn) (editor : Editor.Inspection) (owns : Bool) :
    NotificationOperational (serviceOrdinary state turn editor owns).1 := by
  unfold serviceOrdinary
  dsimp only
  repeat' first | exact operational_frame operational rfl rfl rfl rfl rfl (fun _ found => found) | split

private theorem accounting_operational {state : State} (operational : NotificationOperational state)
    (pending : Accounting) (reply : Response) :
    NotificationOperational (applyAccounting state pending reply).1 := by
  unfold applyAccounting
  repeat' first
    | exact operational_frame operational rfl rfl rfl rfl rfl (fun _ found => found)
    | exact operational_empty rfl
    | split

private theorem pending_operational {state : State} (operational : NotificationOperational state)
    (turn : Turn) (due : Due) :
    NotificationOperational (servicePending state turn { due with regular := false }).1 := by
  have suppressed : accountingRequest state turn { due with regular := false } = none := by
    cases pending : state.pending <;> simp [accountingRequest, pending]
  unfold servicePending
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · split
    · exact operational_empty rfl
    · rw [suppressed]
      exact operational
  · exact operational

private theorem enter_operational {state : State} (operational : NotificationOperational state)
    (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    NotificationOperational (serviceEnter state turn due editor).1 := by
  have resolved (notificationDestination : MessageTarget) (write : WriteRequest) (target : write.target = .message notificationDestination)
      (id : RequestId) (result : WriteResult) :
      NotificationOperational
        (resolveEnter (request state turn (.ptyWrite write) (due := due)).state turn id write result) := by
    have requested := request_operational operational turn (.ptyWrite write) due (by
      intro other human same
      have equal := Request.ptyWrite.inj same
      rw [← equal, target] at human
      contradiction)
    unfold resolveEnter
    dsimp only
    split <;> exact operational_frame requested rfl rfl rfl rfl rfl (fun _ found => found)
  have issued (notificationDestination : MessageTarget) (attempt : Nat) (bytes : List UInt8) :
      NotificationOperational
        (request state turn (.ptyWrite ⟨.message notificationDestination, .submit, attempt, 0, bytes⟩) (due := due)).state := by
    apply request_operational operational turn _ due
    intro other human same
    have equal := Request.ptyWrite.inj same
    rw [← equal] at human
    contradiction
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact operational_frame operational rfl rfl rfl rfl rfl (fun _ found => found)
    | exact resolved _ _ rfl _ _
    | exact issued _ _ _
    | split

private theorem enter_admission (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    let next := (serviceEnter state turn due editor).1
    next.status = state.status ∧ next.closing = state.closing ∧ next.transportStopped = state.transportStopped := by
  have resolved (write : WriteRequest) (id : RequestId) (result : WriteResult) :
      let next := resolveEnter (request state turn (.ptyWrite write) (due := due)).state turn id write result
      next.status = state.status ∧ next.closing = state.closing ∧ next.transportStopped = state.transportStopped := by
    unfold resolveEnter
    dsimp only
    split <;> exact ⟨rfl, rfl, rfl⟩
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | exact resolved _ _ _ | split

private theorem ordinary_admission (state : State) (turn : Turn) (editor : Editor.Inspection) (owns : Bool) :
    let next := (serviceOrdinary state turn editor owns).1
    next.status = state.status ∧ next.closing = state.closing ∧ next.transportStopped = state.transportStopped := by
  unfold serviceOrdinary
  dsimp only
  repeat' first | exact ⟨rfl, rfl, rfl⟩ | split

private theorem serviceMandatory_operational (prepared : PreparedInbox) (turn : Turn) (pending : Accounting)
    (operational : NotificationOperational prepared.state) :
    NotificationOperational (serviceMandatory prepared turn pending).1 := by
  let sent := request prepared.state turn (.account pending 0)
  let updated := applyAccounting sent.state pending sent.response
  let recorded := journal sent.state updated.1 turn (.account pending sent.response)
    (applyAccounting_rowEffect sent.state pending sent.response)
  have requested := request_operational operational turn (.account pending 0) ⟨false, false⟩ (by simp)
  have accounted := accounting_operational requested pending sent.response
  have supported : NotificationOperational recorded :=
    operational_frame accounted rfl rfl rfl rfl rfl (fun _ found => found)
  exact ordinary_operational supported turn prepared.editor true

private theorem serviceInbox_operational (prepared : PreparedInbox) (turn : Turn)
    (operational : NotificationOperational prepared.state) :
    NotificationOperational (serviceInbox prepared turn).1 := by
  unfold serviceInbox
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact operational
  rename_i stopped
  split
  · exact ordinary_operational (pending_operational operational turn prepared.due) turn prepared.editor true
  split
  · split
    · exact ordinary_operational operational turn prepared.editor _
    · exact operational
  rename_i blocked
  obtain ⟨running, closing⟩ : prepared.state.status = .running ∧ prepared.state.closing = none := by
    cases status : prepared.state.status <;> cases closer : prepared.state.closing <;> simp_all
  have available : prepared.state.transportStopped = false := by
    cases available : prepared.state.transportStopped
    · rfl
    · simp [available] at stopped
  split
  · exact ordinary_operational operational turn prepared.editor _
  let entered := (serviceEnter prepared.state turn prepared.due prepared.editor).1
  have enteredSupport : NotificationOperational entered :=
    enter_operational operational turn prepared.due prepared.editor
  split
  · exact enteredSupport
  let owns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
  let ordinary := (serviceOrdinary entered turn prepared.editor owns).1
  have legal : NotificationOperational ordinary := ordinary_operational enteredSupport turn prepared.editor owns
  split
  · exact legal
  split
  · rename_i active installed
    exact ⟨advanceNotification_notificationLive ordinary turn active false installed legal.1,
      advanceNotification_notificationIsolated ordinary turn active false installed legal.2⟩
  split
  · obtain ⟨enteredRunning, enteredClosing, enteredAvailable⟩ :=
      enter_admission prepared.state turn prepared.due prepared.editor
    obtain ⟨ordinaryRunning, ordinaryClosing, ordinaryAvailable⟩ :=
      ordinary_admission entered turn prepared.editor owns
    exact ⟨startNotification_notificationLive ordinary turn prepared.editor
      (ordinaryRunning.trans (enteredRunning.trans running)) (ordinaryClosing.trans (enteredClosing.trans closing)) legal.1,
      startNotification_notificationIsolated ordinary turn prepared.editor
        (ordinaryAvailable.trans (enteredAvailable.trans available)) legal.2⟩
  · exact legal

theorem serviceInbox_notificationLive (prepared : PreparedInbox) (turn : Turn)
    (live : NotificationLive prepared.state) (isolated : NotificationIsolated prepared.state) :
    NotificationLive (serviceInbox prepared turn).1 :=
  (serviceInbox_operational prepared turn ⟨live, isolated⟩).1

theorem serviceMandatory_notificationLive (prepared : PreparedInbox) (turn : Turn) (pending : Accounting)
    (live : NotificationLive prepared.state) (isolated : NotificationIsolated prepared.state) :
    NotificationLive (serviceMandatory prepared turn pending).1 :=
  (serviceMandatory_operational prepared turn pending ⟨live, isolated⟩).1

private theorem service_operational (state : State) (turn : Turn) (operational : NotificationOperational state) :
    NotificationOperational (service state turn).1 := by
  let transported := (prepareTransport state turn).1
  have live : NotificationLive transported := prepareTransport_notificationLive state turn operational.1
  have isolated : NotificationIsolated transported := prepareTransport_notificationIsolated state turn operational.2
  unfold service
  dsimp only
  split
  · exact operational_empty rfl
  split
  · apply operational_empty
    unfold shutdown
    dsimp only
    repeat' first | rfl | split
  · let prepared := prepareInbox transported turn
    have supported : NotificationOperational prepared.state :=
      ⟨prepareInbox_notificationLive transported turn live,
        prepareInbox_notificationIsolated transported turn live isolated⟩
    have finish (worked : State) (valid : NotificationOperational worked) :
        NotificationOperational (finishPrepared state worked turn prepared.drainReady).1 :=
      ⟨finishPrepared_notificationLive state worked turn prepared.drainReady valid.1 valid.2.cleared,
        finishPrepared_notificationIsolated state worked turn prepared.drainReady valid.2⟩
    split
    · exact finish _ (serviceMandatory_operational prepared turn _ supported)
    · exact finish _ (serviceInbox_operational prepared turn supported)

private theorem create_operational {scenario : Scenario} {state : State} (created : create scenario = .ok state) :
    NotificationOperational state := by
  apply operational_empty
  unfold create at created
  split at created
  · contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause => rw [terminal] at created; cases created
  | ok value =>
    cases outer : OuterInput.configureSubmit {} [13] with
    | error cause => rw [terminal, outer] at created; cases created
    | ok configured =>
      rw [terminal, outer] at created
      cases created
      rfl

private theorem Reachable.notificationOperational (history : Reachable turns effects state) :
    NotificationOperational state := by
  induction history with
  | initial created => exact create_operational created
  | extend _ transition previous =>
    unfold step evaluate at transition
    split at transition
    · have next := congrArg Prod.fst (Except.ok.inj transition)
      dsimp only at next
      rw [← next]
      exact service_operational _ _ previous
    · contradiction

@[spec_entry] theorem Reachable.notificationLive (history : Reachable turns effects state) :
    NotificationLive state :=
  history.notificationOperational.1

@[spec_entry] theorem Reachable.notificationIsolated (history : Reachable turns effects state) :
    NotificationIsolated state :=
  history.notificationOperational.2

end Runner

attribute [guide_entry] Runner.Reachable.notificationLive Runner.Reachable.notificationIsolated
