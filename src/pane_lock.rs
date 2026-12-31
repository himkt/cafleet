use crate::broker::MemberRecord;
use crate::broker::Placement;
use crate::config::Settings;
use crate::db::with_database_budget;
use crate::error::CafleetError;
use crate::time::Deadline;
use rusqlite::Connection;
use std::fs::File;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

pub(crate) fn valid_input(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

pub(crate) fn member_pane_input_error(member_id: i64) -> impl FnOnce(CafleetError) -> CafleetError {
    move |error| {
        CafleetError::App(format!(
            "member {member_id} pane input: {}",
            error.message()
        ))
    }
}

pub(crate) struct PaneLock {
    file: File,
    path: PathBuf,
}

pub(crate) const LAYOUT_LOCK_WAIT: Duration = Duration::from_secs(60);

/// `<canonical database file><suffix>/<sha256 hex of key>.lock`.
fn database_lock_path(
    database_url: &str,
    suffix: &str,
    purpose: &str,
    key: &[u8],
) -> Result<PathBuf, CafleetError> {
    let database =
        std::fs::canonicalize(crate::db::database_path(database_url)?).map_err(|error| {
            CafleetError::App(format!(
                "cannot resolve database {purpose}-lock identity: {error}"
            ))
        })?;
    let mut directory = database.into_os_string();
    directory.push(suffix);
    let key = crate::digest::sha256_hex(key);
    Ok(PathBuf::from(directory).join(format!("{key}.lock")))
}

/// Opens (creating `0600` and its directory on demand) and tries the lock at `path`; `None`
/// means another holder has it.
fn open_and_try_lock(path: &Path, label: &str) -> Result<Option<File>, CafleetError> {
    open_and_try_lock_mode(path, label, false)
}

fn open_and_try_lock_mode(
    path: &Path,
    label: &str,
    shared: bool,
) -> Result<Option<File>, CafleetError> {
    let directory = path
        .parent()
        .expect("a database lock has its database-adjacent directory");
    std::fs::create_dir_all(directory).map_err(|error| {
        CafleetError::App(format!(
            "cannot create {label}-lock directory {}: {error}",
            directory.display()
        ))
    })?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|error| {
            CafleetError::App(format!(
                "cannot open {label} lock {}: {error}",
                path.display()
            ))
        })?;
    let acquired = if shared {
        check_lock_result(file.try_lock_shared(), path, label)?
    } else {
        try_lock(&file, path, label)?
    };
    Ok(acquired.then_some(file))
}

pub(crate) fn lock_path(
    database_url: &str,
    placement: &Placement,
) -> Result<PathBuf, CafleetError> {
    let pane = placement
        .mux_pane_id
        .as_deref()
        .ok_or_else(|| CafleetError::App("pane input requires a concrete placement".into()))?;
    let key = format!("{}\0{}\0{pane}", placement.backend, placement.mux_session);
    database_lock_path(database_url, ".pane-locks", "input", key.as_bytes())
}

pub(crate) fn layout_lock_path(database_url: &str, fleet_id: i64) -> Result<PathBuf, CafleetError> {
    database_lock_path(
        database_url,
        ".layout-locks",
        "layout",
        fleet_id.to_string().as_bytes(),
    )
}

/// The fleet-scoped lock serializing every member pane creation and close; dropping it releases
/// the lock.
pub(crate) struct LayoutLock {
    _file: File,
}

pub(crate) struct OwnerLock {
    _file: File,
}

impl OwnerLock {
    pub(crate) fn try_acquire(
        database_url: &str,
        fleet_id: i64,
    ) -> Result<Option<Self>, CafleetError> {
        Self::try_acquire_mode(database_url, fleet_id, false)
    }

    pub(crate) fn try_acquire_shared(
        database_url: &str,
        fleet_id: i64,
    ) -> Result<Option<Self>, CafleetError> {
        Self::try_acquire_mode(database_url, fleet_id, true)
    }

    fn try_acquire_mode(
        database_url: &str,
        fleet_id: i64,
        shared: bool,
    ) -> Result<Option<Self>, CafleetError> {
        let path = database_lock_path(
            database_url,
            ".owner-locks",
            "Director owner",
            fleet_id.to_string().as_bytes(),
        )?;
        Ok(open_and_try_lock_mode(&path, "Director owner", shared)?
            .map(|file| Self { _file: file }))
    }
}

