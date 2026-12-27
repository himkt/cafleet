import Spec.Runner.FrameEnd
import Spec.Runner.Message.Journal
import Spec.Runner.Message.Targets
import Spec.Runner.MessagingProjection

namespace Runner

theorem Reachable.message_owners_local (history : Reachable turns effects state) :
    ∀ entry ∈ state.messages, entry.owner.database = state.scenario.owner.database := by
  intro entry member
  exact congrArg RecipientKey.database (history.message_keys_local entry member)

theorem Reachable.foreign_advance (projection : MessageProjection)
    (history : Reachable turns effects before) (transition : step before turn emitted after)
    (otherDatabase : projection.key.database ≠ before.scenario.owner.database) :
    projection.Advance before after := by
  have next := Reachable.extend history transition
  have same : after.scenario.owner.database = before.scenario.owner.database :=
    congrArg RecipientKey.database (step_recipientKey transition)
  have different : projection.key.database ≠ after.scenario.owner.database := by
    rwa [same]
  obtain ⟨entries, records, appended, written⟩ :=
    (Frame.evaluate_factor (Frame.reachableNonordinary history) transition).1
  apply MessageProjection.Advance.foreign otherDatabase different entries appended _ records written
  · intro record member notificationDestination target
    have recorded : record ∈ after.writes := by
      rw [written]
      exact List.mem_append_right _ member
    rw [next.message_writes_local record recorded notificationDestination target]
    exact Ne.symm different
  · intro entry member
    have recorded : entry ∈ after.messages := by
      rw [appended]
      exact List.mem_append_right _ member
    rw [next.message_owners_local entry recorded]
    exact Ne.symm different

attribute [spec_entry] Reachable.message_owners_local Reachable.foreign_advance

#print axioms Reachable.foreign_advance

end Runner

attribute [guide_entry] Runner.Reachable.foreign_advance
