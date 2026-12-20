use rusqlite::{Connection, DropBehavior, Transaction, TransactionBehavior};
use std::time::Duration;

use crate::broker::{PreviewAttempt, PreviewReservation};
use crate::error::CafleetError;
use crate::time::Deadline;

use super::{PreviewOwner, preview_database};

pub(super) struct OwnedAttempt {
    pub(super) owner: PreviewOwner,
    pub(super) evidence: PreviewAttempt,
}

pub(super) struct PendingAccounting {
    pub(super) write: OwnedAttempt,
    pub(super) completed_at: String,
}

pub(super) enum Accounting {
    Committed,
    Pending,
    Fenced(CafleetError),
}

impl Accounting {
    pub(super) fn reusing_connection(
        self,
        conn: &mut Connection,
        spare: &mut Option<Connection>,
        database_url: Option<&str>,
        owner: &PreviewOwner,
        timeout: Duration,
    ) -> Self {
        match discard_active_connection(conn, spare, database_url, owner, timeout) {
            Ok(()) => self,
            Err(cleanup) => match self {
                Self::Fenced(cause) => Self::Fenced(cause.with_diagnostic(cleanup.message())),
                _ => Self::Fenced(cleanup),
            },
        }
    }
}

pub(super) fn prepare_recovery(
    spare: &mut Option<Connection>,
    conn: &Connection,
) -> super::Result<Duration> {
    if spare.is_none() {
        let mut disabled = Connection::open_in_memory()?;
        disabled.authorizer(Some(|_: rusqlite::hooks::AuthContext<'_>| {
            rusqlite::hooks::Authorization::Deny
        }))?;
        *spare = Some(disabled);
    }
    let timeout: u32 = conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
    Ok(Duration::from_millis(u64::from(timeout)))
}

impl PendingAccounting {
    pub(super) fn retry(
        &self,
        conn: &mut Connection,
        owner: &PreviewOwner,
        deadline: Deadline,
        validate_owner: impl FnOnce(&Connection) -> super::Result<bool>,
    ) -> Accounting {
        if self.write.owner != *owner {
            return Accounting::Fenced(super::super::error("message accounting owner changed"));
        }
        let attempt = &self.write.evidence;
        match preview_database(conn, deadline, |conn| {
            assert!(
                conn.is_autocommit(),
                "message accounting requires an idle database connection"
            );
            let mut tx = match Transaction::new_unchecked(conn, TransactionBehavior::Immediate) {
                Ok(tx) => tx,
                Err(cause) => return Ok(on_failure(conn, cause.into(), false)),
            };
            let verified = validate_owner(&tx).and_then(|valid| {
                if !valid {
                    return Err(super::super::error("message accounting owner changed"));
                }
                attempt.reservation.validate(&tx, &attempt.reserved_at)
            });
            let result = match verified {
                Ok(()) => record(
                    &tx,
                    &attempt.reservation,
                    &attempt.reserved_at,
                    &self.completed_at,
                ),
                Err(cause) => on_failure(&tx, cause, false),
            };
            tx.set_drop_behavior(DropBehavior::Ignore);
            Ok(result)
        }) {
            Ok(result) => result,
            Err(cause) => Accounting::Fenced(cause),
        }
    }
}

fn discard_active_connection(
    conn: &mut Connection,
    spare: &mut Option<Connection>,
    database_url: Option<&str>,
    owner: &PreviewOwner,
    timeout: Duration,
) -> super::Result<()> {
    if conn.is_autocommit() {
        return Ok(());
    }
    let disabled = spare
        .take()
        .expect("accounting prepares a disconnected replacement before starting");
    drop(std::mem::replace(conn, disabled));
    let url = database_url.ok_or_else(|| {
        super::super::error(
            "preview accounting discarded an active connection without a database URL",
        )
    })?;
    let replacement = crate::db::open_existing(url, false)?.ok_or_else(|| {
        super::super::error("preview accounting could not reopen the original database")
    })?;
    replacement.busy_timeout(Duration::ZERO)?;
    super::super::ensure_same_database(&replacement, owner.database_identity())?;
    replacement.busy_timeout(timeout)?;
    *conn = replacement;
    Ok(())
}

pub(super) fn record(
    tx: &Transaction<'_>,
    reservation: &PreviewReservation,
    reserved_at: &str,
    completed_at: &str,
) -> Accounting {
    if let Err(cause) = reservation.complete(tx, reserved_at, completed_at) {
        return on_failure(tx, cause, false);
    }
    match tx.execute_batch("COMMIT") {
        Ok(()) if tx.is_autocommit() => Accounting::Committed,
        Ok(()) => on_failure(
            tx,
            super::super::error("message accounting commit left the transaction active"),
            true,
        ),
        Err(cause) => on_failure(tx, cause.into(), true),
    }
}

fn on_failure(conn: &Connection, cause: CafleetError, commit: bool) -> Accounting {
    let was_active = !conn.is_autocommit();
    if was_active && let Err(rollback) = conn.execute_batch("ROLLBACK") {
        return Accounting::Fenced(
            cause.with_diagnostic(format!("message accounting rollback failed: {rollback}")),
        );
    }
    if !conn.is_autocommit() {
        return Accounting::Fenced(
            cause.with_diagnostic("message accounting rollback left the transaction active"),
        );
    }
    if matches!(cause, CafleetError::DatabaseBusy(_)) && (!commit || was_active) {
        Accounting::Pending
    } else {
        Accounting::Fenced(cause)
    }
}
