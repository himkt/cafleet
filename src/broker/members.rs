use crate::broker::MemberKind;
use crate::broker::MemberRecord;
use crate::broker::MemberStatus;
use crate::broker::Placement;
use crate::broker::RegisteredMember;
use crate::error::CafleetError;
use crate::multiplexer::layout::ColumnSide;
use crate::time::{now_stamp, parse_rfc3339};
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;

pub(crate) fn missing_run(member_id: i64) -> CafleetError {
    CafleetError::App(format!("member {member_id} has no recorded run"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlacementPane {
    pub(crate) mux_window_id: String,
    pub(crate) mux_window_name: String,
    pub(crate) mux_pane_id: String,
}

/// `pane: None` registers a pending placement whose window and pane are published later.
#[derive(Debug, Clone)]
pub(crate) struct NewPlacement {
    pub(crate) column_side: ColumnSide,
    pub(crate) backend: String,
    pub(crate) mux_session: String,
    pub(crate) window_ordinal: i64,
    pub(crate) coding_agent: String,
    pub(crate) mux_server: String,
    pub(crate) pane: Option<PlacementPane>,
}

impl NewPlacement {
    pub(crate) fn director(
        backend: String,
        mux_session: String,
        coding_agent: String,
        mux_server: String,
        pane: PlacementPane,
    ) -> Self {
        Self {
            backend,
            column_side: ColumnSide::Left,
            mux_session,
            window_ordinal: 0,
            coding_agent,
            mux_server,
            pane: Some(pane),
        }
    }
}

/// An overflow or Director window holding at least one active concrete ordinary member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OccupiedWindow {
    pub(crate) window_ordinal: i64,
    pub(crate) mux_window_id: String,
    pub(crate) mux_window_name: String,
    pub(crate) panes: Vec<String>,
}

pub(crate) fn last_window_ordinal(conn: &Connection, fleet_id: i64) -> Result<i64, CafleetError> {
    conn.query_row(
        "SELECT last_window_ordinal FROM fleets WHERE fleet_id=?1",
        [fleet_id],
        |row| row.get(0),
    )
    .map_err(CafleetError::from)
}

pub(crate) fn concrete_occupancy(
    conn: &Connection,
    fleet_id: i64,
) -> Result<Vec<OccupiedWindow>, CafleetError> {
    let mut stmt = conn.prepare(
        "SELECT p.window_ordinal, p.mux_window_id, p.mux_window_name, p.mux_pane_id,
                p.backend=d.backend AND p.mux_session=d.mux_session AND p.mux_server=d.mux_server
         FROM members m JOIN fleets f ON f.fleet_id=m.fleet_id
         JOIN member_placements p ON p.member_id=m.member_id
         JOIN member_placements d ON d.member_id=f.director_member_id
         WHERE m.fleet_id=?1 AND m.status='active' AND p.mux_pane_id IS NOT NULL
           AND f.director_member_id IS NOT m.member_id
         ORDER BY p.window_ordinal, m.member_id",
    )?;
    let rows = stmt.query_map([fleet_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, bool>(4)?,
        ))
    })?;
    let mut windows: Vec<OccupiedWindow> = Vec::new();
    for row in rows {
        let (window_ordinal, mux_window_id, mux_window_name, pane, session_matches) = row?;
        if !session_matches {
            return Err(CafleetError::App(format!(
                "window {mux_window_id} (ordinal {window_ordinal}) has a member outside the registered fleet session; inspect the placement with cafleet doctor"
            )));
        }
        if windows.last().map(|window| window.window_ordinal) != Some(window_ordinal) {
            windows.push(OccupiedWindow {
                window_ordinal,
                mux_window_id: mux_window_id.clone(),
                mux_window_name,
                panes: Vec::new(),
            });
        }
        let window = windows
            .last_mut()
            .expect("the row's window was just pushed");
        if window.mux_window_id != mux_window_id {
            return Err(CafleetError::App(format!(
                "window ordinal {window_ordinal} names both {} and {mux_window_id}; inspect the placement with cafleet doctor",
                window.mux_window_id
            )));
        }
        window.panes.push(pane);
    }
    Ok(windows)
}

