#[cfg(test)]
use crate::broker::runtime::CleanupState;
use crate::runtime::*;
use cafleet_terminal::pty::{Command, Exit, Pty, PtyChild};
use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProcessIdentity {
    pub(crate) pid: i64,
    pub(crate) start_identity: String,
}
impl ProcessIdentity {
    pub(crate) fn current() -> Result<Self> {
        Self::read(i64::from(std::process::id()))?
            .ok_or_else(|| error("current process identity unavailable"))
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn read(pid: i64) -> Result<Option<Self>> {
        Ok(kernel_process(pid)?.map(|process| process.identity))
    }
    #[cfg(not(target_os = "macos"))]
    pub(crate) fn read(pid: i64) -> Result<Option<Self>> {
        Self::from_stat(pid, std::fs::read_to_string(format!("/proc/{pid}/stat")))
    }
    #[cfg(not(target_os = "macos"))]
    pub(super) fn from_stat(pid: i64, stat: io::Result<String>) -> Result<Option<Self>> {
        let Some(text) = present_stat(stat)? else {
            return Ok(None);
        };
        let (_, tail) = text
            .rsplit_once(')')
            .ok_or_else(|| error("malformed process stat"))?;
        let fields: Vec<_> = tail.split_whitespace().collect();
        let start = fields
            .get(19)
            .ok_or_else(|| error("missing process birth time"))?;
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(io_error)?;
        Ok(Some(Self {
            pid,
            start_identity: format!("{}:{start}", boot.trim()),
        }))
    }
    pub(crate) fn matches(&self) -> Result<bool> {
        Ok(Self::read(self.pid)?.as_ref() == Some(self))
    }
    /// An unreaped zombie keeps its identity but is not alive.
    pub(crate) fn is_alive(&self) -> Result<bool> {
        Ok(self.matches()? && !stopped(self.pid)?)
    }

    pub(crate) fn parent_pid(&self) -> Result<Option<i64>> {
        if !self.is_alive()? {
            return Ok(None);
        }
        #[cfg(target_os = "macos")]
        let parent = i64::from(process_short_info(self.pid)?.pbsi_ppid);
        #[cfg(target_os = "linux")]
        let parent = match std::fs::read(format!("/proc/{}/stat", self.pid)) {
            Ok(stat) => parse_stat_parent(self.pid, &stat)?,
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(cause) => return Err(io_error(cause)),
        };
        Ok((parent > 0 && self.is_alive()?).then_some(parent))
    }
}

#[cfg(target_os = "macos")]
struct KernelProcess {
    identity: ProcessIdentity,
    zombie: bool,
}
// LP64 Darwin kinfo_proc: kp_proc.p_starttime (timeval) at 0, p_stat at 36, p_pid at 40.
#[cfg(target_os = "macos")]
const KINFO_PROC_BYTES: usize = 648;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn kern_proc(
    selector: nix::libc::c_int,
    argument: nix::libc::c_int,
    buffer: Option<&mut [u8]>,
) -> io::Result<usize> {
    let mut mib = [
        nix::libc::CTL_KERN,
        nix::libc::KERN_PROC,
        selector,
        argument,
    ];
    let (old, mut length): (*mut nix::libc::c_void, nix::libc::size_t) = match buffer {
        Some(buffer) => (buffer.as_mut_ptr().cast(), buffer.len()),
        None => (std::ptr::null_mut(), 0),
    };
    // SAFETY: `mib` is a live four-element array and its length is passed exactly. With a
    // buffer, `old` points to a live, writable byte slice whose capacity is passed in `length`;
    // the kernel writes at most `length` bytes and stores the written count back into `length`.
    // Without one, `old` is null and the kernel only stores the required size into `length`.
    // No new value is set.
    let status = unsafe {
        nix::libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as nix::libc::c_uint,
            old,
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(length)
}
#[cfg(target_os = "macos")]
fn kernel_process(pid: i64) -> Result<Option<KernelProcess>> {
    const SZOMB: u8 = 5;
    let pid32 = i32::try_from(pid).map_err(io_error)?;
    let mut bytes = [0u8; KINFO_PROC_BYTES];
    let length = kern_proc(nix::libc::KERN_PROC_PID, pid32, Some(&mut bytes))
        .map_err(|cause| error(format!("cannot establish process start identity: {cause}")))?;
    if length == 0 {
        return Ok(None);
    }
    ensure(
        length == KINFO_PROC_BYTES,
        "kern.proc.pid returned an unexpected kinfo_proc size",
    )?;
    let reported = i32::from_ne_bytes(bytes[40..44].try_into().expect("four-byte p_pid"));
    ensure(
        i64::from(reported) == pid,
        "kern.proc.pid returned another process",
    )?;
    let seconds = i64::from_ne_bytes(bytes[0..8].try_into().expect("eight-byte tv_sec"));
    let micros = i32::from_ne_bytes(bytes[8..12].try_into().expect("four-byte tv_usec"));
    Ok(Some(KernelProcess {
        identity: ProcessIdentity {
            pid,
            start_identity: format!("{seconds}:{micros}"),
        },
        zombie: bytes[36] == SZOMB,
    }))
}
#[cfg(target_os = "macos")]
fn group_members(group: i32) -> Result<Vec<i64>> {
    const ATTEMPTS: usize = 3;
    const SLACK_RECORDS: usize = 8;
    for _ in 0..ATTEMPTS {
        let size = kern_proc(nix::libc::KERN_PROC_PGRP, group, None).map_err(io_error)?;
        let mut buffer = vec![0u8; size + SLACK_RECORDS * KINFO_PROC_BYTES];
        let length = match kern_proc(nix::libc::KERN_PROC_PGRP, group, Some(&mut buffer)) {
            Ok(length) => length,
            Err(cause) if cause.raw_os_error() == Some(nix::libc::ENOMEM) => continue,
            Err(cause) => return Err(io_error(cause)),
        };
        let (records, partial) = buffer[..length].as_chunks::<KINFO_PROC_BYTES>();
        ensure(
            partial.is_empty(),
            "kern.proc.pgrp returned a partial kinfo_proc record",
        )?;
        return Ok(records
            .iter()
            .map(|record| {
                i64::from(i32::from_ne_bytes(
                    record[40..44].try_into().expect("four-byte p_pid"),
                ))
            })
            .collect());
    }
    Err(error("kern.proc.pgrp kept growing during the read"))
}
#[cfg(not(target_os = "macos"))]
fn group_members(group: i32) -> Result<Vec<i64>> {
    let mut members = Vec::new();
    for entry in std::fs::read_dir("/proc").map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        match nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(pid))) {
            Ok(pgid) if pgid.as_raw() == group => members.push(i64::from(pid)),
            Ok(_) | Err(nix::errno::Errno::ESRCH) => {}
            Err(cause) => return Err(io_error(cause)),
        }
    }
    Ok(members)
}
#[cfg(target_os = "macos")]
fn stopped(pid: i64) -> Result<bool> {
    Ok(kernel_process(pid)?.is_none_or(|process| process.zombie))
}
// A task reaped after its `/proc/<pid>` entry was found fails the stat read with ESRCH rather
// than ENOENT; both mean the process is gone.
#[cfg(not(target_os = "macos"))]
fn present_stat(stat: io::Result<String>) -> Result<Option<String>> {
    match stat {
        Ok(text) => Ok(Some(text)),
        Err(cause)
            if cause.kind() == io::ErrorKind::NotFound
                || cause.raw_os_error() == Some(nix::libc::ESRCH) =>
        {
            Ok(None)
        }
        Err(cause) => Err(io_error(cause)),
    }
}
#[cfg(not(target_os = "macos"))]
fn stopped(pid: i64) -> Result<bool> {
    stopped_from_stat(std::fs::read_to_string(format!("/proc/{pid}/stat")))
}
#[cfg(not(target_os = "macos"))]
fn stopped_from_stat(stat: io::Result<String>) -> Result<bool> {
    let Some(text) = present_stat(stat)? else {
        return Ok(true);
    };
    Ok(text
        .rsplit_once(')')
        .ok_or_else(|| error("malformed process status"))?
        .1
        .trim_start()
        .starts_with('Z'))
}

