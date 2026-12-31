#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Actor;
    use crate::broker::runtime::test_support::Fixture;
    use crate::broker::send_message;
    use serde_json::{Value, json};

    fn director(fixture: &Fixture) -> Actor {
        Actor {
            fleet_id: fixture.fleet,
            member_id: fixture.director,
            director_id: fixture.director,
            run_id: None,
            generation: 1,
            operator: false,
        }
    }

    #[test]
    fn event_inspection_distinguishes_durable_associations_from_identical_message_text() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let event = fixture.open(&owner);
        let event_message = event.message_id.unwrap();
        let body = event.payload_json.to_string();
        let ordinary =
            send_message(&mut fixture.conn, fixture.member, fixture.director, &body).unwrap();
        let actor = director(&fixture);

        for (case, message_id, event_id) in [
            ("associated", event_message, json!(event.event_id)),
            ("ordinary", ordinary.message_id, Value::Null),
        ] {
            let data = handle(
                &fixture.conn,
                &actor,
                "event-inspect",
                &json!({"message_id": message_id}),
                case,
            )
            .unwrap();
            assert_eq!(data["message_id"], message_id, "{case}");
            assert_eq!(data.get("event_id"), Some(&event_id), "{case}");
            assert_eq!(data["actionable"], false, "{case}");
        }

        fixture
            .conn
            .execute(
                "UPDATE messages SET text=text || ' ' WHERE message_id=?1",
                [event_message],
            )
            .unwrap();
        let error = handle(
            &fixture.conn,
            &actor,
            "event-inspect",
            &json!({"message_id": event_message}),
            "tampered",
        )
        .unwrap_err();
        assert!(error.message().starts_with("integrity_error"), "{error}");
    }

    #[test]
    fn inspection_and_capture_enforce_the_authenticated_member_scope() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let event = fixture.open(&owner);
        let message_id = event.message_id.unwrap();
        let unrelated = fixture.second_owner();
        let unrelated = crate::broker::runtime::get_run(&fixture.conn, unrelated.run_id).unwrap();
        let actor = Actor {
            member_id: unrelated.member_id,
            run_id: Some(unrelated.run_id),
            ..director(&fixture)
        };
        for (operation, params) in [
            ("event-inspect", json!({"message_id": message_id})),
            ("capture", json!({"member_id": fixture.member})),
        ] {
            let error = handle(&fixture.conn, &actor, operation, &params, operation).unwrap_err();
            assert!(error.message().starts_with("forbidden"), "{operation}: {error}");
        }
    }

    #[test]
    fn capture_cursor_returns_exact_appends_and_resets_at_a_stream_change() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let actor = director(&fixture);
        let append = |stream_generation, sequence, rows, columns, bytes| {
            record_capture(
                &fixture.conn,
                &owner,
                CaptureObservation {
                    stream_generation,
                    sequence,
                    rows,
                    columns,
                    bytes,
                },
            )
            .unwrap();
        };
        let capture = |case, cursor: Option<&Value>| {
            let mut params = json!({"member_id": fixture.member});
            if let Some(cursor) = cursor {
                params["cursor"] = cursor.clone();
            }
            let result = handle(&fixture.conn, &actor, "capture", &params, case).unwrap();
            assert_eq!(result["run_id"], fixture.run.run_id, "{case}");
            result
        };
        let chunks = |result: &Value| -> Vec<Vec<u8>> {
            result["evidence_ids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| {
                    crate::agent::evidence::read(&fixture.conn, &actor, id.as_str().unwrap())
                        .unwrap()
                })
                .collect()
        };

        append(1, 1, 24, 80, b"first\x00");
        let baseline = capture("initial", None);
        assert_eq!(baseline["stream_generation"], 1);
        assert_eq!(baseline["geometry"], json!({"rows": 24, "columns": 80}));
        assert_eq!(chunks(&baseline), [b"first\x00".to_vec()]);

        append(1, 2, 30, 100, b"second\xff");
        append(1, 3, 30, 100, b"third\r\n");
        let delta = capture("append after resize", Some(&baseline["cursor"]));
        assert_eq!(delta["reset"], false);
        assert_eq!(delta["geometry"], json!({"rows": 30, "columns": 100}));
        assert_eq!(
            chunks(&delta),
            [b"second\xff".to_vec(), b"third\r\n".to_vec()]
        );

        append(2, 1, 30, 100, b"\x1b[2Jredrawn");
        let reset = capture("redraw", Some(&delta["cursor"]));
        assert_eq!(reset["stream_generation"], 2);
        assert_eq!(reset["reset"], true);
        assert_eq!(chunks(&reset), [b"\x1b[2Jredrawn".to_vec()]);
        assert_eq!(chunks(&baseline), [b"first\x00".to_vec()]);
    }
}
