import Spec.Runner.Message.Dispatch
import Spec.Runner.Message.LiveTransport

namespace Runner

private theorem request_excludes_human (state : State) (turn : Turn) (operation : Request)
    (preview : Option (ValidatedPreview state.scenario.owner turn.owner turn.paneLocked))
    (previous : ∀ id write, write.target = .human → (id, Request.ptyWrite write) ∉ state.awaiting)
    (excluded : ∀ write, write.target = .human → operation ≠ .ptyWrite write) :
    ∀ id write, write.target = .human →
      (id, Request.ptyWrite write) ∉ (request state turn operation preview).state.awaiting := by
  intro id write human member
  change (id, Request.ptyWrite write) ∈ (if (request state turn operation preview).response == .outstanding then
    state.awaiting ++ [(state.nextId, operation)] else state.awaiting) at member
  split at member
  · rcases List.mem_append.mp member with earlier | added
    · exact previous id write human earlier
    · have same := List.mem_singleton.mp added
      exact excluded write human (congrArg Prod.snd same).symm
  · exact previous id write human member

private theorem advance_preserves_target (active next : ActiveWrite) (write : WriteRequest) (result : WriteResult) :
    (active.advance write result = .ok (.pending next) → next.target = active.target) ∧
      (active.advance write result = .ok (.complete next) → next.target = active.target) := by
  constructor <;> intro advanced <;> unfold ActiveWrite.advance at advanced
  all_goals repeat' first | contradiction | split at advanced
  all_goals
    simp only [Pure.pure, Except.pure, Except.ok.injEq, WriteAdvance.pending.injEq,
      WriteAdvance.complete.injEq, reduceCtorEq] at advanced <;> subst next <;> rfl

@[spec_entry] theorem resolveNotificationWrite_notificationIsolated (state : State) (turn : Turn)
    (active : Notification) (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (installed : state.notification = some active) (isolated : NotificationIsolated state) :
    NotificationIsolated (resolveNotificationWrite state turn active id write result).1 := by
  obtain ⟨available, target, excluded⟩ := isolated active installed
  unfold resolveNotificationWrite
  split
  · rename_i next advanced
    have sameTarget := (advance_preserves_target active.write next write result).1 advanced
    intro current present
    let updated : Notification := { active with
      write := next
      effective := active.effective || (⟨id, write, result⟩ : WriteRecord).possiblyEffective }
    have same : updated = current := Option.some.inj present
    subst current
    exact ⟨available, fun human => target (sameTarget.symm.trans human), excluded⟩
  · rename_i next advanced
    have sameTarget := (advance_preserves_target active.write next write result).2 advanced
    cases write.target
    all_goals first
      | exact NotificationIsolated.empty complete_notification_none
      | (intro current present
         let updated : Notification := { active with write := next, effective := true }
         have same : updated = current := Option.some.inj present
         subst current
         exact ⟨available, fun human => target (sameTarget.symm.trans human), excluded⟩)
  · exact NotificationIsolated.empty (stop_notification_none _ _ _ _)
  · exact NotificationIsolated.empty (stop_notification_none _ _ _ _)

private theorem literalRequest_notificationIsolated (state : State) (turn : Turn)
    (active : Notification) (write : WriteRequest) (evidence : Option Queue.Attempt)
    (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked)
    (running : state.transportStopped = false) (nonhuman : active.write.target ≠ .human)
    (target : write.target = active.write.target)
    (excluded : ∀ id write, write.target = .human → (id, Request.ptyWrite write) ∉ state.awaiting) :
    let issuing := { state with notification := some active, attemptEvidence := evidence }
    let sent := request issuing turn (.ptyWrite write) (some preview)
    NotificationIsolated sent.state := by
  intro issuing sent current present
  have same : active = current := Option.some.inj present
  subst current
  refine ⟨running, nonhuman, request_excludes_human issuing turn (.ptyWrite write) (some preview) excluded ?_⟩
  intro other human equal
  exact nonhuman (target.symm.trans ((congrArg WriteRequest.target (Request.ptyWrite.inj equal)).trans human))

@[spec_entry] theorem advanceNotification_notificationIsolated (state : State) (turn : Turn)
    (active : Notification) (echoChecked : Bool) (installed : state.notification = some active)
    (isolated : NotificationIsolated state) :
    NotificationIsolated (advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_preserves state turn active echoChecked NotificationIsolated isolated
  · exact NotificationIsolated.empty rfl
  · exact NotificationIsolated.empty (stop_notification_none _ _ _ _)
  · intro stamped write preview _ same issued evidence sent
    obtain ⟨available, nonhuman, excluded⟩ := isolated active installed
    have safe : NotificationIsolated sent.state :=
      literalRequest_notificationIsolated state turn stamped write evidence preview available
        (by rwa [same]) (by rw [same]; exact (ActiveWrite.request_matches issued).1) excluded
    exact ⟨safe, abandonOutstandingStep_notificationIsolated safe,
      fun result => resolveNotificationWrite_notificationIsolated sent.state turn stamped sent.id write result rfl safe⟩

private theorem startLiteral_notificationIsolated (state : State) (turn : Turn) (frozen : FrozenNotification)
    (insertion : String) (available : state.transportStopped = false)
    (excluded : ∀ id write, write.target = .human → (id, Request.ptyWrite write) ∉ state.awaiting) :
    NotificationIsolated (startLiteral state turn frozen insertion).1 := by
  unfold startLiteral
  apply advanceNotification_notificationIsolated
  · rfl
  · intro active installed
    have same := Option.some.inj installed
    subst active
    exact ⟨available, fun impossible => WriteTarget.noConfusion impossible, excluded⟩

@[spec_entry] theorem startNotification_notificationIsolated (state : State) (turn : Turn)
    (editor : Editor.Inspection) (available : state.transportStopped = false)
    (isolated : NotificationIsolated state) : NotificationIsolated (startNotification state turn editor).1 := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact isolated
  · rename_i rejected
    have qualified : requestDrainReady state turn = true := by
      cases ready : requestDrainReady state turn
      · simp [ready] at rejected
      · rfl
    have excluded := drained_no_human state turn qualified
    have updated (operation : Request)
        (nonhuman : ∀ write, write.target = .human → operation ≠ .ptyWrite write) :
        ∀ id write, write.target = .human → (id, Request.ptyWrite write) ∉
          (request state turn operation).state.awaiting :=
      request_excludes_human state turn operation none excluded nonhuman
    have retained (operation : Request) (nonhuman : ∀ write, write.target = .human → operation ≠ .ptyWrite write) :
        NotificationIsolated (request state turn operation).state := by
      intro active installed
      obtain ⟨_, target, _⟩ := isolated active installed
      exact ⟨available, target, updated operation nonhuman⟩
    repeat' first
      | exact isolated
      | exact NotificationIsolated.empty rfl
      | exact startLiteral_notificationIsolated _ _ _ _ available excluded
      | (apply startLiteral_notificationIsolated
         · exact available
         · exact updated _ (by intro write target impossible; cases impossible))
      | exact retained _ (by intro write target impossible; cases impossible)
      | split

end Runner
