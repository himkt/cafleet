use crate::broker::MemberStatus;
use crate::broker::MessageRecord;
use crate::broker::MessageStatus;
use crate::error::CafleetError;
use crate::time::now_stamp;
use rusqlite::Connection;
use rusqlite::Error;
use rusqlite::OptionalExtension;
use rusqlite::Row;
use rusqlite::Transaction;
use rusqlite::params;
use rusqlite::types::FromSql;
use rusqlite::types::Type;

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

pub(crate) struct PreviewAttempt {
    pub(crate) reservation: PreviewReservation,
    pub(crate) reserved_at: String,
    pub(crate) attempted_at: String,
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

    pub(crate) fn validate(
        &self,
        tx: &Transaction<'_>,
        reserved_at: &str,
    ) -> Result<(), CafleetError> {
        self.check_progress(false)?;
        let present: bool = tx.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE {} AND preview_reserved_at=?5)",
                Self::expected()
            ),
            params![
                self.recipient,
                self.message_id,
                self.total,
                self.written,
                reserved_at
            ],
            |row| row.get(0),
        )?;
        if !present {
            return Err(self.changed());
        }
        Ok(())
    }

    pub(crate) fn release(
        &self,
        tx: &Transaction<'_>,
        reserved_at: &str,
    ) -> Result<(), CafleetError> {
        self.check_progress(true)?;
        self.update(tx, 0, 0, None, reserved_at)
    }

    pub(crate) fn complete(
        &self,
        tx: &Transaction<'_>,
        reserved_at: &str,
        completed_at: &str,
    ) -> Result<(), CafleetError> {
        self.check_progress(false)?;
        if self.written + 1 == self.total {
            self.update(
                tx,
                0,
                0,
                Some((MessageStatus::Sent, completed_at)),
                reserved_at,
            )
        } else {
            self.update(tx, self.total, self.written + 1, None, reserved_at)
        }
    }

    pub(crate) fn uncertain(
        &self,
        tx: &Transaction<'_>,
        reserved_at: &str,
        attempted_at: &str,
    ) -> Result<(), CafleetError> {
        self.check_progress(false)?;
        self.update(
            tx,
            0,
            0,
            Some((MessageStatus::Uncertain, attempted_at)),
            reserved_at,
        )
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
        reserved_at: &str,
    ) -> Result<(), CafleetError> {
        let changed = tx.execute(
            &format!(
                "UPDATE messages SET preview_total=?5, preview_written=?6,
                 preview_reserved_at=CASE WHEN ?5>0 THEN preview_reserved_at END,
                 status_state=COALESCE(?7, status_state), status_timestamp=COALESCE(?8, status_timestamp)
                 WHERE {} AND preview_reserved_at=?9",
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
                reserved_at,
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
    attempt: Option<&PreviewAttempt>,
) -> Result<Option<i64>, CafleetError> {
    let live = attempt.filter(|attempt| attempt.reservation.recipient == recipient);
    Ok(conn
        .query_row(
            "UPDATE messages SET status_state='uncertain',
         status_timestamp=CASE WHEN message_id=?2 AND preview_total=?3 AND preview_written=?4
              AND preview_reserved_at=?5 THEN ?6 ELSE preview_reserved_at END,
         preview_total=0, preview_written=0, preview_reserved_at=NULL
         WHERE to_member_id=?1 AND status_state='queued' AND preview_total>0 RETURNING message_id",
            params![
                recipient,
                live.map(|attempt| attempt.reservation.message_id),
                live.map(|attempt| attempt.reservation.total),
                live.map(|attempt| attempt.reservation.written),
                live.map(|attempt| attempt.reserved_at.as_str()),
                live.map(|attempt| attempt.attempted_at.as_str()),
            ],
            |row| row.get(0),
        )
        .optional()?)
}

fn message_column<T: FromSql>(row: &Row<'_>, column: &str) -> rusqlite::Result<T> {
    row.get(column).map_err(|error| {
        let (index, storage_type, description) = match error {
            Error::Utf8Error(index, _) => (index, Type::Text, "not valid UTF-8"),
            Error::InvalidColumnType(index, _, storage_type) => {
                (index, storage_type, "unexpected SQLite value")
            }
            other => return other,
        };
        Error::FromSqlConversionFailure(
            index,
            storage_type,
            Box::new(CafleetError::InvalidStoredValue {
                field: format!("messages.{column}"),
                value: description.into(),
            }),
        )
    })
}

pub(crate) fn map_message_row(row: &Row<'_>) -> rusqlite::Result<MessageRecord> {
    Ok(MessageRecord {
        message_id: message_column(row, "message_id")?,
        from_member_id: message_column(row, "from_member_id")?,
        to_member_id: message_column(row, "to_member_id")?,
        created_at: message_column(row, "created_at")?,
        status: message_column(row, "status_state")?,
        status_timestamp: message_column(row, "status_timestamp")?,
        text: message_column(row, "text")?,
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
    send_message_with_rollback(
        conn,
        from_member_id,
        to_member_id,
        text,
        Transaction::rollback,
    )
}

fn send_message_with_rollback<'conn>(
    conn: &'conn mut Connection,
    from_member_id: i64,
    to_member_id: i64,
    text: &str,
    rollback: impl FnOnce(Transaction<'conn>) -> rusqlite::Result<()>,
) -> Result<MessageRecord, CafleetError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let message = match insert_message_validated(&tx, from_member_id, to_member_id, text) {
        Ok(message) => message,
        Err(cause) if tx.is_autocommit() => return Err(cause),
        Err(cause) => {
            return Err(match rollback(tx) {
                Ok(()) => cause,
                Err(cleanup) => cause.with_cleanup(format!(
                    "failed to roll back message transaction: {}",
                    CafleetError::from(cleanup)
                )),
            });
        }
    };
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

#[cfg(test)]
pub(crate) fn queued_head_id(
    conn: &Connection,
    member_id: i64,
) -> Result<Option<i64>, CafleetError> {
    Ok(conn.query_row(QUEUED_HEAD, [member_id], |row| row.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::{deregister_member, register};
    use crate::db::test_support::{initialized_file_conn, initialized_memory_conn};
    use rusqlite::TransactionBehavior::Immediate;

    const RESERVED: &str = "2026-12-19T12:00:00+00:00";
    const WRITTEN: &str = "2026-12-19T12:00:01+00:00";
    const COMPLETED: &str = "2026-12-19T12:00:02+00:00";

    #[test]
    fn insert_failure_rolls_back_only_when_sqlite_leaves_the_transaction_active() {
        use crate::db::test_support::table_rows;
        use rusqlite::types::Value;

        for (action, active, fail_cleanup) in [
            ("FAIL", true, false),
            ("ROLLBACK", false, false),
            ("FAIL", true, true),
        ] {
            let case = format!("RAISE({action}), cleanup fault={fail_cleanup}");
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            let (_, member) = create_fleet_fixture(&mut conn, "sender");
            let original = send_message(&mut conn, member, member, "existing message").unwrap();
            conn.execute_batch(&format!(
                "CREATE TABLE insert_effects(body TEXT);
                 CREATE TRIGGER fail_message BEFORE INSERT ON messages BEGIN
                   INSERT INTO insert_effects VALUES (NEW.text);
                   SELECT RAISE({action}, 'message insert failed');
                 END;"
            ))
            .unwrap();
            let reader = Connection::open(conn.path().unwrap()).unwrap();
            let before = table_rows(&reader, "SELECT * FROM messages ORDER BY message_id");
            let effects = "SELECT body FROM insert_effects";
            let pending = vec![vec![Value::Text("new message".into())]];
            let mut cleanup_observed = false;
            let error =
                send_message_with_rollback(&mut conn, member, member, "new message", |mut tx| {
                    cleanup_observed = true;
                    assert!(!tx.is_autocommit(), "{case}");
                    assert_eq!(table_rows(&tx, effects), pending, "{case}");
                    if fail_cleanup {
                        tx.set_drop_behavior(rusqlite::DropBehavior::Ignore);
                        return Err(rusqlite::Error::InvalidParameterName(
                            "rollback fault".into(),
                        ));
                    }
                    tx.rollback()
                })
                .unwrap_err();
            assert_eq!(cleanup_observed, active, "{case}");
            assert_eq!(error.exit_code(), 1, "{case}");
            let diagnostic = error.message();
            assert!(
                diagnostic.contains("message insert failed"),
                "{case}: {diagnostic}"
            );
            assert_eq!(
                diagnostic.contains("rollback fault"),
                fail_cleanup,
                "{case}: {diagnostic}"
            );
            assert_eq!(conn.is_autocommit(), !fail_cleanup, "{case}");
            assert_eq!(
                table_rows(&reader, "SELECT * FROM messages ORDER BY message_id"),
                before,
                "{case}"
            );
            assert!(table_rows(&reader, effects).is_empty(), "{case}");

            if fail_cleanup {
                assert_eq!(table_rows(&conn, effects), pending, "{case}");
                conn.execute_batch("ROLLBACK").unwrap();
            }
            assert!(table_rows(&conn, effects).is_empty(), "{case}");
            conn.execute_batch("DROP TRIGGER fail_message").unwrap();
            let sent = send_message(&mut conn, member, member, "new message").unwrap();
            assert_eq!(
                get_message(&reader, sent.message_id).unwrap(),
                sent,
                "{case}"
            );
            assert_eq!(
                get_message(&reader, original.message_id).unwrap(),
                original,
                "{case}"
            );
        }
    }

    fn counters(conn: &Connection, id: i64) -> (i64, i64, Option<String>) {
        conn.query_row(
            "SELECT preview_total,preview_written,preview_reserved_at FROM messages WHERE message_id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    }

    fn enqueue(conn: &mut Connection) -> (MessageRecord, PreviewReservation) {
        let (_, recipient) = create_fleet_fixture(conn, "preview");
        let head = send_message(conn, recipient, recipient, "multipart body").unwrap();
        let reservation = PreviewReservation {
            recipient,
            message_id: head.message_id,
            total: 2,
            written: 0,
        };
        (head, reservation)
    }

    #[test]
    fn stale_reservations_cannot_validate_or_settle_a_partial_delivery() {
        let mut conn = initialized_memory_conn();
        let (head, reservation) = enqueue(&mut conn);
        let (_, other) = create_fleet_fixture(&mut conn, "other");
        let tx = conn.transaction_with_behavior(Immediate).unwrap();
        reservation.reserve(&tx, RESERVED).unwrap();
        assert!(reservation.release(&tx, WRITTEN).is_err());
        reservation.complete(&tx, RESERVED, WRITTEN).unwrap();
        assert!(reservation.release(&tx, RESERVED).is_err());
        let mut owner = reservation;
        owner.written = 1;
        owner.validate(&tx, RESERVED).unwrap();
        let progress = (2, 1, Some(RESERVED.into()));
        for (name, recipient, total, written, reserved_at) in [
            ("wrong recipient", other, 2, 1, RESERVED),
            ("wrong total", owner.recipient, 3, 1, RESERVED),
            ("stale progress", owner.recipient, 2, 0, RESERVED),
            ("stale timestamp", owner.recipient, 2, 1, WRITTEN),
        ] {
            let stale = PreviewReservation {
                recipient,
                total,
                written,
                ..owner
            };
            assert!(stale.validate(&tx, reserved_at).is_err(), "{name}");
            assert!(
                stale.complete(&tx, reserved_at, COMPLETED).is_err(),
                "{name}"
            );
            assert!(
                stale.uncertain(&tx, reserved_at, WRITTEN).is_err(),
                "{name}"
            );
            assert_eq!(get_message(&tx, head.message_id).unwrap(), head, "{name}");
            assert_eq!(counters(&tx, head.message_id), progress, "{name}");
        }
    }

    #[test]
    fn failed_final_commit_reopens_with_one_part_to_retire_at_reservation_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let (mut head, mut reservation) = enqueue(&mut conn);
        let id = head.message_id;
        let recipient = reservation.recipient;
        let next = send_message(&mut conn, recipient, recipient, "next").unwrap();
        let tx = conn.transaction_with_behavior(Immediate).unwrap();
        reservation.reserve(&tx, RESERVED).unwrap();
        reservation.complete(&tx, RESERVED, WRITTEN).unwrap();
        tx.commit().unwrap();

        reservation.written = 1;
        let mode: String = conn
            .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        conn.busy_timeout(std::time::Duration::ZERO).unwrap();
        let reader = Connection::open(conn.path().unwrap()).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        assert_eq!(counters(&reader, id), (2, 1, Some(RESERVED.into())));
        let tx = conn.transaction_with_behavior(Immediate).unwrap();
        reservation.complete(&tx, RESERVED, COMPLETED).unwrap();
        let updated = get_message(&tx, id).unwrap();
        assert_eq!(updated.status, MessageStatus::Sent);
        assert_eq!(updated.status_timestamp, COMPLETED);
        let error = tx.execute_batch("COMMIT").unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        assert!(!tx.is_autocommit());
        tx.rollback().unwrap();
        assert!(conn.is_autocommit());
        reader.execute_batch("ROLLBACK").unwrap();
        let url = format!("sqlite:///{}", conn.path().unwrap());
        drop(conn);

        let conn = crate::db::connect(&url).unwrap();
        assert_eq!(get_message(&conn, id).unwrap(), head);
        assert_eq!(counters(&conn, id), (2, 1, Some(RESERVED.into())));
        assert_eq!(retire_preview(&conn, recipient, None).unwrap(), Some(id));
        assert_eq!(retire_preview(&conn, recipient, None).unwrap(), None);
        head.status = MessageStatus::Uncertain;
        head.status_timestamp = RESERVED.into();
        assert_eq!(get_message(&conn, id).unwrap(), head);
        assert_eq!(counters(&conn, id), (0, 0, None));
        assert_eq!(counters(&conn, next.message_id), (0, 0, None));
        assert_eq!(oldest_queued_message(&conn, recipient).unwrap(), Some(next));
    }

    #[test]
    fn equal_preview_counters_decode_and_retire_but_fail_live_validation() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let (mut head, mut reservation) = enqueue(&mut conn);
        let id = head.message_id;
        assert_eq!(
            conn.execute(
                "UPDATE messages SET preview_total=1, preview_written=1, preview_reserved_at=?1 WHERE message_id=?2",
                params![RESERVED, id],
            )
            .unwrap(),
            1
        );
        let url = format!("sqlite:///{}", conn.path().unwrap());
        drop(conn);

        let mut conn = crate::db::connect(&url).unwrap();
        assert_eq!(get_message(&conn, id).unwrap(), head);
        reservation.total = 1;
        reservation.written = 1;
        let changes = conn.total_changes();
        let tx = conn.transaction_with_behavior(Immediate).unwrap();
        let error = reservation.validate(&tx, RESERVED).unwrap_err();
        assert_eq!(
            error.message(),
            format!("invalid preview progress 1 of 1 for message {id}")
        );
        assert_eq!(tx.total_changes(), changes);
        assert_eq!(counters(&tx, id), (1, 1, Some(RESERVED.into())));
        assert_eq!(get_message(&tx, id).unwrap(), head);

        let evidence = PreviewAttempt {
            reservation,
            reserved_at: RESERVED.into(),
            attempted_at: WRITTEN.into(),
        };
        assert_eq!(
            retire_preview(&tx, reservation.recipient, Some(&evidence)).unwrap(),
            Some(id)
        );
        tx.commit().unwrap();
        head.status = MessageStatus::Uncertain;
        head.status_timestamp = WRITTEN.into();
        assert_eq!(get_message(&conn, id).unwrap(), head);
        assert_eq!(counters(&conn, id), (0, 0, None));
    }

    #[test]
    fn retiring_a_preview_uses_the_attempt_time_for_matching_live_evidence() {
        for (name, evidence_recipient, evidence_message, total, written, reserved_at, expected) in [
            ("exact reservation", 0, 0, 2, 1, RESERVED, WRITTEN),
            ("different recipient", 1, 0, 2, 1, RESERVED, RESERVED),
            ("different message", 0, 1, 2, 1, RESERVED, RESERVED),
            ("different part count", 0, 0, 3, 1, RESERVED, RESERVED),
            ("different progress", 0, 0, 2, 0, RESERVED, RESERVED),
            (
                "different reservation time",
                0,
                0,
                2,
                1,
                COMPLETED,
                RESERVED,
            ),
        ] {
            let mut conn = initialized_memory_conn();
            let (mut head, reservation) = enqueue(&mut conn);
            let recipient = reservation.recipient;
            let id = head.message_id;
            let next = send_message(&mut conn, recipient, recipient, "next").unwrap();
            let tx = conn.transaction_with_behavior(Immediate).unwrap();
            reservation.reserve(&tx, RESERVED).unwrap();
            reservation.complete(&tx, RESERVED, WRITTEN).unwrap();
            let evidence = PreviewAttempt {
                reservation: PreviewReservation {
                    recipient: recipient + evidence_recipient,
                    message_id: id + evidence_message,
                    total,
                    written,
                },
                reserved_at: reserved_at.into(),
                attempted_at: WRITTEN.into(),
            };
            assert_eq!(
                retire_preview(&tx, recipient, Some(&evidence)).unwrap(),
                Some(id),
                "{name}"
            );
            tx.commit().unwrap();
            head.status = MessageStatus::Uncertain;
            head.status_timestamp = expected.into();
            assert_eq!(get_message(&conn, id).unwrap(), head, "{name}");
            assert_eq!(counters(&conn, id), (0, 0, None), "{name}");
            assert_eq!(
                oldest_queued_message(&conn, recipient).unwrap(),
                Some(next),
                "{name}"
            );
        }
    }

    #[test]
    fn invalid_members_stop_insertion_and_preserve_the_cause() {
        let mut conn = initialized_memory_conn();
        let (fleet, director) = create_fleet_fixture(&mut conn, "alpha");
        let (_, other) = create_fleet_fixture(&mut conn, "other");
        let inactive = register(&mut conn, fleet, "inactive", None);
        deregister_member(&mut conn, inactive).unwrap();
        for (name, sender, recipient) in [
            ("inactive sender", inactive, director),
            ("inactive recipient", director, inactive),
            ("foreign recipient", director, other),
        ] {
            let result = send_message(&mut conn, sender, recipient, name);
            assert!(matches!(result, Err(CafleetError::App(_))), "{name}");
        }
        let worker = register(&mut conn, fleet, "worker", None);
        conn.pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        conn.execute(
            "UPDATE members SET status='corrupt' WHERE member_id=?1",
            [worker],
        )
        .unwrap();
        assert!(matches!(
            send_message(&mut conn, director, worker, "invalid"),
            Err(CafleetError::InvalidStoredValue { field, value })
                if field == "members.status" && value == "corrupt"
        ));
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn releasing_an_unwritten_head_restores_creation_order_then_id() {
        let mut conn = initialized_memory_conn();
        let (head, reservation) = enqueue(&mut conn);
        assert_eq!(head.status, MessageStatus::Queued);
        assert_eq!(head.created_at, head.status_timestamp);
        let recipient = reservation.recipient;
        let [first, second] = ["first", "second"].map(|body| {
            send_message(&mut conn, recipient, recipient, body)
                .unwrap()
                .message_id
        });
        let tx = conn.transaction_with_behavior(Immediate).unwrap();
        reservation.reserve(&tx, RESERVED).unwrap();
        tx.execute(
            "UPDATE messages SET created_at='2026-01-01T01:00:00+02:00' WHERE message_id=?1",
            [head.message_id],
        )
        .unwrap();
        tx.execute(
            "UPDATE messages SET created_at='2026-01-01T00:00:00Z' WHERE message_id IN (?1, ?2)",
            [first, second],
        )
        .unwrap();
        let head = get_message(&tx, head.message_id).unwrap();
        assert_eq!(
            queued_head_id(&tx, recipient).unwrap(),
            Some(head.message_id)
        );
        reservation.release(&tx, RESERVED).unwrap();
        assert_eq!(get_message(&tx, head.message_id).unwrap(), head);
        assert_eq!(counters(&tx, head.message_id), (0, 0, None));
        assert_eq!(queued_head_id(&tx, recipient).unwrap(), Some(first));
        assert!(reservation.reserve(&tx, RESERVED).is_err());
    }
}
