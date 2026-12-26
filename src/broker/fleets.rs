use crate::broker::CreatedFleet;
use crate::broker::FleetRecord;
use crate::broker::FleetSummary;
use crate::broker::MemberStatus;
use crate::broker::Placement;
use crate::broker::members::NewPlacement;
use crate::broker::members::insert_member_row;
use crate::broker::members::insert_placement_row;
use crate::error::CafleetError;
use crate::time::now_stamp;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::Transaction;
use rusqlite::params;

const DIRECTOR_NAME: &str = "Director";
const DIRECTOR_DESCRIPTION: &str = "Root Director for this fleet";

fn read_director_id(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<i64> {
    crate::broker::read_required_identity(row, column, "fleets.director_member_id")
}

pub(crate) fn get_fleet(
    conn: &Connection,
    fleet_id: i64,
) -> Result<Option<FleetRecord>, CafleetError> {
    conn.query_row(
        "SELECT fleet_id, name, created_at, deleted_at, director_member_id FROM fleets WHERE fleet_id=?1",
        [fleet_id],
        |row| Ok(FleetRecord {
            fleet_id: row.get(0)?, name: row.get(1)?, created_at: row.get(2)?,
            deleted_at: row.get(3)?,
            director_member_id: read_director_id(row, 4)?,
        }),
    ).optional().map_err(crate::error::CafleetError::from)
}

pub(crate) fn require_fleet(conn: &Connection, fleet_id: i64) -> Result<FleetRecord, CafleetError> {
    get_fleet(conn, fleet_id)?
        .ok_or_else(|| CafleetError::App(format!("fleet '{fleet_id}' not found.")))
}

pub(crate) fn register_fleet(
    conn: &mut Connection,
    name: &str,
    director: impl FnOnce(&Connection, i64) -> Result<NewPlacement, CafleetError>,
) -> Result<CreatedFleet, CafleetError> {
    let now = now_stamp();
    let tx = conn.transaction()?;
    let result = (|| {
        let fleet_id = tx.query_row(
            "INSERT INTO fleets (name, created_at) VALUES (?1, ?2) RETURNING fleet_id",
            params![name, now],
            |row| row.get(0),
        )?;
        let director = director(&tx, fleet_id)?;
        assert!(
            director.pane.is_some()
                && director.window_ordinal == 0
                && director.column_side == crate::multiplexer::layout::ColumnSide::Left,
            "the Director placement records its pane in the Director window's left column"
        );
        let director_id =
            insert_member_row(&tx, fleet_id, DIRECTOR_NAME, DIRECTOR_DESCRIPTION, &now)?;
        insert_placement_row(&tx, director_id, &director, &now)?;
        tx.execute(
            "UPDATE fleets SET director_member_id=?1 WHERE fleet_id=?2",
            params![director_id, fleet_id],
        )?;
        let director = crate::broker::members::get_member(&tx, director_id, fleet_id)?
            .expect("the created root Director is active");
        let created = CreatedFleet {
            fleet_id,
            name: name.to_owned(),
            created_at: now,
            director,
        };
        tx.execute_batch("COMMIT").map_err(|error| {
            let error = CafleetError::from(error);
            if tx.is_autocommit() {
                error.with_diagnostic(
                    "fleet registration outcome is unconfirmed: SQLite ended the transaction after a failed commit",
                )
            } else {
                error
            }
        })?;
        Ok(created)
    })();
    let error = match result {
        Ok(created) => return Ok(created),
        Err(error) => error,
    };
    let cleanup = if tx.is_autocommit() {
        Ok(())
    } else {
        tx.rollback().map_err(|error| {
            CafleetError::App(format!("rolling back fleet registration failed: {error}"))
        })
    };
    CafleetError::merge_cleanup(Err(error), cleanup)
}

/// The recorded placement of `fleet_id`'s root Director.
pub(crate) fn director_placement(
    conn: &Connection,
    fleet_id: i64,
) -> Result<Placement, CafleetError> {
    conn.query_row(
        &format!(
            "SELECT f.director_member_id, p.member_id, {} FROM fleets f
             LEFT JOIN member_placements p ON p.member_id=f.director_member_id
             WHERE f.fleet_id=?1",
            crate::broker::PLACEMENT_COLUMNS
        ),
        [fleet_id],
        |row| {
            read_director_id(row, 0)?;
            if row.get::<_, Option<i64>>(1)?.is_none() {
                return Ok(None);
            }
            Placement::from_row(row, 2).map(Some)
        },
    )
    .optional()?
    .flatten()
    .ok_or_else(|| missing_director_placement(fleet_id))
}

fn missing_director_placement(fleet_id: i64) -> CafleetError {
    CafleetError::App(format!(
        "fleet {fleet_id} has no recorded Director placement; re-create the fleet with 'cafleet fleet create'."
    ))
}

pub(crate) fn visit_live_director_placements(
    conn: &Connection,
    mut visit: impl FnMut(i64, i64, Placement, &rusqlite::Row<'_>) -> Result<(), CafleetError>,
) -> Result<(), CafleetError> {
    let mut statement = conn.prepare(&format!(
        "SELECT f.fleet_id, f.director_member_id, m.status, p.member_id, {}, s.*
         FROM fleets f
         LEFT JOIN members m ON m.member_id=f.director_member_id AND m.fleet_id=f.fleet_id
         LEFT JOIN member_placements p ON p.member_id=m.member_id
         LEFT JOIN director_sessions s ON s.fleet_id=f.fleet_id
         WHERE f.deleted_at IS NULL ORDER BY f.fleet_id",
        crate::broker::PLACEMENT_COLUMNS
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let fleet_id = row.get(0)?;
        let director = read_director_id(row, 1)?;
        if row.get::<_, Option<MemberStatus>>(2)? != Some(MemberStatus::Active) {
            continue;
        }
        if row.get::<_, Option<i64>>(3)?.is_none() {
            return Err(missing_director_placement(fleet_id));
        }
        visit(fleet_id, director, Placement::from_row(row, 4)?, row)?;
    }
    Ok(())
}

pub(crate) fn require_live_fleet(
    conn: &Connection,
    fleet_id: i64,
) -> Result<FleetRecord, CafleetError> {
    let fleet = require_fleet(conn, fleet_id)?;
    if fleet.deleted_at.is_some() {
        return Err(CafleetError::App(format!("fleet {fleet_id} is deleted")));
    }
    let director = fleet.director_member_id;
    let director_status: Option<MemberStatus> = conn
        .query_row(
            "SELECT status FROM members WHERE member_id=?1 AND fleet_id=?2",
            params![director, fleet_id],
            |row| row.get(0),
        )
        .optional()?;
    match director_status {
        Some(MemberStatus::Active) => Ok(fleet),
        _ => Err(CafleetError::App(format!(
            "fleet {fleet_id}'s root Director (member {director}) is not active."
        ))),
    }
}

pub(crate) fn list_fleets(conn: &Connection) -> Result<Vec<FleetSummary>, CafleetError> {
    let mut stmt = conn.prepare(
        "SELECT f.fleet_id, f.name, f.created_at, f.director_member_id,
            (SELECT COUNT(*) FROM members m WHERE m.fleet_id=f.fleet_id AND m.status='active')
         FROM fleets f WHERE f.deleted_at IS NULL ORDER BY f.created_at DESC, f.fleet_id DESC",
    )?;
    stmt.query_map([], |row| {
        Ok(FleetSummary {
            fleet_id: row.get(0)?,
            name: row.get(1)?,
            created_at: row.get(2)?,
            director_member_id: read_director_id(row, 3)?,
            member_count: row.get(4)?,
        })
    })?
    .collect::<Result<_, _>>()
    .map_err(crate::error::CafleetError::from)
}

pub(crate) fn delete_fleet_rows(
    tx: &Transaction<'_>,
    fleet_id: i64,
) -> Result<(usize, Option<i64>), CafleetError> {
    let fleet = require_fleet(tx, fleet_id)?;
    let detached = tx.execute(
        "UPDATE director_sessions SET fleet_id=NULL,observed_at=NULL,rows=NULL,columns=NULL,
         min_rows=NULL,min_columns=NULL,delivery_state=NULL,reason=NULL,message_id=NULL,
         last_uncertain_at=NULL,last_uncertain_message_id=NULL WHERE fleet_id=?1",
        [fleet_id],
    )?;
    let retired = if detached == 1 {
        crate::broker::retire_preview(tx, fleet.director_member_id, None)?
    } else {
        None
    };
    let now = now_stamp();
    tx.execute(
        "UPDATE fleets SET deleted_at=?1 WHERE fleet_id=?2 AND deleted_at IS NULL",
        params![now, fleet_id],
    )?;
    let deregistered_count = tx.execute(
        "UPDATE members SET status='deregistered' WHERE fleet_id=?1 AND status='active'",
        [fleet_id],
    )?;
    tx.execute("DELETE FROM member_placements WHERE member_id IN (SELECT member_id FROM members WHERE fleet_id=?1)", [fleet_id])?;
    Ok((deregistered_count, retired))
}

#[cfg(test)]
pub(crate) mod test_support {
    use rusqlite::Connection;

    pub(crate) fn create_fleet_fixture(conn: &mut Connection, name: &str) -> (i64, i64) {
        let fleet = crate::broker::fleets::register_fleet(conn, name, |_, _| {
            Ok(crate::broker::members::test_support::director_new_placement("%0"))
        })
        .unwrap();
        (fleet.fleet_id, fleet.director.member_id)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::create_fleet_fixture;
    use super::*;
    use crate::broker;
    use crate::broker::members::test_support::*;
    use crate::db::test_support::{initialized_file_conn, initialized_memory_conn};
    use crate::runtime::director_session::test_support::Launch;

    #[test]
    fn fleet_deletion_detaches_the_director_and_retires_an_unwritten_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let bound = launch.bind(&mut conn);
        let id = bound.director_id;
        let head = broker::send_message(&mut conn, id, id, "head").unwrap();
        let next = broker::send_message(&mut conn, id, id, "next").unwrap();
        let stamp = "2026-01-01T00:00:00Z";
        let sql = "UPDATE messages SET preview_total=2, preview_reserved_at=?1 WHERE message_id=?2";
        conn.execute(sql, params![stamp, head.message_id]).unwrap();
        let tx = conn.transaction().unwrap();
        let (_, retired) = delete_fleet_rows(&tx, bound.fleet_id).unwrap();
        tx.commit().unwrap();
        assert_eq!(retired, Some(head.message_id));
        assert!(launch.session.binding(&conn).unwrap().is_none());
        let settled = broker::get_message(&conn, head.message_id).unwrap();
        assert_eq!(settled.status, broker::MessageStatus::Uncertain);
        assert_eq!(settled.status_timestamp, stamp);
        assert_eq!(broker::get_message(&conn, next.message_id).unwrap(), next);
    }

    fn assert_empty_registry(conn: &Connection, case: &str) {
        for table in ["fleets", "members", "member_placements"] {
            let sql = format!("SELECT COUNT(*) FROM {table}");
            let count: i64 = conn.query_row(&sql, [], |row| row.get(0)).unwrap();
            assert_eq!(count, 0, "{case} {table}");
        }
    }

    #[test]
    fn unreadable_director_placement_rolls_back_registration() {
        let mut conn = initialized_memory_conn();
        conn.execute_batch(
            "CREATE TRIGGER corrupt AFTER INSERT ON member_placements BEGIN
             UPDATE member_placements SET backend=X'00' WHERE member_id=NEW.member_id;
             END;",
        )
        .unwrap();
        let error = register_fleet(&mut conn, "alpha", |_, _| Ok(director_new_placement("%0")))
            .unwrap_err();
        assert!(error.message().contains("backend"), "{error}");
        assert!(conn.is_autocommit());
        assert_empty_registry(&conn, "readback");
    }

    #[test]
    fn placement_decoding_rejects_invalid_backend_names_and_types() {
        let mut conn = initialized_memory_conn();
        let cases = [
            ("backend", "'unknown-multiplexer'"),
            ("backend", "X'FF'"),
            ("coding_agent", "'unknown-agent'"),
            ("coding_agent", "X'FF'"),
        ];
        for (field, value) in cases {
            let (fleet, member) = create_fleet_fixture(&mut conn, field);
            let original = director_placement(&conn, fleet).unwrap();
            conn.execute(
                &format!("UPDATE member_placements SET {field}={value} WHERE member_id=?1"),
                [member],
            )
            .unwrap();
            let error = director_placement(&conn, fleet).unwrap_err();
            let expected = format!("invalid stored value for member_placements.{field}");
            assert!(
                error.message().contains(&expected),
                "{field}={value}: {error}"
            );
            conn.execute(
                "UPDATE member_placements SET backend=?1, coding_agent=?2 WHERE member_id=?3",
                params![original.backend, original.coding_agent, member],
            )
            .unwrap();
            assert_eq!(
                director_placement(&conn, fleet).unwrap(),
                original,
                "{field}={value}"
            );
        }
    }

    #[test]
    fn failed_commit_preserves_the_primary_error_and_any_rollback_failure() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation::*};

        let cases = [("rollback succeeds", false), ("rollback denied", true)];
        for (name, deny) in cases {
            let mut conn = initialized_memory_conn();
            conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
                AuthAction::Transaction { operation: Unknown } => Authorization::Deny,
                AuthAction::Transaction {
                    operation: Rollback,
                } if deny => Authorization::Deny,
                _ => Authorization::Allow,
            }))
            .unwrap();
            let result = register_fleet(&mut conn, name, |_, _| Ok(director_new_placement("%0")));
            let message = result.unwrap_err().to_string();
            let errors = message.matches("not authorized").count();
            assert_eq!(errors, 1 + usize::from(deny), "{name} {message}");
            assert_eq!(message.contains("rolling back"), deny, "{name} {message}");
            assert_eq!(conn.is_autocommit(), !deny, "{name}");
            if deny {
                conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
                    .unwrap();
                conn.execute_batch("ROLLBACK").unwrap();
            }
            assert_empty_registry(&conn, name);
        }
    }

    #[test]
    fn fleet_listing_uses_time_then_id_and_counts_only_active_members() {
        let mut conn = initialized_memory_conn();
        let [a, b, c] = ["a", "b", "c"].map(|name| create_fleet_fixture(&mut conn, name).0);
        register(&mut conn, a, "live", None);
        let gone = register(&mut conn, c, "gone", None);
        deregister_member(&mut conn, gone).unwrap();
        let sql = "UPDATE fleets SET created_at=CASE fleet_id WHEN ?1 THEN '2026-01-02T00:00:00Z'
                   ELSE '2026-01-01T00:00:00Z' END";
        conn.execute(sql, [a]).unwrap();
        let rows = list_fleets(&conn).unwrap();
        let counts: Vec<_> = rows.iter().map(|r| (r.fleet_id, r.member_count)).collect();
        assert_eq!(counts, [(a, 2), (c, 1), (b, 1)]);
    }
}
