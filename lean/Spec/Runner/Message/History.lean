import Spec.Runner.Message.Inactive
import Spec.Runner.Message.ActiveStep
import Spec.Runner.Message.LineageFresh
import Spec.Runner.TimestampCoverage

namespace Runner

def MessageProjection.forHistory (key : RecipientKey) (turns : List Turn) (state : State) :
    MessageProjection :=
  let owners := state.messages.flatMap (fun entry => [entry.owner, entry.afterOwner])
  let wallTimes := turns.flatMap fun turn =>
    turn.wallStamp :: (turn.previewWallStamps.toList.flatMap fun stamps =>
      [stamps.reservation, stamps.attempt, stamps.completion])
  { key, creationTimestamps := recipientTimestamps key.recipient turns
    creationShift := 0
    ownerGenerations := owners ++ [state.scenario.owner]
    reservationTime := Queue.rank wallTimes 0
    completionTime := Queue.rank wallTimes 0 }

theorem Reachable.step_lineage (history : Reachable turns effects before)
    (transition : step before turn emitted after) (lineage : MessageLineage before)
    (fresh : MessageFresh before) : MessageLineage after ∧ MessageFresh after := by
  let projection := MessageProjection.forHistory before.recipientKey (turns ++ [turn]) after
  refine ⟨(history.active_supported projection transition rfl rfl lineage fresh ?_ ?_).2,
    step_messageFresh fresh transition⟩
  · exact history.recipient_covered_append before.scenario.recipient [turn]
  · intro row member matching
    exact recipientTimestamps_of_insert (List.mem_append_right turns (by simp)) member matching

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
    (history : Reachable turns effects before) (transition : step before turn emitted after)
    (domain : recipientTimestamps projection.key.recipient (turns ++ [turn]) ⊆ projection.creationTimestamps) :
    projection.Advance before after := by
  by_cases database : projection.key.database = before.scenario.owner.database
  · by_cases recipient : projection.key.recipient = before.scenario.recipient
    · obtain ⟨lineage, fresh⟩ := history.lineage
      apply history.active_advance projection transition database recipient lineage fresh
      · intro row member
        apply domain
        rw [recipient]
        simp only [recipientTimestamps, List.flatMap_append, List.mem_append]
        exact Or.inl (history.recipient_covered _ row member)
      · intro row member addressed
        apply domain
        rw [recipient]
        simp only [recipientTimestamps, List.flatMap_append, List.flatMap_singleton, List.mem_append]
        exact Or.inr (List.mem_map_of_mem (List.mem_filter.mpr ⟨member, by simp [addressed]⟩))
    · exact history.inactive_advance projection transition database (Ne.symm recipient)
  · exact history.foreign_advance projection transition database

theorem Reachable.projected (projection : MessageProjection) (history : Reachable turns effects state)
    (domain : recipientTimestamps projection.key.recipient turns ⊆ projection.creationTimestamps) :
    projection.Valid state := by
  induction history with
  | initial created => exact projection.initial created
  | extend prior transition ih =>
    apply (prior.message_advance projection transition domain).valid
    apply ih
    intro stamp present
    apply domain
    simp only [recipientTimestamps, List.flatMap_append]
    exact List.mem_append_left _ present

theorem Reachable.projected_prefix (history : Reachable turns effects state)
    (key : RecipientKey) (suffix : List Turn) (final : State) :
    (MessageProjection.forHistory key (turns ++ suffix) final).Valid state := by
  apply history.projected
  intro stamp present
  simp only [MessageProjection.forHistory, recipientTimestamps, List.flatMap_append]
  exact List.mem_append_left _ present

theorem message_projection (history : Reachable turns effects state) (key : RecipientKey) :
    let projection := MessageProjection.forHistory key turns state
    Messaging.Reachable key.recipient.toNat (projection.events state)
      (projection.view state).rows (projection.view state).live :=
  messaging_projection (history.projected (MessageProjection.forHistory key turns state) (fun _ h => h))

theorem message_attempt_count (history : Reachable turns effects state) (key : RecipientKey)
    (id : Int) (positive : 0 < id) (part : Nat) :
    countAttempts (messageTarget key id part) state.writes =
      Messaging.attempts id.toNat part ((MessageProjection.forHistory key turns state).events state) :=
  messaging_attempt_count (history.projected (MessageProjection.forHistory key turns state) (fun _ h => h))
    id positive part

theorem message_attempt_bound (history : Reachable turns effects state) (key : RecipientKey)
    (id : Int) (positive : 0 < id) (part : Nat) :
    countAttempts (messageTarget key id part) state.writes ≤ 1 := by
  rw [message_attempt_count history key id positive part]
  exact Messaging.at_most_one_attempt (message_projection history key) id.toNat part

attribute [spec_entry] MessageProjection.forHistory Reachable.step_lineage Reachable.lineage Reachable.message_advance
  Reachable.projected Reachable.projected_prefix message_projection message_attempt_count message_attempt_bound

#print axioms message_projection
#print axioms message_attempt_count
#print axioms message_attempt_bound

end Runner

attribute [guide_entry] Runner.Reachable.lineage Runner.message_projection
  Runner.Reachable.step_lineage Runner.MessageProjection.forHistory Runner.Reachable.projected
  Runner.message_attempt_bound