trait ProcessObservations {
    fn members(&mut self, group: i32) -> Result<Vec<i64>>;
    fn identity(&mut self, pid: i64) -> Result<Option<ProcessIdentity>>;
    fn stopped(&mut self, pid: i64) -> Result<bool>;
}

struct NativeProcessObservations;

impl ProcessObservations for NativeProcessObservations {
    fn members(&mut self, group: i32) -> Result<Vec<i64>> {
        group_members(group)
    }

    fn identity(&mut self, pid: i64) -> Result<Option<ProcessIdentity>> {
        ProcessIdentity::read(pid)
    }

    fn stopped(&mut self, pid: i64) -> Result<bool> {
        stopped(pid)
    }
}

/// Sends `signal` to `pid`; a process that is already gone counts as signalled.
pub(super) fn signal_pid(pid: i64, signal: nix::sys::signal::Signal) -> Result<()> {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(pid).map_err(io_error)?);
    match nix::sys::signal::kill(pid, signal) {
        Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
        Err(cause) => Err(io_error(cause)),
    }
}

/// The members of `group` that have not exited; an unreaped zombie member counts as exited.
fn live_group_members(group: i32) -> Result<Vec<i64>> {
    let mut live = Vec::new();
    for pid in group_members(group)? {
        if !stopped(pid)? {
            live.push(pid);
        }
    }
    Ok(live)
}

pub(super) fn recover_descendants(
    run: &crate::broker::runtime::RunRecord,
    deadlines: ShutdownDeadlines,
    clock: &dyn crate::time::Clock,
) -> Result<ShutdownOutcome> {
    let mut outcome = ShutdownOutcome::complete(None);
    let Some(child) = run.child_process()? else {
        return Ok(outcome);
    };
    let group = i32::try_from(child.pid).map_err(io_error)?;
    if !child.is_alive()? {
        if !live_group_members(group)?.is_empty() {
            outcome
                .fail("descendant ownership cannot be anchored to the recorded child generation");
        }
        return Ok(outcome);
    }
    let mut owned = BTreeMap::new();
    owned.insert(child.pid, child.clone());
    for signal in [
        nix::sys::signal::Signal::SIGTERM,
        nix::sys::signal::Signal::SIGKILL,
    ] {
        let anchored = owned
            .values()
            .try_fold(false, |found, process| -> Result<bool> {
                Ok(found || process.matches()?)
            })?;
        if !anchored {
            if !live_group_members(group)?.is_empty() {
                outcome.fail("descendant ownership lost its recorded process generation");
            }
            break;
        }
        for pid in group_members(group)? {
            if let Some(process) = ProcessIdentity::read(pid)? {
                if let Some(previous) = owned.get(&pid) {
                    ensure(
                        previous == &process,
                        "recovery descendant PID generation changed",
                    )?;
                } else {
                    owned.insert(pid, process);
                }
            }
        }
        for process in owned.values() {
            if process.is_alive()? {
                signal_pid(process.pid, signal)?;
            }
        }
        let until = if signal == nix::sys::signal::Signal::SIGTERM {
            deadlines.child_deadline()
        } else {
            deadlines.storage_deadline()
        };
        while clock.now() < until {
            let alive = owned.values().try_fold(false, |alive, process| {
                Ok::<_, CafleetError>(alive || process.is_alive()?)
            })?;
            if !alive {
                break;
            }
            nap_until(clock, until);
        }
    }
    for process in owned.values() {
        if process.is_alive()? {
            outcome.fail("verified descendants remain after the original cleanup deadline");
            break;
        }
    }
    Ok(outcome)
}

pub(crate) struct PtySession {
    pty: Option<Pty>,
    child: Option<PtyChild>,
    native: Option<ProcessIdentity>,
    exit: Option<ChildExit>,
    owned: BTreeMap<i64, ProcessIdentity>,
    group_closed: bool,
    shutdown_deadlines: Option<ShutdownDeadlines>,
    clock: std::sync::Arc<dyn crate::time::Clock>,
}
impl PtySession {
    pub(crate) fn has_child(&self) -> bool {
        self.child.is_some()
    }
    pub(crate) fn prepare(
        size: TerminalSize,
        clock: std::sync::Arc<dyn crate::time::Clock>,
    ) -> Result<Self> {
        size.validate()?;
        let pty = Pty::prepare(size.into()).map_err(io_error)?;
        Ok(Self {
            pty: Some(pty),
            child: None,
            native: None,
            exit: None,
            owned: BTreeMap::new(),
            group_closed: false,
            shutdown_deadlines: None,
            clock,
        })
    }
    pub(crate) fn spawn(&mut self, spec: &SpawnSpec) -> Result<ProcessIdentity> {
        self.spawn_with_error_detail(spec, false)
    }

