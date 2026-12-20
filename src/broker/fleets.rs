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
            director_member_id: row
                .get::<_, Option<i64>>(4)?
                .expect("a committed fleet records its root Director"),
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
            "SELECT {} FROM fleets f JOIN member_placements p ON p.member_id=f.director_member_id
             WHERE f.fleet_id=?1",
            crate::broker::PLACEMENT_COLUMNS
        ),
        [fleet_id],
        |row| Placement::from_row(row, 0),
    )
    .optional()?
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
        let director = row
            .get::<_, Option<i64>>(1)?
            .expect("a committed fleet records its root Director");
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
            director_member_id: row
                .get::<_, Option<i64>>(3)?
                .expect("a committed fleet records its root Director"),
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
        crate::broker::retire_preview(tx, fleet.director_member_id)?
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
    use crate::broker;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::fleets::*;
    use crate::broker::members::test_support::director_new_placement;
    use crate::broker::members::test_support::register;
    use crate::db::test_support::initialized_memory_conn;
    use crate::multiplexer::layout::ColumnSide;

    fn assert_empty_registry(conn: &Connection, case: &str) {
        for table in ["fleets", "members", "member_placements"] {
            let count: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "{case}: {table}");
        }
    }

    #[test]
    fn preview_reservation_fleet_deletion_retires_the_dead_director_binding() {
        use crate::db::test_support::initialized_file_conn;
        use crate::runtime::director_session::test_support::Launch;

        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let bound = launch.bind(&mut conn);
        let director = bound.director_id;
        let head = broker::send_message(&mut conn, director, director, "head").unwrap();
        let follow_up = broker::send_message(&mut conn, director, director, "follow-up").unwrap();
        let reserved_at = broker::MessageRecord::FIXTURE_STAMP;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        broker::PreviewReservation {
            recipient: director,
            message_id: head.message_id,
            total: 2,
            written: 0,
        }
        .reserve(&tx, reserved_at)
        .unwrap();
        tx.commit().unwrap();
        launch.stop_native();
        let changed = conn.execute(
            "UPDATE director_sessions SET runner_pid=native_pid,runner_started_at=native_started_at WHERE fleet_id=?1",
            [bound.fleet_id],
        )
        .unwrap();
        assert_eq!(changed, 1);

        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        delete_fleet_rows(&tx, bound.fleet_id).unwrap();
        tx.commit().unwrap();

        let binding: Option<i64> = conn
            .query_row("SELECT fleet_id FROM director_sessions", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(binding, None);
        let settled = broker::get_message(&conn, head.message_id).unwrap();
        assert_eq!(settled.status, broker::MessageStatus::Uncertain);
        assert_eq!(settled.status_timestamp, reserved_at);
        assert_eq!(
            broker::get_message(&conn, follow_up.message_id).unwrap(),
            follow_up
        );
    }

    #[test]
    fn registration_is_atomic_at_every_stage_and_preserves_identity() {
        for trigger in [
            "BEFORE INSERT ON fleets",
            "BEFORE INSERT ON members",
            "BEFORE INSERT ON member_placements",
            "BEFORE UPDATE OF director_member_id ON fleets",
        ] {
            let mut conn = initialized_memory_conn();
            conn.execute_batch(&format!("CREATE TRIGGER fail_registration {trigger} BEGIN SELECT RAISE(ABORT, 'registration failure'); END;")).unwrap();
            let mut calls = 0;
            let error = register_fleet(&mut conn, "alpha", |_, fleet_id| {
                assert_eq!(fleet_id, 1);
                calls += 1;
                Ok(director_new_placement("%0"))
            })
            .unwrap_err();
            assert!(error.message().contains("registration failure"), "{error}");
            assert_eq!(
                calls,
                usize::from(trigger != "BEFORE INSERT ON fleets"),
                "{trigger}"
            );
            assert!(conn.is_autocommit());
            assert_empty_registry(&conn, trigger);
            conn.execute_batch("DROP TRIGGER fail_registration")
                .unwrap();
            let (fleet, director) = create_fleet_fixture(&mut conn, "alpha");
            assert_eq!((fleet, director), (1, 1));
            let stored = get_fleet(&conn, fleet).unwrap().unwrap();
            assert_eq!(stored.director_member_id, director);
            let member = broker::get_member(&conn, director, fleet).unwrap().unwrap();
            assert_eq!(member.kind, crate::broker::MemberKind::Director);
            assert_eq!(member.placement.mux_pane_id.as_deref(), Some("%0"));
            assert_eq!(stored.created_at, member.registered_at, "{trigger}");
            assert_eq!(
                member.registered_at, member.placement.created_at,
                "{trigger}"
            );
        }
    }

    #[test]
    fn placement_factory_receives_the_allocated_id_once_and_preserves_existing_names() {
        let mut conn = initialized_memory_conn();
        let (legacy, _) = create_fleet_fixture(&mut conn, "legacy");
        let mut seen = Vec::new();
        let created = register_fleet(&mut conn, "alpha", |_, fleet_id| {
            seen.push(fleet_id);
            let mut placement = director_new_placement("%5");
            placement.pane.as_mut().unwrap().mux_window_name = format!("cafleet-{fleet_id}-0");
            Ok(placement)
        })
        .unwrap();
        assert_eq!(seen, [2]);
        assert_eq!(created.fleet_id, 2);
        assert_eq!(created.director.name, "Director");
        assert_eq!(
            created.director.placement.mux_window_name.as_deref(),
            Some("cafleet-2-0")
        );
        assert_eq!(
            director_placement(&conn, created.fleet_id).unwrap(),
            created.director.placement
        );
        assert_eq!(
            director_placement(&conn, legacy)
                .unwrap()
                .mux_window_name
                .as_deref(),
            Some("main")
        );
        assert!(conn.is_autocommit());
    }

    #[test]
    fn placement_factory_failure_rolls_back_registration_and_allows_id_reuse() {
        let mut conn = initialized_memory_conn();
        let mut calls = 0;
        let error = register_fleet(&mut conn, "alpha", |_, fleet_id| {
            assert_eq!(fleet_id, 1);
            calls += 1;
            Err(CafleetError::App("placement factory failure".into()))
        })
        .unwrap_err();
        assert_eq!(calls, 1);
        assert!(error.message().contains("placement factory failure"));
        assert!(conn.is_autocommit());
        assert_empty_registry(&conn, "factory failure");
        assert_eq!(create_fleet_fixture(&mut conn, "retry").0, 1);
    }

    #[test]
    fn registration_asserts_the_director_placement_contract() {
        let mut missing_pane = director_new_placement("%0");
        missing_pane.pane = None;
        let mut overflow = director_new_placement("%0");
        overflow.window_ordinal = 1;
        let mut right = director_new_placement("%0");
        right.column_side = ColumnSide::Right;
        let cases = [
            ("missing pane", missing_pane),
            ("overflow window", overflow),
            ("right column", right),
        ];
        for (name, placement) in cases {
            let mut conn = initialized_memory_conn();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                register_fleet(&mut conn, "alpha", |_, _| Ok(placement))
            }));
            assert!(result.is_err(), "{name}");
            assert!(conn.is_autocommit(), "{name}");
            assert_empty_registry(&conn, name);
        }
    }

    #[test]
    fn transaction_acquisition_failure_keeps_the_placement_factory_uninvoked() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};

        let mut conn = initialized_memory_conn();
        conn.authorizer(Some(|context: AuthContext<'_>| {
            if matches!(
                context.action,
                AuthAction::Transaction {
                    operation: TransactionOperation::Begin
                }
            ) {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }))
        .unwrap();
        let result = register_fleet(&mut conn, "alpha", |_, _| {
            panic!("a transaction is acquired before invoking the placement factory")
        });
        conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        let error = result.unwrap_err();
        assert!(error.message().contains("not authorized"), "{error}");
        assert!(conn.is_autocommit());
        assert_empty_registry(&conn, "begin denied");
    }

    #[test]
    fn placement_failure_and_rollback_failure_both_remain_visible() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};

        let mut conn = initialized_memory_conn();
        conn.authorizer(Some(|context: AuthContext<'_>| {
            if matches!(
                context.action,
                AuthAction::Transaction {
                    operation: TransactionOperation::Rollback
                }
            ) {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }))
        .unwrap();
        let result = register_fleet(&mut conn, "alpha", |_, _| {
            Err(CafleetError::App("placement factory failure".into()))
        });
        let transaction_open = !conn.is_autocommit();
        conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        if transaction_open {
            conn.execute_batch("ROLLBACK").unwrap();
        }
        let error = result.unwrap_err();
        assert!(
            error.message().contains("placement factory failure"),
            "{error}"
        );
        assert!(error.message().contains("not authorized"), "{error}");
        assert!(transaction_open);
        assert_empty_registry(&conn, "rollback denied");
    }

    #[test]
    fn result_construction_failure_rolls_back_before_any_commit_attempt() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut conn = initialized_memory_conn();
        let commits = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&commits);
        conn.commit_hook(Some(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            false
        }))
        .unwrap();
        conn.authorizer(Some(|context: AuthContext<'_>| {
            if matches!(
                context.action,
                AuthAction::Read {
                    table_name: "member_placements",
                    column_name: "backend"
                }
            ) {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }))
        .unwrap();
        let result = register_fleet(&mut conn, "alpha", |_, _| Ok(director_new_placement("%0")));
        conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        conn.commit_hook(None::<fn() -> bool>).unwrap();
        let error = result.unwrap_err();
        assert!(error.message().contains("prohibited"), "{error}");
        assert_eq!(commits.load(Ordering::SeqCst), 0);
        assert!(conn.is_autocommit());
        assert_empty_registry(&conn, "readback denied");
    }

    #[test]
    fn a_failed_commit_resolves_an_active_transaction_and_preserves_rollback_errors() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
        use std::sync::{Arc, Mutex};

        for deny_rollback in [false, true] {
            let mut conn = initialized_memory_conn();
            let attempts = Arc::new(Mutex::new(Vec::new()));
            let observed = Arc::clone(&attempts);
            conn.authorizer(Some(move |context: AuthContext<'_>| match context.action {
                AuthAction::Transaction {
                    operation: TransactionOperation::Unknown,
                } => {
                    observed.lock().unwrap().push("commit");
                    Authorization::Deny
                }
                AuthAction::Transaction {
                    operation: TransactionOperation::Rollback,
                } => {
                    observed.lock().unwrap().push("rollback");
                    if deny_rollback {
                        Authorization::Deny
                    } else {
                        Authorization::Allow
                    }
                }
                _ => Authorization::Allow,
            }))
            .unwrap();
            let result =
                register_fleet(&mut conn, "alpha", |_, _| Ok(director_new_placement("%0")));
            let transaction_open = !conn.is_autocommit();
            conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
                .unwrap();
            if transaction_open {
                conn.execute_batch("ROLLBACK").unwrap();
            }
            let error = result.unwrap_err();
            let diagnostic = error.message();
            assert!(diagnostic.contains("not authorized"), "{diagnostic}");
            let attempts = attempts.lock().unwrap();
            assert_eq!(attempts.first(), Some(&"commit"));
            assert!(attempts[1..].contains(&"rollback"), "{attempts:?}");
            assert_eq!(transaction_open, deny_rollback);
            if deny_rollback {
                assert!(
                    diagnostic.to_lowercase().contains("rollback")
                        || diagnostic.contains("rolling back"),
                    "{diagnostic}"
                );
                assert!(
                    diagnostic.matches("not authorized").count() >= 2,
                    "{diagnostic}"
                );
            }
            assert_empty_registry(&conn, &format!("deny_rollback={deny_rollback}"));
        }
    }

    #[test]
    fn a_failed_commit_with_an_ended_transaction_reports_an_unconfirmed_outcome() {
        let mut conn = initialized_memory_conn();
        conn.commit_hook(Some(|| true)).unwrap();
        let result = register_fleet(&mut conn, "alpha", |_, _| Ok(director_new_placement("%0")));
        conn.commit_hook(None::<fn() -> bool>).unwrap();
        let error = result.unwrap_err();
        assert!(error.message().contains("unconfirmed"), "{error}");
        assert!(conn.is_autocommit());
        assert_empty_registry(&conn, "commit hook");
    }

    #[test]
    fn fleet_listing_uses_time_then_id_and_counts_only_active_members() {
        let mut conn = initialized_memory_conn();
        let (first, _) = create_fleet_fixture(&mut conn, "first");
        let (second, _) = create_fleet_fixture(&mut conn, "second");
        let (third, _) = create_fleet_fixture(&mut conn, "third");
        let worker = register(&mut conn, first, "worker", None);
        conn.execute("UPDATE fleets SET created_at='2026-01-01T00:00:00Z'", [])
            .unwrap();
        conn.execute(
            "UPDATE fleets SET created_at='2026-01-02T00:00:00Z' WHERE fleet_id=?1",
            [first],
        )
        .unwrap();
        let rows = list_fleets(&conn).unwrap();
        assert_eq!(
            rows.iter().map(|row| row.fleet_id).collect::<Vec<_>>(),
            [first, third, second]
        );
        assert_eq!(rows[0].member_count, 2);
        crate::broker::members::test_support::deregister_member(&mut conn, worker).unwrap();
        assert_eq!(list_fleets(&conn).unwrap()[0].member_count, 1);
        let tx = conn.transaction().unwrap();
        delete_fleet_rows(&tx, second).unwrap();
        tx.commit().unwrap();
        assert_eq!(list_fleets(&conn).unwrap().len(), 2);
        assert!(
            get_fleet(&conn, second)
                .unwrap()
                .unwrap()
                .deleted_at
                .is_some()
        );
        assert!(get_fleet(&conn, 999).unwrap().is_none());
    }

    #[test]
    fn require_live_fleet_refuses_a_deleted_fleet_or_an_inactive_root_director() {
        let mut conn = initialized_memory_conn();
        let (fleet, director) = create_fleet_fixture(&mut conn, "alpha");
        assert_eq!(require_live_fleet(&conn, fleet).unwrap().fleet_id, fleet);
        for (damage, expected) in [
            (
                format!("UPDATE members SET status='deregistered' WHERE member_id={director}"),
                format!("fleet {fleet}'s root Director (member {director}) is not active."),
            ),
            (
                "UPDATE fleets SET deleted_at='2026-01-01T00:00:00Z'".to_owned(),
                format!("fleet {fleet} is deleted"),
            ),
        ] {
            conn.execute_batch("SAVEPOINT damage").unwrap();
            conn.execute_batch(&damage).unwrap();
            assert_eq!(
                require_live_fleet(&conn, fleet).unwrap_err().message(),
                expected,
                "{damage}"
            );
            conn.execute_batch("ROLLBACK TO damage; RELEASE damage")
                .unwrap();
        }
    }

    #[test]
    fn director_placement_reads_the_recorded_director_pane_and_server() {
        let mut conn = initialized_memory_conn();
        let (fleet, _) = create_fleet_fixture(&mut conn, "alpha");
        register(&mut conn, fleet, "worker", Some("%5"));
        let expected = director_new_placement("%0");
        let recorded = director_placement(&conn, fleet).unwrap();
        assert_eq!(
            (
                recorded.backend.as_str(),
                recorded.mux_session.as_str(),
                recorded.mux_window_id.as_deref(),
                recorded.mux_window_name.as_deref(),
                recorded.window_ordinal,
                recorded.column_side,
                recorded.mux_pane_id.as_deref(),
                recorded.coding_agent.as_str(),
                recorded.mux_server.as_str(),
            ),
            (
                expected.backend.as_str(),
                expected.mux_session.as_str(),
                Some("@1"),
                Some("main"),
                0,
                ColumnSide::Left,
                Some("%0"),
                expected.coding_agent.as_str(),
                expected.mux_server.as_str(),
            )
        );
        assert_eq!(
            director_placement(&conn, 999).unwrap_err().message(),
            "fleet 999 has no recorded Director placement; re-create the fleet with 'cafleet fleet create'."
        );
    }

    #[test]
    fn bootstrap_records_the_director_window_as_ordinal_zero_left_and_starts_the_ordinal_at_zero() {
        let mut conn = initialized_memory_conn();
        let director = NewPlacement::director(
            "herdr".into(),
            "w4".into(),
            "codex".into(),
            "work".into(),
            crate::broker::members::PlacementPane {
                mux_window_id: "w4:t1".into(),
                mux_window_name: "agents".into(),
                mux_pane_id: "w4:p3N".into(),
            },
        );
        assert_eq!(
            (director.window_ordinal, director.column_side),
            (0, ColumnSide::Left)
        );
        let fleet = register_fleet(&mut conn, "alpha", |_, _| Ok(director)).unwrap();
        let placement = &fleet.director.placement;
        assert_eq!(
            (
                placement.window_ordinal,
                placement.column_side,
                placement.mux_window_id.as_deref(),
                placement.mux_window_name.as_deref(),
                placement.mux_pane_id.as_deref(),
            ),
            (
                0,
                ColumnSide::Left,
                Some("w4:t1"),
                Some("agents"),
                Some("w4:p3N")
            )
        );
        assert_eq!(
            conn.query_row(
                "SELECT last_window_ordinal FROM fleets WHERE fleet_id=?1",
                [fleet.fleet_id],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }
}