pub(crate) fn window_member_ids(
    conn: &Connection,
    fleet_id: i64,
    window_ordinal: i64,
) -> Result<Vec<i64>, CafleetError> {
    let mut stmt = conn.prepare(
        "SELECT m.member_id
         FROM members m JOIN fleets f ON f.fleet_id=m.fleet_id
         JOIN member_placements p ON p.member_id=m.member_id
         WHERE m.fleet_id=?1 AND m.status='active' AND p.window_ordinal=?2
           AND f.director_member_id IS NOT m.member_id
         ORDER BY m.member_id",
    )?;
    stmt.query_map(params![fleet_id, window_ordinal], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()
        .map_err(CafleetError::from)
}

pub(crate) fn register_member_rows(
    conn: &Connection,
    fleet_id: i64,
    name: &str,
    description: &str,
    placement: &NewPlacement,
) -> Result<(RegisteredMember, i64), CafleetError> {
    let director_member_id =
        crate::broker::fleets::require_live_fleet(conn, fleet_id)?.director_member_id;
    let now = now_stamp();
    let member_id = insert_member_row(conn, fleet_id, name, description, &now)?;
    insert_placement_row(conn, member_id, placement)?;
    let member = RegisteredMember {
        member_id,
        name: name.into(),
        registered_at: now,
    };
    Ok((member, director_member_id))
}

pub(super) fn insert_member_row(
    conn: &Connection,
    fleet_id: i64,
    name: &str,
    description: &str,
    now: &str,
) -> Result<i64, CafleetError> {
    conn.query_row(
        "INSERT INTO members (fleet_id, name, status, registered_at, description)
         VALUES (?1, ?2, 'active', ?3, ?4) RETURNING member_id",
        params![fleet_id, name, now, description],
        |row| row.get(0),
    )
    .map_err(CafleetError::from)
}

pub(super) fn insert_placement_row(
    conn: &Connection,
    member_id: i64,
    placement: &NewPlacement,
) -> Result<(), CafleetError> {
    let pane = placement.pane.as_ref();
    conn.execute(
        "INSERT INTO member_placements
         (member_id, mux_session, mux_window_id, mux_window_name, window_ordinal,
          mux_pane_id, backend, mux_server, coding_agent, column_side)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            member_id,
            placement.mux_session,
            pane.map(|pane| &pane.mux_window_id),
            pane.map(|pane| &pane.mux_window_name),
            placement.window_ordinal,
            pane.map(|pane| &pane.mux_pane_id),
            placement.backend,
            placement.mux_server,
            placement.coding_agent,
            placement.column_side.as_str()
        ],
    )?;
    Ok(())
}

const MEMBER_FIELDS: usize = 5;

fn member_columns() -> String {
    format!(
        "m.member_id, m.fleet_id, m.name, f.director_member_id=m.member_id, m.description, {}",
        crate::broker::PLACEMENT_COLUMNS
    )
}

const MEMBER_FROM: &str = "FROM members m JOIN fleets f ON f.fleet_id=m.fleet_id
    JOIN member_placements p ON p.member_id=m.member_id";

fn member_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemberRecord> {
    let placement = Placement::from_row(row, MEMBER_FIELDS)?;
    Ok(MemberRecord {
        member_id: row.get(0)?,
        fleet_id: row.get(1)?,
        name: row.get(2)?,
        registered_at: placement.created_at.clone(),
        description: crate::db::column(row, 4, "members.description")?,
        kind: if row.get(3)? {
            MemberKind::Director
        } else {
            MemberKind::Member
        },
        placement,
        runtime: None,
    })
}

pub(crate) fn get_member(
    conn: &Connection,
    member_id: i64,
    fleet_id: i64,
) -> Result<Option<MemberRecord>, CafleetError> {
    crate::broker::fleets::require_live_fleet(conn, fleet_id)?;
    let mut member = conn
        .query_row(
            &format!(
                "SELECT {} {MEMBER_FROM}
                 WHERE m.member_id=?1 AND m.fleet_id=?2 AND m.status='active'",
                member_columns()
            ),
            params![member_id, fleet_id],
            member_row,
        )
        .optional()?;
    if let Some(member) = &mut member {
        member.runtime = crate::broker::runtime::member_runtime(conn, member_id)?;
    }
    Ok(member)
}

