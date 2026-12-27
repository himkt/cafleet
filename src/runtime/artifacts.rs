use crate::broker::runtime as storage;
use crate::broker::runtime::OwnerKind;
use crate::broker::runtime::RunOwner;
use crate::broker::runtime::RunRecord;
use crate::digest::canonical_json;
use crate::runtime::*;
use rusqlite::Connection;
use rusqlite::params;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;
use std::cell::RefCell;
use std::fs;
use std::fs::DirBuilder;
use std::fs::File;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::SocketAddr;
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

#[cfg(test)]
use std::time::Duration;

fn namespace(identity: &Value) -> String {
    let digest = Sha256::digest(canonical_json(identity).as_bytes());
    let alphabet = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::new();
    let mut bits = 0u32;
    let mut count = 0;
    for byte in digest {
        bits = (bits << 8) | u32::from(byte);
        count += 8;
        while count >= 5 {
            count -= 5;
            out.push(alphabet[((bits >> count) & 31) as usize] as char);
            if out.len() == 26 {
                return out;
            }
        }
    }
    unreachable!("SHA-256 contains enough namespace bits")
}

#[derive(Debug, Clone)]
pub(crate) struct RuntimeNamespace {
    pub(crate) namespace_dir: PathBuf,
    pub(crate) namespace_manifest: PathBuf,
}
impl RuntimeNamespace {
    pub(crate) fn for_database(identity: &Value) -> Result<Self> {
        let path = identity
            .get("canonical_path")
            .and_then(Value::as_str)
            .ok_or_else(|| error("canonical database path required"))?;
        let path = Path::new(path);
        ensure(
            path.is_absolute(),
            "absolute canonical database path required",
        )?;
        let parent = path
            .parent()
            .ok_or_else(|| error("database parent required"))?;
        let namespace_dir = parent.join(".cafleet-runs").join(namespace(identity));
        Ok(Self {
            namespace_manifest: namespace_dir.join("identity.json"),
            namespace_dir,
        })
    }

    fn root(&self) -> &Path {
        self.namespace_dir.parent().expect("namespace parent")
    }

    pub(crate) fn initialize(&self, identity: &Value) -> Result<()> {
        directory(self.root())?;
        directory(&self.namespace_dir)?;
        ensure_namespace_manifest(self, identity)
    }

    pub(crate) fn validate(&self, identity: &Value) -> Result<()> {
        private_metadata(self.root(), uid(), 0o700, true)?;
        private_metadata(&self.namespace_dir, uid(), 0o700, true)?;
        self.validate_manifest(identity)
    }

    fn validate_manifest(&self, identity: &Value) -> Result<()> {
        ensure(
            read_manifest(&self.namespace_manifest)? == *identity,
            "runtime namespace identity collision",
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RuntimePaths {
    pub(crate) namespace_dir: PathBuf,
    pub(crate) namespace_manifest: PathBuf,
    pub(crate) run_dir: PathBuf,
    pub(crate) descriptor: PathBuf,
    pub(crate) control_socket: PathBuf,
    pub(crate) owner_lock: PathBuf,
}
impl RuntimePaths {
    pub(crate) fn for_run(identity: &Value, run_id: i64) -> Result<Self> {
        ensure(run_id > 0, "runtime run ID must be positive")?;
        let RuntimeNamespace {
            namespace_dir,
            namespace_manifest,
        } = RuntimeNamespace::for_database(identity)?;
        let run_dir = namespace_dir.join(run_id.to_string());
        let control_socket = run_dir.join("control.sock");
        ensure(
            !control_socket.as_os_str().as_bytes().contains(&0),
            "complete runtime socket path contains a NUL byte",
        )?;
        SocketAddr::from_pathname(&control_socket)
            .map_err(|_| error("complete runtime socket path exceeds platform limit"))?;
        Ok(Self {
            namespace_manifest,
            descriptor: run_dir.join("launch.json"),
            owner_lock: run_dir.join("owner.lock"),
            control_socket,
            run_dir,
            namespace_dir,
        })
    }

    fn namespace(&self) -> RuntimeNamespace {
        RuntimeNamespace {
            namespace_dir: self.namespace_dir.clone(),
            namespace_manifest: self.namespace_manifest.clone(),
        }
    }
}
fn uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}
fn identity(metadata: &fs::Metadata) -> Value {
    json!({"device":metadata.dev(),"inode":metadata.ino()})
}
pub(super) fn private_metadata(
    path: &Path,
    expected_uid: u32,
    mode: u32,
    directory: bool,
) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path).map_err(io_error)?;
    check_private_metadata(&meta, expected_uid, mode, directory)?;
    Ok(meta)
}

