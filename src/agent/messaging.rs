#[cfg(test)]
mod tests {
    use rusqlite::{Connection, TransactionBehavior};
    use serde_json::{Value, json};

    use super::{handle, preauthorize, reserve_claim, settle_claim};
    use crate::agent::{Actor, execute};
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::register;
    use crate::broker::messaging::{get_message, oldest_queued_message, send_message};
    use crate::broker::runtime::test_support::Fixture;
    use crate::error::CafleetError;

    const EXACT_TEXT: &str = "  日本語\nline two\t\n";

    fn member(fixture: &Fixture) -> Actor {
        Actor {
            fleet_id: fixture.fleet,
            member_id: fixture.member,
            director_id: fixture.director,
            run_id: Some(fixture.run.run_id),
            generation: 1,
            operator: false,
        }
    }

    fn director(fixture: &Fixture) -> Actor {
        Actor {
            member_id: fixture.director,
            run_id: None,
            ..member(fixture)
        }
    }

    fn transaction<T>(
        conn: &mut Connection,
        action: impl FnOnce(&Connection) -> Result<T, CafleetError>,
    ) -> Result<T, CafleetError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = action(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    fn invoke(
        conn: &mut Connection,
        actor: &Actor,
        operation: &str,
        request_id: &str,
        params: Value,
    ) -> Result<Value, CafleetError> {
        transaction(conn, |conn| {
            handle(conn, actor, operation, &params, request_id)
        })
    }

    fn request(actor: &Actor, request_id: &str, params: Value) -> Value {
        json!({"version": 1, "request_id": request_id, "fleet_id": actor.fleet_id, "params": params})
    }

    fn enable_messaging(fixture: &mut Fixture) {
        let actor = director(fixture);
        execute(
            &mut fixture.conn,
            &actor,
            "capability",
            &request(&actor, "enable-messaging", json!({
                "name": "messaging", "state": "enabled", "expected_generation": 0
            })),
        )
        .unwrap();
    }

    fn open_workflow(fixture: &mut Fixture) -> (i64, i64) {
        let actor = director(fixture);
        let path = fixture._dir.path().join("absent.md");
        let opened = transaction(&mut fixture.conn, |conn| {
            crate::agent::workflow::handle(
                conn,
                &actor,
                "workflow-open",
                &json!({
                    "kind": "create",
                    "entry_mode": "fresh",
                    "path": path,
                    "document_condition": "absent"
                }),
                "open-workflow",
            )
        })
        .unwrap();
        (id(&opened, "workflow_id"), id(&opened, "revision"))
    }

    fn id(result: &Value, field: &str) -> i64 {
        result[field]
            .as_i64()
            .unwrap_or_else(|| panic!("Expected integer {field} in {result}"))
    }

    #[test]
    fn ready_delivers_and_acknowledges_exact_authorized_head() {
        let mut fixture = Fixture::new();
        fixture.activate();
        enable_messaging(&mut fixture);
        let actor = member(&fixture);
        let (workflow_id, revision) = open_workflow(&mut fixture);
        transaction(&mut fixture.conn, |conn| {
            preauthorize(
                conn,
                actor.member_id,
                actor.run_id.unwrap(),
                workflow_id,
                revision,
                None,
                EXACT_TEXT,
            )
        })
        .unwrap();
        let assignment = oldest_queued_message(&fixture.conn, actor.member_id)
            .unwrap()
            .unwrap();

        let ready_request = request(&actor, "direct-ready", json!({"workflow_id": workflow_id}));
        let ready = execute(&mut fixture.conn, &actor, "ready", &ready_request).unwrap();
        assert_eq!(ready["delivery_mode"], "direct");
        assert_eq!(ready["assignment_message_id"], assignment.message_id);
        assert_eq!(ready["assignment_text"], EXACT_TEXT);
        let ready_message = get_message(&fixture.conn, id(&ready, "message_id")).unwrap();
        assert_eq!(ready_message.from_member_id, actor.member_id);
        assert_eq!(ready_message.to_member_id, actor.director_id);
        assert_eq!(ready_message.text, "ready");
        let mut reopened = Connection::open(fixture.conn.path().unwrap()).unwrap();
        assert_eq!(execute(&mut reopened, &actor, "ready", &ready_request).unwrap(), ready);

        invoke(
            &mut reopened,
            &actor,
            "assignment-ack",
            "assignment-ack",
            json!({
                "ready_request_id": "direct-ready",
                "assignment_delivery_receipt_id": id(&ready, "assignment_delivery_receipt_id")
            }),
        )
        .unwrap();
        assert!(oldest_queued_message(&reopened, actor.member_id).unwrap().is_none());
        assert_eq!(get_message(&reopened, assignment.message_id).unwrap(), assignment);
    }

    #[test]
    fn ready_keeps_an_assignment_behind_an_earlier_head() {
        let mut fixture = Fixture::new();
        fixture.activate();
        let actor = member(&fixture);
        let (workflow_id, revision) = open_workflow(&mut fixture);
        let head = send_message(&mut fixture.conn, actor.director_id, actor.member_id, "earlier")
            .unwrap();
        transaction(&mut fixture.conn, |conn| {
            preauthorize(
                conn, actor.member_id, actor.run_id.unwrap(), workflow_id, revision, None, EXACT_TEXT,
            )
        })
        .unwrap();

        let ready = invoke(
            &mut fixture.conn, &actor, "ready", "generic-ready", json!({"workflow_id": workflow_id}),
        )
        .unwrap();
        assert_eq!(ready["delivery_mode"], "generic");
        assert!(ready.get("assignment_message_id").is_none());
        assert_eq!(oldest_queued_message(&fixture.conn, actor.member_id).unwrap(), Some(head));
    }

    #[test]
    fn inbox_pages_preserve_order_fidelity_and_reader_scope() {
        let mut fixture = Fixture::new();
        let actor = member(&fixture);
        let director = director(&fixture);
        let peer = register(&mut fixture.conn, actor.fleet_id, "peer", Some("%3"));
        let foreign = send_message(&mut fixture.conn, actor.director_id, peer, "for peer").unwrap();
        let messages: Vec<_> = (0..33)
            .map(|_| send_message(&mut fixture.conn, actor.director_id, actor.member_id, EXACT_TEXT).unwrap())
            .collect();

        let first = invoke(&mut fixture.conn, &actor, "inbox", "inbox-first", json!({})).unwrap();
        let cursor = first["cursor"].as_str().expect("first-page continuation");
        let items = first["items"].as_array().unwrap();
        assert!(!items.is_empty() && items.len() <= 32);
        for (item, expected) in items.iter().zip(&messages) {
            assert_eq!(item["message_id"], expected.message_id);
            if let Some(text) = item.get("text") {
                assert_eq!(text, EXACT_TEXT);
            }
            assert_eq!(item["from_member_id"], actor.director_id);
            assert_eq!(item["to_member_id"], actor.member_id);
        }
        let next = invoke(
            &mut fixture.conn, &actor, "inbox", "inbox-next", json!({"cursor": cursor}),
        )
        .unwrap();
        assert_eq!(next["items"][0]["message_id"], messages[items.len()].message_id);
        assert_eq!(items[0]["text"], EXACT_TEXT);
        let error = invoke(
            &mut fixture.conn, &director, "inbox", "wrong-reader", json!({"cursor": cursor}),
        ).unwrap_err();
        assert!(error.message().starts_with("stale_cursor"), "{error}");
        assert_eq!(oldest_queued_message(&fixture.conn, actor.member_id).unwrap(), messages.first().cloned());
        assert_eq!(oldest_queued_message(&fixture.conn, peer).unwrap(), Some(foreign));
    }

    #[test]
    fn reply_replays_the_same_queued_message_after_reopen() {
        let mut fixture = Fixture::new();
        fixture.activate();
        enable_messaging(&mut fixture);
        let actor = member(&fixture);
        let original = send_message(&mut fixture.conn, actor.director_id, actor.member_id, "question").unwrap();
        let request = request(&actor, "reply-key", json!({
            "inbound_message_id": original.message_id, "text": EXACT_TEXT
        }));
        let first = execute(&mut fixture.conn, &actor, "reply", &request).unwrap();
        let mut reopened = Connection::open(fixture.conn.path().unwrap()).unwrap();
        assert_eq!(execute(&mut reopened, &actor, "reply", &request).unwrap(), first);
        let reply = get_message(&reopened, id(&first, "message_id")).unwrap();
        assert_eq!(reply.from_member_id, actor.member_id);
        assert_eq!(reply.to_member_id, actor.director_id);
        assert_eq!(reply.text, EXACT_TEXT);
        assert_eq!(oldest_queued_message(&reopened, actor.director_id).unwrap(), Some(reply));
        let count: i64 = reopened.query_row(
            "SELECT count(*) FROM messages WHERE from_member_id=?1 AND to_member_id=?2",
            [actor.member_id, actor.director_id],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn reply_rejects_a_message_for_another_recipient_or_fleet() {
        let mut fixture = Fixture::new();
        let actor = member(&fixture);
        let peer = register(&mut fixture.conn, actor.fleet_id, "peer", Some("%3"));
        let other_recipient =
            send_message(&mut fixture.conn, actor.director_id, peer, "for peer").unwrap();
        let (_, foreign_director) = create_fleet_fixture(&mut fixture.conn, "another-fleet");
        let other_fleet =
            send_message(&mut fixture.conn, foreign_director, foreign_director, "foreign").unwrap();
        for (case, message) in [("wrong-recipient", other_recipient), ("wrong-fleet", other_fleet)] {
            assert!(
                invoke(
                    &mut fixture.conn, &actor, "reply", case,
                    json!({"inbound_message_id": message.message_id, "text": EXACT_TEXT}),
                )
                .is_err(),
                "{case}"
            );
        }
        let outgoing_count: i64 = fixture.conn.query_row(
            "SELECT count(*) FROM messages WHERE from_member_id=?1",
            [actor.member_id],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(outgoing_count, 0);
    }

    #[test]
    fn claim_replays_after_reopen_and_releases_only_the_untouched_suffix() {
        let mut fixture = Fixture::new();
        fixture.activate();
        let actor = member(&fixture);
        let first = send_message(&mut fixture.conn, actor.director_id, actor.member_id, "first").unwrap();
        let second = send_message(&mut fixture.conn, actor.director_id, actor.member_id, "second").unwrap();
        let ids = [first.message_id, second.message_id];
        let claim = transaction(&mut fixture.conn, |conn| {
            reserve_claim(conn, &actor, &ids, "batch")
        })
        .unwrap();
        let mut reopened = Connection::open(fixture.conn.path().unwrap()).unwrap();
        assert_eq!(
            transaction(&mut reopened, |conn| reserve_claim(conn, &actor, &ids, "batch")).unwrap(),
            claim,
        );
        assert!(transaction(&mut reopened, |conn| {
            reserve_claim(conn, &actor, &ids[..1], "overlap")
        }).is_err());
        transaction(&mut reopened, |conn| {
            settle_claim(conn, &actor, claim, &[(ids[0], "delivered"), (ids[1], "released")])
        })
        .unwrap();

        let shown = invoke(
            &mut reopened, &actor, "claim-show", "claim-state", json!({"claim_id": claim}),
        ).unwrap();
        let items = shown["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["message_id"], ids[0]);
        assert_eq!(items[0]["disposition"], "delivered");
        assert_eq!(items[1]["message_id"], ids[1]);
        assert_eq!(items[1]["disposition"], "released");
        assert_eq!(get_message(&reopened, ids[0]).unwrap(), first);
        assert_eq!(oldest_queued_message(&reopened, actor.member_id).unwrap(), Some(second));
    }
}
