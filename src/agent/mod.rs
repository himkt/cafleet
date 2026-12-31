#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::db::test_support::initialized_file_conn;
    use serde_json::{Value, json};
    use tempfile::tempdir;

    fn director(conn: &mut rusqlite::Connection, name: &str) -> Actor {
        let (fleet_id, director_id) = create_fleet_fixture(conn, name);
        Actor {
            fleet_id,
            member_id: director_id,
            director_id,
            run_id: None,
            generation: 1,
            operator: false,
        }
    }

    fn request(actor: &Actor, request_id: &str, params: Value) -> Value {
        json!({
            "version": 1,
            "request_id": request_id,
            "fleet_id": actor.fleet_id,
            "params": params
        })
    }

    fn report(actor: &Actor) -> Value {
        request(
            actor,
            "publish-report",
            json!({"kind": "report", "scope": "director", "text": "Original report"}),
        )
    }

    #[test]
    fn evidence_write_replays_its_original_result_and_rejects_a_changed_request() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "author");
        let report = report(&actor);
        let first = execute(&mut conn, &actor, "evidence-publish", &report).unwrap();
        let mut conn = initialized_file_conn(&dir);
        let reordered = request(
            &actor,
            "publish-report",
            json!({"text": "Original report", "scope": "director", "kind": "report"}),
        );
        assert_eq!(
            execute(&mut conn, &actor, "evidence-publish", &reordered).unwrap(),
            first
        );

        let mut changed = report.clone();
        changed["params"]["text"] = json!("Different report");
        let error = execute(&mut conn, &actor, "evidence-publish", &changed).unwrap_err();
        assert!(error.message().starts_with("conflict"), "{error}");

        let evidence_id = first["evidence_id"].as_str().unwrap();
        let read = request(&actor, "read-report", json!({"evidence_id": evidence_id}));
        let original = execute(&mut conn, &actor, "evidence-read", &read).unwrap();
        assert_eq!(original["text"], "Original report");
    }

    #[test]
    fn invalid_envelopes_leave_the_request_key_available_for_a_valid_write() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "author");
        let other = director(&mut conn, "other");
        let valid = report(&actor);
        let cases = [
            ("unknown version", "version", json!(2), "invalid_request"),
            ("unknown field", "extra", json!(true), "invalid_request"),
            ("non-object params", "params", json!([]), "invalid_request"),
            ("nonpositive fleet", "fleet_id", json!(0), "invalid_request"),
            ("foreign fleet", "fleet_id", json!(other.fleet_id), "forbidden"),
        ];
        for (name, field, value, code) in cases {
            let mut invalid = valid.clone();
            invalid[field] = value;
            let error = execute(&mut conn, &actor, "evidence-publish", &invalid).unwrap_err();
            assert!(error.message().starts_with(code), "{name}: {error}");
        }
        execute(&mut conn, &actor, "evidence-publish", &valid).unwrap();
    }

    #[test]
    fn capability_generation_fences_changes_and_allows_replay_of_the_winning_write() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "director");
        let enable = request(
            &actor,
            "enable-repo-query",
            json!({"name": "repo-query", "state": "enabled", "expected_generation": 0}),
        );
        let enabled = execute(&mut conn, &actor, "capability", &enable).unwrap();
        assert_eq!(enabled["generation"], 1);

        let stale = request(
            &actor,
            "disable-repo-query",
            json!({"name": "repo-query", "state": "disabled", "expected_generation": 0}),
        );
        let error = execute(&mut conn, &actor, "capability", &stale).unwrap_err();
        assert!(error.message().starts_with("conflict"), "{error}");

        let mut disable = stale;
        disable["params"]["expected_generation"] = json!(1);
        let disabled = execute(&mut conn, &actor, "capability", &disable).unwrap();
        assert_eq!(disabled["generation"], 2);
        assert_eq!(execute(&mut conn, &actor, "capability", &enable).unwrap(), enabled);
    }
}