fn check_private_metadata(
    meta: &fs::Metadata,
    expected_uid: u32,
    mode: u32,
    directory: bool,
) -> Result<()> {
    ensure(
        !meta.file_type().is_symlink()
            && if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            },
        "runtime artifact type mismatch",
    )?;
    ensure(
        meta.uid() == expected_uid && meta.mode() & 0o777 == mode,
        "runtime artifact ownership or permissions mismatch",
    )
}
fn validate_private_file(path: &Path, expected_uid: u32, mode: u32) -> Result<()> {
    private_metadata(path, expected_uid, mode, false).map(|_| ())
}
fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(cause) => Err(io_error(cause)),
    }
}
fn read_manifest(path: &Path) -> Result<Value> {
    let named = private_metadata(path, uid(), 0o600, false)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC | nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(io_error)?;
    ensure(
        identity(&file.metadata().map_err(io_error)?) == identity(&named),
        "runtime artifact changed while opening",
    )?;
    let mut text = String::new();
    file.take(65537)
        .read_to_string(&mut text)
        .map_err(io_error)?;
    ensure(
        text.len() <= 65536,
        "runtime namespace manifest exceeds size limit",
    )?;
    serde_json::from_str(&text).map_err(io_error)
}

fn ensure_namespace_manifest(paths: &RuntimeNamespace, expected: &Value) -> Result<()> {
    let path = &paths.namespace_manifest;
    if present(path)? {
        return paths.validate_manifest(expected);
    }
    let mut staged = tempfile::NamedTempFile::new_in(&paths.namespace_dir).map_err(io_error)?;
    let published = (|| {
        validate_private_file(staged.path(), uid(), 0o600)?;
        staged
            .write_all(canonical_json(expected).as_bytes())
            .map_err(io_error)?;
        staged.as_file().sync_all().map_err(io_error)?;
        #[cfg(test)]
        test_support::run_hook(&test_support::BEFORE_MANIFEST_PUBLICATION, path)?;
        match fs::hard_link(staged.path(), path) {
            Ok(()) => Ok(()),
            Err(cause) if cause.kind() == std::io::ErrorKind::AlreadyExists => {
                paths.validate_manifest(expected)
            }
            Err(cause) => Err(io_error(cause)),
        }
    })();
    CafleetError::merge_cleanup(published, staged.close().map_err(io_error))
}

fn directory(path: &Path) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(cause) if cause.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(cause) => return Err(io_error(cause)),
    }
    private_metadata(path, uid(), 0o700, true)?;
    Ok(())
}
pub(super) fn open_private(path: &Path, create: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC);
    if create {
        options.create_new(true).mode(0o600);
    }
    let file = options.open(path).map_err(io_error)?;
    let named = private_metadata(path, uid(), 0o600, false)?;
    ensure(
        identity(&file.metadata().map_err(io_error)?) == identity(&named),
        "runtime artifact changed while opening",
    )?;
    Ok(file)
}
pub(crate) fn ensure_same_database(conn: &Connection, expected: &Value) -> Result<()> {
    ensure(
        storage::database_identity(conn)? == *expected,
        "runtime database identity changed",
    )
}

pub(super) fn placement_of(
    conn: &Connection,
    member_id: i64,
) -> Result<Option<crate::broker::Placement>> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        &format!(
            "SELECT {} FROM member_placements p
             JOIN members m USING (member_id) WHERE p.member_id=?1",
            crate::broker::PLACEMENT_COLUMNS
        ),
        [member_id],
        |row| crate::broker::Placement::from_row(row, 0),
    )
    .optional()
    .map_err(CafleetError::from)
}
pub(crate) fn validate_run_paths(conn: &Connection, run: &RunRecord) -> Result<RuntimePaths> {
    let paths = registered_run_paths(conn, run)?;
    let dir = private_metadata(&paths.run_dir, uid(), 0o700, true)?;
    let lock = private_metadata(&paths.owner_lock, uid(), 0o600, false)?;
    ensure(
        run.runtime_dir_identity_json.as_ref() == Some(&identity(&dir))
            && run.run_lock_identity_json.as_ref() == Some(&identity(&lock)),
        "runtime directory or owner lock identity changed; explicit recovery required",
    )?;
    Ok(paths)
}

fn registered_run_paths(conn: &Connection, run: &RunRecord) -> Result<RuntimePaths> {
    ensure_same_database(conn, &run.database_identity_json)?;
    let paths = RuntimePaths::for_run(&run.database_identity_json, run.run_id)?;
    ensure(
        paths.run_dir == Path::new(&run.runtime_path),
        "runtime registry path mismatch",
    )?;
    paths.namespace().validate(&run.database_identity_json)?;
    Ok(paths)
}

#[derive(PartialEq, Eq)]
pub(super) enum RecoveryArtifactLoss {
    DirectoryMissing,
    DirectoryReplaced(Value),
    LockMissing,
    LockReplaced(Value),
}

