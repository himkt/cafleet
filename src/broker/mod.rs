pub(crate) use crate::broker::fleets::*;
pub(crate) use crate::broker::members::*;
pub(crate) use crate::broker::messaging::*;
pub(crate) mod fleets;
pub(crate) mod members;
pub(crate) mod messaging;
pub(crate) mod runtime;

use crate::db::{column, invalid_column};

macro_rules! stored_enum {
    (values $name:ident, $field:literal, {$($variant:ident => $wire:literal),+ $(,)?}) => {
        stored_enum!(@enum $name, $field, {$($variant => $wire),+});
        impl $name {
            pub(crate) const VALUES: &'static [&'static str] = &[$($wire),+];
        }
    };
    (@enum $name:ident, $field:literal, {$($variant:ident => $wire:literal),+}) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub(crate) enum $name { $(#[serde(rename = $wire)] $variant),+ }
        impl $name {
            pub(crate) fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }
        }
        impl TryFrom<&str> for $name {
            type Error = $crate::error::CafleetError;
            fn try_from(value: &str) -> ::std::result::Result<Self, Self::Error> {
                value.parse()
            }
        }
        impl ::std::str::FromStr for $name {
            type Err = $crate::error::CafleetError;
            fn from_str(value: &str) -> ::std::result::Result<Self, Self::Err> {
                match value {
                    $($wire => Ok(Self::$variant),)+
                    _ => Err($crate::error::CafleetError::InvalidStoredValue {
                        field: $field.into(), value: value.into(),
                    }),
                }
            }
        }
        impl rusqlite::types::FromSql for $name {
            fn column_result(
                value: rusqlite::types::ValueRef<'_>,
            ) -> rusqlite::types::FromSqlResult<Self> {
                Self::try_from(value.as_str()?)
                    .map_err(|error| rusqlite::types::FromSqlError::Other(Box::new(error)))
            }
        }
    };
    ($name:ident, $field:literal, {$($variant:ident => $wire:literal),+ $(,)?}) => {
        stored_enum!(@enum $name, $field, {$($variant => $wire),+});
    };
}

pub(crate) use stored_enum;

stored_enum!(MemberStatus, "members.status", {Active => "active", Deregistered => "deregistered"});
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemberKind {
    Director,
    Member,
}