impl LayoutLock {
    pub(crate) fn try_acquire(
        database_url: &str,
        fleet_id: i64,
    ) -> Result<Option<Self>, CafleetError> {
        let path = layout_lock_path(database_url, fleet_id)?;
        Ok(open_and_try_lock(&path, "pane layout")?.map(|file| Self { _file: file }))
    }

    /// Retry every 50 ms until `lock_deadline`; `None` means the lock stayed busy.
    pub(crate) fn acquire_within(
        database_url: &str,
        fleet_id: i64,
        lock_deadline: Deadline,
    ) -> Result<Option<Self>, CafleetError> {
        retry_until(lock_deadline, || {
            if lock_deadline.remaining().is_err() {
                return Ok(None);
            }
            Self::try_acquire(database_url, fleet_id)
                .map(|lock| lock.filter(|_| lock_deadline.remaining().is_ok()))
        })
    }
}

impl PaneLock {
    pub(crate) fn validate_binding(
        &self,
        database_url: &str,
        placement: &Placement,
    ) -> Result<(), CafleetError> {
        use std::os::unix::fs::MetadataExt;
        let path = lock_path(database_url, placement)?;
        if self.path != path {
            return Err(CafleetError::App("held pane lock binding mismatch".into()));
        }
        let open = self
            .file
            .metadata()
            .map_err(|cause| CafleetError::App(cause.to_string()))?;
        let named = std::fs::symlink_metadata(&path)
            .map_err(|cause| CafleetError::App(cause.to_string()))?;
        if !named.is_file()
            || named.file_type().is_symlink()
            || (open.dev(), open.ino()) != (named.dev(), named.ino())
        {
            return Err(CafleetError::App(
                "held pane lock pathname identity mismatch".into(),
            ));
        }
        Ok(())
    }
    pub(crate) fn try_acquire(
        database_url: &str,
        placement: &Placement,
    ) -> Result<Option<Self>, CafleetError> {
        let path = lock_path(database_url, placement)?;
        Ok(open_and_try_lock(&path, PANE_INPUT)?.map(|file| Self { file, path }))
    }

    /// Unlock explicitly between PTY turns. A forked child can keep the same file
    /// description open until exec, extending a lock released by close alone.
    pub(crate) fn release(&self) -> Result<(), CafleetError> {
        self.file.unlock().map_err(|error| {
            CafleetError::App(format!(
                "cannot release pane input {}: {error}",
                self.path.display()
            ))
        })
    }

    /// Retakes a released lock, retrying every 50 ms until `lock_deadline`; `false` means it
    /// stayed busy.
    pub(crate) fn reacquire_within(&self, lock_deadline: Deadline) -> Result<bool, CafleetError> {
        let reacquired = retry_until(lock_deadline, || {
            Ok(try_lock(&self.file, &self.path, PANE_INPUT)?.then_some(()))
        })?;
        Ok(reacquired.is_some())
    }

    /// Retry a held lock every 50 ms until `lock_deadline`; `None` means it stayed busy.
    pub(crate) fn acquire_within(
        database_url: &str,
        placement: &Placement,
        lock_deadline: Deadline,
    ) -> Result<Option<Self>, CafleetError> {
        retry_until(lock_deadline, || Self::try_acquire(database_url, placement))
    }
}

const PANE_INPUT: &str = "pane input";

/// `false` means another holder has the lock.
fn try_lock(file: &File, path: &Path, label: &str) -> Result<bool, CafleetError> {
    check_lock_result(file.try_lock(), path, label)
}

fn check_lock_result(
    result: Result<(), TryLockError>,
    path: &Path,
    label: &str,
) -> Result<bool, CafleetError> {
    match result {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(CafleetError::App(format!(
            "cannot lock {label} {}: {error}",
            path.display()
        ))),
    }
}

