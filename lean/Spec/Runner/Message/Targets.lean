import Spec.Runner.Message.Dispatch
import Spec.Runner.Message.Identity
import Spec.Runner.Message.TargetsInbox
import Spec.Runner.Message.TargetsTransport

namespace Runner.Message.Targets

private theorem advanceLocal {active : Notification} (safe : At key state)
    (activeSafe : TargetLocal key active.write.target) :
    At key (advanceNotification state turn active echoChecked).1 := by
  apply advanceNotification_preserves state turn active echoChecked (At key) safe
  · exact fenceLocal (state := state) (owner := state.scenario.owner) safe
  · exact stopLocal safe activeSafe
  · intro stamped write preview _ same selected evidence sent
    have target : TargetLocal key stamped.write.target := by rwa [same]
    have legal := literalRequestLocal activeSafe selected
    have next : At key sent.state := requestLocal (withNotification safe target) legal
    exact ⟨next, abandonOutstandingStepLocal next legal, fun _ => resolveNotificationLocal next target legal⟩

private theorem startLiteralLocal {insertion : String} (safe : At key state)
    (recipient : state.scenario.owner.database = key.database)
    (reservation : frozen.reservation.recipient = key.recipient) :
    At key (startLiteral state turn frozen insertion).1 := by
  have target : (⟨state.scenario.owner.database, frozen.reservation.recipient⟩ : RecipientKey) = key := by
    cases key
    simp only [RecipientKey.mk.injEq]
    exact ⟨recipient, reservation⟩
  unfold startLiteral
  apply advanceLocal
  · exact withNotification (state := state) safe target
  · exact target

private theorem startLocal (safe : At key state) (recipient : state.recipientKey = key) :
    At key (startNotification state turn editor).1 := by
  unfold startNotification
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have reserved (reservation : Queue.Reservation) :
      At key (request state turn (.reserve state.scenario.owner reservation)).state := requestLocal safe trivial
  have fenced (reservation : Queue.Reservation) :
      At key (fence (request state turn (.reserve state.scenario.owner reservation)).state state.scenario.owner).1 :=
    fenceLocal (state := (request state turn (.reserve state.scenario.owner reservation)).state)
      (owner := state.scenario.owner) (reserved reservation)
  have installed (reservation : Queue.Reservation) (plan : NotificationPlan)
      (matching : reservation.recipient = key.recipient) :
      At key {(request state turn (.reserve state.scenario.owner reservation)).state with
        frozen := some ⟨reservation, plan⟩} := by
    have prior := reserved reservation
    refine ⟨prior.awaiting, prior.closing, prior.notification, prior.enter, prior.occupied,
      prior.writes, ?_⟩
    intro current present
    have same := Option.some.inj present
    subst current
    exact matching
  have database := congrArg RecipientKey.database recipient
  split
  · exact safe
  split
  · exact safe
  split
  · exact safe
  · split
    · split
      · rename_i row found
        have matching := List.find?_some found
        have rowRecipient : row.recipient = state.scenario.recipient :=
          beq_iff_eq.mp (Bool.and_eq_true_iff.mp matching).2
        have rowKey : row.recipient = key.recipient :=
          rowRecipient.trans (congrArg RecipientKey.recipient recipient)
        repeat' first
          | exact safe
          | exact reserved _
          | (apply startLiteralLocal
             · apply journalLocal
               exact installed _ _ rowKey
             · exact database
             · exact rowKey)
          | (apply journalLocal
             exact fenced _)
          | split
      · exact safe
    · exact safe