    pub(super) fn spawn_launch(&mut self, spec: &SpawnSpec) -> Result<ProcessIdentity> {
        self.spawn_with_error_detail(spec, true)
    }

    fn spawn_with_error_detail(
        &mut self,
        spec: &SpawnSpec,
        explain_spawn_error: bool,
    ) -> Result<ProcessIdentity> {
        ensure(
            self.native.is_none() && self.child.is_none(),
            "native child spawn is single-use",
        )?;
        spec.validate()?;
        let mut command = Command::new(&spec.argv[0]);
        command.args(&spec.argv[1..]);
        command.current_dir(&spec.cwd);
        for (key, value) in &spec.environment {
            command.env(key, value);
        }
        let child = self
            .pty
            .as_mut()
            .ok_or_else(|| error("prepared PTY slave required"))?
            .spawn(&command)
            .map_err(|cause| {
                if explain_spawn_error {
                    error(format!("native child spawn failed: {cause}"))
                } else {
                    error("native child spawn failed")
                }
            })?;
        let pid = i64::from(child.pid());
        self.child = Some(child);
        let native = ProcessIdentity::read(pid)?
            .ok_or_else(|| error("native child start identity unavailable"))?;
        self.native = Some(native.clone());
        self.owned.insert(pid, native.clone());
        self.refresh_owned()?;
        Ok(native)
    }
    pub(crate) fn try_wait(&mut self) -> Result<Option<ChildExit>> {
        self.try_wait_with(&mut NativeProcessObservations)
    }

    /// Pins the process group only once the leader is a zombie: until it is reaped, the zombie
    /// keeps its PID and therefore the group ID, so the scan still sees every live member.
    fn try_wait_with(
        &mut self,
        observed: &mut impl ProcessObservations,
    ) -> Result<Option<ChildExit>> {
        if self.exit.is_some() {
            return Ok(self.exit);
        }
        if self.child.is_none() {
            return Ok(None);
        }
        if let Some(native) = &self.native
            && !observed.stopped(native.pid)?
        {
            return Ok(None);
        }
        self.refresh_owned_with(observed)?;
        let child = self.child.as_mut().expect("checked child");
        if let Some(status) = child.try_wait().map_err(io_error)? {
            self.exit = Some(match status {
                Exit::Code(code) => ChildExit::Code(code),
                Exit::Signal(signal) => ChildExit::Signal(signal),
            });
            self.begin_shutdown(ShutdownDeadlines::starting_now(self.clock.as_ref()));
        }
        Ok(self.exit)
    }
    fn refresh_owned(&mut self) -> Result<()> {
        self.refresh_owned_with(&mut NativeProcessObservations)
    }

    fn refresh_owned_with(&mut self, observed: &mut impl ProcessObservations) -> Result<()> {
        let Some(native) = &self.native else {
            return Ok(());
        };
        if self.group_closed {
            return Ok(());
        }
        let group = i32::try_from(native.pid).map_err(io_error)?;
        let members = observed.members(group)?;
        if members.is_empty() {
            self.group_closed = true;
            return Ok(());
        }
        let mut active = Vec::new();
        for pid in members {
            if let Some(process) = observed.identity(pid)?
                && !observed.stopped(pid)?
            {
                active.push(process);
            }
        }
        if active.is_empty() {
            self.group_closed = true;
            return Ok(());
        }
        let anchored = self.owned.values().try_fold(
            self.child.is_some() && self.exit.is_none(),
            |found, identity| {
                observed
                    .identity(identity.pid)
                    .map(|current| found || current.as_ref() == Some(identity))
            },
        )?;
        if !anchored && observed.members(group)?.is_empty() {
            self.group_closed = true;
            return Ok(());
        }
        ensure(anchored, "owned process group lost its pinned generation")?;
        for process in active {
            if let Some(prior) = self.owned.get(&process.pid) {
                ensure(
                    prior == &process,
                    "owned PID was replaced by another generation",
                )?;
            } else {
                self.owned.insert(process.pid, process);
            }
        }
        Ok(())
    }
    pub(crate) fn signal_verified(&mut self, signal: nix::sys::signal::Signal) -> Result<()> {
        if self.native.is_none()
            && self.exit.is_none()
            && let Some(child) = self.child.as_mut()
        {
            signal_pid(i64::from(child.pid()), signal)?;
        }
        self.refresh_owned()?;
        for process in self.owned.values() {
            if stopped(process.pid)? {
                continue;
            }
            if let Some(current) = ProcessIdentity::read(process.pid)? {
                ensure(
                    current == *process,
                    "process generation changed before termination",
                )?;
                if stopped(process.pid)? {
                    continue;
                }
                signal_pid(process.pid, signal)?;
            }
        }
        Ok(())
    }
    pub(crate) fn survivors(&mut self) -> Result<bool> {
        self.survivors_with(&mut NativeProcessObservations)
    }

    fn survivors_with(&mut self, observed: &mut impl ProcessObservations) -> Result<bool> {
        self.refresh_owned_with(observed)?;
        for process in self.owned.values() {
            if observed.stopped(process.pid)? {
                continue;
            }
            if let Some(current) = observed.identity(process.pid)? {
                ensure(
                    current == *process,
                    "owned PID generation changed during cleanup",
                )?;
                return Ok(true);
            }
        }
        self.unpinned_group_member(observed)
    }

