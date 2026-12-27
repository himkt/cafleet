pub(crate) use crate::broker::fleets::*;
pub(crate) use crate::broker::members::*;
pub(crate) use crate::broker::messaging::*;
pub(crate) mod fleets;
pub(crate) mod members;
pub(crate) mod messaging;
pub(crate) mod runtime;

use crate::multiplexer::layout::ColumnSide;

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
    pub(crate) column_side: ColumnSide,
    pub(crate) mux_pane_id: Option<String>,
    pub(crate) coding_agent: String,
    pub(crate) created_at: String,
    pub(crate) mux_server: String,
}

/// The `member_placements` columns [`Placement::from_row`] reads, in order, for the `p` alias.
pub(crate) const PLACEMENT_COLUMNS: &str = "p.backend, p.mux_session, p.mux_window_id, p.mux_window_name, p.window_ordinal, p.column_side, p.mux_pane_id, p.coding_agent, p.created_at, p.mux_server";
pub(crate) const PLACEMENT_COLUMN_COUNT: usize = 10;

pub(crate) fn read_required_identity<T: rusqlite::types::FromSql>(
    row: &rusqlite::Row<'_>,
    index: usize,
    field: &str,
) -> rusqlite::Result<T> {
    row.get(index).map_err(|error| {
        let value_type = match &error {
            rusqlite::Error::InvalidColumnType(_, _, value_type) => *value_type,
            rusqlite::Error::Utf8Error(..) => rusqlite::types::Type::Text,
            rusqlite::Error::FromSqlConversionFailure(_, value_type, cause)
                if !cause.is::<crate::error::CafleetError>() =>
            {
                *value_type
            }
            _ => return error,
        };
        let value = if value_type == rusqlite::types::Type::Null {
            "NULL".to_owned()
        } else {
            format!("invalid {value_type} encoding")
        };
        rusqlite::Error::FromSqlConversionFailure(
            index,
            value_type,
            Box::new(crate::error::CafleetError::InvalidStoredValue {
                field: field.into(),
                value,
            }),
        )
    })
}

impl Placement {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            backend: read_placement_name(row, offset, "member_placements.backend", |name| {
                crate::multiplexer::MuxBackend::parse(name).is_ok()
            })?,
            mux_session: read_required_identity(row, offset + 1, "member_placements.mux_session")?,
            mux_window_id: read_required_identity(
                row,
                offset + 2,
                "member_placements.mux_window_id",
            )?,
            mux_window_name: read_required_identity(
                row,
                offset + 3,
                "member_placements.mux_window_name",
            )?,
            window_ordinal: row.get(offset + 4)?,
            column_side: row.get(offset + 5)?,
            mux_pane_id: read_required_identity(row, offset + 6, "member_placements.mux_pane_id")?,
            coding_agent: read_placement_name(
                row,
                offset + 7,
                "member_placements.coding_agent",
                |name| crate::coding_agent::coding_agent(name).is_some(),
            )?,
            created_at: row.get(offset + 8)?,
            mux_server: read_required_identity(row, offset + 9, "member_placements.mux_server")?,
        })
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
    let value: String = read_required_identity(row, index, field)?;
    if recognized(&value) {
        return Ok(value);
    }
    Err(rusqlite::Error::FromSqlConversionFailure(
        index,
        rusqlite::types::Type::Text,
        Box::new(crate::error::CafleetError::InvalidStoredValue {
            field: field.into(),
            value,
        }),
    ))
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MemberRecord {
    pub(crate) member_id: i64,
    pub(crate) fleet_id: i64,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) registered_at: String,
    pub(crate) status: MemberStatus,
    pub(crate) kind: MemberKind,
    pub(crate) placement: Placement,
    pub(crate) runtime: Option<crate::broker::runtime::RuntimeSnapshot>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MemberActivity {
    pub(crate) member: MemberRecord,
    pub(crate) last_sent: Option<String>,
    pub(crate) last_recv: Option<String>,
    pub(crate) idle: Option<i64>,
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
                &format!("SELECT {PLACEMENT_COLUMNS} FROM member_placements p WHERE member_id=?1"),
                [member],
                |row| Placement::from_row(row, 0),
            )
            .map_err(CafleetError::from)
        };
        let (_, control) = create_fleet_fixture(&mut conn, "decode controls");
        conn.execute(
            "UPDATE member_placements SET mux_session='session-λ', mux_window_id='@4',
             mux_window_name='window-λ', mux_pane_id='%5', mux_server='/tmp/server-λ'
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
                Some("window-λ"),
                Some("%5"),
                "/tmp/server-λ",
            )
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

        for field in [
            "backend",
            "coding_agent",
            "mux_session",
            "mux_window_id",
            "mux_window_name",
            "mux_pane_id",
            "mux_server",
        ] {
            let (_, member) = create_fleet_fixture(&mut conn, field);
            conn.execute(
                &format!(
                    "UPDATE member_placements SET {field}=CAST(X'FF' AS TEXT) WHERE member_id=?1"
                ),
                [member],
            )
            .unwrap();
            let error = read(&conn, member).unwrap_err();
            let expected = format!("member_placements.{field}");
            assert!(
                matches!(&error, CafleetError::InvalidStoredValue { field, .. } if field == &expected),
                "{expected}: {error}"
            );
        }
    }
}
