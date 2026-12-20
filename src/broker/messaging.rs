use crate::broker::MemberStatus;
use crate::broker::MessageRecord;
use crate::broker::MessageStatus;
use crate::error::CafleetError;
use crate::time::now_stamp;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::Transaction;
use rusqlite::params;

pub(crate) const MESSAGE_COLUMNS: &str =
    "message_id, from_member_id, to_member_id, created_at, status_state, status_timestamp, text";

const QUEUED_HEAD: &str = "SELECT COALESCE(
    (SELECT message_id FROM messages WHERE to_member_id=?1 AND status_state='queued' AND preview_total>0),
    (SELECT message_id FROM messages WHERE to_member_id=?1 AND status_state='queued' ORDER BY created_at, message_id LIMIT 1)
)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PreviewReservation {
    pub(crate) recipient: i64,
    pub(crate) message_id: i64,
    pub(crate) total: i64,
    pub(crate) written: i64,
}

impl PreviewReservation {
    fn changed(&self) -> CafleetError {
        CafleetError::App(format!(
            "queued message {} changed during preview reservation",
            self.message_id
        ))
    }

    fn check_progress(&self, zero_required: bool) -> Result<(), CafleetError> {
        if self.written < 0 || self.written >= self.total || (zero_required && self.written != 0) {
            return Err(CafleetError::App(format!(
                "invalid preview progress {} of {} for message {}",
                self.written, self.total, self.message_id
            )));
        }
        Ok(())
    }

    pub(crate) fn reserve(&self, tx: &Transaction<'_>, stamp: &str) -> Result<(), CafleetError> {
        self.check_progress(true)?;
        let changed = tx.execute(
            &format!(
                "UPDATE messages SET preview_total=?3, preview_reserved_at=?4
                 WHERE message_id=?2 AND message_id=({QUEUED_HEAD}) AND preview_total=0 AND preview_written=0"
            ),
            params![self.recipient, self.message_id, self.total, stamp],
        )?;
        if changed != 1 {
            return Err(self.changed());
        }
        Ok(())
    }

    pub(crate) fn validate(&self, tx: &Transaction<'_>) -> Result<(), CafleetError> {
        self.check_progress(false)?;
        let present: bool = tx.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE {})",
                Self::expected()
            ),
            params![self.recipient, self.message_id, self.total, self.written],
            |row| row.get(0),
        )?;
        if !present {
            return Err(self.changed());
        }
        Ok(())
    }

    pub(crate) fn release(&self, tx: &Transaction<'_>) -> Result<(), CafleetError> {
        self.check_progress(true)?;
        self.update(tx, 0, 0, None)
    }

    pub(crate) fn complete(&self, tx: &Transaction<'_>, stamp: &str) -> Result<(), CafleetError> {
        self.check_progress(false)?;
        if self.written + 1 == self.total {
            self.update(tx, 0, 0, Some((MessageStatus::Sent, stamp)))
        } else {
            self.update(tx, self.total, self.written + 1, None)
        }
    }

    pub(crate) fn uncertain(&self, tx: &Transaction<'_>, stamp: &str) -> Result<(), CafleetError> {
        self.check_progress(false)?;
        self.update(tx, 0, 0, Some((MessageStatus::Uncertain, stamp)))
    }

    fn expected() -> String {
        format!(
            "message_id=?2 AND message_id=({QUEUED_HEAD}) AND preview_total=?3 AND preview_written=?4"
        )
    }

    fn update(
        &self,
        tx: &Transaction<'_>,
        total: i64,
        written: i64,
        settlement: Option<(MessageStatus, &str)>,
    ) -> Result<(), CafleetError> {
        let changed = tx.execute(
            &format!(
                "UPDATE messages SET preview_total=?5, preview_written=?6,
                 preview_reserved_at=CASE WHEN ?5>0 THEN preview_reserved_at END,
                 status_state=COALESCE(?7, status_state), status_timestamp=COALESCE(?8, status_timestamp)
                 WHERE {}",
                Self::expected(),
            ),
            params![
                self.recipient,
                self.message_id,
                self.total,
                self.written,
                total,
                written,
                settlement.map(|(status, _)| status.as_str()),
                settlement.map(|(_, stamp)| stamp),
            ],
        )?;
        if changed != 1 {
            return Err(self.changed());
        }
        Ok(())
    }
}