pub(crate) fn member_fleet_status(
    conn: &Connection,
    member_id: i64,
) -> Result<Option<(i64, MemberStatus)>, CafleetError> {
    conn.query_row(
        "SELECT fleet_id, status FROM members WHERE member_id=?1",
        [member_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .map_err(CafleetError::from)
}

pub(crate) fn active_member_fleet(
    conn: &Connection,
    member_id: i64,
) -> Result<Option<i64>, CafleetError> {
    Ok(member_fleet_status(conn, member_id)?
        .filter(|(_, status)| *status == MemberStatus::Active)
        .map(|(fleet_id, _)| fleet_id))
}

pub(crate) fn deregister_member_rows(
    conn: &Connection,
    member_id: i64,
) -> Result<bool, CafleetError> {
    let is_root: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fleets \
             WHERE director_member_id=?1 AND deleted_at IS NULL)",
        [member_id],
        |row| row.get(0),
    )?;
    if is_root {
        return Err(CafleetError::App(
            "cannot deregister the root Director; use 'cafleet fleet delete' instead".to_string(),
        ));
    }
    let changed = conn.execute(
        "UPDATE members SET status=?2 WHERE member_id=?1 AND status='active'",
        params![member_id, MemberStatus::Deregistered.as_str()],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    conn.execute(
        "DELETE FROM member_placements WHERE member_id=?1",
        [member_id],
    )?;
    Ok(true)
}

pub(crate) fn list_members(
    conn: &Connection,
    fleet_id: i64,
) -> Result<Vec<MemberRecord>, CafleetError> {
    crate::broker::fleets::require_live_fleet(conn, fleet_id)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT {} {MEMBER_FROM}
         WHERE m.fleet_id=?1 AND m.status='active'
         ORDER BY m.member_id",
        member_columns()
    ))?;
    stmt.query_map([fleet_id], member_row)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(CafleetError::from)
}

pub(crate) struct MemberActivity {
    pub(crate) member: MemberRecord,
    pub(crate) last_sent: Option<String>,
    pub(crate) last_recv: Option<String>,
    pub(crate) idle: Option<i64>,
}

pub(crate) fn member_activity(
    conn: &Connection,
    fleet_id: i64,
) -> Result<Vec<MemberActivity>, CafleetError> {
    crate::broker::fleets::require_live_fleet(conn, fleet_id)?;
    let now = jiff::Timestamp::now();
    let mut stmt = conn.prepare(&format!(
        "SELECT {},
          (SELECT MAX(created_at) FROM messages WHERE from_member_id=m.member_id) AS last_sent,
          (SELECT MAX(created_at) FROM messages WHERE to_member_id=m.member_id) AS last_recv
          {MEMBER_FROM} WHERE m.fleet_id=?1 AND m.status='active' ORDER BY m.member_id",
        member_columns()
    ))?;
    let rows = stmt.query_map([fleet_id], |row| {
        Ok((
            member_row(row)?,
            row.get::<_, Option<String>>("last_sent")?,
            row.get::<_, Option<String>>("last_recv")?,
        ))
    })?;
    rows.map(|row| {
        let (member, last_sent, last_recv) = row?;
        let mut latest = None;
        for stamp in last_sent.iter().chain(&last_recv) {
            let time = parse_rfc3339(stamp)
                .map_err(|_| CafleetError::InvalidStoredValue {
                    field: "messages.created_at".into(),
                    value: stamp.clone(),
                })?
                .utc_since_epoch;
            latest = Some(time.max(latest.unwrap_or(time)));
        }
        let idle = latest.map(|t| (now.as_duration() - t).as_secs().max(0));
        Ok(MemberActivity {
            member,
            last_sent,
            last_recv,
            idle,
        })
    })
    .collect()
}