/// Repeats `attempt` every 50 ms until it yields a value, making one last attempt after the
/// sleep that reaches `deadline`; `None` means every attempt came up empty.
fn retry_until<T>(
    deadline: Deadline,
    mut attempt: impl FnMut() -> Result<Option<T>, CafleetError>,
) -> Result<Option<T>, CafleetError> {
    loop {
        if let Some(value) = attempt()? {
            return Ok(Some(value));
        }
        let Ok(left) = deadline.remaining() else {
            return Ok(None);
        };
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

#[cfg(test)]
impl PaneLock {
    pub(crate) const RELEASED_LOCK_GRACE: Duration = Duration::from_secs(2);
    /// Acquire a lock the caller has just seen released. A child forked by a concurrent
    /// test shares the released descriptor's flock until its exec closes it, so retry briefly.
    pub(crate) fn acquire_released(
        database_url: &str,
        placement: &Placement,
    ) -> Result<Option<Self>, CafleetError> {
        Self::acquire_within(
            database_url,
            placement,
            Deadline::until(std::time::Instant::now() + Self::RELEASED_LOCK_GRACE),
        )
    }
}

pub(crate) struct LockedMember {
    pub(crate) member: MemberRecord,
    guard: PaneLock,
}

impl LockedMember {
    pub(crate) fn pane_lock(&self, database_url: &str) -> Result<&PaneLock, CafleetError> {
        self.guard
            .validate_binding(database_url, &self.member.placement)?;
        Ok(&self.guard)
    }
}

pub(crate) struct LockedDeletion<S, T> {
    pub(crate) snapshot: S,
    pub(crate) value: T,
    guards: Vec<PaneLock>,
    _span: crate::time::DeferTermination,
}

pub(crate) fn pane_lock_for<'a>(
    guards: &'a [PaneLock],
    database_url: &str,
    placement: &Placement,
) -> Result<&'a PaneLock, CafleetError> {
    let path = lock_path(database_url, placement)?;
    let guard = guards
        .iter()
        .find(|guard| guard.path == path)
        .ok_or_else(|| CafleetError::App("matching held pane lock required".into()))?;
    guard.validate_binding(database_url, placement)?;
    Ok(guard)
}

impl<S, T> LockedDeletion<S, T> {
    pub(crate) fn pane_lock(
        &self,
        database_url: &str,
        placement: &Placement,
    ) -> Result<&PaneLock, CafleetError> {
        pane_lock_for(&self.guards, database_url, placement)
    }

    pub(crate) fn snapshot_and_pane_lock(
        &mut self,
        database_url: &str,
        placement: &Placement,
    ) -> Result<(&mut S, &PaneLock), CafleetError> {
        let guard = pane_lock_for(&self.guards, database_url, placement)?;
        Ok((&mut self.snapshot, guard))
    }
}

pub(crate) fn lock_deletion<S, T>(
    conn: &mut Connection,
    settings: &Settings,
    deadline: Deadline,
    mut load: impl FnMut(&mut Connection) -> Result<(S, Vec<(i64, Placement)>), CafleetError>,
    mut revalidate: impl FnMut(&mut Connection, &S) -> Result<Option<T>, CafleetError>,
    busy: impl Fn(i64) -> CafleetError,
) -> Result<LockedDeletion<S, T>, CafleetError> {
    let span = crate::time::DeferTermination::begin()?;
    loop {
        let (snapshot, targets) = with_database_budget(conn, deadline, &mut load)?;
        let mut targets = targets
            .into_iter()
            .map(|(member_id, placement)| {
                let path = lock_path(&settings.database_url, &placement)
                    .map_err(member_pane_input_error(member_id))?;
                Ok((path, member_id, placement))
            })
            .collect::<Result<Vec<_>, CafleetError>>()?;
        targets.sort_by(|left, right| (&left.0, left.1).cmp(&(&right.0, right.1)));
        targets.dedup_by(|left, right| left.0 == right.0);
        let mut guards = Vec::new();
        for (_, member_id, placement) in targets {
            deadline.remaining()?;
            let guard = PaneLock::acquire_within(&settings.database_url, &placement, deadline)
                .map_err(member_pane_input_error(member_id))?
                .ok_or_else(|| busy(member_id))?;
            guards.push(guard);
        }
        let value = with_database_budget(conn, deadline, |conn| revalidate(conn, &snapshot))?;
        if let Some(value) = value {
            return Ok(LockedDeletion {
                snapshot,
                value,
                _span: span,
                guards,
            });
        }
        drop(guards);
        std::thread::sleep(deadline.remaining()?.min(Duration::from_millis(50)));
    }
}