pub(crate) fn retire_preview(
    conn: &Connection,
    recipient: i64,
) -> Result<Option<i64>, CafleetError> {
    Ok(conn
        .query_row(
            "UPDATE messages SET status_state='uncertain', status_timestamp=preview_reserved_at,
         preview_total=0, preview_written=0, preview_reserved_at=NULL
         WHERE to_member_id=?1 AND status_state='queued' AND preview_total>0 RETURNING message_id",
            [recipient],
            |row| row.get(0),
        )
        .optional()?)
}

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
    Ok(conn.query_row(
        &format!("INSERT INTO messages (from_member_id, to_member_id, created_at, status_state, status_timestamp, text)
         VALUES (?1, ?2, ?3, 'queued', ?3, ?4) RETURNING {MESSAGE_COLUMNS}"),
        params![from_member_id, to_member_id, now, text],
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
    Ok(conn.query_row(QUEUED_HEAD, [member_id], |row| row.get(0))?)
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

    mod preview_reservation {
        use super::*;
        use crate::broker::PreviewReservation;
        use crate::broker::retire_preview;
        use rusqlite::TransactionBehavior::Immediate;

        const RESERVED_AT: &str = "2026-12-19T12:00:00+00:00";
        const WROTE_AT: &str = "2026-12-19T12:00:01+00:00";

        fn counters(conn: &Connection, id: i64) -> (i64, i64, Option<String>) {
            conn.query_row(
                "SELECT preview_total,preview_written,preview_reserved_at FROM messages WHERE message_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
        }

        fn enqueue(conn: &mut Connection) -> (broker::MessageRecord, PreviewReservation) {
            let (_, recipient) = create_fleet_fixture(conn, "preview-reservation");
            let message = send_message(conn, recipient, recipient, "multipart body").unwrap();
            let reservation = PreviewReservation {
                recipient,
                message_id: message.message_id,
                total: 2,
                written: 0,
            };
            (message, reservation)
        }

        #[test]
        fn preview_reservation_pins_the_head_until_the_final_literal() {
            let mut conn = initialized_memory_conn();
            let (message, mut reservation) = enqueue(&mut conn);
            let recipient = reservation.recipient;
            let tx = conn.transaction_with_behavior(Immediate).unwrap();
            reservation.reserve(&tx, RESERVED_AT).unwrap();
            tx.commit().unwrap();

            let follow_up = send_message(&mut conn, recipient, recipient, "backdated").unwrap();
            conn.execute(
                "UPDATE messages SET created_at='2000-01-01T00:00:00+00:00' WHERE message_id=?1",
                [follow_up.message_id],
            )
            .unwrap();
            assert_eq!(
                queued_head_id(&conn, recipient).unwrap(),
                Some(message.message_id)
            );
            assert_eq!(
                oldest_queued_message(&conn, recipient).unwrap(),
                Some(message.clone())
            );
            let tx = conn.transaction_with_behavior(Immediate).unwrap();
            reservation.validate(&tx).unwrap();
            reservation.complete(&tx, WROTE_AT).unwrap();
            tx.commit().unwrap();

            assert_eq!(get_message(&conn, message.message_id).unwrap(), message);
            assert_eq!(
                counters(&conn, message.message_id),
                (2, 1, Some(RESERVED_AT.into()))
            );
            assert_eq!(
                queued_head_id(&conn, recipient).unwrap(),
                Some(message.message_id)
            );

            reservation.written = 1;
            let tx = conn.transaction_with_behavior(Immediate).unwrap();
            reservation.validate(&tx).unwrap();
            reservation.complete(&tx, WROTE_AT).unwrap();
            tx.commit().unwrap();
            let settled = get_message(&conn, message.message_id).unwrap();
            assert_eq!(settled.status, MessageStatus::Sent);
            assert_eq!(settled.status_timestamp, WROTE_AT);
            assert_eq!(counters(&conn, message.message_id), (0, 0, None));
            assert_eq!(
                queued_head_id(&conn, recipient).unwrap(),
                Some(follow_up.message_id)
            );
        }

        #[test]
        fn preview_reservation_release_restores_queue_order_and_preserves_timestamps() {
            let mut conn = initialized_memory_conn();
            let (message, mut reservation) = enqueue(&mut conn);
            let follow_up = send_message(
                &mut conn,
                reservation.recipient,
                reservation.recipient,
                "backdated",
            )
            .unwrap();
            let tx = conn.transaction_with_behavior(Immediate).unwrap();
            reservation.reserve(&tx, RESERVED_AT).unwrap();
            tx.execute(
                "UPDATE messages SET created_at='2000-01-01T00:00:00+00:00' WHERE message_id=?1",
                [follow_up.message_id],
            )
            .unwrap();
            reservation.release(&tx).unwrap();
            assert_eq!(get_message(&tx, message.message_id).unwrap(), message);
            assert_eq!(counters(&tx, message.message_id), (0, 0, None));
            assert!(reservation.reserve(&tx, RESERVED_AT).is_err());
            reservation.message_id = follow_up.message_id;
            reservation.reserve(&tx, RESERVED_AT).unwrap();
            tx.commit().unwrap();
        }

        #[test]
        fn preview_reservation_cas_refuses_wrong_recipient_total_progress_and_head() {
            let mut conn = initialized_memory_conn();
            let (message, mut reservation) = enqueue(&mut conn);
            let fleet = sender_fleet(&conn, reservation.recipient).unwrap();
            let other = register(&mut conn, fleet, "other", Some("%2"));
            let follow_up = send_message(
                &mut conn,
                reservation.recipient,
                reservation.recipient,
                "next",
            )
            .unwrap();
            let tx = conn.transaction_with_behavior(Immediate).unwrap();
            reservation.reserve(&tx, RESERVED_AT).unwrap();
            assert!(reservation.reserve(&tx, RESERVED_AT).is_err());
            reservation.complete(&tx, WROTE_AT).unwrap();
            for (name, recipient, message_id, total, written) in [
                ("wrong recipient", other, message.message_id, 2, 1),
                (
                    "wrong total",
                    reservation.recipient,
                    message.message_id,
                    3,
                    1,
                ),
                (
                    "stale progress",
                    reservation.recipient,
                    message.message_id,
                    2,
                    0,
                ),
                (
                    "different head",
                    reservation.recipient,
                    follow_up.message_id,
                    2,
                    0,
                ),
            ] {
                let stale = PreviewReservation {
                    recipient,
                    message_id,
                    total,
                    written,
                };
                assert!(stale.validate(&tx).is_err(), "{name}");
                assert!(stale.complete(&tx, WROTE_AT).is_err(), "{name}");
                assert!(stale.uncertain(&tx, WROTE_AT).is_err(), "{name}");
                assert_eq!(
                    get_message(&tx, message.message_id).unwrap(),
                    message,
                    "{name}"
                );
                assert_eq!(
                    counters(&tx, message.message_id),
                    (2, 1, Some(RESERVED_AT.into())),
                    "{name}"
                );
            }
            assert!(reservation.release(&tx).is_err());
            reservation.written = 1;
            reservation.uncertain(&tx, WROTE_AT).unwrap();
            assert!(reservation.validate(&tx).is_err());
            assert!(reservation.complete(&tx, WROTE_AT).is_err());
            assert_eq!(counters(&tx, message.message_id), (0, 0, None));
            let settled = get_message(&tx, message.message_id).unwrap();
            assert_eq!(settled.status, MessageStatus::Uncertain);
            assert_eq!(settled.status_timestamp, WROTE_AT);
            tx.commit().unwrap();
        }

        #[test]
        fn preview_reservation_restart_retires_only_unsettled_attempts() {
            for (case, completed) in [
                ("before result", 0),
                ("between parts", 1),
                ("after final commit", 2),
            ] {
                let dir = TempDir::new().unwrap();
                let mut conn = initialized_file_conn(&dir);
                let (message, mut reservation) = enqueue(&mut conn);
                let follow_up = send_message(
                    &mut conn,
                    reservation.recipient,
                    reservation.recipient,
                    "next",
                )
                .unwrap();
                let tx = conn.transaction_with_behavior(Immediate).unwrap();
                reservation.reserve(&tx, RESERVED_AT).unwrap();
                tx.commit().unwrap();
                for _ in 0..completed {
                    let tx = conn.transaction_with_behavior(Immediate).unwrap();
                    reservation.complete(&tx, WROTE_AT).unwrap();
                    tx.commit().unwrap();
                    reservation.written += 1;
                }
                let path = conn.path().unwrap().to_owned();
                drop(conn);
                let mut conn = crate::db::connect(&format!("sqlite:///{path}")).unwrap();
                let tx = conn.transaction_with_behavior(Immediate).unwrap();
                let (retired, status, stamp) = if completed == 2 {
                    (None, MessageStatus::Sent, WROTE_AT)
                } else {
                    (
                        Some(message.message_id),
                        MessageStatus::Uncertain,
                        RESERVED_AT,
                    )
                };
                assert_eq!(
                    retire_preview(&tx, reservation.recipient).unwrap(),
                    retired,
                    "{case}"
                );
                assert_eq!(
                    retire_preview(&tx, reservation.recipient).unwrap(),
                    None,
                    "{case}"
                );
                tx.commit().unwrap();
                let settled = get_message(&conn, message.message_id).unwrap();
                assert_eq!(settled.status, status, "{case}");
                assert_eq!(settled.status_timestamp, stamp, "{case}");
                assert_eq!(counters(&conn, message.message_id), (0, 0, None), "{case}");
                assert_eq!(
                    oldest_queued_message(&conn, reservation.recipient).unwrap(),
                    Some(follow_up),
                    "{case}"
                );
            }
        }

        #[test]
        fn preview_reservation_failed_result_commit_leaves_the_precommitted_boundary() {
            let mut conn = initialized_memory_conn();
            let (message, mut reservation) = enqueue(&mut conn);
            let tx = conn.transaction_with_behavior(Immediate).unwrap();
            reservation.reserve(&tx, RESERVED_AT).unwrap();
            tx.commit().unwrap();
            for (case, written) in [("intermediate", 0), ("final", 1)] {
                reservation.written = written;
                conn.commit_hook(Some(|| true)).unwrap();
                let tx = conn.transaction_with_behavior(Immediate).unwrap();
                reservation.complete(&tx, WROTE_AT).unwrap();
                assert!(tx.commit().is_err(), "{case}");
                conn.commit_hook(None::<fn() -> bool>).unwrap();
                assert_eq!(
                    get_message(&conn, message.message_id).unwrap(),
                    message,
                    "{case}"
                );
                assert_eq!(
                    counters(&conn, message.message_id),
                    (2, written, Some(RESERVED_AT.into())),
                    "{case}"
                );
                let tx = conn.transaction_with_behavior(Immediate).unwrap();
                reservation.complete(&tx, WROTE_AT).unwrap();
                tx.commit().unwrap();
            }
        }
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
        let sender = register(&mut conn, fleet, "sender", None);
        let recipient = register(&mut conn, fleet, "recipient", None);
        conn.execute(
            "UPDATE members SET status='deregistered' WHERE member_id=?1",
            [director],
        )
        .unwrap();
        let error = send_message(&mut conn, sender, recipient, "inactive root").unwrap_err();
        assert_eq!(
            error.message(),
            format!("fleet {fleet}'s root Director (member {director}) is not active.")
        );
        let messages: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(messages, 0);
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