private theorem serviceInboxLocal {prepared : PreparedInbox} (safe : At key prepared.state)
    (recipient : prepared.state.recipientKey = key) :
    At key (serviceInbox prepared turn).1 := by
  unfold serviceInbox
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [Id.run]
  split
  · exact safe
  split
  · exact ordinaryLocal (pendingLocal safe)
  split
  · split
    · exact ordinaryLocal safe
    · exact safe
  split
  · exact ordinaryLocal safe
  have entered := serviceEnterLocal (turn := turn) (due := due) (editor := editor) safe
  split
  · exact entered
  let owns := (serviceEnter state turn due editor).1.notificationOwns
  have served := ordinaryLocal (turn := turn) (editor := editor) (notificationOwns := owns) entered
  split
  · exact served
  split
  · rename_i active present
    exact advanceLocal served (served.notification active present)
  have currentKey :
      (serviceOrdinary (serviceEnter state turn due editor).1 turn editor owns).1.recipientKey = key := by
    simpa only [State.recipientKey, Identity.serviceOrdinary_scenario, Identity.serviceEnter_scenario] using recipient
  split
  · exact startLocal served currentKey
  · exact served

private theorem shutdownLocal (safe : At key state) : At key (shutdown state turn).1 := by
  let abandoned := abandonOutstanding state turn
  have prior : At key abandoned := abandonOutstandingLocal safe
  unfold shutdown
  dsimp only
  split
  · exact finishProcessLossLocal prior
  repeat' first
    | (refine ⟨prior.awaiting, ?_, ?_, ?_, prior.occupied, prior.writes, ?_⟩ <;>
       intro _ impossible <;> cases impossible)
    | split

private theorem serviceLocal (safe : At state.recipientKey state)
    (admitted : entryAdmissible state turn = true) :
    At state.recipientKey (service state turn).1 := by
  unfold service
  dsimp only
  have transported := prepareTransportLocal (turn := turn) safe
  split
  · exact finishProcessLossLocal transported
  split
  · exact shutdownLocal (beginDirectorLocal transported)
  have prepared := prepareInboxLocal (turn := turn) transported
  have recipient : (prepareInbox (prepareTransport state turn).1 turn).state.recipientKey =
      state.recipientKey := by
    simpa only [State.recipientKey, Identity.prepared_scenario, Identity.transport_scenario] using
      Identity.reopen_key state turn admitted
  apply finishPreparedLocal
  split
  · exact mandatoryLocal prepared
  · exact serviceInboxLocal prepared recipient

end Runner.Message.Targets

namespace Runner

theorem Reachable.message_targets (history : Reachable turns effects state) :
    Message.Targets.At state.recipientKey state := by
  induction history with
  | initial created => exact Message.Targets.createdLocal created
  | @extend priorTurns priorEffects before turn emitted after prior advanced ih =>
    have key := step_recipientKey advanced
    by_cases allowed : admissible before turn = true
    · have success : (Except.ok (service before turn) : Except String (State × List Effect)) =
          .ok (after, emitted) := by
        simpa only [step, evaluate, allowed, ite_true] using advanced
      have target : (service before turn).1 = after := congrArg Prod.fst (Except.ok.inj success)
      have admitted : entryAdmissible before turn = true := (Bool.and_eq_true_iff.mp allowed).1
      have localTargets := Message.Targets.serviceLocal ih admitted
      simpa only [target, ← key] using localTargets
    · simp [step, evaluate, allowed] at advanced

theorem Reachable.message_writes_recipient (history : Reachable turns effects state) :
    ∀ record ∈ state.writes, ∀ notificationDestination, record.request.target = .message notificationDestination →
      notificationDestination.key = state.recipientKey := by
  intro record present notificationDestination target
  have localTarget := history.message_targets.writes record present
  simpa only [target, Message.Targets.TargetLocal] using localTarget

theorem Reachable.message_writes_local (history : Reachable turns effects state) :
    ∀ record ∈ state.writes, ∀ notificationDestination, record.request.target = .message notificationDestination →
      notificationDestination.key.database = state.scenario.owner.database := by
  intro record present notificationDestination target
  exact congrArg RecipientKey.database (history.message_writes_recipient record present notificationDestination target)

attribute [spec_entry] Reachable.message_targets Reachable.message_writes_recipient Reachable.message_writes_local

end Runner