fn recovery_identity(path: &Path, directory: bool) -> Result<Option<Value>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let mode = if directory { 0o700 } else { 0o600 };
            check_private_metadata(&meta, uid(), mode, directory)?;
            Ok(Some(identity(&meta)))
        }
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(cause) => Err(io_error(cause)),
    }
}

pub(super) fn recovery_paths(
    conn: &Connection,
    run: &RunRecord,
) -> Result<std::result::Result<RuntimePaths, RecoveryArtifactLoss>> {
    use RecoveryArtifactLoss::*;

    let paths = registered_run_paths(conn, run)?;
    let expected_dir = run
        .runtime_dir_identity_json
        .as_ref()
        .ok_or_else(|| error("runtime recovery requires a recorded directory identity"))?;
    let expected_lock = run
        .run_lock_identity_json
        .as_ref()
        .ok_or_else(|| error("runtime recovery requires a recorded lock identity"))?;
    let Some(dir) = recovery_identity(&paths.run_dir, true)? else {
        return Ok(Err(DirectoryMissing));
    };
    if dir != *expected_dir {
        return Ok(Err(DirectoryReplaced(dir)));
    }
    let Some(lock) = recovery_identity(&paths.owner_lock, false)? else {
        return Ok(Err(LockMissing));
    };
    if lock != *expected_lock {
        return Ok(Err(LockReplaced(lock)));
    }
    Ok(Ok(paths))
}

pub(super) enum RecoveryLock {
    Acquired(RunLock),
    Held,
    ArtifactLoss(RecoveryArtifactLoss),
}