    /// A live member of the native's process group still belongs to this run even when the
    /// ownership refresh never pinned it, so cleanup must not report it as gone.
    fn unpinned_group_member(&self, observed: &mut impl ProcessObservations) -> Result<bool> {
        let Some(native) = &self.native else {
            return Ok(false);
        };
        let group = i32::try_from(native.pid).map_err(io_error)?;
        for pid in observed.members(group)? {
            if observed.identity(pid)?.is_some() && !observed.stopped(pid)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(crate) fn begin_shutdown(&mut self, deadlines: ShutdownDeadlines) -> ShutdownDeadlines {
        let first = match self.shutdown_deadlines {
            Some(prior) if prior.child_deadline() <= deadlines.child_deadline() => prior,
            _ => deadlines,
        };
        self.shutdown_deadlines = Some(first);
        first
    }
    pub(crate) fn shutdown(&mut self, deadlines: ShutdownDeadlines) -> ShutdownOutcome {
        let deadlines = self.begin_shutdown(deadlines);
        let mut diagnostics = Vec::new();
        note(
            &mut diagnostics,
            self.signal_verified(nix::sys::signal::Signal::SIGTERM),
        );
        while self.clock.now() < deadlines.child_deadline() {
            if note(&mut diagnostics, self.try_wait()).is_none() {
                break;
            }
            match note(&mut diagnostics, self.survivors()) {
                Some(true) => {}
                Some(false) | None => break,
            }
            let mut bytes = [0; 16384];
            match self.try_read(&mut bytes) {
                Ok(_) => {}
                Err(cause) if cause.kind() == io::ErrorKind::WouldBlock => {}
                Err(cause) => {
                    diagnostics.push(cause.to_string());
                    break;
                }
            }
            self.clock.sleep(
                Duration::from_millis(5).min(
                    deadlines
                        .child_deadline()
                        .saturating_duration_since(self.clock.now()),
                ),
            );
        }
        note(
            &mut diagnostics,
            self.signal_verified(nix::sys::signal::Signal::SIGKILL),
        );
        note(&mut diagnostics, self.close());
        while self.clock.now() < deadlines.storage_deadline() {
            let waited = self.try_wait();
            let alive = self.survivors();
            match (waited, alive) {
                (Ok(status), Ok(false)) if status.is_some() || self.native.is_none() => break,
                (Err(cause), _) | (_, Err(cause)) => {
                    diagnostics.push(cause.message().into_owned());
                    break;
                }
                _ => {}
            }
            nap_until(self.clock.as_ref(), deadlines.storage_deadline());
        }
        if note(&mut diagnostics, self.survivors()) == Some(true) {
            diagnostics.push("owned descendants remain unconfirmed".into());
        }
        if self.child.is_some() && self.native.is_none() {
            diagnostics.push(
                "native start identity unavailable; descendant cleanup remains unverified".into(),
            );
        }
        if self.child.is_some() && self.exit.is_none() {
            diagnostics.push("native child reaping remains unconfirmed".into());
        }
        ShutdownOutcome::new(self.exit, diagnostics)
    }
}
impl ByteInput for PtySession {
    fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match &mut self.pty {
            Some(pty) => pty.try_read(bytes),
            None => Ok(0),
        }
    }
}
impl PtyIo for PtySession {
    fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.pty
            .as_mut()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?
            .try_write(bytes)
    }
    fn wait_writable(&mut self, deadline: Instant) -> io::Result<()> {
        self.pty
            .as_ref()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?
            .wait_writable(deadline)
    }
    fn resize(&mut self, size: TerminalSize) -> Result<()> {
        size.validate()?;
        self.pty
            .as_mut()
            .ok_or_else(|| error("PTY is closed"))?
            .resize(size.into())
            .map_err(io_error)
    }
    fn close(&mut self) -> Result<()> {
        if let Some(mut pty) = self.pty.take() {
            pty.close();
        }
        Ok(())
    }
}
impl Drop for PtySession {
    fn drop(&mut self) {
        if self.child.is_some() && (self.exit.is_none() || self.pty.is_some()) {
            let outcome = self.shutdown(ShutdownDeadlines::starting_now(self.clock.as_ref()));
            for diagnostic in outcome.diagnostics {
                eprintln!("{diagnostic}");
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessEntry {
    pub(crate) parent: i64,
    pub(crate) argv: Vec<String>,
}

pub(crate) trait ProcessTable {
    fn own_pid(&self) -> i64;
    fn is_wrapper(&self, pid: i64, argv: &[String]) -> Result<bool>;
    /// `None` when the process no longer exists.
    fn entry(&self, pid: i64) -> Result<Option<ProcessEntry>>;
    /// Whether this process runs in a PID namespace nested below the initial one.
    fn nested_pid_namespace(&self) -> Result<bool>;
}

pub(crate) struct SystemProcessTable;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn process_executable(pid: i64) -> Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut path = vec![0u8; 4096];
    // SAFETY: proc_pidpath receives a writable buffer of the declared length.
    let length = unsafe {
        nix::libc::proc_pidpath(
            i32::try_from(pid).map_err(io_error)?,
            path.as_mut_ptr().cast(),
            path.len() as u32,
        )
    };
    if length <= 0 {
        return Err(io_error(io::Error::last_os_error()));
    }
    path.truncate(length as usize);
    Ok(PathBuf::from(std::ffi::OsString::from_vec(path)))
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn kernel_arguments(process: &ProcessIdentity, parent: i64) -> Result<Vec<String>> {
    let mut mib = [
        nix::libc::CTL_KERN,
        nix::libc::KERN_PROCARGS2,
        i32::try_from(process.pid).map_err(io_error)?,
    ];
    // Darwin rejects a KERN_PROCARGS2 buffer larger than the system argument limit.
    // SAFETY: sysconf takes a constant selector and has no pointer arguments.
    let limit = unsafe { nix::libc::sysconf(nix::libc::_SC_ARG_MAX) };
    let mut bytes = vec![0u8; usize::try_from(limit).map_err(io_error)?];
    let mut length = bytes.len();
    // SAFETY: the MIB and destination are live buffers of the supplied lengths. This query sets no value.
    let rc = unsafe {
        nix::libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            bytes.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return verified_login_arguments(
            io::Error::last_os_error(),
            process,
            parent,
            nix::unistd::geteuid().as_raw(),
            || {
                Ok((
                    process_executable(process.pid)?,
                    process_short_info(process.pid)?,
                ))
            },
        );
    }
    let (count, body) = bytes[..length]
        .split_first_chunk::<4>()
        .ok_or_else(|| error("missing process argument count"))?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).map_err(io_error)?;
    let end = body
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| error("missing process executable"))?;
    let mut fields = body[end..].split(|&b| b == 0).skip_while(|s| s.is_empty());
    (0..count)
        .map(|_| {
            let bytes = fields
                .next()
                .ok_or_else(|| error("incomplete process argument vector"))?;
            String::from_utf8(bytes.to_vec()).map_err(io_error)
        })
        .collect()
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn process_short_info(pid: i64) -> Result<nix::libc::proc_bsdshortinfo> {
    let mut info = std::mem::MaybeUninit::<nix::libc::proc_bsdshortinfo>::uninit();
    let size = i32::try_from(std::mem::size_of_val(&info)).map_err(io_error)?;
    // SAFETY: the output buffer matches the requested flavor and has exactly `size` bytes.
    let length = unsafe {
        nix::libc::proc_pidinfo(
            i32::try_from(pid).map_err(io_error)?,
            nix::libc::PROC_PIDT_SHORTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if length <= 0 {
        return Err(io_error(io::Error::last_os_error()));
    }
    ensure(length == size, "incomplete process credentials")?;
    // SAFETY: proc_pidinfo filled the complete proc_bsdshortinfo record.
    Ok(unsafe { info.assume_init() })
}

#[cfg(target_os = "macos")]
fn verified_login_arguments(
    cause: io::Error,
    process: &ProcessIdentity,
    parent: i64,
    caller: u32,
    inspect: impl FnOnce() -> Result<(PathBuf, nix::libc::proc_bsdshortinfo)>,
) -> Result<Vec<String>> {
    const SYSTEM_LOGIN: &str = "/usr/bin/login";
    // Darwin also returns EINVAL when the target's effective UID differs from ours.
    if cause.raw_os_error() != Some(nix::libc::EINVAL) || caller == 0 {
        return Err(io_error(cause));
    }
    let (path, info) = inspect()?;
    if path.as_os_str() == SYSTEM_LOGIN
        && info.pbsi_uid == 0
        && info.pbsi_ruid == caller
        && i64::from(info.pbsi_pid) == process.pid
        && i64::from(info.pbsi_ppid) == parent
        && process.is_alive()?
    {
        return Ok(vec![SYSTEM_LOGIN.to_owned()]);
    }
    Err(io_error(cause))
}

fn launch_candidate(same: bool, path: &std::path::Path, argv: &[String]) -> Result<bool> {
    let named = |path: &std::path::Path| path.file_name().is_some_and(|name| name == "cafleet");
    if !same && !named(path) && !argv.first().is_some_and(|arg| named(arg.as_ref())) {
        return Ok(false);
    }
    let launch = crate::cli::is_launch_argv(argv)?;
    ensure(
        !launch || same,
        "ancestor cafleet launch uses another executable; select the launching binary",
    )?;
    Ok(launch)
}

pub(super) fn executable_identity(pid: i64) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    #[cfg(target_os = "macos")]
    let metadata = process_executable(pid)?.metadata().map_err(io_error)?;
    #[cfg(target_os = "linux")]
    let metadata = std::fs::metadata(format!("/proc/{pid}/exe")).map_err(io_error)?;
    Ok((metadata.dev(), metadata.ino()))
}

impl ProcessTable for SystemProcessTable {
    fn is_wrapper(&self, pid: i64, argv: &[String]) -> Result<bool> {
        #[cfg(target_os = "macos")]
        let path = process_executable(pid)?;
        #[cfg(not(target_os = "macos"))]
        let path = std::fs::read_link(format!("/proc/{pid}/exe")).map_err(io_error)?;
        let same = executable_identity(self.own_pid())? == executable_identity(pid)?;
        launch_candidate(same, &path, argv)
    }

    fn own_pid(&self) -> i64 {
        i64::from(std::process::id())
    }

    #[cfg(target_os = "linux")]
    fn entry(&self, pid: i64) -> Result<Option<ProcessEntry>> {
        let read = |file: &str| match std::fs::read(format!("/proc/{pid}/{file}")) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(CafleetError::App(format!(
                "cannot read /proc/{pid}/{file}: {error}"
            ))),
        };
        let (Some(stat), Some(cmdline)) = (read("stat")?, read("cmdline")?) else {
            return Ok(None);
        };
        Ok(Some(ProcessEntry {
            parent: parse_stat_parent(pid, &stat)?,
            argv: parse_cmdline(&cmdline),
        }))
    }

    #[cfg(not(target_os = "linux"))]
    fn entry(&self, pid: i64) -> Result<Option<ProcessEntry>> {
        #[cfg(target_os = "macos")]
        let Some(process) = ProcessIdentity::read(pid)? else {
            return Ok(None);
        };
        let output = std::process::Command::new("/bin/ps")
            .args(["-o", "ppid=", "-o", "args=", "-p", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|error| CafleetError::App(format!("cannot run ps: {error}")))?;
        let entry = parse_ps_output(pid, &String::from_utf8_lossy(&output.stdout))?;
        #[cfg(target_os = "macos")]
        if let Some(mut entry) = entry {
            entry.argv = kernel_arguments(&process, entry.parent)?;
            return Ok(Some(entry));
        }
        Ok(entry)
    }

    #[cfg(target_os = "linux")]
    fn nested_pid_namespace(&self) -> Result<bool> {
        let status = std::fs::read_to_string("/proc/self/status").map_err(|error| {
            CafleetError::App(format!("cannot read /proc/self/status: {error}"))
        })?;
        parse_nspid_nested(&status)
    }

    #[cfg(not(target_os = "linux"))]
    fn nested_pid_namespace(&self) -> Result<bool> {
        Ok(false)
    }
}

#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "the /proc reader runs only on Linux")
)]
pub(crate) fn parse_stat_parent(pid: i64, stat: &[u8]) -> Result<i64> {
    String::from_utf8_lossy(stat)
        .rsplit_once(')')
        .and_then(|(_, tail)| tail.split_whitespace().nth(1))
        .and_then(|field| field.parse().ok())
        .ok_or_else(|| CafleetError::App(format!("malformed /proc/{pid}/stat")))
}

#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "the /proc reader runs only on Linux")
)]
pub(crate) fn parse_cmdline(cmdline: &[u8]) -> Vec<String> {
    let mut argv: Vec<String> = cmdline
        .split(|byte| *byte == 0)
        .map(|argument| String::from_utf8_lossy(argument).into_owned())
        .collect();
    if argv.last().is_some_and(String::is_empty) {
        argv.pop();
    }
    argv
}

