use std::borrow::Cow;
use std::fmt;

pub(crate) type Result<T> = std::result::Result<T, CafleetError>;

#[derive(Debug, Clone)]
pub enum CafleetError {
    Usage(String),
    App(String),
    AgentResponse(String),
    DatabaseBusy(String),
    /// An SQLite I/O-class failure; it behaves like `App` except under `transient_storage`.
    DatabaseIo(String),
    /// A statement that SQLite interrupted; it behaves like `App` until a deadline scope that has
    /// passed turns it into `DeadlineExceeded`.
    DatabaseInterrupted(String),
    DeadlineExceeded,
    WithDiagnostics {
        cause: Box<CafleetError>,
        diagnostics: Vec<String>,
    },
    InvalidStoredValue {
        field: String,
        value: String,
    },
}

impl CafleetError {
    pub(crate) fn with_diagnostic(self, diagnostic: impl Into<String>) -> Self {
        Self::WithDiagnostics {
            cause: Box::new(self),
            diagnostics: vec![diagnostic.into()],
        }
    }
    /// Append a compensation diagnostic without changing the primary exit category.
    pub(crate) fn with_cleanup(self, diagnostic: impl std::fmt::Display) -> Self {
        let message = format!("{self}\n{diagnostic}");
        match self {
            Self::Usage(_) => Self::Usage(message),
            Self::WithDiagnostics { cause, .. } if cause.exit_code() == 2 => Self::Usage(message),
            Self::App(_)
            | Self::AgentResponse(_)
            | Self::InvalidStoredValue { .. }
            | Self::DatabaseBusy(_)
            | Self::DatabaseIo(_)
            | Self::DatabaseInterrupted(_)
            | Self::DeadlineExceeded
            | Self::WithDiagnostics { .. } => Self::App(message),
        }
    }

    pub(crate) fn interrupted(&self) -> bool {
        match self {
            Self::WithDiagnostics { cause, .. } => cause.interrupted(),
            Self::DatabaseInterrupted(_) => true,
            _ => false,
        }
    }

    /// Whether a storage attempt failing with this cause may succeed when retried unchanged.
    pub(crate) fn transient_storage(&self) -> bool {
        match self {
            Self::WithDiagnostics { cause, .. } => cause.transient_storage(),
            Self::DatabaseBusy(_) | Self::DeadlineExceeded | Self::DatabaseIo(_) => true,
            Self::Usage(_)
            | Self::App(_)
            | Self::AgentResponse(_)
            | Self::DatabaseInterrupted(_)
            | Self::InvalidStoredValue { .. } => false,
        }
    }

    /// Keep the primary failure and append the cleanup failure when both fail.
    pub(crate) fn merge_cleanup<T>(
        result: std::result::Result<T, Self>,
        cleanup: std::result::Result<(), Self>,
    ) -> std::result::Result<T, Self> {
        match (result, cleanup) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(primary), Err(cleanup)) => Err(primary.with_cleanup(cleanup.message())),
            (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            CafleetError::WithDiagnostics { cause, .. } => cause.exit_code(),
            CafleetError::Usage(_) => 2,
            CafleetError::App(_)
            | CafleetError::AgentResponse(_)
            | CafleetError::DatabaseBusy(_)
            | CafleetError::DatabaseIo(_)
            | CafleetError::DatabaseInterrupted(_)
            | CafleetError::DeadlineExceeded
            | CafleetError::InvalidStoredValue { .. } => 1,
        }
    }

    pub fn message(&self) -> Cow<'_, str> {
        match self {
            CafleetError::WithDiagnostics { cause, diagnostics } => {
                Cow::Owned(format!("{cause}\n{}", diagnostics.join("\n")))
            }
            CafleetError::Usage(message)
            | CafleetError::App(message)
            | CafleetError::AgentResponse(message)
            | CafleetError::DatabaseBusy(message)
            | CafleetError::DatabaseIo(message)
            | CafleetError::DatabaseInterrupted(message) => Cow::Borrowed(message),
            CafleetError::DeadlineExceeded => Cow::Borrowed("operation exceeded its deadline"),
            CafleetError::InvalidStoredValue { field, value } => {
                Cow::Owned(format!("invalid stored value for {field}: {value}"))
            }
        }
    }
}

impl fmt::Display for CafleetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl From<rusqlite::Error> for CafleetError {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                return CafleetError::DatabaseBusy(format!("database error: {e}"));
            }
            Some(
                rusqlite::ErrorCode::SystemIoFailure
                | rusqlite::ErrorCode::DiskFull
                | rusqlite::ErrorCode::CannotOpen
                | rusqlite::ErrorCode::OutOfMemory
                | rusqlite::ErrorCode::ReadOnly
                | rusqlite::ErrorCode::FileLockingProtocolFailed,
            ) => return CafleetError::DatabaseIo(format!("database error: {e}")),
            Some(rusqlite::ErrorCode::OperationInterrupted) => {
                return CafleetError::DatabaseInterrupted(format!("database error: {e}"));
            }
            _ => {}
        }
        if let rusqlite::Error::FromSqlConversionFailure(_, _, source) = &e
            && let Some(error) = source.downcast_ref::<CafleetError>()
        {
            return error.clone();
        }
        CafleetError::App(format!("database error: {e}"))
    }
}

impl std::error::Error for CafleetError {}

#[cfg(test)]
mod tests {
    use super::CafleetError;
    use rusqlite::ffi;

    #[test]
    fn storage_retry_classes_survive_diagnostics_but_failed_cleanup_is_permanent() {
        let cases = [
            (ffi::SQLITE_BUSY, true),
            (ffi::SQLITE_LOCKED, true),
            (ffi::SQLITE_IOERR_WRITE, true),
            (ffi::SQLITE_FULL, true),
            (ffi::SQLITE_CANTOPEN, true),
            (ffi::SQLITE_NOMEM, true),
            (ffi::SQLITE_READONLY, true),
            (ffi::SQLITE_PROTOCOL, true),
            (ffi::SQLITE_INTERRUPT, false),
            (ffi::SQLITE_CONSTRAINT_TRIGGER, false),
            (ffi::SQLITE_CORRUPT, false),
            (ffi::SQLITE_NOTADB, false),
        ];
        for (code, retry) in cases {
            let error = rusqlite::Error::SqliteFailure(ffi::Error::new(code), None);
            let mapped = CafleetError::from(error);
            let busy = matches!(code, ffi::SQLITE_BUSY | ffi::SQLITE_LOCKED);
            assert_eq!(
                matches!(mapped, CafleetError::DatabaseBusy(_)),
                busy,
                "{code}"
            );
            let cause = mapped.with_diagnostic("context");
            assert_eq!(cause.interrupted(), code == ffi::SQLITE_INTERRUPT, "{code}");
            assert_eq!(cause.transient_storage(), retry, "{code}");
            let failed = cause.with_cleanup("rollback failed");
            assert!(!failed.transient_storage(), "{code}");
        }
        let expired = CafleetError::DeadlineExceeded.with_diagnostic("step");
        assert!(expired.transient_storage());
    }
}