pub(crate) fn active_member(
    conn: &Connection,
    member_id: i64,
) -> Result<MemberRecord, CafleetError> {
    let missing = || CafleetError::App(format!("Member {member_id} not found"));
    let fleet_id = crate::broker::active_member_fleet(conn, member_id)?.ok_or_else(missing)?;
    crate::broker::get_member(conn, member_id, fleet_id)?.ok_or_else(missing)
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::broker::members::*;
    use rusqlite::TransactionBehavior;

    pub(crate) fn register_member(
        conn: &mut Connection,
        fleet_id: i64,
        name: &str,
        placement: &NewPlacement,
    ) -> Result<RegisteredMember, CafleetError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (member, _) = register_member_rows(&tx, fleet_id, name, "", placement)?;
        tx.commit()?;
        Ok(member)
    }

    pub(crate) fn deregister_member(
        conn: &mut Connection,
        member_id: i64,
    ) -> Result<bool, CafleetError> {
        let tx = conn.transaction()?;
        let changed = deregister_member_rows(&tx, member_id)?;
        tx.commit()?;
        Ok(changed)
    }

    pub(crate) const TEST_WINDOW_ID: &str = "@1";
    pub(crate) const TEST_WINDOW_NAME: &str = "main";

    pub(crate) fn placement(pane: Option<&str>) -> NewPlacement {
        NewPlacement {
            backend: "tmux".into(),
            column_side: ColumnSide::Left,
            mux_session: "main".into(),
            window_ordinal: 0,
            coding_agent: "claude".into(),
            mux_server: "/nonexistent/cafleet-test/tmux.sock".into(),
            pane: pane.map(|id| PlacementPane {
                mux_window_id: TEST_WINDOW_ID.into(),
                mux_window_name: TEST_WINDOW_NAME.into(),
                mux_pane_id: id.into(),
            }),
        }
    }

    pub(crate) fn director_new_placement(pane: &str) -> NewPlacement {
        placement(Some(pane))
    }

    pub(crate) fn register_in_slot(
        conn: &mut Connection,
        fleet: i64,
        name: &str,
        window_ordinal: i64,
        concrete: Option<(&str, &str, &str)>,
    ) -> i64 {
        let placement = NewPlacement {
            window_ordinal,
            pane: concrete.map(|(window_id, window_name, pane_id)| PlacementPane {
                mux_window_id: window_id.into(),
                mux_window_name: window_name.into(),
                mux_pane_id: pane_id.into(),
            }),
            ..placement(None)
        };
        register_member(conn, fleet, name, &placement)
            .unwrap()
            .member_id
    }

    pub(crate) fn register(
        conn: &mut Connection,
        fleet: i64,
        name: &str,
        pane: Option<&str>,
    ) -> i64 {
        register_member(conn, fleet, name, &placement(pane))
            .unwrap()
            .member_id
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{deregister_member, register, register_in_slot};
    use super::*;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::{get_message, send_message};
    use crate::db::test_support::initialized_memory_conn;

    #[test]
    fn deregistration_is_fleet_scoped_and_keeps_history() {
        let mut conn = initialized_memory_conn();
        let (fleet, root) = create_fleet_fixture(&mut conn, "alpha");
        let (other, _) = create_fleet_fixture(&mut conn, "other");
        let worker = register(&mut conn, fleet, "worker", Some("%2"));
        let sent = send_message(&mut conn, root, worker, "history").unwrap();
        assert_eq!(active_member(&conn, worker).unwrap().member_id, worker);
        assert!(get_member(&conn, worker, other).unwrap().is_none());
        assert!(deregister_member(&mut conn, root).is_err());
        assert!(deregister_member(&mut conn, worker).unwrap());
        let status = member_fleet_status(&conn, worker).unwrap();
        assert_eq!(status, Some((fleet, MemberStatus::Deregistered)));
        let sql = "SELECT COUNT(*) FROM member_placements WHERE member_id=?1";
        let count: i64 = conn.query_row(sql, [worker], |row| row.get(0)).unwrap();
        assert_eq!(count, 0);
        assert_eq!(get_message(&conn, sent.message_id).unwrap(), sent);
        let inactive = active_member(&conn, worker).unwrap_err();
        assert_eq!(inactive.message(), format!("Member {worker} not found"));
        conn.execute(
            "UPDATE members SET status='corrupt' WHERE member_id=?1",
            [worker],
        )
        .unwrap();
        assert!(matches!(
            active_member(&conn, worker),
            Err(CafleetError::InvalidStoredValue { field, value })
                if field == "members.status" && value == "corrupt"
        ));
    }

    #[test]
    fn pending_members_belong_to_the_window_without_occupying_panes() {
        let mut conn = initialized_memory_conn();
        let (fleet, _) = create_fleet_fixture(&mut conn, "layout");
        let (other, _) = create_fleet_fixture(&mut conn, "other");
        register(&mut conn, other, "foreign", Some("%4"));
        let first = register(&mut conn, fleet, "first", Some("%3"));
        let pending = register(&mut conn, fleet, "pending", None);
        let second = register(&mut conn, fleet, "second", Some("%2"));
        register_in_slot(&mut conn, fleet, "overflow", 1, None);
        let windows = concrete_occupancy(&conn, fleet).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].panes, ["%3", "%2"]);
        let ids = window_member_ids(&conn, fleet, 0).unwrap();
        assert_eq!(ids, [first, pending, second]);
    }
}