pub(crate) struct RunArtifacts {
    pub(crate) paths: RuntimePaths,
    descriptor_identity: RefCell<Option<Value>>,
}
impl RunArtifacts {
    #[cfg(test)]
    pub(crate) fn create(conn: &mut Connection, run_id: i64) -> Result<Self> {
        Self::create_with_deadline(
            conn,
            run_id,
            crate::time::Clock::now(&crate::time::SystemClock) + Duration::from_secs(5),
        )
    }
    pub(crate) fn create_with_deadline(
        conn: &mut Connection,
        run_id: i64,
        deadline: Instant,
    ) -> Result<Self> {
        let run = storage::get_run(conn, run_id)?;
        ensure_same_database(conn, &run.database_identity_json)?;
        ensure(
            run.owner_kind == OwnerKind::Creator && !run.status.terminal(),
            "artifact allocation requires the pending creator",
        )?;
        let paths = RuntimePaths::for_run(&run.database_identity_json, run_id)?;
        paths.namespace().initialize(&run.database_identity_json)?;
        DirBuilder::new()
            .mode(0o700)
            .create(&paths.run_dir)
            .map_err(|cause| {
                error(format!(
                    "runtime directory requires exclusive allocation or explicit recovery: {cause}"
                ))
            })?;
        let lock = open_private(&paths.owner_lock, true)?;
        let dir_id = identity(&private_metadata(&paths.run_dir, uid(), 0o700, true)?);
        let lock_id = identity(&lock.metadata().map_err(io_error)?);
        with_database_deadline(conn, deadline, |conn| {
            ensure_same_database(conn, &run.database_identity_json)?;
            let changed=conn.execute("UPDATE member_runs SET runtime_path=?1,runtime_dir_identity_json=?2,run_lock_identity_json=?3 WHERE run_id=?4 AND owner_epoch=?5 AND owner_kind='creator' AND runtime_dir_identity_json IS NULL",params![paths.run_dir.to_string_lossy(),dir_id.to_string(),lock_id.to_string(),run_id,run.owner_epoch])?;
            ensure(changed == 1, "artifact ownership changed during allocation")
        })?;
        Ok(Self {
            paths,
            descriptor_identity: RefCell::new(None),
        })
    }
    pub(crate) fn from_run(conn: &Connection, run: &RunRecord) -> Result<Self> {
        Ok(Self {
            paths: validate_run_paths(conn, run)?,
            descriptor_identity: RefCell::new(None),
        })
    }
    pub(crate) fn write_descriptor(&self, descriptor: &LaunchDescriptor) -> Result<()> {
        ensure(
            self.paths.run_dir
                == RuntimePaths::for_run(
                    &descriptor.identity.database_identity_json,
                    descriptor.identity.run_id,
                )?
                .run_dir,
            "descriptor path mismatch",
        )?;
        descriptor.spawn.validate()?;
        let mut file = open_private(&self.paths.descriptor, true)?;
        *self.descriptor_identity.borrow_mut() =
            Some(identity(&file.metadata().map_err(io_error)?));
        let data = serde_json::to_vec(descriptor).map_err(io_error)?;
        ensure(
            data.len() as u64 <= DESCRIPTOR_LIMIT,
            "launch descriptor exceeds private size limit",
        )?;
        file.write_all(&data).map_err(io_error)?;
        file.sync_all().map_err(io_error)
    }
    pub(crate) fn remove_descriptor(&self) -> Result<()> {
        let meta = match fs::symlink_metadata(&self.paths.descriptor) {
            Ok(meta) => meta,
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(cause) => return Err(io_error(cause)),
        };
        validate_private_file(&self.paths.descriptor, uid(), 0o600)?;
        if let Some(expected) = self.descriptor_identity.borrow().as_ref() {
            ensure(
                identity(&meta) == *expected,
                "descriptor identity changed before unlink",
            )?;
        }
        fs::remove_file(&self.paths.descriptor)
            .map_err(|cause| error(format!("descriptor unlink failed: {cause}")))
    }
}
impl Drop for RunArtifacts {
    fn drop(&mut self) {
        if self.descriptor_identity.borrow().is_some()
            && let Err(cause) = self.remove_descriptor()
        {
            eprintln!("{cause}");
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LaunchDescriptor {
    pub(crate) identity: ControlIdentity,
    pub(crate) spawn: SpawnSpec,
}
impl LaunchDescriptor {
    pub(crate) fn new(run: &RunRecord, spawn: SpawnSpec) -> Result<Self> {
        spawn.validate()?;
        Ok(Self {
            identity: ControlIdentity::from_run(run),
            spawn,
        })
    }
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(|_| error("malformed launch descriptor"))
    }
}
pub(crate) const DESCRIPTOR_LIMIT: u64 = 1024 * 1024;

fn read_descriptor_bytes(file: &mut File) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    Read::by_ref(file)
        .take(DESCRIPTOR_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    ensure(
        bytes.len() as u64 <= DESCRIPTOR_LIMIT,
        "launch descriptor exceeds private size limit",
    )?;
    Ok(bytes)
}

pub(crate) fn load_descriptor(conn: &Connection, path: &Path) -> Result<LaunchDescriptor> {
    ensure(
        path.is_absolute(),
        "absolute runner descriptor path required",
    )?;
    let mut file = open_private(path, false)?;
    ensure(
        file.metadata().map_err(io_error)?.len() <= DESCRIPTOR_LIMIT,
        "launch descriptor exceeds private size limit",
    )?;
    #[cfg(test)]
    test_support::run_hook(&test_support::AFTER_STARTUP_SIZE_CHECK, path)?;
    let bytes = read_descriptor_bytes(&mut file)?;
    let descriptor = LaunchDescriptor::parse(&bytes)?;
    descriptor.spawn.validate()?;
    let run = storage::get_run(conn, descriptor.identity.run_id)?;
    let paths = validate_run_paths(conn, &run)?;
    ensure(
        path == paths.descriptor,
        "runner descriptor was not allocated for this run",
    )?;
    ensure(
        run.owner_kind == OwnerKind::Creator
            && descriptor.identity == ControlIdentity::from_run(&run),
        "launch descriptor identity mismatch",
    )?;
    Ok(descriptor)
}

pub(crate) struct RunLock {
    file: File,
}
impl RunLock {
    pub(super) fn transfer_to_reconciler_checked(
        &self,
        conn: &mut Connection,
        expected: &RunRecord,
        process: ProcessIdentity,
        deadline: Instant,
        check: impl FnOnce(&Connection) -> Result<()>,
        clock: &dyn crate::time::Clock,
    ) -> Result<RunRecord> {
        with_database_deadline(conn, deadline, |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            check(&tx)?;
            let current = storage::get_run(&tx, expected.run_id)?;
            ensure_same_database(&tx, &expected.database_identity_json)?;
            ensure(
                crate::runtime::recovery::stable_run_identity(&current)
                    == crate::runtime::recovery::stable_run_identity(expected),
                "recovery ownership changed before CAS",
            )?;
            let next = if current.is_settled() {
                current
            } else {
                self.validate(&tx, &expected.owner())?;
                crate::runtime::recovery::advance_recovery_owner(&tx, expected, &process)?
            };
            check_deadline(clock.now(), deadline)?;
            tx.commit()?;
            Ok(next)
        })
    }
    pub(super) fn acquire_for_recovery(
        conn: &Connection,
        owner: &RunOwner,
    ) -> Result<RecoveryLock> {
        let run = storage::get_run(conn, owner.run_id)?;
        ensure(run.owner() == *owner, "stale runtime owner")?;
        let paths = match recovery_paths(conn, &run)? {
            Ok(paths) => paths,
            Err(loss) => return Ok(RecoveryLock::ArtifactLoss(loss)),
        };
        Ok(match Self::try_acquire_path(conn, owner, &paths)? {
            Some(lock) => RecoveryLock::Acquired(lock),
            None => RecoveryLock::Held,
        })
    }

    pub(crate) fn acquire(conn: &Connection, owner: &RunOwner) -> Result<Option<Self>> {
        let run = storage::get_run(conn, owner.run_id)?;
        ensure(run.owner() == *owner, "stale runtime owner")?;
        let paths = validate_run_paths(conn, &run)?;
        Self::try_acquire_path(conn, owner, &paths)
    }

    fn try_acquire_path(
        conn: &Connection,
        owner: &RunOwner,
        paths: &RuntimePaths,
    ) -> Result<Option<Self>> {
        let file = open_private(&paths.owner_lock, false)?;
        match file.try_lock() {
            Ok(()) => {
                let lock = Self { file };
                lock.validate(conn, owner)?;
                Ok(Some(lock))
            }
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(cause)) => Err(io_error(cause)),
        }
    }
    /// The run-lock counterpart of [`crate::pane_lock::PaneLock::acquire_released`].
    #[cfg(test)]
    pub(crate) fn acquire_released(conn: &Connection, owner: &RunOwner) -> Result<Option<Self>> {
        let until = crate::time::Clock::now(&crate::time::SystemClock)
            + crate::pane_lock::PaneLock::RELEASED_LOCK_GRACE;
        loop {
            if let Some(lock) = Self::acquire(conn, owner)? {
                return Ok(Some(lock));
            }
            if crate::time::Clock::now(&crate::time::SystemClock) >= until {
                return Ok(None);
            }
            crate::time::Clock::sleep(&crate::time::SystemClock, Duration::from_millis(50));
        }
    }
    pub(crate) fn validate(&self, conn: &Connection, owner: &RunOwner) -> Result<()> {
        let run = storage::get_run(conn, owner.run_id)?;
        ensure(run.owner() == *owner, "stale runtime owner")?;
        validate_run_paths(conn, &run)?;
        ensure(
            run.run_lock_identity_json.as_ref()
                == Some(&identity(&self.file.metadata().map_err(io_error)?)),
            "open owner lock identity mismatch",
        )
    }
    #[cfg(test)]
    pub(crate) fn transfer_to_runner(
        &self,
        conn: &mut Connection,
        owner: &RunOwner,
        process: ProcessIdentity,
    ) -> Result<RunOwner> {
        self.transfer_to_runner_with_deadline(
            conn,
            owner,
            process,
            crate::time::Clock::now(&crate::time::SystemClock) + Duration::from_secs(5),
            &crate::time::SystemClock,
        )
    }
    pub(crate) fn transfer_to_runner_with_deadline(
        &self,
        conn: &mut Connection,
        owner: &RunOwner,
        process: ProcessIdentity,
        deadline: Instant,
        clock: &dyn crate::time::Clock,
    ) -> Result<RunOwner> {
        ensure(
            owner.owner_kind == OwnerKind::Creator,
            "runner transfer requires creator ownership",
        )?;
        with_database_deadline(conn, deadline, |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            self.validate(&tx, owner)?;
            let epoch = owner
                .owner_epoch
                .checked_add(1)
                .ok_or_else(|| error("owner epoch exhausted"))?;
            let changed=tx.execute("UPDATE member_runs SET owner_epoch=?1,owner_kind='runner',owner_pid=?2,owner_start_identity=?3,runner_pid=?2,runner_start_identity=?3,last_health_at=?4 WHERE run_id=?5 AND owner_epoch=?6 AND owner_kind='creator'",params![epoch,process.pid,process.start_identity,clock.wall_stamp(),owner.run_id,owner.owner_epoch])?;
            ensure(changed == 1, "creator ownership transfer lost CAS")?;
            let next = storage::get_run(&tx, owner.run_id)?.owner();
            tx.commit()?;
            Ok(next)
        })
    }
}