impl MemberKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Director => "director",
            Self::Member => "member",
        }
    }
}
stored_enum!(MessageStatus, "messages.status_state", {
    Queued => "queued",
    Sent => "sent",
    Uncertain => "uncertain",
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(crate) backend: String,
    pub(crate) mux_session: String,
    pub(crate) mux_window_id: Option<String>,
    pub(crate) mux_window_name: Option<String>,
    pub(crate) window_ordinal: i64,
    pub(crate) column_side: crate::multiplexer::layout::ColumnSide,
    pub(crate) mux_pane_id: Option<String>,
    pub(crate) coding_agent: String,
    pub(crate) created_at: String,
    pub(crate) mux_server: String,
}

/// The columns [`Placement::from_row`] reads from placement `p` and member `m`.
pub(crate) const PLACEMENT_COLUMNS: &str = "p.backend, p.mux_session, p.mux_window_id, p.mux_window_name, p.window_ordinal, p.mux_pane_id, p.coding_agent, m.registered_at, p.mux_server, p.column_side";

impl Placement {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<Self> {
        let placement = Self {
            backend: read_placement_name(row, offset, "member_placements.backend", |name| {
                crate::multiplexer::MuxBackend::parse(name).is_ok()
            })?,
            mux_session: column(row, offset + 1, "member_placements.mux_session")?,
            mux_window_id: column(row, offset + 2, "member_placements.mux_window_id")?,
            mux_window_name: column(row, offset + 3, "member_placements.mux_window_name")?,
            window_ordinal: row.get(offset + 4)?,
            column_side: row.get(offset + 9)?,
            mux_pane_id: column(row, offset + 5, "member_placements.mux_pane_id")?,
            coding_agent: read_placement_name(
                row,
                offset + 6,
                "member_placements.coding_agent",
                |name| crate::coding_agent::coding_agent(name).is_some(),
            )?,
            created_at: column(row, offset + 7, "members.registered_at")?,
            mux_server: column(row, offset + 8, "member_placements.mux_server")?,
        };
        let present = placement.mux_pane_id.is_some();
        if placement.mux_window_id.is_some() != present
            || placement.mux_window_name.is_some() != present
        {
            return Err(invalid_column(
                offset + 5,
                rusqlite::types::Type::Null,
                "member_placements.pane",
                "unexpected SQLite value".into(),
            ));
        }
        Ok(placement)
    }

    pub(crate) fn concrete_window_id(&self) -> &str {
        self.mux_window_id
            .as_deref()
            .expect("a concrete placement records its window")
    }
}

fn read_placement_name(
    row: &rusqlite::Row<'_>,
    index: usize,
    field: &str,
    recognized: impl FnOnce(&str) -> bool,
) -> rusqlite::Result<String> {
    let value: String = column(row, index, field)?;
    if recognized(&value) {
        return Ok(value);
    }
    Err(invalid_column(
        index,
        rusqlite::types::Type::Text,
        field,
        value,
    ))
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MemberRecord {
    pub(crate) description: String,
    pub(crate) member_id: i64,
    pub(crate) fleet_id: i64,
    pub(crate) name: String,
    pub(crate) registered_at: String,
    pub(crate) kind: MemberKind,
    pub(crate) placement: Placement,
    pub(crate) runtime: Option<crate::broker::runtime::RuntimeSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegisteredMember {
    pub(crate) member_id: i64,
    pub(crate) name: String,
    pub(crate) registered_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MessageRecord {
    pub(crate) message_id: i64,
    pub(crate) from_member_id: i64,
    pub(crate) to_member_id: i64,
    pub(crate) created_at: String,
    pub(crate) status: MessageStatus,
    pub(crate) status_timestamp: String,
    pub(crate) text: String,
}

#[cfg(test)]
impl MessageRecord {
    pub(crate) const FIXTURE_STAMP: &str = "2026-10-25T01:00:00.000000+00:00";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FleetRecord {
    pub(crate) fleet_id: i64,
    pub(crate) name: String,
    pub(crate) created_at: String,
    pub(crate) deleted_at: Option<String>,
    pub(crate) director_member_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FleetSummary {
    pub(crate) fleet_id: i64,
    pub(crate) name: String,
    pub(crate) created_at: String,
    pub(crate) director_member_id: i64,
    pub(crate) member_count: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CreatedFleet {
    pub(crate) fleet_id: i64,
    pub(crate) name: String,
    pub(crate) created_at: String,
    pub(crate) director: MemberRecord,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeletedFleet {
    pub(crate) fleet_id: i64,
    pub(crate) deregistered_count: usize,
    pub(crate) members: Vec<DeletedMember>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeletedMember {
    pub(crate) member_id: i64,
    pub(crate) pane_status: String,
}

#[cfg(test)]
mod tests {
    use super::{PLACEMENT_COLUMNS, Placement, fleets::test_support::create_fleet_fixture};
    use crate::db::test_support::initialized_memory_conn;
    use crate::error::CafleetError;

    #[test]
    fn placement_decoding_names_invalid_utf8_text_fields() {
        let mut conn = initialized_memory_conn();
        let read = |conn: &rusqlite::Connection, member| {
            conn.query_row(
                &format!(
                    "SELECT {PLACEMENT_COLUMNS} FROM member_placements p
                     JOIN members m USING (member_id) WHERE p.member_id=?1"
                ),
                [member],
                |row| Placement::from_row(row, 0),
            )
            .map_err(CafleetError::from)
        };
        let (fleet, control) = create_fleet_fixture(&mut conn, "decode controls");
        let stamp = "registered-λ\r\n";
        conn.execute(
            "UPDATE members SET registered_at=?1 WHERE member_id=?2",
            (stamp, control),
        )
        .unwrap();
        conn.execute(
            "UPDATE member_placements SET mux_session='session-λ', mux_window_id='@4',
             mux_window_name='', mux_pane_id='%5', mux_server='/tmp/server-λ'
             WHERE member_id=?1",
            [control],
        )
        .unwrap();
        let mut expected = read(&conn, control).unwrap();
        assert_eq!(
            (
                expected.mux_session.as_str(),
                expected.mux_window_id.as_deref(),
                expected.mux_window_name.as_deref(),
                expected.mux_pane_id.as_deref(),
                expected.mux_server.as_str(),
            ),
            (
                "session-λ",
                Some("@4"),
                Some(""),
                Some("%5"),
                "/tmp/server-λ",
            )
        );
        assert_eq!(expected.created_at, stamp);
        assert_eq!(
            super::get_member(&conn, control, fleet)
                .unwrap()
                .unwrap()
                .placement,
            expected
        );
        conn.execute(
            "UPDATE member_placements SET mux_window_id=NULL, mux_window_name=NULL,
             mux_pane_id=NULL WHERE member_id=?1",
            [control],
        )
        .unwrap();
        expected.mux_window_id = None;
        expected.mux_window_name = None;
        expected.mux_pane_id = None;
        assert_eq!(read(&conn, control).unwrap(), expected);
        assert_eq!(
            super::get_member(&conn, control, fleet)
                .unwrap()
                .unwrap()
                .placement,
            expected
        );
        conn.execute_batch(
            "PRAGMA ignore_check_constraints=ON;
             UPDATE member_placements SET mux_window_id='@4', mux_window_name='window-λ'
             WHERE mux_session='session-λ';
             PRAGMA ignore_check_constraints=OFF;",
        )
        .unwrap();
        assert!(matches!(
            read(&conn, control),
            Err(CafleetError::InvalidStoredValue { field, .. }) if field == "member_placements.pane"
        ));

        for (table, field) in [
            ("member_placements", "backend"),
            ("member_placements", "coding_agent"),
            ("member_placements", "mux_session"),
            ("member_placements", "mux_window_id"),
            ("member_placements", "mux_window_name"),
            ("member_placements", "mux_pane_id"),
            ("member_placements", "mux_server"),
            ("members", "registered_at"),
        ] {
            let (_, member) = create_fleet_fixture(&mut conn, field);
            conn.execute(
                &format!("UPDATE {table} SET {field}=CAST(X'FF' AS TEXT) WHERE member_id=?1"),
                [member],
            )
            .unwrap();
            let error = read(&conn, member).unwrap_err();
            let expected = format!("{table}.{field}");
            assert!(
                matches!(&error, CafleetError::InvalidStoredValue { field, .. } if field == &expected),
                "{expected}: {error}"
            );
        }
    }
}
