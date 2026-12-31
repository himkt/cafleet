#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Actor;
    use crate::broker::members::test_support::{placement, register_member};
    use crate::broker::{get_message, send_message};
    use crate::db::test_support::initialized_file_conn;
    use crate::runtime::director_session::test_support::Launch;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn refused_handover_preserves_the_current_director_and_queued_delivery() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let session_id: String = conn
            .query_row(
                "SELECT session_id FROM director_sessions WHERE fleet_id=?1",
                [binding.fleet_id],
                |row| row.get(0),
            )
            .unwrap();
        let sender = register_member(&mut conn, binding.fleet_id, "worker", &placement(Some("%2")))
            .unwrap();
        let queued = send_message(
            &mut conn,
            sender.member_id,
            binding.director_id,
            "still queued",
        )
        .unwrap();

        for (case, operator, expected_generation, successor, code) in [
            ("unverified operator", false, 1, "unknown-successor", "forbidden"),
            ("stale generation", true, 2, "unknown-successor", "conflict"),
            ("attached successor", true, 1, session_id.as_str(), "conflict"),
        ] {
            let actor = Actor {
                fleet_id: binding.fleet_id,
                member_id: binding.director_id,
                director_id: binding.director_id,
                run_id: None,
                generation: 1,
                operator,
            };
            let params = json!({
                "successor_session_id": successor,
                "expected_owner_generation": expected_generation,
                "operator_authorization": true
            });
            let error = handle(&conn, &actor, "handover", &params, case).unwrap_err();
            assert!(error.message().starts_with(code), "{case}: {error}");
            assert_eq!(
                launch.session.binding(&conn).unwrap(),
                Some(binding.clone()),
                "{case}"
            );
            assert_eq!(
                get_message(&conn, queued.message_id).unwrap(),
                queued,
                "{case}"
            );
        }
    }
}
