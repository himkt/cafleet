use crate::broker::MemberStatus;
use crate::broker::MessageRecord;
use crate::broker::MessageStatus;
use crate::error::CafleetError;
use crate::time::now_stamp;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;

pub(crate) const MESSAGE_COLUMNS: &str =
    "message_id, from_member_id, to_member_id, created_at, status_state, status_timestamp, text";

const POLLABLE: &str = "status_state IN ('queued', 'manual_only')";
const QUEUED_HEAD: &str = "SELECT message_id FROM messages WHERE to_member_id=?1 AND status_state='queued' ORDER BY created_at, message_id LIMIT 1";

pub(crate) fn map_message_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRecord> {
    Ok(MessageRecord {
        message_id: row.get(0)?,
        from_member_id: row.get(1)?,
        to_member_id: row.get(2)?,
        created_at: row.get(3)?,
        status: row.get(4)?,
        status_timestamp: row.get(5)?,
        text: row.get(6)?,
    })
}

pub(crate) fn get_message(
    conn: &Connection,
    message_id: i64,
) -> Result<MessageRecord, CafleetError> {
    conn.query_row(
        &format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE message_id=?1"),
        [message_id],
        map_message_row,
    )
    .optional()?
    .ok_or_else(|| CafleetError::App(format!("Message {message_id} not found")))
}

fn sender_fleet(conn: &Connection, from_member_id: i64) -> Result<i64, CafleetError> {
    crate::broker::members::active_member_fleet(conn, from_member_id)?.ok_or_else(|| {
        CafleetError::App(format!(
            "Sender member not found or not active: {from_member_id}"
        ))
    })
}

pub(crate) fn send_message(
    conn: &mut Connection,
    from_member_id: i64,
    to_member_id: i64,
    text: &str,
) -> Result<MessageRecord, CafleetError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let message = insert_message_validated(&tx, from_member_id, to_member_id, text)?;
    tx.commit()?;
    Ok(message)
}