struct PinnedFile {
    file: File,
    identity: Value,
    digest: [u8; 32],
}

pub(crate) struct RecoveryDescriptor {
    path: PathBuf,
    pinned: Option<PinnedFile>,
}

fn validated_paths(
    conn: &mut Connection,
    run: &RunRecord,
    lock: &RunLock,
    until: Instant,
    clock: &dyn crate::time::Clock,
) -> Result<RuntimePaths> {
    let paths = with_database_deadline(conn, until, |conn| {
        let current = storage::get_run(conn, run.run_id)?;
        ensure(
            crate::runtime::recovery::stable_run_identity(&current)
                == crate::runtime::recovery::stable_run_identity(run),
            "descriptor runtime ownership changed",
        )?;
        lock.validate(conn, &run.owner())?;
        validate_run_paths(conn, run)
    })?;
    let process = ProcessIdentity::current()?;
    ensure(
        run.owner_pid == process.pid && run.owner_start_identity == process.start_identity,
        "descriptor access requires the current runtime owner",
    )?;
    check_deadline(clock.now(), until)?;
    Ok(paths)
}

fn read_bounded(
    file: &mut File,
    until: Instant,
    clock: &dyn crate::time::Clock,
) -> Result<Vec<u8>> {
    check_deadline(clock.now(), until)?;
    ensure(
        file.metadata().map_err(io_error)?.len() <= DESCRIPTOR_LIMIT,
        "launch descriptor exceeds private size limit",
    )?;
    file.seek(SeekFrom::Start(0)).map_err(io_error)?;
    let bytes = read_descriptor_bytes(file)?;
    check_deadline(clock.now(), until)?;
    Ok(bytes)
}

