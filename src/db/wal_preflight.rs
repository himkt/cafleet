use super::{Classification, classify_schema, with_database_budget};
use crate::error::CafleetError;
use crate::time::Deadline;
use rusqlite::{Connection, OpenFlags, ffi};
use std::fmt::Write as _;
use std::fs::{self, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) fn classify(
    source: &Connection,
    path: &str,
    deadline: Deadline,
) -> Result<Option<Classification>, CafleetError> {
    let source_file = DatabaseFile::for_connection(source)?;
    let mut header = [0; 20];
    if !source_file.read_at(&mut header, 0)?
        || &header[..16] != b"SQLite format 3\0"
        || !header[18..20].contains(&2)
    {
        return Ok(None);
    }

    let snapshot_error = |error: io::Error| {
        CafleetError::App(format!("cannot inspect database at '{path}': {error}"))
    };
    let real_path = fs::canonicalize(path).map_err(snapshot_error)?;
    let wal_path = sidecar(&real_path, "-wal");
    // The main-file lock prevents SQLite's last writer from removing the sidecars while the
    // read-only connection opens them. It leaves ordinary WAL writes and checkpoints enabled.
    source_file.lock_shared(deadline)?;
    let had_wal = optional_stamp(&wal_path).map_err(snapshot_error)?.is_some();
    if !had_wal {
        let result = read_schema(&real_path, WalRead::MainFile, deadline);
        if optional_stamp(&wal_path).map_err(snapshot_error)?.is_none()
            && !source_file.has_moved()?
        {
            return result;
        }
    }
    if optional_stamp(&wal_path).map_err(snapshot_error)?.is_some()
        && optional_stamp(&sidecar(&real_path, "-shm"))
            .map_err(snapshot_error)?
            .is_some()
        && let Some(result) = read_schema(&real_path, WalRead::SharedIndex, deadline)?
        && !source_file.has_moved()?
    {
        return Ok(Some(result));
    }

    let dir = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .map_err(snapshot_error)?;
    let database_copy = dir.path().join("database");
    let wal_copy = sidecar(&database_copy, "-wal");
    let mut buffer = vec![0; 64 * 1024];
    loop {
        deadline.remaining()?;
        let database = stamp(&real_path).map_err(snapshot_error)?;
        let wal = optional_stamp(&wal_path).map_err(snapshot_error)?;
        let database_copied = copy_prefix(
            &database_copy,
            database.len,
            &mut buffer,
            deadline,
            path,
            |bytes, offset| source_file.read_at(bytes, offset),
        )?;
        let wal_copied = match wal {
            Some(wal) => match OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
                .open(&wal_path)
            {
                Ok(mut reader)
                    if FileStamp::from(reader.metadata().map_err(snapshot_error)?) == wal =>
                {
                    copy_prefix(
                        &wal_copy,
                        wal.len,
                        &mut buffer,
                        deadline,
                        path,
                        |bytes, _| match reader.read_exact(bytes) {
                            Ok(()) => Ok(true),
                            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
                            Err(error) => Err(snapshot_error(error)),
                        },
                    )?
                }
                Ok(_) => false,
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => return Err(snapshot_error(error)),
            },
            None => match fs::remove_file(&wal_copy) {
                Ok(()) => true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => true,
                Err(error) => return Err(snapshot_error(error)),
            },
        };
        // A concurrent checkpoint or WAL reset can change one file while the other is copied.
        if database_copied
            && wal_copied
            && stamp(&real_path).map_err(snapshot_error)? == database
            && optional_stamp(&wal_path).map_err(snapshot_error)? == wal
            && !source_file.has_moved()?
        {
            let mut conn =
                Connection::open_with_flags(&database_copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            return with_database_budget(&mut conn, deadline, |conn| classify_schema(conn))
                .map(Some);
        }
        if source_file.has_moved()? {
            return Err(CafleetError::App(format!(
                "database changed while inspecting '{path}'"
            )));
        }
        std::thread::sleep(
            deadline
                .remaining()?
                .min(std::time::Duration::from_millis(10)),
        );
    }
}

#[derive(Clone, Copy)]
enum WalRead {
    MainFile,
    SharedIndex,
}

fn read_schema(
    database: &Path,
    mode: WalRead,
    deadline: Deadline,
) -> Result<Option<Classification>, CafleetError> {
    let mut uri = String::from("file:");
    for &byte in database.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(&mut uri, "%{byte:02X}").expect("writing to a String succeeds");
        }
    }
    uri.push_str(match mode {
        WalRead::MainFile => "?immutable=1",
        WalRead::SharedIndex => "?readonly_shm=1",
    });

    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        true,
    )?;
    let mapping = match mode {
        WalRead::MainFile => None,
        WalRead::SharedIndex => Some(DatabaseFile::for_connection(&conn)?.map_read_only()),
    };
    let mut reader = SchemaReader {
        conn,
        _mapping: mapping,
    };
    with_database_budget(&mut reader.conn, deadline, |conn| {
        conn.execute_batch("BEGIN")?;
        let probe = conn.query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0));
        match probe {
            Ok(_) => super::classify_readable_schema(conn).map(Some),
            Err(error) if super::is_not_a_database(&error) => {
                Ok(Some(Classification::Incompatible))
            }
            Err(rusqlite::Error::SqliteFailure(error, _))
                if matches!(mode, WalRead::SharedIndex)
                    && (error.code == rusqlite::ErrorCode::CannotOpen
                        || matches!(
                            error.extended_code,
                            ffi::SQLITE_READONLY_CANTINIT
                                | ffi::SQLITE_READONLY_CANTLOCK
                                | ffi::SQLITE_READONLY_RECOVERY
                                | ffi::SQLITE_IOERR_SHMOPEN
                        )) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    })
}