#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "the /proc reader runs only on Linux")
)]
pub(crate) fn parse_nspid_nested(status: &str) -> Result<bool> {
    let Some(line) = status.lines().find(|line| line.starts_with("NSpid:")) else {
        return Ok(false);
    };
    let fields: Option<Vec<i64>> = line["NSpid:".len()..]
        .split_whitespace()
        .map(|field| field.parse().ok())
        .collect();
    let fields = fields.ok_or_else(|| {
        CafleetError::App(format!("malformed /proc/self/status NSpid line: {line}"))
    })?;
    Ok(fields.len() > 1)
}

#[cfg_attr(
    target_os = "linux",
    allow(dead_code, reason = "the ps reader runs only outside Linux")
)]
pub(crate) fn parse_ps_output(pid: i64, output: &str) -> Result<Option<ProcessEntry>> {
    let Some(line) = output.lines().find(|line| !line.trim().is_empty()) else {
        return Ok(None);
    };
    let mut fields = line.split_whitespace();
    let parent = fields
        .next()
        .and_then(|field| field.parse().ok())
        .ok_or_else(|| CafleetError::App(format!("ps printed no parent for {pid}: {line}")))?;
    let argv: Vec<String> = fields.map(str::to_owned).collect();
    if argv.is_empty() {
        return Err(CafleetError::App(format!(
            "ps printed no command for {pid}: {line}"
        )));
    }
    Ok(Some(ProcessEntry { parent, argv }))
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;

    use crate::error::CafleetError;
    use crate::runtime::process::ProcessEntry;
    use crate::runtime::process::ProcessTable;

    #[cfg(target_os = "macos")]
    pub(crate) fn raw_darwin_start_time(pid: i64) -> (i64, i32) {
        let mut record = [0; 648];
        let length = super::kern_proc(
            nix::libc::KERN_PROC_PID,
            i32::try_from(pid).unwrap(),
            Some(&mut record),
        )
        .unwrap();
        assert_eq!(
            length,
            record.len(),
            "expected one kinfo_proc for PID {pid}"
        );

        // LP64 Darwin places p_pid at byte 40 and the p_starttime timeval at byte 0.
        let reported_pid = i32::from_ne_bytes(record[40..44].try_into().unwrap());
        assert_eq!(i64::from(reported_pid), pid);
        let seconds = i64::from_ne_bytes(record[..8].try_into().unwrap());
        let micros = i32::from_ne_bytes(record[8..12].try_into().unwrap());
        assert!(seconds > 0 && (0..1_000_000).contains(&micros));
        (seconds, micros)
    }

    /// A literal process table: absent pids read as `None`, `unreadable` pids fail with their message.
    pub(crate) struct FixtureProcessTable {
        own_pid: i64,
        entries: HashMap<i64, ProcessEntry>,
        errors: HashMap<i64, String>,
        nested: bool,
        namespace_error: Option<String>,
    }

    impl FixtureProcessTable {
        pub(crate) fn new(own_pid: i64) -> Self {
            Self {
                own_pid,
                entries: HashMap::new(),
                errors: HashMap::new(),
                nested: false,
                namespace_error: None,
            }
        }

        pub(crate) fn process(mut self, pid: i64, parent: i64, argv: &[&str]) -> Self {
            let entry = ProcessEntry {
                parent,
                argv: argv.iter().map(|token| (*token).to_owned()).collect(),
            };
            assert!(
                self.entries.insert(pid, entry).is_none(),
                "fixture pid {pid} is declared twice"
            );
            self
        }

        pub(crate) fn unreadable(mut self, pid: i64, message: &str) -> Self {
            assert!(
                self.errors.insert(pid, message.to_owned()).is_none(),
                "fixture pid {pid} is declared unreadable twice"
            );
            self
        }

        pub(crate) fn nested(mut self) -> Self {
            self.nested = true;
            self
        }

        pub(crate) fn namespace_error(mut self, message: &str) -> Self {
            self.namespace_error = Some(message.to_owned());
            self
        }
    }

    impl ProcessTable for FixtureProcessTable {
        fn is_wrapper(&self, _pid: i64, argv: &[String]) -> Result<bool, CafleetError> {
            if argv.first().is_some_and(|arg| arg == "cafleet") {
                crate::cli::is_launch_argv(argv)
            } else {
                Ok(false)
            }
        }

        fn own_pid(&self) -> i64 {
            self.own_pid
        }

        fn entry(&self, pid: i64) -> Result<Option<ProcessEntry>, CafleetError> {
            if let Some(message) = self.errors.get(&pid) {
                return Err(CafleetError::App(message.clone()));
            }
            Ok(self.entries.get(&pid).cloned())
        }

        fn nested_pid_namespace(&self) -> Result<bool, CafleetError> {
            match &self.namespace_error {
                Some(message) => Err(CafleetError::App(message.clone())),
                None => Ok(self.nested),
            }
        }
    }

    /// A killed child that stays unreaped until the caller waits on it.
    pub(crate) fn zombie() -> (std::process::Child, crate::runtime::ProcessIdentity) {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let identity = crate::runtime::ProcessIdentity::read(i64::from(child.id()))
            .unwrap()
            .expect("a just-spawned child is visible");
        child.kill().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !super::stopped(identity.pid).unwrap() {
            assert!(
                std::time::Instant::now() < deadline,
                "the killed child did not exit"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            identity.matches().unwrap(),
            "an unreaped zombie keeps its recorded identity"
        );
        (child, identity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::system::test_support::TestChild;
    use crate::runtime::test_support::Fixture;
    use crate::time::SystemClock;
    use std::os::unix::process::CommandExt;

    fn spawn(spec: &SpawnSpec) -> (PtySession, ProcessIdentity) {
        let mut session = PtySession::prepare(spec.size, std::sync::Arc::new(SystemClock)).unwrap();
        assert_eq!(session.try_wait().unwrap(), None);
        let native = session.spawn(spec).unwrap();
        assert!(session.spawn(spec).is_err());
        (session, native)
    }

    fn read_line(session: &mut PtySession) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut output = Vec::new();
        while !output.contains(&b'\n') {
            let mut bytes = [0u8; 1024];
            match session.try_read(&mut bytes) {
                Ok(0) => panic!("unexpected PTY EOF"),
                Ok(count) => output.extend_from_slice(&bytes[..count]),
                Err(cause) if cause.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(cause) => panic!("fixture PTY read failed: {cause}"),
            }
            assert!(Instant::now() < deadline, "fixture PTY timed out");
        }
        String::from_utf8(output).unwrap().trim().to_owned()
    }

    fn wait(session: &mut PtySession, observed: &mut impl ProcessObservations) -> ChildExit {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(exit) = session.try_wait_with(observed).unwrap() {
                return exit;
            }
            assert!(Instant::now() < deadline, "native child did not exit");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn shutdown(session: &mut PtySession) -> Option<ChildExit> {
        let start = Instant::now();
        let outcome = session.shutdown(ShutdownDeadlines::starting_at(
            start.checked_sub(Duration::from_millis(1700)).unwrap(),
            crate::time::SHUTDOWN_UNIT,
        ));
        assert!(start.elapsed() < Duration::from_millis(4750));
        assert_eq!(outcome.cleanup_state, CleanupState::Complete, "{outcome:?}");
        outcome.native_exit
    }

    #[test]
    fn runner_real_pty_retains_the_numeric_native_signal_exit() {
        let fixture = Fixture::new();
        let mut spec = fixture.spec();
        spec.argv = vec!["/bin/sh".into(), "-c".into(), "kill -TERM $$".into()];
        let (mut session, _) = spawn(&spec);
        let status = wait(&mut session, &mut NativeProcessObservations);
        assert_eq!(status, ChildExit::Signal(15));
        assert_eq!(shutdown(&mut session), Some(status));
    }

    #[test]
    fn runner_real_shutdown_kills_and_reaps_a_term_ignoring_owned_child_within_the_shared_deadline()
    {
        let fixture = Fixture::new();
        let mut spec = fixture.spec();
        spec.argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            "trap '' TERM; printf 'ready\\n'; while :; do sleep 1; done".into(),
        ];
        let (mut session, process) = spawn(&spec);
        assert_eq!(read_line(&mut session), "ready");
        assert_eq!(shutdown(&mut session), Some(ChildExit::Signal(9)));
        assert_eq!(
            nix::sys::wait::waitpid(
                nix::unistd::Pid::from_raw(i32::try_from(process.pid).unwrap()),
                Some(nix::sys::wait::WaitPidFlag::WNOHANG)
            ),
            Err(nix::errno::Errno::ECHILD)
        );
    }

    struct ScanBeforeReap {
        leader: ProcessIdentity,
        scanned: bool,
    }

    impl ProcessObservations for ScanBeforeReap {
        fn members(&mut self, group: i32) -> Result<Vec<i64>> {
            assert_eq!(i64::from(group), self.leader.pid);
            assert!(self.leader.matches()? && stopped(self.leader.pid)?);
            self.scanned = true;
            group_members(group)
        }

        fn identity(&mut self, pid: i64) -> Result<Option<ProcessIdentity>> {
            ProcessIdentity::read(pid)
        }

        fn stopped(&mut self, pid: i64) -> Result<bool> {
            stopped(pid)
        }
    }

    #[test]
    fn runner_real_shutdown_closes_a_slave_retaining_descendant_and_preserves_the_native_zero_exit()
    {
        let fixture = Fixture::new();
        let ready = fixture._dir.path().join("descendant-ready");
        let mut spec = fixture.spec();
        // A fork during KILL enumeration would introduce an unpinned group member.
        spec.argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            r#"while [ ! -f start ]; do sleep 0.01; done
                /bin/sh -c 'trap "" TERM HUP; printf ready > "$1"; exec /bin/sleep 600' descendant "$1" &
                descendant=$!
                while [ ! -f "$1" ]; do sleep 0.01; done
                printf '%s\n' "$descendant"
                exit 0"#.into(),
            "parent".into(),
            ready.to_str().unwrap().into(),
        ];
        let (mut session, leader) = spawn(&spec);
        std::fs::write(spec.cwd.join("start"), b"").unwrap();
        let pid = read_line(&mut session).parse::<i64>().unwrap();
        assert!(!session.owned.contains_key(&pid));
        let descendant = ProcessIdentity::read(pid).unwrap().unwrap();
        let mut scan = ScanBeforeReap {
            leader,
            scanned: false,
        };
        assert_eq!(wait(&mut session, &mut scan), ChildExit::Code(0));
        assert!(scan.scanned);
        assert!(!scan.leader.matches().unwrap());
        assert_eq!(session.owned[&pid], descendant);
        assert!(descendant.is_alive().unwrap());
        assert_eq!(shutdown(&mut session), Some(ChildExit::Code(0)));
        let observation = std::process::Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        assert!(observation.status.success() || observation.status.code() == Some(1));
        let state = String::from_utf8(observation.stdout).unwrap();
        assert!(
            state.trim().is_empty() || state.trim().starts_with('Z'),
            "owned descendant remains running: {state}"
        );
    }

    fn sleeper(group: i32) -> TestChild {
        TestChild::new(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .process_group(group)
                .spawn()
                .unwrap(),
        )
    }

    #[test]
    fn refresh_same_pid_replacement_cannot_supply_an_anchor_or_be_adopted() {
        let leader = sleeper(0);
        let mut stale = leader.identity();
        stale.start_identity.push_str("-stale");
        let mut session = PtySession {
            pty: None,
            child: None,
            native: Some(stale.clone()),
            exit: Some(ChildExit::Code(0)),
            owned: BTreeMap::from([(stale.pid, stale)]),
            group_closed: false,
            shutdown_deadlines: None,
            clock: std::sync::Arc::new(SystemClock),
        };
        let check = |session: &mut PtySession, reason: &str| {
            let pinned = session.owned.clone();
            assert_eq!(session.refresh_owned().unwrap_err().message(), reason);
            assert_eq!(session.owned, pinned);
            assert!(!session.group_closed);
        };
        check(
            &mut session,
            "owned process group lost its pinned generation",
        );
        let anchor = sleeper(i32::try_from(leader.id()).unwrap());
        let identity = anchor.identity();
        session.owned.insert(identity.pid, identity);
        check(&mut session, "owned PID was replaced by another generation");
    }

    #[cfg(target_os = "linux")]
    mod reaped_stat {
        use super::*;
        use std::io::Read;

        const PID: i64 = 41002;

        fn reaped_stat_read() -> io::Error {
            let mut child = std::process::Command::new("true").spawn().unwrap();
            let mut stat = std::fs::File::open(format!("/proc/{}/stat", child.id())).unwrap();
            child.wait().unwrap();
            let mut text = String::new();
            stat.read_to_string(&mut text)
                .expect_err("a stat read of a reaped task fails")
        }

        #[test]
        fn runner_process_esrch_stat_read_is_a_vanished_process() {
            assert_eq!(
                ProcessIdentity::from_stat(PID, Err(reaped_stat_read())).unwrap(),
                None
            );
            assert!(stopped_from_stat(Err(reaped_stat_read())).unwrap());
        }

        #[test]
        fn runner_process_other_stat_read_errors_still_fail() {
            let denied = || io::Error::from_raw_os_error(nix::libc::EACCES);
            assert!(ProcessIdentity::from_stat(PID, Err(denied())).is_err());
            assert!(stopped_from_stat(Err(denied())).is_err());
        }
    }

    mod process_table_tests {
        use super::*;

        fn argv(tokens: &[&str]) -> Vec<String> {
            tokens.iter().map(|token| (*token).to_owned()).collect()
        }

        #[test]
        fn reads_the_second_field_after_the_last_closing_parenthesis() {
            assert_eq!(
                parse_stat_parent(412, b"412 (we) ird (x)) S 77 412 412 0 -1 4194304\n").unwrap(),
                77
            );
        }

        #[test]
        fn keeps_an_empty_argument_before_the_end() {
            assert_eq!(parse_cmdline(b"sh\0\0-c\0"), argv(&["sh", "", "-c"]));
        }

        #[test]
        fn several_pids_are_nested() {
            assert!(parse_nspid_nested("Name:\tcafleet\nNSpid:\t4242\t17\nPPid:\t1\n").unwrap());
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn only_the_callers_verified_system_login_can_recover_from_einval() {
            use nix::libc::{EINVAL, EIO};

            let process = ProcessIdentity::current().unwrap();
            let stale = ProcessIdentity {
                start_identity: "stale".to_owned(),
                ..process.clone()
            };
            let mut info = process_short_info(process.pid).unwrap();
            let parent = i64::from(nix::unistd::getppid().as_raw());
            info.pbsi_uid = 0;
            info.pbsi_ruid = 501;
            let login = "/usr/bin/login";
            let args = verified_login_arguments(
                io::Error::from_raw_os_error(EINVAL),
                &process,
                parent,
                501,
                || Ok((login.into(), info)),
            )
            .unwrap();
            assert_eq!(args, argv(&[login]));
            assert!(!launch_candidate(false, login.as_ref(), &args).unwrap());

            let mut user = info;
            user.pbsi_uid = 501;
            let mut root = info;
            root.pbsi_ruid = 0;
            let mut other_pid = info;
            other_pid.pbsi_pid += 1;
            let other = "/opt/login";
            let cases = [
                ("other error", EIO, &process, parent, 501, login, info),
                ("same name", EINVAL, &process, parent, 501, other, info),
                ("root caller", EINVAL, &process, parent, 0, login, root),
                ("other user", EINVAL, &process, parent, 502, login, info),
                ("effective uid", EINVAL, &process, parent, 501, login, user),
                ("other pid", EINVAL, &process, parent, 501, login, other_pid),
                ("reparented", EINVAL, &process, parent + 1, 501, login, info),
                ("reused pid", EINVAL, &stale, parent, 501, login, info),
            ];
            for (name, errno, identity, ppid, caller, path, record) in cases {
                let result = verified_login_arguments(
                    io::Error::from_raw_os_error(errno),
                    identity,
                    ppid,
                    caller,
                    || Ok((path.into(), record)),
                );
                assert_eq!(
                    result.unwrap_err().to_string(),
                    io_error(io::Error::from_raw_os_error(errno)).to_string(),
                    "{name}"
                );
            }
        }

        #[test]
        fn wrapper_discovery_requires_the_launching_executable_and_original_tokens() {
            let path = std::path::Path::new("/bin/cafleet");
            let args = argv(&[
                "cafleet",
                "launch",
                "--database-url",
                "sqlite:////tmp/selected database",
                "--",
                "codex",
            ]);
            assert!(launch_candidate(true, path, &args).unwrap());
            assert!(launch_candidate(false, path, &args).is_err());
            assert!(launch_candidate(false, std::path::Path::new("/opt/another"), &args).is_err());
            assert!(launch_candidate(true, path, &argv(&["cafleet", "--malformed"])).is_err());
            assert!(!launch_candidate(true, path, &argv(&["cafleet", "doctor"])).unwrap());
        }

        #[test]
        fn entry_for_its_own_pid_reads_the_parent_and_a_non_empty_argv() {
            let table = SystemProcessTable;
            let entry = table
                .entry(table.own_pid())
                .unwrap()
                .expect("the running test process has an entry");
            assert_eq!(entry.parent, i64::from(nix::unistd::getppid().as_raw()));
            assert!(!entry.argv.is_empty());
        }
    }

    fn with_child(child: &ProcessIdentity) -> crate::broker::runtime::RunRecord {
        let mut run = Fixture::new().run;
        run.child_pid = Some(child.pid);
        run.child_start_identity = Some(child.start_identity.clone());
        run
    }

    fn clock() -> ShutdownDeadlines {
        ShutdownDeadlines::starting_at(Instant::now(), Duration::from_millis(100))
    }

    #[test]
    fn recovery_completes_for_a_zombie_child_alone_in_its_group() {
        let (mut child, identity) = super::test_support::zombie();
        assert!(!identity.is_alive().unwrap());
        let outcome = recover_descendants(&with_child(&identity), clock(), &SystemClock).unwrap();
        child.wait().unwrap();
        assert!(!identity.matches().unwrap());
        assert_eq!(outcome.diagnostics, Vec::<String>::new());
        assert_eq!(outcome.cleanup_state, CleanupState::Complete);
    }

    #[test]
    fn recovery_still_refuses_a_live_group_member_it_cannot_anchor() {
        let leader = sleeper(0);
        let identity = leader.identity();
        let stale = ProcessIdentity {
            start_identity: format!("{}-stale", identity.start_identity),
            ..identity
        };
        let outcome = recover_descendants(&with_child(&stale), clock(), &SystemClock).unwrap();
        assert!(leader.identity().is_alive().unwrap());
        assert_eq!(
            outcome.diagnostics,
            ["descendant ownership cannot be anchored to the recorded child generation"]
        );
        assert_eq!(outcome.cleanup_state, CleanupState::Incomplete);
    }
}