fn validate_named(path: &Path, pinned: &PinnedFile) -> Result<()> {
    let named = private_metadata(path, uid(), 0o600, false)?;
    ensure(
        identity(&named) == pinned.identity
            && identity(&pinned.file.metadata().map_err(io_error)?) == pinned.identity,
        "descriptor identity changed before unlink",
    )
}

impl RecoveryDescriptor {
    pub(crate) fn pin(
        conn: &mut Connection,
        run: &RunRecord,
        lock: &RunLock,
        until: Instant,
        clock: &dyn crate::time::Clock,
    ) -> Result<Self> {
        let path = validated_paths(conn, run, lock, until, clock)?.descriptor;
        if !present(&path)? {
            return Ok(Self { path, pinned: None });
        }
        let mut file = open_private(&path, false)?;
        let file_identity = identity(&file.metadata().map_err(io_error)?);
        let bytes = read_bounded(&mut file, until, clock)?;
        let descriptor = LaunchDescriptor::parse(&bytes)?;
        let recorded = &descriptor.identity;
        ensure(
            recorded.owner_epoch > 0
                && recorded.owner_epoch <= run.owner_epoch
                && ControlIdentity {
                    owner_epoch: run.owner_epoch,
                    ..recorded.clone()
                } == ControlIdentity::from_run(run),
            "launch descriptor identity mismatch",
        )?;
        let pinned = PinnedFile {
            file,
            identity: file_identity,
            digest: Sha256::digest(&bytes).into(),
        };
        validate_named(&path, &pinned)?;
        check_deadline(clock.now(), until)?;
        Ok(Self {
            path,
            pinned: Some(pinned),
        })
    }