pub(crate) fn insert_message_validated(
    conn: &Connection,
    from_member_id: i64,
    to_member_id: i64,
    text: &str,
) -> Result<MessageRecord, CafleetError> {
    let fleet_id = sender_fleet(conn, from_member_id)?;
    crate::broker::fleets::require_live_fleet(conn, fleet_id)?;
    let Some((recipient_fleet, MemberStatus::Active)) =
        crate::broker::members::member_fleet_status(conn, to_member_id)?
    else {
        return Err(CafleetError::App(format!(
            "Destination member not found: {to_member_id}"
        )));
    };
    if recipient_fleet != fleet_id {
        return Err(CafleetError::App(format!(
            "members {from_member_id} and {to_member_id} are not in the same fleet."
        )));
    }

    let now = now_stamp();
    let status = if to_member_id == from_member_id {
        MessageStatus::ManualOnly
    } else {
        MessageStatus::Queued
    };
    Ok(conn.query_row(
        &format!("INSERT INTO messages (from_member_id, to_member_id, created_at, status_state, status_timestamp, text)
         VALUES (?1, ?2, ?3, ?4, ?3, ?5) RETURNING {MESSAGE_COLUMNS}"),
        params![from_member_id, to_member_id, now, status.as_str(), text],
        map_message_row,
    )?)
}

pub(crate) fn oldest_queued_message(
    conn: &Connection,
    member_id: i64,
) -> Result<Option<MessageRecord>, CafleetError> {
    conn.query_row(
        &format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE message_id=({QUEUED_HEAD})"),
        [member_id],
        map_message_row,
    )
    .optional()
    .map_err(CafleetError::from)
}

pub(crate) fn queued_head_id(
    conn: &Connection,
    member_id: i64,
) -> Result<Option<i64>, CafleetError> {
    Ok(conn
        .query_row(QUEUED_HEAD, [member_id], |row| row.get(0))
        .optional()?)
}

pub(crate) fn record_message_write(
    tx: &rusqlite::Transaction<'_>,
    message_id: i64,
    status: MessageStatus,
    stamp: &str,
) -> Result<(), CafleetError> {
    assert!(matches!(
        status,
        MessageStatus::Sent | MessageStatus::ManualOnly
    ));
    let changed = tx.execute(
        "UPDATE messages SET status_state=?2, status_timestamp=?3 WHERE message_id=?1 AND status_state='queued'",
        params![message_id, status.as_str(), stamp],
    )?;
    if changed != 1 {
        return Err(CafleetError::App(
            "queued message changed during literal write".into(),
        ));
    }
    Ok(())
}

pub(crate) fn poll_messages(
    conn: &Connection,
    member_id: i64,
) -> Result<Vec<MessageRecord>, CafleetError> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if crate::broker::members::active_member_fleet(&tx, member_id)?.is_none() {
        return Err(CafleetError::App(format!("Member {member_id} not found")));
    }
    let pending_ids = tx
        .prepare(&format!(
            "SELECT message_id FROM messages \
             WHERE to_member_id=?1 AND {POLLABLE} \
             ORDER BY status_timestamp DESC, message_id DESC",
        ))?
        .query_map([member_id], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let consumed_at = now_stamp();
    let consumed = {
        let mut consume = tx.prepare(&format!(
            "UPDATE messages SET status_state='completed', status_timestamp=?1 \
             WHERE message_id=?2 AND {POLLABLE} RETURNING {MESSAGE_COLUMNS}"
        ))?;
        pending_ids
            .into_iter()
            .map(|message_id| consume.query_row(params![consumed_at, message_id], map_message_row))
            .collect::<Result<Vec<_>, _>>()?
    };
    tx.commit()?;
    Ok(consumed)
}

#[cfg(test)]
mod tests {
    use crate::broker;
    use crate::broker::MessageStatus;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::register;
    use crate::broker::messaging::*;
    use crate::db::test_support::initialized_file_conn;
    use crate::db::test_support::initialized_memory_conn;
    use std::sync::atomic::Ordering;
    use tempfile::TempDir;

    fn status_state(conn: &rusqlite::Connection, message_id: i64) -> String {
        conn.query_row(
            "SELECT status_state FROM messages WHERE message_id=?1",
            [message_id],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn second_connection(conn: &rusqlite::Connection) -> rusqlite::Connection {
        crate::db::connect(&format!("sqlite:///{}", conn.path().unwrap())).unwrap()
    }

    #[test]
    fn send_and_show_preserve_the_complete_body_and_queued_state() {
        let mut conn = initialized_memory_conn();
        let (fleet, director) = create_fleet_fixture(&mut conn, "messages");
        let worker = register(&mut conn, fleet, "worker", Some("%2"));
        let body = format!("Unicode 世界\n{}\n\"quoted\" \u{1b}", "界".repeat(4096));
        let message = send_message(&mut conn, director, worker, &body).unwrap();
        assert_eq!(message.text, body);
        assert_eq!(
            (message.from_member_id, message.to_member_id),
            (director, worker)
        );
        assert_eq!(message.status, MessageStatus::Queued);
        assert_eq!(message.created_at, message.status_timestamp);
        assert_eq!(get_message(&conn, message.message_id).unwrap(), message);
        assert_eq!(oldest_queued_message(&conn, worker).unwrap(), Some(message));
        assert!(get_message(&conn, 999).is_err());
    }

    #[test]
    fn message_ids_from_interleaved_inserts_increase_in_commit_order() {
        use std::sync::Arc;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicU64;

        let dir = TempDir::new().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let (fleet, director) = create_fleet_fixture(&mut conn, "commit-order");
        let worker = register(&mut conn, fleet, "worker", Some("%2"));
        let commits = Arc::new(AtomicU64::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let senders = (0..4)
            .map(|sender| {
                let mut writer = second_connection(&conn);
                let commits = Arc::clone(&commits);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let committed = Arc::new(Mutex::new(None));
                    let hook = Arc::clone(&committed);
                    writer
                        .commit_hook(Some(move || {
                            *hook.lock().unwrap() = Some(commits.fetch_add(1, Ordering::SeqCst));
                            false
                        }))
                        .unwrap();
                    barrier.wait();
                    (0..25)
                        .map(|index| {
                            let id = send_message(
                                &mut writer,
                                director,
                                worker,
                                &format!("{sender}-{index}"),
                            )
                            .unwrap()
                            .message_id;
                            let sequence = committed.lock().unwrap().take().unwrap();
                            (sequence, id)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        let mut observed = senders
            .into_iter()
            .flat_map(|sender| sender.join().unwrap())
            .collect::<Vec<_>>();
        observed.sort();
        assert_eq!(observed.len(), 100);
        assert!(
            observed.windows(2).all(|pair| pair[0].1 < pair[1].1),
            "IDs ordered by commit sequence must strictly increase: {observed:?}"
        );
    }

    #[test]
    fn self_sends_and_pending_placement_messages_are_queued() {
        let mut conn = initialized_memory_conn();
        let (fleet, director) = create_fleet_fixture(&mut conn, "placement");
        let pending = register(&mut conn, fleet, "pending", None);
        for (name, recipient) in [("self", director), ("pending", pending)] {
            let message = send_message(&mut conn, director, recipient, name).unwrap();
            assert_eq!(message.created_at, message.status_timestamp, "{name}");
            assert_eq!(message.status, MessageStatus::Queued, "{name}");
            assert_eq!(
                get_message(&conn, message.message_id).unwrap(),
                message,
                "{name}"
            );
            assert_eq!(
                oldest_queued_message(&conn, recipient).unwrap(),
                Some(message),
                "{name}"
            );
        }
    }

    #[test]
    fn sending_requires_active_same_fleet_members_and_a_live_root() {
        let mut conn = initialized_memory_conn();
        let (fleet, director) = create_fleet_fixture(&mut conn, "alpha");
        let worker = register(&mut conn, fleet, "worker", None);
        let (_, other) = create_fleet_fixture(&mut conn, "other");
        for (sender, recipient) in [(999, worker), (director, 999), (director, other)] {
            assert!(matches!(
                send_message(&mut conn, sender, recipient, "invalid"),
                Err(CafleetError::App(_))
            ));
        }
        crate::broker::members::test_support::deregister_member(&mut conn, worker).unwrap();
        assert!(send_message(&mut conn, director, worker, "inactive recipient").is_err());
        assert!(send_message(&mut conn, worker, director, "inactive sender").is_err());
        conn.execute(
            "UPDATE members SET status='deregistered' WHERE member_id=?1",
            [director],
        )
        .unwrap();
        assert!(send_message(&mut conn, director, director, "inactive root").is_err());
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn corrupt_recipient_status_stops_a_send_with_the_domain_cause_before_inserting() {
        let mut conn = initialized_memory_conn();
        let (fleet, director) = create_fleet_fixture(&mut conn, "typed-records");
        let worker = register(&mut conn, fleet, "worker", Some("%2"));
        conn.execute_batch("PRAGMA ignore_check_constraints=ON")
            .unwrap();
        conn.execute(
            "UPDATE members SET status='corrupt-recipient' WHERE member_id=?1",
            [worker],
        )
        .unwrap();
        assert!(matches!(
            send_message(&mut conn, director, worker, "pending assignment"),
            Err(CafleetError::InvalidStoredValue { field, value })
                if field == "members.status" && value == "corrupt-recipient"
        ));
        let messages: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(messages, 0);
    }

    #[test]
    fn corrupt_required_message_values_surface_their_decode_errors() {
        let mut conn = initialized_memory_conn();
        let (_, director) = create_fleet_fixture(&mut conn, "corrupt");
        let message = send_message(&mut conn, director, director, "body").unwrap();
        let corrupt_status = |conn: &Connection| {
            conn.execute(
                "UPDATE messages SET status_state='corrupt' WHERE message_id=?1",
                [message.message_id],
            )
        };
        assert!(corrupt_status(&conn).is_err());
        conn.pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        corrupt_status(&conn).unwrap();
        assert!(
            matches!(get_message(&conn, message.message_id), Err(CafleetError::InvalidStoredValue { field, value }) if field == "messages.status_state" && value == "corrupt")
        );
        conn.execute(
            "UPDATE messages SET status_state='queued', text=X'00' WHERE message_id=?1",
            [message.message_id],
        )
        .unwrap();
        conn.pragma_update(None, "ignore_check_constraints", false)
            .unwrap();
        assert!(get_message(&conn, message.message_id).is_err());
        assert!(oldest_queued_message(&conn, director).is_err());
        assert_eq!(status_state(&conn, message.message_id), "queued");
        assert!(conn.is_autocommit());
    }

    #[test]
    fn send_failure_rolls_back_the_message_without_leaving_an_identifier_gap() {
        let mut conn = initialized_memory_conn();
        let (fleet, director) = create_fleet_fixture(&mut conn, "atomic");
        let worker = register(&mut conn, fleet, "worker", None);
        conn.execute_batch(
            "CREATE TRIGGER reject_message BEFORE INSERT ON messages
            BEGIN SELECT RAISE(ABORT, 'injected message failure'); END;",
        )
        .unwrap();
        let error = broker::send_message(&mut conn, director, worker, "first").unwrap_err();
        assert!(
            error.message().contains("injected message failure"),
            "{error}"
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM messages", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        conn.execute_batch("DROP TRIGGER reject_message").unwrap();
        let message = broker::send_message(&mut conn, director, worker, "second").unwrap();
        assert_eq!(message.message_id, 1);
    }

    #[test]
    fn queued_head_uses_creation_order_then_ascending_id_and_skips_other_states() {
        let mut conn = initialized_memory_conn();
        let (fleet, director) = create_fleet_fixture(&mut conn, "queue");
        let worker = register(&mut conn, fleet, "worker", None);
        let peer = register(&mut conn, fleet, "peer", None);
        let other = send_message(&mut conn, director, peer, "other recipient").unwrap();
        let ids = ["sent", "uncertain", "newest", "oldest", "tied"].map(|text| {
            send_message(&mut conn, director, worker, text)
                .unwrap()
                .message_id
        });
        conn.execute(
            "UPDATE messages SET status_state=CASE message_id WHEN ?1 THEN 'sent' ELSE 'uncertain' END
             WHERE message_id IN (?1,?2)",
            params![ids[0], ids[1]],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET created_at=CASE WHEN message_id IN (?1,?2,?3) THEN '2020-01-01T00:00:00+00:00'
                WHEN message_id=?4 THEN '2026-02-01T00:00:00+00:00' ELSE '2026-01-01T00:00:00+00:00' END,
             status_timestamp=CASE WHEN message_id=?5 THEN '2099-01-01T00:00:00+00:00' ELSE '2020-01-01T00:00:00+00:00' END",
            params![other.message_id, ids[0], ids[1], ids[2], ids[3]],
        )
        .unwrap();
        assert_eq!(
            oldest_queued_message(&conn, worker)
                .unwrap()
                .unwrap()
                .message_id,
            ids[3]
        );
    }
}