struct SchemaReader {
    // SQLite closes the connection before Rust drops the replacement method table.
    conn: Connection,
    _mapping: Option<Box<ReadOnlyMapping>>,
}

#[repr(C)]
struct ReadOnlyMapping {
    methods: ffi::sqlite3_io_methods,
    original: ffi::sqlite3_io_methods,
}

#[allow(unsafe_code)]
impl ReadOnlyMapping {
    unsafe extern "C" fn map(
        file: *mut ffi::sqlite3_file,
        page: i32,
        size: i32,
        _extend: i32,
        out: *mut *mut std::ffi::c_void,
    ) -> i32 {
        // The installed table is the first field of the live ReadOnlyMapping. Its original
        // callback operates on the same SQLite-owned file, with extension explicitly disabled.
        let result = unsafe {
            let map = &*(*file).pMethods.cast::<Self>();
            let original = map
                .original
                .xShmMap
                .expect("the default SQLite VFS supports WAL");
            original(file, page, size, 0, out)
        };
        match result {
            ffi::SQLITE_OK => ffi::SQLITE_READONLY,
            result => result,
        }
    }
}

fn copy_prefix(
    destination: &Path,
    len: u64,
    buffer: &mut [u8],
    deadline: Deadline,
    source: &str,
    mut read: impl FnMut(&mut [u8], u64) -> Result<bool, CafleetError>,
) -> Result<bool, CafleetError> {
    let write_error = |error: io::Error| {
        CafleetError::App(format!("cannot inspect database at '{source}': {error}"))
    };
    let mut copy = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(destination)
        .map_err(write_error)?;
    let mut offset = 0;
    while offset < len {
        deadline.remaining()?;
        let count = (len - offset).min(buffer.len() as u64) as usize;
        let bytes = &mut buffer[..count];
        if !read(bytes, offset)? {
            return Ok(false);
        }
        copy.write_all(bytes).map_err(write_error)?;
        offset += count as u64;
    }
    Ok(true)
}

