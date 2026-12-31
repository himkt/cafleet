#[cfg(test)]
mod tests {
    use super::{handle, prepare_projection, recover_projection};
    use crate::agent::Actor;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::{placement, register_member};
    use crate::db::test_support::initialized_file_conn;
    use crate::digest::sha256_hex;
    use rusqlite::{Connection, Transaction, TransactionBehavior};
    use serde_json::{Value, json};
    use std::fs;
    use std::path::PathBuf;

    const APPROVED: &[u8] = b"# Example\n\n**Status**: Approved\n\n**Progress**: 0/1 tasks complete\n\n## Implementation\n\n### Step 1: Record the revision\n\n- [ ] Record the revision. <!-- completed: -->\n";
    const REVIEW_BASE: &str = "0123456789abcdef0123456789abcdef01234567";

    struct Fixture {
        dir: tempfile::TempDir,
        path: PathBuf,
        actor: Actor,
        tester_id: i64,
        workflow_id: i64,
    }

    impl Fixture {
        fn create() -> (Self, Connection) {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            let (fleet_id, director_id) = create_fleet_fixture(&mut conn, "workflow");
            let tester_id = register_member(&mut conn, fleet_id, "tester", &placement(Some("%1")))
                .unwrap()
                .member_id;
            let actor = Actor {
                fleet_id,
                member_id: director_id,
                director_id,
                run_id: None,
                generation: 1,
                operator: false,
            };
            let path = dir.path().join("design-doc.md");
            fs::write(&path, APPROVED).unwrap();
            let tx = immediate(&mut conn);
            let opened = handle(
                &tx,
                &actor,
                "workflow-open",
                &json!({
                    "kind": "execute",
                    "entry_mode": "execute",
                    "path": path,
                    "document_condition": {"digest": sha256_hex(APPROVED)},
                    "review_base": REVIEW_BASE,
                }),
                "open",
            )
            .unwrap();
            tx.commit().unwrap();
            let workflow_id = opened["workflow_id"].as_i64().unwrap();
            (
                Self {
                    dir,
                    path,
                    actor,
                    tester_id,
                    workflow_id,
                },
                conn,
            )
        }

        fn view(&self, conn: &Connection) -> Value {
            handle(
                conn,
                &self.actor,
                "workflow-view",
                &json!({"workflow_id": self.workflow_id}),
                "view",
            )
            .unwrap()
        }

        fn assignment(&self, view: &Value) -> Value {
            let tasks = view["tasks"].as_array().unwrap();
            assert_eq!(tasks.len(), 1);
            json!({
                "action": "assign-task",
                "workflow_id": self.workflow_id,
                "target_id": tasks[0]["task_id"].as_i64().unwrap(),
                "expected_workflow_revision": view["revision"].as_i64().unwrap(),
                "expected_task_revision": tasks[0]["revision"].as_i64().unwrap(),
                "payload": {"member_id": self.tester_id, "role": "tester"},
            })
        }

        fn outbox(&self, conn: &Connection) -> Vec<i64> {
            conn.prepare("SELECT sequence FROM agent_outbox WHERE workflow_id = ?1 ORDER BY sequence")
                .unwrap()
                .query_map([self.workflow_id], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }
    }

    fn immediate(conn: &mut Connection) -> Transaction<'_> {
        conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap()
    }

    #[test]
    fn mismatched_workflow_or_task_revision_preserves_assignment_and_outbox() {
        let (fixture, mut conn) = Fixture::create();
        let initial_view = fixture.view(&conn);
        let initial_outbox = fixture.outbox(&conn);
        let params = fixture.assignment(&initial_view);
        for key in ["expected_workflow_revision", "expected_task_revision"] {
            let mut mismatched = params.clone();
            mismatched[key] = json!(params[key].as_i64().unwrap() + 1);
            let tx = immediate(&mut conn);
            let error = handle(&tx, &fixture.actor, "workflow-transition", &mismatched, key)
                .unwrap_err();
            assert!(error.message().contains("conflict"), "{key}: {error}");
            tx.rollback().unwrap();
            assert_eq!(fixture.view(&conn), initial_view, "{key}");
            assert_eq!(fixture.outbox(&conn), initial_outbox, "{key}");
        }

        let tx = immediate(&mut conn);
        let assigned = handle(&tx, &fixture.actor, "workflow-transition", &params, "assign").unwrap();
        tx.commit().unwrap();

        let current = fixture.view(&conn);
        let current_params = fixture.assignment(&current);
        let outbox = fixture.outbox(&conn);
        let sequence = assigned["outbox_sequence"].as_i64().unwrap();
        assert_eq!(outbox, [initial_outbox, vec![sequence]].concat());
        assert_eq!(current["revision"], assigned["revision"]);
        assert_eq!(
            current["revision"].as_i64().unwrap(),
            initial_view["revision"].as_i64().unwrap() + 1
        );
        assert_eq!(
            current_params["expected_task_revision"].as_i64().unwrap(),
            params["expected_task_revision"].as_i64().unwrap() + 1
        );
        assert_eq!(current_params["target_id"], params["target_id"]);
    }

    #[test]
    fn workflow_transition_and_wake_commit_together() {
        let (fixture, mut conn) = Fixture::create();
        let initial_view = fixture.view(&conn);
        let initial_outbox = fixture.outbox(&conn);
        let params = fixture.assignment(&initial_view);
        let tx = immediate(&mut conn);
        let assigned = handle(&tx, &fixture.actor, "workflow-transition", &params, "assign").unwrap();
        let sequence = assigned["outbox_sequence"].as_i64().unwrap();
        assert!(fixture.outbox(&tx).contains(&sequence));
        tx.rollback().unwrap();

        assert_eq!(fixture.view(&conn), initial_view);
        assert_eq!(fixture.outbox(&conn), initial_outbox);
    }

    #[test]
    fn projection_recovers_from_both_crash_windows_and_preserves_external_edits() {
        const NEW: &[u8] = b"# Example\n\n**Status**: Approved\n\n**Progress**: 1/1 tasks complete\n";
        const EXTERNAL: &[u8] = b"# Edited outside CAFleet\n";
        let cases = [
            ("before replacement", None, false, NEW),
            ("after replacement", Some(NEW), false, NEW),
            ("external edit", Some(EXTERNAL), true, EXTERNAL),
        ];
        for (name, replacement, conflict, expected) in cases {
            let (fixture, mut conn) = Fixture::create();
            let old = fs::read(&fixture.path).unwrap();
            let tx = immediate(&mut conn);
            prepare_projection(&tx, fixture.workflow_id, &sha256_hex(&old), NEW)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            tx.commit().unwrap();
            assert_eq!(fs::read(&fixture.path).unwrap(), old, "{name}");
            drop(conn);

            if let Some(bytes) = replacement {
                fs::write(&fixture.path, bytes).unwrap();
            }
            let conn = initialized_file_conn(&fixture.dir);
            let result = recover_projection(&conn, fixture.workflow_id);
            if conflict {
                let error = result.unwrap_err();
                assert!(error.message().contains("conflict"), "{name}: {error}");
            } else {
                result.unwrap_or_else(|error| panic!("{name}: {error}"));
            }
            assert_eq!(fs::read(&fixture.path).unwrap(), expected, "{name}");
        }
    }
}