    pub(crate) fn remove(
        &mut self,
        conn: &mut Connection,
        run: &RunRecord,
        lock: &RunLock,
        until: Instant,
        clock: &dyn crate::time::Clock,
        unlink: impl FnOnce(&Path, Instant) -> Result<()>,
    ) -> Result<()> {
        let paths = validated_paths(conn, run, lock, until, clock)?;
        ensure(paths.descriptor == self.path, "descriptor pathname changed")?;
        if !present(&self.path)? {
            self.pinned = None;
            return Ok(());
        }
        let pinned = self
            .pinned
            .as_mut()
            .ok_or_else(|| error("descriptor appeared after absence was pinned"))?;
        validate_named(&self.path, pinned)?;
        let bytes = read_bounded(&mut pinned.file, until, clock)?;
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        ensure(
            digest == pinned.digest,
            "descriptor content changed before unlink",
        )?;
        validate_named(&self.path, pinned)?;
        check_deadline(clock.now(), until)?;
        unlink(&self.path, until)?;
        ensure(!present(&self.path)?, "descriptor remains after unlink")?;
        check_deadline(clock.now(), until)?;
        self.pinned = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{
        AFTER_STARTUP_SIZE_CHECK, BEFORE_MANIFEST_PUBLICATION, mutate_descriptor_identity,
        short_tempdir,
    };
    use super::*;
    use crate::runtime::test_support::Fixture;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn runner_artifact_allocation_rejects_a_symlinked_runtime_namespace() {
        let mut fixture = Fixture::new();
        let paths =
            RuntimePaths::for_run(&fixture.run.database_identity_json, fixture.run.run_id).unwrap();
        let target = fixture._dir.path().join("foreign");
        std::fs::create_dir(&target).unwrap();
        std::fs::create_dir(paths.namespace_dir.parent().unwrap()).unwrap();
        symlink(&target, &paths.namespace_dir).unwrap();
        assert!(RunArtifacts::create(&mut fixture.conn, fixture.run.run_id).is_err());
        assert!(std::fs::read_dir(&target).unwrap().next().is_none());
    }

    #[test]
    fn publication_accepts_only_a_complete_private_matching_manifest() {
        let cases = ["first", "identical", "conflicting"];
        for name in cases {
            let mut fixture = Fixture::new();
            let run = &fixture.run;
            let identity = &run.database_identity_json;
            let namespace = RuntimeNamespace::for_database(identity).unwrap();
            let manifest = &namespace.namespace_manifest;
            assert!(namespace.validate(identity).is_err(), "{name}");
            assert!(!namespace.namespace_dir.try_exists().unwrap(), "{name}");
            let winner = if name == "conflicting" {
                br#"{"instance_id":"other database"}"#.to_vec()
            } else {
                canonical_json(identity).into_bytes()
            };
            let competing = winner.clone();
            BEFORE_MANIFEST_PUBLICATION.with_borrow_mut(|hook| {
                *hook = Some(Box::new(move |path| {
                    assert!(!path.try_exists().unwrap(), "{name}");
                    if name != "first" {
                        open_private(path, true)?.write_all(&competing).unwrap();
                    }
                    Ok(())
                }));
            });
            let result = namespace.initialize(identity);
            if name == "conflicting" {
                let error = result.expect_err("conflicting manifest must fail initialization");
                assert_eq!(
                    error.message(),
                    "runtime namespace identity collision",
                    "{name}"
                );
                assert!(namespace.validate(identity).is_err(), "{name}");
                assert!(
                    RunArtifacts::create(&mut fixture.conn, run.run_id).is_err(),
                    "{name}"
                );
            } else {
                result.unwrap();
                namespace.validate(identity).unwrap();
                let manifest_inode = fs::metadata(manifest).unwrap().ino();
                let artifacts = RunArtifacts::create(&mut fixture.conn, run.run_id).unwrap();
                assert_eq!(
                    fs::metadata(&artifacts.paths.namespace_manifest)
                        .unwrap()
                        .ino(),
                    manifest_inode,
                    "{name}"
                );
            }
            assert_eq!(fs::read(manifest).unwrap(), winner, "{name}");
            assert_eq!(
                fs::metadata(manifest).unwrap().mode() & 0o777,
                0o600,
                "{name}"
            );
            let entries = fs::read_dir(namespace.namespace_dir).unwrap().count();
            assert_eq!(entries, 1 + usize::from(name != "conflicting"), "{name}");
        }
    }

    #[test]
    fn startup_checks_bytes_read_when_the_descriptor_grows_after_its_size_check() {
        let mut fixture = Fixture::new();
        let artifacts = fixture.artifacts();
        artifacts
            .write_descriptor(&LaunchDescriptor::new(&fixture.run, fixture.spec()).unwrap())
            .unwrap();
        let path = &artifacts.paths.descriptor;
        let mut bytes = fs::read(path).unwrap();
        bytes.resize(DESCRIPTOR_LIMIT.try_into().unwrap(), b' ');
        fs::write(path, bytes).unwrap();
        let loaded = load_descriptor(&fixture.conn, path).unwrap();
        assert_eq!(loaded.spawn.argv, fixture.spec().argv);
        AFTER_STARTUP_SIZE_CHECK.with_borrow_mut(|hook| {
            *hook = Some(Box::new(|path| {
                let mut file = OpenOptions::new().append(true).open(path).unwrap();
                file.write_all(b" ").unwrap();
                Ok(())
            }));
        });
        let result = load_descriptor(&fixture.conn, path);
        assert_eq!(fs::metadata(path).unwrap().len(), DESCRIPTOR_LIMIT + 1);
        assert_eq!(
            result.unwrap_err().message(),
            "launch descriptor exceeds private size limit"
        );
    }

    #[test]
    fn damaged_descriptors_fail_without_disclosing_launch_data() {
        let mut fixture = Fixture::new();
        let artifacts = fixture.artifacts();
        let descriptor = LaunchDescriptor::new(&fixture.run, fixture.spec()).unwrap();
        artifacts.write_descriptor(&descriptor).unwrap();
        let path = &artifacts.paths.descriptor;
        let original = fs::read(path).unwrap();
        let mismatch = "launch descriptor identity mismatch";
        let cases = [
            ("nonce", mismatch),
            ("epoch", mismatch),
            ("malformed", "malformed launch descriptor"),
            ("mode", "runtime artifact ownership or permissions mismatch"),
        ];
        for (name, expected) in cases {
            fs::write(path, &original).unwrap();
            match name {
                "nonce" => mutate_descriptor_identity(path, |id| id.launch_nonce = "b".repeat(64)),
                "epoch" => mutate_descriptor_identity(path, |id| id.owner_epoch += 1),
                "malformed" => fs::write(path, b"{private").unwrap(),
                "mode" => fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap(),
                _ => unreachable!(),
            }
            let cause = load_descriptor(&fixture.conn, path).unwrap_err();
            assert_eq!(cause.message(), expected, "{name}");
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    fn runner_private_metadata_validation_rejects_a_different_owner_without_privileged_chown() {
        let mut fixture = Fixture::new();
        let artifacts = fixture.artifacts();
        let lock = &artifacts.paths.owner_lock;
        let uid = fs::metadata(lock).unwrap().uid();
        validate_private_file(lock, uid, 0o600).unwrap();
        let other = uid.checked_add(1).unwrap();
        assert!(validate_private_file(lock, other, 0o600).is_err());
    }

    #[test]
    fn runner_lock_keeps_the_original_inode_exclusive_even_if_its_path_is_unlinked() {
        let mut fixture = Fixture::new();
        let artifacts = fixture.artifacts();
        let owner = fixture.run.owner();
        let held = RunLock::acquire(&fixture.conn, &owner).unwrap().unwrap();
        assert!(RunLock::acquire(&fixture.conn, &owner).unwrap().is_none());
        let path = &artifacts.paths.owner_lock;
        let original = fs::metadata(path).unwrap().ino();
        fs::remove_file(path).unwrap();
        let replacement = open_private(path, true).unwrap();
        assert_ne!(replacement.metadata().unwrap().ino(), original);
        assert!(RunLock::acquire(&fixture.conn, &owner).is_err());
        assert!(held.validate(&fixture.conn, &owner).is_err());
        let current = storage::get_run(&fixture.conn, owner.run_id).unwrap();
        assert_eq!(current.owner_epoch, owner.owner_epoch);
    }

    #[test]
    fn socket_limit_applies_to_the_whole_path_in_bytes_before_creation() {
        let temp = short_tempdir();
        let root = temp.path().canonicalize().unwrap();
        let limit = if cfg!(target_os = "macos") { 103 } else { 107 };
        let suffix = format!(".cafleet-runs/{}/1/control.sock", "x".repeat(26));
        let padding = limit - root.join("é").join(&suffix).as_os_str().len();
        let cases = [("exact", padding), ("one byte over", padding + 1)];
        for (name, len) in cases {
            let parent = root.join(format!("{}é", "x".repeat(len)));
            fs::create_dir(&parent).unwrap();
            let identity = json!({"canonical_path": parent.join("registry.db")});
            let result = RuntimePaths::for_run(&identity, 1);
            if len == padding {
                assert_eq!(
                    result.unwrap().control_socket.as_os_str().len(),
                    limit,
                    "{name}"
                );
            } else {
                let cause = result.unwrap_err();
                let expected = "complete runtime socket path exceeds platform limit";
                assert_eq!(cause.message(), expected, "{name}");
            }
            assert!(fs::read_dir(parent).unwrap().next().is_none(), "{name}");
        }
    }

    #[test]
    fn runner_database_replacement_fences_descriptors_and_owned_lock_checks() {
        let mut fixture = Fixture::new();
        let artifacts = fixture.artifacts();
        artifacts
            .write_descriptor(&LaunchDescriptor::new(&fixture.run, fixture.spec()).unwrap())
            .unwrap();
        let owner = fixture.run.owner();
        let held = RunLock::acquire(&fixture.conn, &owner).unwrap().unwrap();
        let selected = std::path::PathBuf::from(fixture.conn.path().unwrap());
        let copy = fixture._dir.path().join("replacement.db");
        fs::copy(&selected, &copy).unwrap();
        fs::rename(&selected, fixture._dir.path().join("old.db")).unwrap();
        fs::rename(&copy, &selected).unwrap();
        assert!(held.validate(&fixture.conn, &owner).is_err());
        assert!(load_descriptor(&fixture.conn, &artifacts.paths.descriptor).is_err());
        assert!(artifacts.paths.run_dir.exists());
        let current = storage::get_run(&fixture.conn, owner.run_id).unwrap();
        assert_eq!(current.owner_epoch, owner.owner_epoch);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::{ControlIdentity, LaunchDescriptor, Path, RefCell, Result};
    use std::thread::LocalKey;
    use tempfile::TempDir;

    pub(crate) fn mutate_descriptor_identity(
        path: &Path,
        mutate: impl FnOnce(&mut ControlIdentity),
    ) {
        let mut descriptor = LaunchDescriptor::parse(&std::fs::read(path).unwrap()).unwrap();
        mutate(&mut descriptor.identity);
        std::fs::write(path, serde_json::to_vec(&descriptor).unwrap()).unwrap();
        let decoded = LaunchDescriptor::parse(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(decoded.identity, descriptor.identity);
    }

    type ArtifactHook = RefCell<Option<Box<dyn FnOnce(&Path) -> Result<()>>>>;

    thread_local! {
        pub(super) static BEFORE_MANIFEST_PUBLICATION: ArtifactHook = const { RefCell::new(None) };
        pub(super) static AFTER_STARTUP_SIZE_CHECK: ArtifactHook = const { RefCell::new(None) };
    }

    pub(super) fn run_hook(hook: &'static LocalKey<ArtifactHook>, path: &Path) -> Result<()> {
        match hook.with_borrow_mut(Option::take) {
            Some(checkpoint) => checkpoint(path),
            None => Ok(()),
        }
    }

    /// A database directory under `/tmp`, because `RuntimePaths::for_run` places the control
    /// socket beneath the database parent and refuses socket paths past the platform limit.
    pub(crate) fn short_tempdir() -> TempDir {
        tempfile::Builder::new()
            .prefix(".cafleet-test-")
            .tempdir_in("/tmp")
            .unwrap()
    }
}
