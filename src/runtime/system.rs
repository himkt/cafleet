//! The real process-facing seams: the subprocess [`CommandRunner`] and the
//! PATH/HOME [`SpawnProbe`].

use crate::coding_agent::SpawnProbe;
use crate::multiplexer::CommandRunner;
use crate::multiplexer::RunError;
use crate::time::Clock as _;
use nix::fcntl::FcntlArg;
use nix::fcntl::OFlag;
use nix::fcntl::fcntl;
use nix::poll::PollFd;
use nix::poll::PollFlags;
use nix::poll::poll;
use std::ffi::OsStr;
use std::io;
use std::io::Read;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;

pub(crate) fn random_bytes(bytes: &mut [u8; 32]) -> io::Result<()> {
    std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(bytes))
}

pub(crate) fn random_hex32() -> io::Result<String> {
    let mut bytes = [0; 32];
    random_bytes(&mut bytes)?;
    Ok(crate::digest::hex(&bytes))
}

/// Resolve `name` to the first executable regular file under an absolute
/// entry of `path`, returning the path as found without resolving links.
fn find_executable_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
}

fn is_executable_file(candidate: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    candidate
        .metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

pub(super) fn resolve_launch_executable(command: &str, cwd: &Path) -> super::Result<PathBuf> {
    if command.contains('/') {
        let path = cwd.join(command);
        launch_execute_access(&path).map_err(|cause| {
            super::error(format!("cannot resolve executable {command:?}: {cause}"))
        })?;
        return Ok(path);
    }
    let mut denied = None;
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = cwd.join(dir).join(command);
            match launch_execute_access(&candidate) {
                Ok(()) => return Ok(candidate),
                Err(cause) => match cause.kind() {
                    io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::InvalidInput => {}
                    io::ErrorKind::PermissionDenied => {
                        denied.get_or_insert(cause);
                    }
                    _ => {
                        return Err(super::error(format!(
                            "cannot access executable {candidate:?}: {cause}"
                        )));
                    }
                },
            }
        }
    }
    Err(match denied {
        Some(cause) => super::error(format!("cannot execute {command:?} from PATH: {cause}")),
        None => super::error(format!("executable {command:?} not found on PATH")),
    })
}

fn launch_execute_access(path: &Path) -> io::Result<()> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    nix::unistd::access(path, nix::unistd::AccessFlags::X_OK).map_err(io::Error::from)
}

pub(crate) struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn binary_exists(&self, name: &str) -> bool {
        std::env::var_os("PATH").is_some_and(|path| find_executable_in(&path, name).is_some())
    }

    fn run(&self, argv: &[String]) -> Result<String, RunError> {
        run_process(argv, None)
    }

    fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError> {
        run_process(argv, Some(timeout))
    }
}

fn spawn_piped(argv: &[String]) -> Result<Child, RunError> {
    let (program, args) = argv.split_first().expect("argv carries the program");
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                RunError::BinaryNotFound(error.to_string())
            } else {
                RunError::NotStarted(error.to_string())
            }
        })
}

fn decode(status: ExitStatus, stdout: &[u8], stderr: &[u8]) -> Result<String, RunError> {
    if status.success() {
        Ok(String::from_utf8_lossy(stdout).into_owned())
    } else {
        Err(RunError::Failed {
            stderr: String::from_utf8_lossy(stderr).into_owned(),
        })
    }
}

fn run_process(argv: &[String], timeout: Option<Duration>) -> Result<String, RunError> {
    let started = crate::time::SystemClock.now();
    if timeout.is_some_and(|timeout| timeout.is_zero()) {
        return Err(RunError::deadline_expired());
    }
    let child = spawn_piped(argv)?;
    if let Some(timeout) = timeout {
        let elapsed = crate::time::SystemClock
            .now()
            .saturating_duration_since(started);
        return run_timed(child, timeout.saturating_sub(elapsed));
    }
    let output = child.wait_with_output().map_err(|e| RunError::Failed {
        stderr: e.to_string(),
    })?;
    decode(output.status, &output.stdout, &output.stderr)
}

struct OwnedChild {
    child: Child,
    reaped: bool,
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = retry_interrupted(|| self.child.wait());
        }
    }
}

