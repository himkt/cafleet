#[cfg(test)]
mod tests {
    use super::Slot;
    use crate::agent::Actor;

    const PROMPT: &str = "[cafleet #51 from #2] resume your work if something was running | fetch";
    const SESSION: &str = "native-session";
    const TURN: &str = "native-turn";

    fn actor() -> Actor {
        Actor {
            fleet_id: 1,
            member_id: 3,
            director_id: 2,
            run_id: Some(4),
            generation: 5,
            operator: false,
        }
    }

    #[test]
    fn a_slot_grants_a_message_once_after_arming() {
        let actor = actor();
        let mut slot = Slot::default();
        assert_eq!(slot.take(&actor, PROMPT, SESSION, "unarmed-turn"), None);

        slot.arm(actor.clone(), 51, PROMPT.to_owned());
        assert_eq!(slot.take(&actor, PROMPT, SESSION, TURN), Some(51));
        assert_eq!(slot.take(&actor, PROMPT, SESSION, "later-turn"), None);
    }

    #[test]
    fn cancellation_revokes_the_armed_message() {
        let actor = actor();
        let mut slot = Slot::default();
        slot.arm(actor.clone(), 51, PROMPT.to_owned());
        slot.cancel();
        assert_eq!(slot.take(&actor, PROMPT, SESSION, TURN), None);
    }

    #[test]
    fn a_prompt_or_actor_mismatch_invalidates_the_armed_message() {
        let owner = actor();
        let stale = Actor {
            generation: owner.generation - 1,
            ..owner.clone()
        };
        let other_run = Actor {
            run_id: Some(6),
            ..owner.clone()
        };
        let edited = format!("{PROMPT} ");
        for (name, claimant, prompt) in [
            ("edited prompt", &owner, edited.as_str()),
            ("stale owner generation", &stale, PROMPT),
            ("different run", &other_run, PROMPT),
        ] {
            let mut slot = Slot::default();
            slot.arm(owner.clone(), 51, PROMPT.to_owned());
            assert_eq!(slot.take(claimant, prompt, SESSION, TURN), None, "{name}");
            assert_eq!(
                slot.take(&owner, PROMPT, SESSION, "later-turn"),
                None,
                "{name} must invalidate the armed message"
            );
        }
    }

    #[test]
    fn a_consumed_turn_cannot_take_a_newly_armed_message() {
        let actor = actor();
        let mut slot = Slot::default();
        slot.arm(actor.clone(), 51, PROMPT.to_owned());
        assert_eq!(slot.take(&actor, PROMPT, SESSION, TURN), Some(51));

        let next = PROMPT.replace("#51", "#52");
        slot.arm(actor.clone(), 52, next.clone());
        assert_eq!(slot.take(&actor, &next, SESSION, TURN), None);

        slot.arm(actor.clone(), 52, next.clone());
        assert_eq!(slot.take(&actor, &next, SESSION, "later-turn"), Some(52));
    }
}
