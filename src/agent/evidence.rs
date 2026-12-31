#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::{placement, register_member};
    use crate::db::test_support::initialized_file_conn;
    use rusqlite::Connection;
    use serde_json::json;
    use tempfile::tempdir;

    fn director(conn: &mut Connection, name: &str) -> Actor {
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

    #[test]
    fn utf8_reads_preserve_text_and_page_on_byte_boundaries() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "producer");
        let text = "Aé界🙂\n ";
        let result = handle(
            &conn,
            &actor,
            "evidence-publish",
            &json!({"kind": "report", "scope": "director", "text": text}),
            "publish",
        )
        .unwrap();
        let id = result["evidence_id"].as_str().unwrap();
        assert_eq!(result["length"], text.len());
        let cases = [
            ("exact original", json!({"evidence_id": id}), text, 0),
            (
                "page before a split code point",
                json!({"evidence_id": id, "offset": 1, "length": 4, "format": "utf8"}),
                "é",
                1,
            ),
        ];
        for (name, params, expected, offset) in cases {
            let page = handle(&conn, &actor, "evidence-read", &params, "read").unwrap();
            assert_eq!(page["text"], expected, "{name}");
            assert_eq!(page["offset"], offset, "{name}");
            assert_eq!(page["length"], expected.len(), "{name}");
        }

        let error = handle(
            &conn,
            &actor,
            "evidence-read",
            &json!({"evidence_id": id, "offset": 2}),
            "split-offset",
        )
        .unwrap_err();
        assert!(error.message().starts_with("invalid_request"), "{error}");
    }

    #[test]
    fn private_evidence_is_readable_by_its_producer_and_director() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let owner = director(&mut conn, "owner");
        let foreign = director(&mut conn, "other fleet");
        let member = register_member(
            &mut conn,
            owner.fleet_id,
            "producer",
            &placement(Some("%1")),
        )
        .unwrap();
        let peer = register_member(
            &mut conn,
            owner.fleet_id,
            "unassigned",
            &placement(Some("%2")),
        )
        .unwrap();
        let producer = Actor {
            member_id: member.member_id,
            ..owner.clone()
        };
        let unassigned = Actor {
            member_id: peer.member_id,
            ..owner.clone()
        };
        let bytes = b"Private report";
        let id = publish(&conn, &producer, "report", "director", bytes).unwrap();
        for (name, reader) in [("producer", &producer), ("director", &owner)] {
            assert_eq!(read(&conn, reader, &id).unwrap(), bytes, "{name}");
        }
        for (name, reader) in [("unassigned", &unassigned), ("cross-fleet", &foreign)] {
            let error = read(&conn, reader, &id).unwrap_err();
            assert!(error.message().starts_with("forbidden"), "{name}: {error}");
        }
    }

    #[test]
    fn partial_reads_fail_when_bytes_outside_the_requested_range_are_corrupt() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "producer");
        let id = publish(&conn, &actor, "report", "director", b"original").unwrap();
        std::fs::write(path(&conn, &actor, &id).unwrap(), b"originam").unwrap();
        let error = handle(
            &conn,
            &actor,
            "evidence-read",
            &json!({"evidence_id": id, "offset": 0, "length": 1}),
            "read-corrupt",
        )
        .unwrap_err();
        assert!(error.message().starts_with("integrity_error"), "{error}");
    }

    #[test]
    fn native_director_cannot_export_without_operator_authority() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "producer");
        let id = publish(&conn, &actor, "report", "director", b"private").unwrap();
        let destination = dir.path().join("export");
        let error = handle(
            &conn,
            &actor,
            "evidence-export",
            &json!({
                "evidence_ids": [id],
                "destination": destination,
                "operator_authorization": "unverified approval"
            }),
            "export",
        )
        .unwrap_err();
        assert!(error.message().starts_with("forbidden"), "{error}");
        assert!(!destination.exists());
    }
}