fn retry_interrupted<T>(mut action: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match action() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

fn run_timed(child: Child, timeout: Duration) -> Result<String, RunError> {
    let started = crate::time::SystemClock.now();
    let mut owned = OwnedChild {
        child,
        reaped: false,
    };
    let result = collect_until(&mut owned, started + timeout, usize::MAX).map_err(RunError::from);
    match result {
        Ok(output) => decode(output.status, &output.stdout, &output.stderr),
        Err(mut primary) => {
            // collect_until owns the read ends, so they have already closed.
            let mut diagnostics = Vec::new();
            if !owned.reaped {
                let killed = retry_interrupted(|| owned.child.kill());
                if let Err(error) = killed {
                    diagnostics.push(format!(
                        "cleanup failed for child {} kill: {error}",
                        owned.child.id()
                    ));
                }
            }
            let waited = retry_interrupted(|| owned.child.wait());
            owned.reaped = waited.is_ok();
            if let Err(error) = waited {
                diagnostics.push(format!(
                    "cleanup failed for child {} wait: {error}",
                    owned.child.id()
                ));
            }
            for diagnostic in diagnostics {
                match &mut primary {
                    RunError::Failed { stderr } => {
                        stderr.push('\n');
                        stderr.push_str(&diagnostic);
                    }
                    _ => {
                        let _ = writeln!(io::stderr().lock(), "{diagnostic}");
                    }
                }
            }
            Err(primary)
        }
    }
}

fn io_failure(error: io::Error) -> RunError {
    RunError::Failed {
        stderr: error.to_string(),
    }
}

/// A process that exited and closed both output pipes before its deadline.
pub(crate) struct BoundedOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

/// Why a bounded run returned no [`BoundedOutput`].
pub(crate) enum BoundedFailure {
    NotStarted(io::Error),
    /// The deadline passed; `exited` tells whether the child had already exited and only its
    /// output pipes were still open.
    Deadline {
        exited: bool,
    },
    Io(io::Error),
}

impl From<BoundedFailure> for RunError {
    fn from(failure: BoundedFailure) -> Self {
        match failure {
            BoundedFailure::Deadline { .. } => RunError::Timeout,
            BoundedFailure::NotStarted(error) | BoundedFailure::Io(error) => io_failure(error),
        }
    }
}

/// Runs `program` with null stdin and `environment` added until `deadline`, keeping at most
/// `cap` bytes of each stream; the child is killed and reaped when the run fails.
pub(crate) fn run_until_exit(
    program: &Path,
    args: &[&str],
    environment: &[(&str, &Path)],
    deadline: Instant,
    cap: usize,
) -> Result<BoundedOutput, BoundedFailure> {
    let child = Command::new(program)
        .args(args)
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(BoundedFailure::NotStarted)?;
    let mut owned = OwnedChild {
        child,
        reaped: false,
    };
    collect_until(&mut owned, deadline, cap)
}

fn configure_pipe(fd: BorrowedFd<'_>) -> io::Result<()> {
    retry_interrupted(|| {
        let flags = OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL)?);
        fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        Ok(())
    })
}

