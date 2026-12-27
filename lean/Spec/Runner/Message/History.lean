import Spec.Runner.Message.Inactive
import Spec.Runner.Message.ActiveStep
import Spec.Runner.Message.LineageFresh

namespace Runner

def MessageProjection.forHistory (key : RecipientKey) (state : State) : MessageProjection :=
  let owners := state.messages.flatMap (fun entry => [entry.owner, entry.afterOwner])
  { key, ownerGenerations := owners ++ [state.scenario.owner] }

theorem Reachable.step_lineage (history : Reachable turns effects before)
    (transition : step before turn emitted after) (lineage : MessageLineage before)
    (fresh : MessageFresh before) : MessageLineage after ∧ MessageFresh after := by
  let projection := MessageProjection.forHistory before.recipientKey after
  exact ⟨(history.active_supported projection transition rfl rfl lineage fresh).2,
    step_messageFresh fresh transition⟩

theorem Reachable.lineage (history : Reachable turns effects state) :
    MessageLineage state ∧ MessageFresh state := by
  induction history with
  | initial created => exact ⟨create_messageLineage created, MessageFresh.created created⟩
  | extend prior transition previous =>
    exact prior.step_lineage transition previous.1 previous.2

@[spec_entry, guide_entry] theorem Reachable.messageFresh (reached : Reachable turns effects state) :
    MessageFresh state :=
  reached.lineage.2

theorem Reachable.message_advance (projection : MessageProjection)
    (history : Reachable turns effects before) (transition : step before turn emitted after) :
    projection.Advance before after := by
  by_cases database : projection.key.database = before.scenario.owner.database
  · by_cases recipient : projection.key.recipient = before.scenario.recipient
    · obtain ⟨lineage, fresh⟩ := history.lineage
      exact history.active_advance projection transition database recipient lineage fresh
    · exact history.inactive_advance projection transition database (Ne.symm recipient)
  · exact history.foreign_advance projection transition database

theorem Reachable.projected (projection : MessageProjection) (history : Reachable turns effects state) :
    projection.Valid state := by
  induction history with
  | initial created => exact projection.initial created
  | extend prior transition ih =>
    exact (prior.message_advance projection transition).valid ih

theorem Reachable.projected_prefix (history : Reachable turns effects state)
    (key : RecipientKey) (final : State) :
    (MessageProjection.forHistory key final).Valid state :=
  history.projected (MessageProjection.forHistory key final)

theorem message_projection (history : Reachable turns effects state) (key : RecipientKey) :
    let projection := MessageProjection.forHistory key state
    Messaging.Reachable key.recipient.toNat (projection.events state)
      (projection.view state).rows (projection.view state).live :=
  messaging_projection (history.projected (MessageProjection.forHistory key state))

theorem message_attempt_count (history : Reachable turns effects state) (key : RecipientKey)
    (id : Int) (positive : 0 < id) :
    countAttempts (messageTarget key id) state.writes =
      Messaging.attempts id.toNat ((MessageProjection.forHistory key state).events state) :=
  messaging_attempt_count (history.projected (MessageProjection.forHistory key state))
    id positive

theorem message_attempt_bound (history : Reachable turns effects state) (key : RecipientKey)
    (id : Int) (positive : 0 < id) :
    countAttempts (messageTarget key id) state.writes ≤ 1 := by
  rw [message_attempt_count history key id positive]
  exact Messaging.at_most_one_attempt (message_projection history key) id.toNat

attribute [spec_entry] MessageProjection.forHistory Reachable.step_lineage Reachable.lineage Reachable.message_advance
  Reachable.projected Reachable.projected_prefix message_projection message_attempt_count message_attempt_bound

#print axioms message_projection
#print axioms message_attempt_count
#print axioms message_attempt_bound

end Runner

attribute [guide_entry] Runner.Reachable.lineage Runner.message_projection
  Runner.Reachable.step_lineage Runner.MessageProjection.forHistory Runner.Reachable.projected
  Runner.message_attempt_bound