const PRESS_LOCK_RESERVE: Duration = Duration::from_secs(1);

pub(crate) fn lock_member_with_reservation(
    conn: &mut Connection,
    settings: &Settings,
    member: &MemberRecord,
    deadline: Deadline,
) -> Result<Option<LockedMember>, CafleetError> {
    let placement = &member.placement;
    let lock_deadline = deadline.reserving(PRESS_LOCK_RESERVE);
    let Some(guard) = retry_until(lock_deadline, || {
        if lock_deadline.remaining().is_err() {
            return Ok(None);
        }
        PaneLock::try_acquire(&settings.database_url, placement)
    })
    .map_err(member_pane_input_error(member.member_id))?
    else {
        return Ok(None);
    };
    let current = with_database_budget(conn, deadline, |conn| {
        crate::broker::get_member(conn, member.member_id, member.fleet_id)
    })?
    .ok_or_else(|| CafleetError::App(format!("Member {} not found", member.member_id)))?;
    if current.placement != member.placement {
        return Err(CafleetError::App(format!(
            "member {} placement changed while acquiring pane input",
            member.member_id
        )));
    }
    Ok(Some(LockedMember {
        member: current,
        guard,
    }))
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::register;
    use crate::db::test_support::initialized_file_conn;
    use crate::pane_lock::*;

    pub(crate) struct LockFixture {
        pub(crate) _dir: tempfile::TempDir,
        pub(crate) conn: Connection,
        pub(crate) settings: Settings,
        pub(crate) member: MemberRecord,
    }

    impl LockFixture {
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            let (fleet, _) = create_fleet_fixture(&mut conn, "locks");
            let worker = register(&mut conn, fleet, "worker", Some("%2"));
            let member = crate::broker::active_member(&conn, worker).unwrap();
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            Self {
                _dir: dir,
                conn,
                settings,
                member,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::LockFixture;
    use super::*;
    use crate::runtime::system::test_support::TestChild;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;
    use std::time::Instant;

    #[test]
    fn runner_recovery_pane_guard_validates_the_actual_database_placement_and_named_inode() {
        let f = LockFixture::new();
        let url = &f.settings.database_url;
        let pane = &f.member.placement;
        let held = PaneLock::try_acquire(url, pane).unwrap().unwrap();
        held.validate_binding(url, pane).unwrap();
        let mut changed = pane.clone();
        changed.mux_pane_id = Some("%foreign".into());
        assert!(held.validate_binding(url, &changed).is_err());
        let sibling = f._dir.path().join("sibling.db");
        File::create(&sibling).unwrap();
        let other = Settings::for_database(&sibling);
        assert!(held.validate_binding(&other.database_url, pane).is_err());
        let path = lock_path(url, pane).unwrap();
        fs::rename(&path, path.with_extension("retained")).unwrap();
        fs::write(&path, b"replacement").unwrap();
        assert!(held.validate_binding(url, pane).is_err());
        assert_eq!(fs::read(path).unwrap(), b"replacement");
    }

    #[test]
    #[ignore = "pane and layout lock holder subprocess"]
    fn lock_holder() {
        let url = std::env::var("LOCK_DATABASE").unwrap();
        let worker = std::env::var("LOCK_WORKER").unwrap().parse().unwrap();
        let conn = crate::db::connect(&url).unwrap();
        let member = crate::broker::active_member(&conn, worker).unwrap();
        let _pane = PaneLock::try_acquire(&url, &member.placement)
            .unwrap()
            .unwrap();
        let _layout = LayoutLock::try_acquire(&url, member.fleet_id)
            .unwrap()
            .unwrap();
        File::create("ready").unwrap();
        std::thread::sleep(Duration::from_secs(15));
    }

    #[test]
    fn killing_the_holder_releases_both_pane_and_layout_locks() {
        let f = LockFixture::new();
        let url = &f.settings.database_url;
        let fleet = f.member.fleet_id;
        let pane = &f.member.placement;
        let mut child = TestChild::new(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--ignored", test_path!(lock_holder)])
                .current_dir(f._dir.path())
                .env("LOCK_DATABASE", url)
                .env("LOCK_WORKER", f.member.member_id.to_string())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let until = Instant::now() + Duration::from_secs(5);
        while !f._dir.path().join("ready").try_exists().unwrap() {
            assert_eq!(child.try_wait().unwrap(), None);
            assert!(
                Instant::now() < until,
                "lock holder did not signal readiness"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(PaneLock::try_acquire(url, pane).unwrap().is_none());
        assert!(LayoutLock::try_acquire(url, fleet).unwrap().is_none());
        child.kill().unwrap();
        let status = child.poll_until(until).unwrap().expect("reap lock holder");
        assert_eq!(status.signal(), Some(nix::libc::SIGKILL));
        let _pane = PaneLock::acquire_released(url, pane).unwrap().unwrap();
        let _layout = LayoutLock::acquire_within(url, fleet, Deadline::until(until))
            .unwrap()
            .unwrap();
    }

    #[test]
    fn canonical_database_aliases_share_private_locks_for_each_pane_and_fleet() {
        let f = LockFixture::new();
        let url = &f.settings.database_url;
        let pane = &f.member.placement;
        let canonical = fs::canonicalize(f.conn.path().unwrap()).unwrap();
        let alias = f._dir.path().join("alias.db");
        symlink(&canonical, &alias).unwrap();
        let alias = Settings::for_database(&alias).database_url;
        let held = PaneLock::try_acquire(url, pane).unwrap().unwrap();
        let path = lock_path(url, pane).unwrap();
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        fs::write(&path, b"marker").unwrap();
        assert!(PaneLock::try_acquire(&alias, pane).unwrap().is_none());
        let mut backend = pane.clone();
        backend.backend = "herdr".into();
        let mut session = pane.clone();
        session.mux_session = "other".into();
        let cases = [("backend", backend), ("session", session)];
        for (name, distinct) in cases {
            let free = PaneLock::try_acquire(url, &distinct).unwrap();
            assert!(free.is_some(), "{name}");
        }
        drop(held);
        let next = PaneLock::acquire_released(&alias, pane).unwrap().unwrap();
        assert_eq!(next.file.metadata().unwrap().ino(), metadata.ino());
        assert_eq!(fs::read(path).unwrap(), b"marker");

        let digest = crate::digest::sha256_hex(b"7");
        let path = format!("{}.layout-locks/{digest}.lock", canonical.display());
        let _held = LayoutLock::try_acquire(url, 7).unwrap().unwrap();
        assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
        assert!(LayoutLock::try_acquire(&alias, 7).unwrap().is_none());
        assert!(LayoutLock::try_acquire(url, 8).unwrap().is_some());
    }

    #[test]
    fn deletion_deduplicates_physical_panes_and_revalidates_after_all_locks() {
        let mut f = LockFixture::new();
        let url = &f.settings.database_url;
        let mut panes = [f.member.placement.clone(), f.member.placement];
        panes[1].mux_pane_id = Some("%99".into());
        panes.sort_by_key(|pane| lock_path(url, pane).unwrap());
        let [low, high] = panes;
        let mut shared = low.clone();
        shared.mux_window_id = Some("@99".into());
        let targets = vec![(1, high.clone()), (2, low.clone()), (3, shared.clone())];
        let locked = lock_deletion(
            &mut f.conn,
            &f.settings,
            Deadline::new(),
            |_| Ok(((), targets.clone())),
            |_, _| {
                assert!(PaneLock::try_acquire(url, &low)?.is_none());
                assert!(PaneLock::try_acquire(url, &high)?.is_none());
                Ok(Some(()))
            },
            |id| panic!("duplicate lock for member {id}"),
        )
        .unwrap();
        let [first, second] = &locked.guards[..] else {
            panic!("expected one guard per distinct pane");
        };
        assert!(std::ptr::eq(locked.pane_lock(url, &low).unwrap(), first));
        assert!(std::ptr::eq(locked.pane_lock(url, &shared).unwrap(), first));
        assert!(std::ptr::eq(locked.pane_lock(url, &high).unwrap(), second));
        drop(locked);
        assert!(PaneLock::acquire_released(url, &low).unwrap().is_some());
        assert!(PaneLock::acquire_released(url, &high).unwrap().is_some());
    }

    #[test]
    #[ignore = "owned deletion lock signal subprocess"]
    fn deletion_signal_child() {
        use nix::sys::pthread::pthread_kill;
        use nix::sys::signal::{SigSet, Signal};
        use std::os::unix::thread::JoinHandleExt;

        let mut f = LockFixture::new();
        let url = f.settings.database_url.clone();
        let mut panes = [f.member.placement.clone(), f.member.placement.clone()];
        panes[1].mux_pane_id = Some("%99".into());
        panes.sort_by_key(|pane| lock_path(&url, pane).unwrap());
        let [first, second] = panes;
        let held = PaneLock::try_acquire(&url, &second).unwrap().unwrap();
        let deadline = Deadline::new();
        let first_target = first.clone();
        let deletion = std::thread::spawn(move || {
            let mut termination = SigSet::empty();
            termination.add(Signal::SIGTERM);
            termination.thread_unblock().unwrap();
            let locked = lock_deletion(
                &mut f.conn,
                &f.settings,
                deadline,
                |_| Ok(((), vec![(1, first_target.clone()), (2, second.clone())])),
                |_, _| Ok(Some(())),
                |id| panic!("pane {id} stayed busy"),
            )
            .unwrap();
            assert_eq!(locked.guards.len(), 2);
            println!("deletion acquired both locks after SIGTERM");
            drop(locked);
            panic!("deletion returned with SIGTERM pending");
        });
        loop {
            let probe = PaneLock::try_acquire(&url, &first).unwrap();
            if probe.is_none() {
                break;
            }
            drop(probe);
            deadline.remaining().unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        pthread_kill(deletion.as_pthread_t(), Signal::SIGTERM).unwrap();
        held.release().unwrap();
        deletion.join().unwrap();
    }

    #[test]
    fn deletion_defers_termination_while_waiting_for_a_second_pane_lock() {
        let child = crate::cli::test_support::run_test_child(
            &mut Command::new(std::env::current_exe().unwrap()),
            test_path!(deletion_signal_child),
        );
        assert_eq!(child.status.signal(), Some(nix::libc::SIGTERM), "{child:?}");
        let stdout = String::from_utf8(child.stdout).unwrap();
        assert!(
            stdout.contains("deletion acquired both locks after SIGTERM"),
            "{stdout}"
        );
    }

    #[test]
    fn press_reservation_skips_lock_acquisition_when_only_the_reserved_second_remains() {
        let mut f = LockFixture::new();
        let path = lock_path(&f.settings.database_url, &f.member.placement).unwrap();
        let at_bound = Instant::now() + Duration::from_secs(1);
        let result = lock_member_with_reservation(
            &mut f.conn,
            &f.settings,
            &f.member,
            Deadline::until(at_bound),
        )
        .unwrap();
        assert!(result.is_none());
        let attempted_at_bound = path.parent().unwrap().exists();
        assert!(!attempted_at_bound, "a lock was attempted");

        let before_bound = Instant::now() + Duration::from_millis(1500);
        let result = lock_member_with_reservation(
            &mut f.conn,
            &f.settings,
            &f.member,
            Deadline::until(before_bound),
        )
        .unwrap();
        assert!(result.is_some());
        assert!(path.is_file());
    }

    #[test]
    fn an_expired_wait_reports_busy_after_its_full_budget() {
        let f = LockFixture::new();
        let url = &f.settings.database_url;
        let _held = LayoutLock::try_acquire(url, 1).unwrap().unwrap();
        let started = Instant::now();
        let wait = Duration::from_millis(300);
        let deadline = Deadline::until(started + wait);
        let acquired = LayoutLock::acquire_within(url, 1, deadline).unwrap();
        assert!(acquired.is_none());
        let waited = started.elapsed();
        assert!(waited >= wait, "{waited:?}");
        assert!(waited < Duration::from_secs(2), "{waited:?}");
    }
}