fn sidecar(database: &Path, suffix: &str) -> PathBuf {
    let mut path = database.as_os_str().to_os_string();
    path.push(suffix);
    path.into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<Metadata> for FileStamp {
    fn from(metadata: Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            len: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

fn stamp(path: &Path) -> io::Result<FileStamp> {
    fs::metadata(path).map(Into::into)
}

fn optional_stamp(path: &Path) -> io::Result<Option<FileStamp>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(metadata.into())),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a regular WAL file", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// Reopening and closing the database inode outside SQLite would release this process's POSIX
// database locks. Reading through the VFS keeps file ownership and close sequencing in SQLite.
struct DatabaseFile<'a> {
    file: *mut ffi::sqlite3_file,
    connection: &'a Connection,
}

#[allow(unsafe_code)]
impl<'a> DatabaseFile<'a> {
    fn for_connection(connection: &'a Connection) -> Result<Self, CafleetError> {
        let mut file = std::ptr::null_mut::<ffi::sqlite3_file>();
        // SQLite fills a pointer owned by this live connection.
        let result = unsafe {
            ffi::sqlite3_file_control(
                connection.handle(),
                c"main".as_ptr(),
                ffi::SQLITE_FCNTL_FILE_POINTER,
                (&mut file as *mut *mut ffi::sqlite3_file).cast(),
            )
        };
        if result != ffi::SQLITE_OK {
            return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(result), None).into());
        }
        assert!(
            !file.is_null(),
            "SQLite exposes the open main database file"
        );
        Ok(Self { file, connection })
    }

    fn lock_shared(&self, deadline: Deadline) -> Result<(), CafleetError> {
        loop {
            deadline.remaining()?;
            // The source connection owns the open file and releases the lock when it closes.
            let result = unsafe {
                let lock = (*(*self.file).pMethods)
                    .xLock
                    .expect("SQLite provides VFS locking");
                lock(self.file, ffi::SQLITE_LOCK_SHARED)
            };
            match result {
                ffi::SQLITE_OK => return Ok(()),
                ffi::SQLITE_BUSY => {
                    std::thread::sleep(deadline.remaining()?.min(Duration::from_millis(1)))
                }
                _ => {
                    return Err(
                        rusqlite::Error::SqliteFailure(ffi::Error::new(result), None).into(),
                    );
                }
            }
        }
    }

    fn map_read_only(&self) -> Box<ReadOnlyMapping> {
        // The caller closes the connection before dropping the table. Its other VFS methods
        // retain their existing addresses and its file stays owned by SQLite.
        unsafe {
            let original = *(*self.file).pMethods;
            assert!(original.xShmMap.is_some(), "SQLite provides WAL mapping");
            let mut mapping = Box::new(ReadOnlyMapping {
                methods: original,
                original,
            });
            mapping.methods.xShmMap = Some(ReadOnlyMapping::map);
            (*self.file).pMethods = &mapping.methods;
            mapping
        }
    }

    fn has_moved(&self) -> Result<bool, CafleetError> {
        let mut moved = 0_i32;
        // The connection is live and the VFS writes its inode check into the output integer.
        let result = unsafe {
            ffi::sqlite3_file_control(
                self.connection.handle(),
                c"main".as_ptr(),
                ffi::SQLITE_FCNTL_HAS_MOVED,
                (&mut moved as *mut i32).cast(),
            )
        };
        if result != ffi::SQLITE_OK {
            return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(result), None).into());
        }
        Ok(moved != 0)
    }

    fn read_at(&self, buffer: &mut [u8], offset: u64) -> Result<bool, CafleetError> {
        let size = i32::try_from(buffer.len()).expect("the VFS read uses bounded chunks");
        let offset = i64::try_from(offset).map_err(|error| CafleetError::App(error.to_string()))?;
        // The connection owns the file and method table throughout this call. The output
        // buffer is writable for exactly the requested byte count.
        let result = unsafe {
            let read = (*(*self.file).pMethods)
                .xRead
                .expect("SQLite provides the VFS read method");
            read(self.file, buffer.as_mut_ptr().cast(), size, offset)
        };
        match result {
            ffi::SQLITE_OK => Ok(true),
            ffi::SQLITE_IOERR_SHORT_READ => Ok(false),
            _ => Err(rusqlite::Error::SqliteFailure(ffi::Error::new(result), None).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::{PriorVersionWal, wal_snapshot};

    #[test]
    fn missing_shm_reads_the_wal_only_version_without_changing_the_source() {
        let original = PriorVersionWal::new();
        let [(_, main), (_, wal), _] = wal_snapshot(&original.path);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing-shm.db");
        let wal_path = sidecar(&path, "-wal");
        fs::write(&path, &main).unwrap();
        fs::write(&wal_path, &wal).unwrap();
        let source = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let result = classify(
            &source,
            path.to_str().unwrap(),
            Deadline::inherited_or_new(),
        );
        assert_eq!(result.unwrap(), Some(Classification::Incompatible));
        drop(source);
        assert!(!sidecar(&path, "-shm").try_exists().unwrap());
        assert!(fs::read(path).unwrap() == main);
        assert!(fs::read(wal_path).unwrap() == wal);
    }
}
