#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Actor;
    use crate::broker::runtime::test_support::Fixture;
    use serde_json::json;

    fn fixture() -> (Fixture, Actor) {
        let mut fixture = Fixture::new();
        fixture.activate();
        let actor = Actor {
            fleet_id: fixture.fleet,
            member_id: fixture.member,
            director_id: fixture.director,
            run_id: Some(fixture.run.run_id),
            generation: 1,
            operator: false,
        };
        (fixture, actor)
    }

    #[test]
    fn reconciliation_coalesces_committed_events_when_frontend_is_ready() {
        let (mut fixture, actor) = fixture();
        let active = set_goal(&fixture.conn, &actor, 0, true).unwrap();
        assert!(
            reconcile_wake(&fixture.conn, &actor, active, true)
                .unwrap()
                .is_none()
        );
        let tx = fixture.conn.transaction().unwrap();
        publish_wake(&tx, actor.fleet_id, actor.member_id, "rolled-back").unwrap();
        tx.rollback().unwrap();
        let first = publish_wake(&fixture.conn, actor.fleet_id, actor.member_id, "assigned")
            .unwrap();
        let second = publish_wake(&fixture.conn, actor.fleet_id, actor.member_id, "input-ready")
            .unwrap();

        let reopened = fixture.reopen();
        assert!(
            reconcile_wake(&reopened, &actor, active, false)
                .unwrap()
                .is_none()
        );
        let wake = reconcile_wake(&reopened, &actor, active, true)
            .unwrap()
            .unwrap();
        assert_eq!(wake.sequences, [first, second]);
        assert!(submit_wake(&reopened, &actor, wake.wake_id, active).unwrap());
        assert!(
            reconcile_wake(&reopened, &actor, active, true)
                .unwrap()
                .is_none()
        );
        ack_wake(&reopened, &actor, wake.wake_id, active).unwrap();
        assert!(
            reconcile_wake(&fixture.reopen(), &actor, active, true)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn paused_goal_refuses_queued_submission_and_resume_rechecks_pending_events() {
        let (fixture, actor) = fixture();
        let active = set_goal(&fixture.conn, &actor, 0, true).unwrap();
        let sequence =
            publish_wake(&fixture.conn, actor.fleet_id, actor.member_id, "assigned").unwrap();
        let original = reconcile_wake(&fixture.conn, &actor, active, true)
            .unwrap()
            .unwrap();
        let paused = set_goal(&fixture.conn, &actor, active, false).unwrap();
        assert!(paused > active);

        let reopened = fixture.reopen();
        assert!(!submit_wake(&reopened, &actor, original.wake_id, active).unwrap());
        assert!(
            reconcile_wake(&reopened, &actor, paused, true)
                .unwrap()
                .is_none()
        );
        let resumed = set_goal(&reopened, &actor, paused, true).unwrap();
        assert!(resumed > paused);
        let wake = reconcile_wake(&reopened, &actor, resumed, true)
            .unwrap()
            .unwrap();
        assert_eq!(wake.sequences, [sequence]);
        assert!(submit_wake(&reopened, &actor, wake.wake_id, resumed).unwrap());
    }

    #[test]
    fn stall_deadline_moves_only_on_verified_progress_and_fires_once_per_episode() {
        let (fixture, actor) = fixture();
        let stages = [
            ("assigned", 0, false),
            ("timer", 119_999, false),
            ("redraw", 119_999, false),
            ("timer", 120_000, true),
            ("timer", 180_000, false),
            ("verified_progress", 180_000, false),
            ("timer", 299_999, false),
            ("timer", 300_000, true),
            ("completed", 300_001, false),
            ("timer", 450_001, false),
        ];
        for (observation, now_ms, emits) in stages {
            let wake = observe_stall(
                &fixture.reopen(),
                &actor,
                "assignment-1",
                now_ms,
                observation,
            )
            .unwrap();
            assert_eq!(wake.is_some(), emits, "{observation} at {now_ms} ms");
        }
    }

    #[test]
    fn bound_command_outcome_survives_retry_with_one_notification() {
        let (fixture, actor) = fixture();
        let conn = &fixture.conn;
        let active = set_goal(conn, &actor, 0, true).unwrap();
        bind_command(conn, &actor, "execution-1", "receipt-1", 42, "child-start").unwrap();
        let outcome = json!({"exit_code": 7, "stdout": "結果\n", "stderr": "failure\n"});
        assert!(
            record_command(conn, &actor, "execution-1", 42, "reused-pid", &outcome).is_err()
        );
        assert!(reconcile_wake(conn, &actor, active, true).unwrap().is_none());

        let result =
            record_command(conn, &actor, "execution-1", 42, "child-start", &outcome).unwrap();
        let reopened = fixture.reopen();
        assert_eq!(
            record_command(&reopened, &actor, "execution-1", 42, "child-start", &outcome)
                .unwrap(),
            result
        );
        assert_eq!(result["receipt"], "receipt-1");
        assert_eq!(result["outcome"], outcome);
        let wake = reconcile_wake(&reopened, &actor, active, true)
            .unwrap()
            .unwrap();
        assert_eq!(wake.sequences, [result["sequence"].as_i64().unwrap()]);
    }
}
