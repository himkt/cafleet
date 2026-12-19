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
    use std::path::Path;
    use std::process::Child;
    use std::process::Command;
    use std::process::ExitStatus;
    use std::process::Stdio;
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
        pub(crate) fn spawn(executable: &Path, arguments: &[String]) -> Self {
            Self::new(
                Command::new(executable)
                    .args(arguments)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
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
    #[ignore = "owned launch resolution subprocess entry"]
    fn launch_path_child() {
        let cwd = std::env::current_dir().unwrap();
        match resolve_launch_executable("launch-path-candidate", &cwd) {
            Ok(path) => println!("selected={}", path.display()),
            Err(cause) => {
                eprintln!("{cause}");
                std::process::exit(cause.exit_code());
            }
        }
    }

    fn launch_path_search(include_runnable: bool) -> std::process::Output {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let access_denied = dir.path().join("access-denied");
        let runnable = dir.path().join("runnable");
        for entry in [&access_denied, &runnable] {
            std::fs::create_dir(entry).unwrap();
        }
        let mode = if nix::unistd::geteuid().is_root() {
            0o640
        } else {
            0o641
        };
        for (entry, mode) in [(&access_denied, mode), (&runnable, 0o755)] {
            let command = entry.join("launch-path-candidate");
            std::fs::write(&command, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&command, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let mut entries = vec![access_denied];
        if include_runnable {
            entries.push(runnable);
        }
        crate::cli::test_support::run_test_child(
            Command::new(std::env::current_exe().unwrap())
                .current_dir(dir.path())
                .env("PATH", std::env::join_paths(entries).unwrap()),
            test_path!(launch_path_child),
        )
    }

    #[test]
    fn launch_path_search_continues_past_a_file_the_caller_cannot_execute() {
        let output = launch_path_search(true);
        assert!(output.status.success(), "{:?}", output);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let selected = stdout
            .lines()
            .find_map(|line| line.strip_prefix("selected="))
            .unwrap();
        assert!(
            Path::new(selected).ends_with("runnable/launch-path-candidate"),
            "{stdout}"
        );
    }

    #[test]
    fn launch_path_search_reports_permission_denied_when_its_only_match_is_inaccessible() {
        let output = launch_path_search(false);
        assert_eq!(output.status.code(), Some(1), "{:?}", output);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("Permission denied"), "{stderr}");
    }

    #[test]
    fn native_executable_resolution_uses_the_first_absolute_path_entry_as_found() {
        use std::ffi::OsString;
        use std::os::unix::fs::PermissionsExt;
        fn executable(path: &std::path::Path) {
            std::fs::write(path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(std::env::current_dir().unwrap(), manifest);
        let in_cwd = tempfile::Builder::new()
            .prefix(".path-test-")
            .tempfile_in(manifest)
            .unwrap();
        std::fs::set_permissions(in_cwd.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let name = in_cwd
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let relative = tempfile::Builder::new()
            .prefix(".path-test-")
            .tempdir_in(manifest)
            .unwrap();
        executable(&relative.path().join(&name));
        let relative_entry = relative.path().file_name().unwrap().to_str().unwrap();
        let absolute = tempfile::tempdir().unwrap();
        let unusable = absolute.path().join("unusable");
        let directory = absolute.path().join("directory");
        let good = absolute.path().join("good");
        let linked = absolute.path().join("linked");
        let dangling = absolute.path().join("dangling");
        for dir in [&unusable, &directory, &good, &linked, &dangling] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(unusable.join(&name), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(unusable.join(&name), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        std::fs::create_dir(directory.join(&name)).unwrap();
        executable(&good.join(&name));
        std::os::unix::fs::symlink(good.join(&name), linked.join(&name)).unwrap();
        std::os::unix::fs::symlink(absolute.path().join("absent"), dangling.join(&name)).unwrap();
        let search =
            |entries: &[&str]| find_executable_in(&OsString::from(entries.join(":")), &name);
        let good_entry = good.to_str().unwrap();
        assert_eq!(
            search(&[relative_entry, "", good_entry]),
            Some(good.join(&name)),
            "relative and empty entries are skipped even when they hold the binary"
        );
        assert_eq!(
            search(&[good_entry, relative_entry, ""]),
            Some(good.join(&name))
        );
        assert_eq!(search(&[relative_entry, ""]), None);
        assert_eq!(
            search(&[
                dangling.to_str().unwrap(),
                unusable.to_str().unwrap(),
                directory.to_str().unwrap(),
                good_entry,
            ]),
            Some(good.join(&name)),
            "dangling links, non-executable files and directories are skipped"
        );
        assert_eq!(
            search(&[linked.to_str().unwrap(), good_entry]),
            Some(linked.join(&name)),
            "a symbolic link is used as found"
        );
        assert_eq!(search(&[]), None);
    }

    struct ProcessFixture {
        dir: TempDir,
    }

    impl ProcessFixture {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn run(&self, script: &str, timeout: Option<u64>) -> Result<String, RunError> {
            let argv = vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                format!("printf '%s' \"$$\" > \"$1/pid\"\n{script}"),
                "cafleet-process-test".to_owned(),
                self.dir.path().to_str().unwrap().to_owned(),
            ];
            match timeout {
                Some(secs) => SystemRunner.run_for(&argv, Duration::from_secs(secs)),
                None => SystemRunner.run(&argv),
            }
        }

        fn write(&self, name: &str, bytes: &[u8]) {
            std::fs::write(self.dir.path().join(name), bytes).unwrap();
        }

        fn assert_direct_child_reaped(&self, result: &Result<String, RunError>) {
            let pid = std::fs::read_to_string(self.dir.path().join("pid"))
                .unwrap_or_else(|error| {
                    panic!("child PID was not recorded: {error}; runner result: {result:?}")
                })
                .parse::<i32>()
                .unwrap();
            assert_eq!(
                waitpid(Pid::from_raw(pid), Some(WaitPidFlag::WNOHANG)),
                Err(Errno::ECHILD),
                "the runner must reap its direct child before returning"
            );
        }
    }

    fn megabyte() -> Vec<u8> {
        (0..1024 * 1024).map(|i| b'a' + (i % 26) as u8).collect()
    }

    #[test]
    fn timed_runner_drains_simultaneous_megabyte_streams_on_success() {
        let fixture = ProcessFixture::new();
        let payload = megabyte();
        fixture.write("payload", &payload);
        let result = fixture.run(
            "cat \"$1/payload\" & writer=$!; cat \"$1/payload\" >&2; wait \"$writer\"",
            Some(10),
        );
        fixture.assert_direct_child_reaped(&result);
        assert_eq!(result.unwrap().as_bytes(), payload);
    }

    #[test]
    fn timed_runner_drains_simultaneous_megabyte_streams_on_failure() {
        let fixture = ProcessFixture::new();
        let payload = megabyte();
        fixture.write("payload", &payload);
        let result = fixture.run(
            "cat \"$1/payload\" & writer=$!; cat \"$1/payload\" >&2; wait \"$writer\"; exit 9",
            Some(10),
        );
        fixture.assert_direct_child_reaped(&result);
        assert!(matches!(result, Err(RunError::Failed { stderr }) if stderr.as_bytes() == payload));
    }

    #[test]
    fn timed_runner_kills_and_reaps_a_sleeping_direct_child_within_five_seconds() {
        let fixture = ProcessFixture::new();
        let start = Instant::now();
        let result = fixture.run("exec sleep 30", Some(2));
        let elapsed = start.elapsed();
        fixture.assert_direct_child_reaped(&result);
        assert!(matches!(result, Err(RunError::Timeout)), "{result:?}");
        assert!(elapsed < Duration::from_secs(5), "elapsed: {elapsed:?}");
    }

    #[test]
    fn timed_runner_checks_deadline_while_both_streams_keep_producing() {
        let fixture = ProcessFixture::new();
        let start = Instant::now();
        let result = fixture.run(
            "while :; do printf 'stdout flood\\n'; printf 'stderr flood\\n' >&2; done",
            Some(2),
        );
        let elapsed = start.elapsed();
        fixture.assert_direct_child_reaped(&result);
        assert!(matches!(result, Err(RunError::Timeout)), "{result:?}");
        assert!(elapsed < Duration::from_secs(5), "elapsed: {elapsed:?}");
    }

    #[test]
    fn timed_runner_applies_deadline_after_child_exit_with_inherited_pipes_open() {
        let fixture = ProcessFixture::new();
        let start = Instant::now();
        let result = fixture.run("sleep 6 & exit 0", Some(2));
        let elapsed = start.elapsed();
        fixture.assert_direct_child_reaped(&result);
        assert!(matches!(result, Err(RunError::Timeout)), "{result:?}");
        assert!(elapsed < Duration::from_secs(5), "elapsed: {elapsed:?}");
    }

    #[test]
    fn timed_runner_waits_for_child_exit_even_after_both_pipes_close() {
        let fixture = ProcessFixture::new();
        let start = Instant::now();
        let result = fixture.run("exec 1>&- 2>&-; exec sleep 30", Some(2));
        let elapsed = start.elapsed();
        fixture.assert_direct_child_reaped(&result);
        assert!(matches!(result, Err(RunError::Timeout)), "{result:?}");
        assert!(elapsed < Duration::from_secs(5), "elapsed: {elapsed:?}");
    }

    #[test]
    fn timed_runner_decodes_successful_stdout_as_lossy_utf8() {
        let fixture = ProcessFixture::new();
        fixture.write("payload", b"a\xffb\xc3");
        let result = fixture.run("cat \"$1/payload\"", Some(10));
        fixture.assert_direct_child_reaped(&result);
        assert_eq!(result.unwrap(), "a\u{fffd}b\u{fffd}");
    }

    #[test]
    fn timed_runner_decodes_failed_stderr_as_lossy_utf8() {
        let fixture = ProcessFixture::new();
        fixture.write("payload", b"a\xffb\xc3");
        let result = fixture.run("cat \"$1/payload\" >&2; exit 1", Some(10));
        fixture.assert_direct_child_reaped(&result);
        assert!(
            matches!(result, Err(RunError::Failed { stderr }) if stderr == "a\u{fffd}b\u{fffd}")
        );
    }

    #[test]
    fn untimed_runner_preserves_large_output_and_reaps_child() {
        let fixture = ProcessFixture::new();
        let payload = megabyte();
        fixture.write("payload", &payload);
        let result = fixture.run(
            "cat \"$1/payload\" & writer=$!; cat \"$1/payload\" >&2; wait \"$writer\"",
            None,
        );
        fixture.assert_direct_child_reaped(&result);
        assert_eq!(result.unwrap().as_bytes(), payload);
    }

    #[test]
    fn runner_preserves_binary_not_found_classification() {
        let fixture = ProcessFixture::new();
        let missing = fixture.dir.path().join("missing-executable");
        let result = SystemRunner.run_for(
            &[missing.to_str().unwrap().to_owned()],
            Duration::from_secs(1),
        );
        assert!(
            matches!(result, Err(RunError::BinaryNotFound(_))),
            "{result:?}"
        );
    }

    struct EndlessReader {
        max_read: usize,
    }

    impl Read for EndlessReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = buffer.len().min(self.max_read);
            buffer[..count].fill(b'x');
            Ok(count)
        }
    }

    #[test]
    fn per_stream_budget_is_64_kib_even_with_short_reads() {
        for max_read in [3, 8192] {
            let mut pipe = Some(EndlessReader { max_read });
            let mut output = Vec::new();
            drain_pipe(&mut pipe, &mut output, usize::MAX).unwrap();
            assert_eq!(output, vec![b'x'; 64 * 1024]);
            assert!(pipe.is_some());
        }
    }

    #[test]
    fn a_drained_stream_keeps_at_most_its_cap_while_still_reading_the_budget() {
        let mut pipe = Some(EndlessReader { max_read: 8192 });
        let mut output = Vec::new();
        drain_pipe(&mut pipe, &mut output, 100).unwrap();
        assert_eq!(output, vec![b'x'; 100]);
        assert!(pipe.is_some());
    }

    #[test]
    fn cleanup_retry_retries_interrupted_and_preserves_other_errors() {
        let mut attempts = 0;
        let result = retry_interrupted(|| {
            attempts += 1;
            match attempts {
                1 | 2 => Err(io::Error::from(io::ErrorKind::Interrupted)),
                _ => Ok("reaped"),
            }
        });
        assert_eq!(result.unwrap(), "reaped");
        assert_eq!(attempts, 3);
        let mut attempts = 0;
        let error = retry_interrupted::<()>(|| {
            attempts += 1;
            Err(io::Error::other("original wait failure"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "original wait failure");
        assert_eq!(attempts, 1);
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
            let result = collect_until_with(&mut child, until, 0, &clock, |_, timeout| {
                waits.push((clock.elapsed().as_millis(), timeout));
                if clock.now() >= until {
                    return Ok(());
                }
                clock.advance(Duration::from_millis(5));
                Err(io::ErrorKind::Interrupted.into())
            });
            assert!(matches!(
                result,
                Err(BoundedFailure::Deadline { exited: false })
            ));
            assert_eq!(waits, [(0, 14), (5, 9), (10, 4)]);
        }

        struct DrainClock {
            clock: TestClock,
            stdout: std::os::fd::OwnedFd,
            drain_cost: Duration,
        }

        impl Clock for DrainClock {
            fn now(&self) -> Instant {
                let mut pipe = [PollFd::new(self.stdout.as_fd(), PollFlags::POLLIN)];
                let readable = retry_interrupted(|| Ok(poll(&mut pipe, 0u16)?)).unwrap();
                if readable == 0 {
                    self.clock.now() + self.drain_cost
                } else {
                    self.clock.now()
                }
            }

            fn wall_now(&self) -> jiff::Timestamp {
                self.clock.wall_now()
            }

            fn monotonic_sample(&self) -> crate::error::Result<crate::time::MonotonicSample> {
                self.clock.monotonic_sample()
            }

            fn sleep(&self, duration: Duration) {
                self.clock.sleep(duration);
            }

            fn shutdown_unit(&self) -> Duration {
                self.clock.shutdown_unit()
            }

            fn kind(&self) -> crate::time::ClockKind {
                self.clock.kind()
            }
        }

        #[test]
        fn poll_budget_accounts_for_the_time_spent_draining_before_the_wait() {
            for (cost_ms, expected_waits) in [(7, &[5u16][..]), (12, &[][..])] {
                let mut child = waiting_child();
                child
                    .child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(b"ready")
                    .unwrap();
                let stdout = child
                    .child
                    .stdout
                    .as_ref()
                    .unwrap()
                    .as_fd()
                    .try_clone_to_owned()
                    .unwrap();
                let mut ready = [PollFd::new(stdout.as_fd(), PollFlags::POLLIN)];
                assert_eq!(
                    retry_interrupted(|| Ok(poll(&mut ready, 5000u16)?)).unwrap(),
                    1
                );
                let start = Instant::now();
                let clock = DrainClock {
                    clock: TestClock::starting_at(start),
                    stdout,
                    drain_cost: Duration::from_millis(cost_ms),
                };
                let until = start + Duration::from_millis(12);
                let mut waits = Vec::new();
                let result = collect_until_with(&mut child, until, 8, &clock, |_, timeout| {
                    waits.push(timeout);
                    clock.clock.advance(Duration::from_millis(12));
                    Ok(())
                });
                assert!(
                    matches!(result, Err(BoundedFailure::Deadline { exited: false })),
                    "drain cost {cost_ms} ms"
                );
                assert_eq!(waits, expected_waits, "drain cost {cost_ms} ms");
            }
        }

        fn shell(dir: &Path, body: &str) -> std::path::PathBuf {
            crate::coding_agent::test_support::executable_stub(dir, "bounded", body)
        }

        fn run(
            program: &Path,
            environment: &[(&str, &Path)],
            bound: Duration,
            cap: usize,
        ) -> Result<BoundedOutput, BoundedFailure> {
            for _ in 0..50 {
                match run_until_exit(program, &[], environment, Instant::now() + bound, cap) {
                    Err(BoundedFailure::NotStarted(cause))
                        if cause.raw_os_error() == Some(nix::libc::ETXTBSY) =>
                    {
                        std::thread::sleep(Duration::from_millis(20))
                    }
                    result => return result,
                }
            }
            panic!("an executable stub stayed busy")
        }

        fn failure(result: Result<BoundedOutput, BoundedFailure>) -> BoundedFailure {
            match result {
                Ok(output) => panic!("the bounded run fails, got {:?}", output.status),
                Err(failure) => failure,
            }
        }

        #[test]
        fn a_finished_child_returns_its_status_streams_and_environment_without_a_polling_tail() {
            let dir = tempfile::tempdir().unwrap();
            let program = shell(
                dir.path(),
                "printf 'out=%s\\n' \"$BOUNDED_VALUE\"; printf 'err\\n' >&2; exit 3",
            );
            let started = Instant::now();
            let output = run(
                &program,
                &[("BOUNDED_VALUE", Path::new("/srv/value"))],
                Duration::from_secs(5),
                4096,
            )
            .unwrap_or_else(|_| panic!("the bounded run finishes"));
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "{:?}",
                started.elapsed()
            );
            assert_eq!(output.status.code(), Some(3));
            assert_eq!(output.stdout, b"out=/srv/value\n");
            assert_eq!(output.stderr, b"err\n");
        }

        #[test]
        fn each_stream_keeps_at_most_its_cap_while_the_child_runs_to_exit() {
            let dir = tempfile::tempdir().unwrap();
            let program = shell(
                dir.path(),
                "head -c 200000 /dev/zero; head -c 200000 /dev/zero >&2",
            );
            let output = run(&program, &[], Duration::from_secs(5), 10)
                .unwrap_or_else(|_| panic!("the bounded run finishes"));
            assert!(output.status.success());
            assert_eq!(output.stdout, vec![0; 10]);
            assert_eq!(output.stderr, vec![0; 10]);
        }

        #[test]
        fn the_deadline_kills_a_running_child_and_reports_whether_it_had_exited() {
            let dir = tempfile::tempdir().unwrap();
            let running = shell(dir.path(), "exec /bin/sleep 30");
            let started = Instant::now();
            assert!(matches!(
                failure(run(&running, &[], Duration::from_millis(300), 4096)),
                BoundedFailure::Deadline { exited: false }
            ));
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "{:?}",
                started.elapsed()
            );
            let held = tempfile::tempdir().unwrap();
            let holding = shell(held.path(), "/bin/sleep 30 & exit 0");
            assert!(matches!(
                failure(run(&holding, &[], Duration::from_millis(300), 4096)),
                BoundedFailure::Deadline { exited: true }
            ));
        }

        #[test]
        fn a_missing_program_is_not_started() {
            let dir = tempfile::tempdir().unwrap();
            assert!(matches!(
                failure(run(
                    &dir.path().join("absent"),
                    &[],
                    Duration::from_secs(1),
                    4096
                )),
                BoundedFailure::NotStarted(_)
            ));
        }
    }

    mod deferral_span_child_mask {
        use crate::multiplexer::CommandRunner;
        use crate::runtime::system::*;
        use nix::sys::signal::SigSet;
        use nix::sys::signal::Signal;

        const BLOCKED_PREFIX: &str = "cafleet-child-blocked-set:";
        const TERMINATION_SIGNALS: [Signal; 3] = [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP];

        /// A shell resets an inherited signal mask at startup, so the probe child is this test
        /// binary, which reports the mask it was started with.
        #[test]
        #[ignore = "owned subprocess entry: reports the signal mask it inherited"]
        fn blocked_set_child() {
            let blocked = SigSet::thread_get_mask().unwrap();
            let names = Signal::iterator()
                .filter(|signal| blocked.contains(*signal))
                .map(|signal| signal.as_str())
                .collect::<Vec<_>>();
            println!("{BLOCKED_PREFIX}{}", names.join(" "));
        }

        fn child_arguments() -> Vec<String> {
            [
                "--exact",
                test_path!(blocked_set_child),
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "--quiet",
            ]
            .map(String::from)
            .to_vec()
        }

        fn reported_blocked_set(stdout: &[u8]) -> Vec<String> {
            let stdout = String::from_utf8_lossy(stdout);
            let line = stdout
                .lines()
                .find_map(|line| line.strip_prefix(BLOCKED_PREFIX))
                .unwrap_or_else(|| panic!("the probe child reported its mask: {stdout:?}"));
            line.split_whitespace().map(str::to_owned).collect()
        }

        struct SpawnPath {
            name: &'static str,
            blocked_set: fn() -> Vec<String>,
        }

        const SPAWN_PATHS: [SpawnPath; 2] = [
            SpawnPath {
                name: "the multiplexer client runner",
                blocked_set: || {
                    let mut argv = vec![std::env::current_exe().unwrap().display().to_string()];
                    argv.extend(child_arguments());
                    let stdout = SystemRunner
                        .run(&argv)
                        .unwrap_or_else(|error| panic!("{error:?}"));
                    reported_blocked_set(stdout.as_bytes())
                },
            },
            SpawnPath {
                name: "the bounded run until exit",
                blocked_set: || {
                    let arguments = child_arguments();
                    let arguments = arguments.iter().map(String::as_str).collect::<Vec<_>>();
                    match run_until_exit(
                        &std::env::current_exe().unwrap(),
                        &arguments,
                        &[],
                        Instant::now() + Duration::from_secs(10),
                        1 << 20,
                    ) {
                        Ok(output) => {
                            assert!(
                                output.status.success(),
                                "{}",
                                String::from_utf8_lossy(&output.stderr)
                            );
                            reported_blocked_set(&output.stdout)
                        }
                        Err(_) => panic!("the blocked-set probe ran to completion"),
                    }
                },
            },
        ];

        #[test]
        fn children_spawned_inside_a_deferral_span_start_with_the_termination_signals_blocked() {
            for path in SPAWN_PATHS {
                let span = crate::time::DeferTermination::begin().unwrap();
                let blocked = (path.blocked_set)();
                drop(span);
                for signal in TERMINATION_SIGNALS {
                    assert!(
                        blocked.iter().any(|name| name == signal.as_str()),
                        "{}: {signal} missing from the child's blocked set {blocked:?}",
                        path.name
                    );
                }
            }
        }
    }
}