/// One stream gets at most 64 KiB per iteration, including short reads, and keeps at most `cap`
/// bytes while still draining the rest. An interruption yields to the outer deadline/status
/// check instead of spinning.
fn drain_pipe(pipe: &mut Option<impl Read>, output: &mut Vec<u8>, cap: usize) -> io::Result<()> {
    let Some(reader) = pipe.as_mut() else {
        return Ok(());
    };
    let mut buffer = [0; 8192];
    let mut budget = 64 * 1024;
    while budget > 0 {
        let capacity = buffer.len().min(budget);
        let result = reader.read(&mut buffer[..capacity]);
        match result {
            Ok(0) => {
                *pipe = None;
                break;
            }
            Ok(count) => {
                let kept = count.min(cap.saturating_sub(output.len()));
                output.extend_from_slice(&buffer[..kept]);
                budget -= count;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                break;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Collects the child's status and both streams, returning as soon as it has exited and both
/// pipes have closed.
fn collect_until(
    owned: &mut OwnedChild,
    deadline: Instant,
    cap: usize,
) -> Result<BoundedOutput, BoundedFailure> {
    collect_until_with(
        owned,
        deadline,
        cap,
        &crate::time::SystemClock,
        |fds, timeout| {
            poll(fds, timeout)?;
            Ok(())
        },
    )
}

fn collect_until_with(
    owned: &mut OwnedChild,
    deadline: Instant,
    cap: usize,
    clock: &dyn crate::time::Clock,
    mut wait_for_pipes: impl FnMut(&mut [PollFd<'_>], u16) -> io::Result<()>,
) -> Result<BoundedOutput, BoundedFailure> {
    let mut stdout = owned.child.stdout.take();
    let mut stderr = owned.child.stderr.take();
    for fd in [
        stdout.as_ref().expect("stdout is piped").as_fd(),
        stderr.as_ref().expect("stderr is piped").as_fd(),
    ] {
        configure_pipe(fd).map_err(BoundedFailure::Io)?;
    }
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut status = None;
    let remaining = |exited| {
        deadline
            .checked_duration_since(clock.now())
            .filter(|left| !left.is_zero())
            .ok_or(BoundedFailure::Deadline { exited })
    };
    loop {
        remaining(status.is_some())?;
        if status.is_none() {
            status = retry_interrupted(|| owned.child.try_wait()).map_err(BoundedFailure::Io)?;
            owned.reaped = status.is_some();
        }
        drain_pipe(&mut stdout, &mut out, cap).map_err(BoundedFailure::Io)?;
        drain_pipe(&mut stderr, &mut err, cap).map_err(BoundedFailure::Io)?;
        if stdout.is_none()
            && stderr.is_none()
            && let Some(status) = status
        {
            return Ok(BoundedOutput {
                status,
                stdout: out,
                stderr: err,
            });
        }
        let mut fds = Vec::with_capacity(2);
        if let Some(pipe) = &stdout {
            fds.push(PollFd::new(pipe.as_fd(), PollFlags::POLLIN));
        }
        if let Some(pipe) = &stderr {
            fds.push(PollFd::new(pipe.as_fd(), PollFlags::POLLIN));
        }
        // With both pipes closed only the exit status is pending, so the wait stays short.
        let wait = if fds.is_empty() {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(20)
        }
        .min(remaining(status.is_some())?);
        // Floor the sub-millisecond remainder so poll never exceeds the budget.
        match wait_for_pipes(&mut fds, wait.as_millis() as u16) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(BoundedFailure::Io(error)),
        }
        if fds.iter().any(|fd| {
            fd.revents()
                .is_some_and(|events| events.contains(PollFlags::POLLNVAL))
        }) {
            return Err(BoundedFailure::Io(io::Error::other(
                "invalid subprocess pipe descriptor",
            )));
        }
    }
}

pub(crate) struct SystemProbe;

impl SpawnProbe for SystemProbe {
    fn resolve_binary(&self, name: &str) -> Option<PathBuf> {
        find_executable_in(&std::env::var_os("PATH")?, name)
    }

    fn home_dir(&self) -> Result<PathBuf, crate::error::CafleetError> {
        crate::config::home_dir()
    }

    fn env_var(&self, name: &str) -> Result<Option<String>, crate::error::CafleetError> {
        crate::config::process_env(name)
    }
}

/// Read stdin to EOF as raw bytes.
pub(crate) fn read_stdin() -> std::io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    std::io::stdin().read_to_end(&mut buffer)?;
    Ok(buffer)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::io;
    use std::ops::Deref;
    use std::ops::DerefMut;
    use std::process::Child;
    use std::process::ExitStatus;
    use std::time::Duration;
    use std::time::Instant;

    use crate::runtime::ProcessIdentity;

    pub(crate) struct TestChild {
        child: Child,
        cleanup_deadline: Option<Instant>,
    }
    impl TestChild {
        pub(crate) fn new(child: Child) -> Self {
            Self {
                child,
                cleanup_deadline: None,
            }
        }
        pub(crate) fn identity(&self) -> ProcessIdentity {
            ProcessIdentity::read(i64::from(self.child.id()))
                .unwrap()
                .expect("owned child generation")
        }
        pub(crate) fn poll_until(&mut self, deadline: Instant) -> io::Result<Option<ExitStatus>> {
            loop {
                if let Some(status) = self.child.try_wait()? {
                    return Ok(Some(status));
                }
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::sleep(
                    Duration::from_millis(2)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        }
        pub(crate) fn terminate_until(&mut self, deadline: Instant) {
            let deadline = self
                .cleanup_deadline
                .map_or(deadline, |original| original.min(deadline));
            self.cleanup_deadline = Some(deadline);
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            drop(self.child.kill());
            drop(self.poll_until(deadline));
        }
    }
    impl Deref for TestChild {
        type Target = Child;
        fn deref(&self) -> &Child {
            &self.child
        }
    }
    impl DerefMut for TestChild {
        fn deref_mut(&mut self) -> &mut Child {
            &mut self.child
        }
    }
    impl Drop for TestChild {
        fn drop(&mut self) {
            self.terminate_until(
                self.cleanup_deadline
                    .unwrap_or_else(|| Instant::now() + Duration::from_secs(2)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::runtime::system::*;
    use nix::errno::Errno;
    use nix::sys::wait::WaitPidFlag;
    use nix::sys::wait::waitpid;
    use nix::unistd::Pid;
    use tempfile::TempDir;

    #[test]
    fn native_executable_resolution_uses_the_first_absolute_path_entry_as_found() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let cwd = std::env::current_dir().unwrap();
        let local = tempfile::NamedTempFile::new_in(&cwd).unwrap();
        local
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let name = local.path().file_name().unwrap().to_str().unwrap();
        let relative = TempDir::new_in(&cwd).unwrap();
        symlink(local.path(), relative.path().join(name)).unwrap();
        let unusable = TempDir::new().unwrap();
        std::fs::write(unusable.path().join(name), b"").unwrap();
        let directory = TempDir::new().unwrap();
        std::fs::create_dir(directory.path().join(name)).unwrap();
        let dangling = TempDir::new().unwrap();
        symlink(dangling.path().join("absent"), dangling.path().join(name)).unwrap();
        let linked = TempDir::new().unwrap();
        let candidate = linked.path().join(name);
        symlink(local.path(), &candidate).unwrap();
        let path = std::env::join_paths([
            Path::new(""),
            relative.path().strip_prefix(&cwd).unwrap(),
            directory.path(),
            dangling.path(),
            unusable.path(),
            linked.path(),
            &cwd,
        ])
        .unwrap();
        assert_eq!(find_executable_in(&path, name), Some(candidate));
    }

    struct ProcessFixture {
        dir: TempDir,
    }

    impl ProcessFixture {
        fn new() -> Self {
            Self {
                dir: TempDir::new().unwrap(),
            }
        }

        fn run(&self, script: &str, seconds: u64) -> Result<String, RunError> {
            let argv = vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                format!("printf '%s' \"$$\" > \"$1/pid\"\n{script}"),
                "cafleet-process-test".to_owned(),
                self.dir.path().to_str().unwrap().to_owned(),
            ];
            let result = SystemRunner.run_for(&argv, Duration::from_secs(seconds));
            let pid = std::fs::read_to_string(self.dir.path().join("pid"))
                .unwrap()
                .parse::<i32>()
                .unwrap();
            assert_eq!(
                waitpid(Pid::from_raw(pid), Some(WaitPidFlag::WNOHANG)),
                Err(Errno::ECHILD),
                "the runner must reap its direct child before returning"
            );
            result
        }
    }

    #[test]
    fn timed_runner_drains_simultaneous_megabyte_streams_on_failure() {
        let fixture = ProcessFixture::new();
        let payload = vec![b'a'; 1024 * 1024];
        std::fs::write(fixture.dir.path().join("payload"), &payload).unwrap();
        let result = fixture.run(
            "head -c 1048576 /dev/zero & writer=$!; cat \"$1/payload\" >&2; wait \"$writer\"; exit 9",
            10,
        );
        assert!(matches!(result, Err(RunError::Failed { stderr }) if stderr.as_bytes() == payload));
    }

    #[test]
    fn timed_runner_checks_deadline_while_both_streams_keep_producing() {
        let fixture = ProcessFixture::new();
        let start = Instant::now();
        let result = fixture.run(
            "while :; do printf 'stdout flood\\n'; printf 'stderr flood\\n' >&2; done",
            2,
        );
        let elapsed = start.elapsed();
        assert!(matches!(result, Err(RunError::Timeout)), "{result:?}");
        assert!(elapsed < Duration::from_secs(5), "elapsed: {elapsed:?}");
    }

    #[test]
    fn timed_runner_applies_deadline_after_child_exit_with_inherited_pipes_open() {
        let fixture = ProcessFixture::new();
        let start = Instant::now();
        let result = fixture.run("sleep 6 & exit 0", 2);
        let elapsed = start.elapsed();
        assert!(matches!(result, Err(RunError::Timeout)), "{result:?}");
        assert!(elapsed < Duration::from_secs(5), "elapsed: {elapsed:?}");
    }

    #[test]
    fn timed_runner_waits_for_child_exit_even_after_both_pipes_close() {
        let fixture = ProcessFixture::new();
        let start = Instant::now();
        let result = fixture.run("exec 1>&- 2>&-; exec sleep 30", 2);
        let elapsed = start.elapsed();
        assert!(matches!(result, Err(RunError::Timeout)), "{result:?}");
        assert!(elapsed < Duration::from_secs(5), "elapsed: {elapsed:?}");
    }

    mod bounded_run {
        use crate::runtime::system::*;
        use crate::time::Clock;
        use crate::time::test_support::TestClock;

        fn waiting_child() -> OwnedChild {
            OwnedChild {
                child: Command::new("/bin/cat")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap(),
                reaped: false,
            }
        }

        #[test]
        fn poll_budget_is_recomputed_after_each_interruption() {
            let mut child = waiting_child();
            let clock = TestClock::starting_at(Instant::now());
            let until = clock.now() + Duration::from_millis(14);
            let mut waits = Vec::new();
            let result = collect_until_with(
                &mut child,
                until,
                0,
                || clock.now(),
                |_, timeout| {
                    waits.push((clock.elapsed().as_millis(), timeout));
                    if clock.now() >= until {
                        return Ok(());
                    }
                    clock.advance(Duration::from_millis(5));
                    Err(io::ErrorKind::Interrupted.into())
                },
            );
            assert!(matches!(
                result,
                Err(BoundedFailure::Deadline { exited: false })
            ));
            assert_eq!(waits, [(0, 14), (5, 9), (10, 4)]);
        }

        #[test]
        fn reaped_status_and_both_pipe_eofs_must_precede_the_cutoff() {
            use std::cell::Cell;

            for elapsed in [4999, 5000, 5001] {
                let mut child =
                    spawn_piped(&["/bin/sh", "-c", "printf out; printf err >&2"].map(String::from))
                        .unwrap();
                assert!(child.wait().unwrap().success());
                let mut owned = OwnedChild {
                    child,
                    reaped: true,
                };
                let start = Instant::now();
                let observed = Cell::new(start);
                let result = collect_until_with(
                    &mut owned,
                    start + Duration::from_secs(5),
                    3,
                    || observed.replace(start + Duration::from_millis(elapsed)),
                    |_, _| panic!("a reaped child with closed pipes requires no poll"),
                );
                if elapsed == 4999 {
                    let output = result.unwrap_or_else(|_| panic!("pipes closed before cutoff"));
                    assert!(output.status.success());
                    assert_eq!(
                        (output.stdout.as_slice(), output.stderr.as_slice()),
                        (b"out".as_slice(), b"err".as_slice())
                    );
                } else {
                    assert!(
                        matches!(result, Err(BoundedFailure::Deadline { exited: true })),
                        "{elapsed}"
                    );
                }
            }
        }

        fn run(script: &str, bound: Duration, cap: usize) -> Result<BoundedOutput, BoundedFailure> {
            run_until_exit(
                Path::new("/bin/sh"),
                &["-c", script],
                &[],
                Instant::now() + bound,
                cap,
            )
        }

        #[test]
        fn each_stream_keeps_at_most_its_cap_while_the_child_runs_to_exit() {
            let output = run(
                "head -c 200000 /dev/zero; head -c 200000 /dev/zero >&2",
                Duration::from_secs(5),
                10,
            )
            .unwrap_or_else(|_| panic!("the bounded run finishes"));
            assert!(output.status.success());
            assert_eq!(output.stdout, vec![0; 10]);
            assert_eq!(output.stderr, vec![0; 10]);
        }

        #[test]
        fn the_deadline_kills_a_running_child_and_reports_whether_it_had_exited() {
            let started = Instant::now();
            let timeout = Duration::from_millis(300);
            assert!(matches!(
                run("exec /bin/sleep 30", timeout, 4096),
                Err(BoundedFailure::Deadline { exited: false })
            ));
            assert!(started.elapsed() < Duration::from_secs(2));
            assert!(matches!(
                run("/bin/sleep 6 & exit 0", timeout, 4096),
                Err(BoundedFailure::Deadline { exited: true })
            ));
        }
    }

    mod deferral_span_child_mask {
        use crate::multiplexer::CommandRunner;
        use crate::runtime::system::*;
        use nix::sys::signal::{SigSet, Signal};

        const SENTINEL: &str = "termination mask verified";

        #[test]
        #[ignore = "owned subprocess entry for inherited signal masks"]
        fn blocked_set_child() {
            let blocked = SigSet::thread_get_mask().unwrap();
            for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
                assert!(blocked.contains(signal), "child did not block {signal}");
            }
            println!("{SENTINEL}");
        }

        #[test]
        fn children_spawned_inside_a_deferral_span_start_with_the_termination_signals_blocked() {
            let executable = std::env::current_exe().unwrap();
            let args = [
                "--exact",
                test_path!(blocked_set_child),
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ];
            let mut argv = vec![executable.to_str().unwrap().to_owned()];
            argv.extend(args.map(String::from));
            let _span = crate::time::DeferTermination::begin().unwrap();
            let stdout = SystemRunner.run(&argv).unwrap();
            assert!(stdout.contains(SENTINEL), "{stdout}");

            let deadline = Instant::now() + Duration::from_secs(10);
            let output = run_until_exit(&executable, &args, &[], deadline, 1 << 20)
                .unwrap_or_else(|_| panic!("the bounded child did not finish"));
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert!(stdout.contains(SENTINEL), "{stdout}");
        }
    }
}
