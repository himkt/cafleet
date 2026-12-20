//! Nonblocking I/O and explicit reaping for a Unix PTY.
//!
//! A low-level caller drives readiness waits and reaps the direct child. For
//! integrated screen observation and direct-child cleanup, use [`crate::Session`].
//!
//! ```no_run
//! use cafleet_terminal::{Command, Size, pty::{Exit, Pty}};
//! use std::io::{self, ErrorKind};
//! use std::time::{Duration, Instant};
//!
//! let mut pty = Pty::prepare(Size { rows: 24, cols: 80 })?;
//! let mut command = Command::new("/bin/sh");
//! command.args(["-c", "printf 'ready\\n'"]);
//! let mut child = pty.spawn(&command)?;
//! let deadline = Instant::now() + Duration::from_secs(5);
//! let mut output = [0; 1024];
//! while Instant::now() < deadline {
//!     match pty.try_read(&mut output) {
//!         Ok(0) => break,
//!         Ok(count) => print!("{}", String::from_utf8_lossy(&output[..count])),
//!         Err(cause) if cause.kind() == ErrorKind::WouldBlock => {
//!             std::thread::sleep(Duration::from_millis(1));
//!         }
//!         Err(cause) if cause.kind() == ErrorKind::Interrupted => {}
//!         Err(cause) => return Err(cause),
//!     }
//! }
//! pty.close();
//! loop {
//!     if let Some(exit) = child.try_wait()? {
//!         assert_eq!(exit, Exit::Code(0));
//!         break;
//!     }
//!     if Instant::now() >= deadline {
//!         return Err(io::Error::from(ErrorKind::TimedOut));
//!     }
//!     std::thread::sleep(Duration::from_millis(1));
//! }
//! # Ok::<(), io::Error>(())
//! ```

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use filedescriptor::FileDescriptor;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use portable_pty::{CommandBuilder, MasterPty, PtySize, SlavePty, native_pty_system};

use crate::Size;

pub type PtyError = io::Error;

pub struct Command {
    executable: OsString,
    arguments: Vec<OsString>,
    directory: Option<PathBuf>,
    environment: Vec<(OsString, OsString)>,
}

impl Command {
    pub fn new(executable: impl Into<OsString>) -> Self {
        Self {
            executable: executable.into(),
            arguments: Vec::new(),
            directory: None,
            environment: Vec::new(),
        }
    }

    pub fn args<T: Into<OsString>>(&mut self, args: impl IntoIterator<Item = T>) -> &mut Self {
        self.arguments.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn current_dir(&mut self, directory: impl Into<PathBuf>) -> &mut Self {
        self.directory = Some(directory.into());
        self
    }

    pub fn env(&mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> &mut Self {
        self.environment.push((name.into(), value.into()));
        self
    }

    fn builder(&self) -> io::Result<CommandBuilder> {
        fn validate(value: &OsStr) -> io::Result<()> {
            if value.as_bytes().contains(&0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "command field contains a NUL",
                ));
            }
            Ok(())
        }

        if self.executable.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "command requires an executable",
            ));
        }
        validate(&self.executable)?;
        let directory = match &self.directory {
            Some(path) if path.is_absolute() => path.clone(),
            Some(path) => std::env::current_dir()?.join(path),
            None => std::env::current_dir()?,
        };
        validate(directory.as_os_str())?;
        if !directory.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!(
                    "command working directory is not a directory: {}",
                    directory.display()
                ),
            ));
        }
        let executable = Path::new(&self.executable);
        // portable-pty searches PATH when a relative path starts with a named component.
        let mut builder = if matches!(executable.components().next(), Some(Component::Normal(_)))
            && self.executable.as_bytes().contains(&b'/')
        {
            CommandBuilder::new(directory.join(executable))
        } else {
            CommandBuilder::new(executable)
        };
        for argument in &self.arguments {
            validate(argument)?;
            builder.arg(argument);
        }
        for (name, value) in &self.environment {
            validate(name)?;
            validate(value)?;
            if name.is_empty() || name.as_bytes().contains(&b'=') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid environment variable name",
                ));
            }
            builder.env(name, value);
        }
        builder.cwd(directory);
        Ok(builder)
    }
}

struct MasterFd(RawFd);

impl AsRawFd for MasterFd {
    fn as_raw_fd(&self) -> RawFd {
        self.0
    }
}

struct Endpoint {
    master: Box<dyn MasterPty + Send>,
    slave: Option<Box<dyn SlavePty + Send>>,
    io: FileDescriptor,
}

pub struct Pty {
    endpoint: Option<Endpoint>,
}

impl Pty {
    pub fn prepare(size: Size) -> Result<Self, PtyError> {
        let pair = native_pty_system()
            .openpty(pty_size(size)?)
            .map_err(io::Error::other)?;
        let descriptor = pair
            .master
            .as_raw_fd()
            .expect("Unix PTY exposes a master descriptor");
        let mut io = FileDescriptor::dup(&MasterFd(descriptor)).map_err(io::Error::other)?;
        io.set_non_blocking(true).map_err(io::Error::other)?;
        Ok(Self {
            endpoint: Some(Endpoint {
                master: pair.master,
                slave: Some(pair.slave),
                io,
            }),
        })
    }

    pub fn spawn(&mut self, command: &Command) -> Result<PtyChild, PtyError> {
        let endpoint = self.endpoint.as_mut().ok_or_else(closed)?;
        let slave = endpoint.slave.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the PTY already spawned a child",
            )
        })?;
        let child: Box<dyn portable_pty::Child> = slave
            .spawn_command(command.builder()?)
            .map_err(io::Error::other)?;
        endpoint.slave = None;
        let child = child
            .downcast::<std::process::Child>()
            .unwrap_or_else(|_| panic!("the Unix portable-pty backend returns a standard child"));
        Ok(PtyChild {
            child: *child,
            exit: None,
        })
    }

    pub fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let Some(endpoint) = self.endpoint.as_mut() else {
            return Ok(0);
        };
        match endpoint.io.read(bytes) {
            Err(cause) if cause.raw_os_error() == Some(nix::libc::EIO) => Ok(0),
            result => result,
        }
    }

    pub fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.endpoint.as_mut().ok_or_else(closed)?.io.write(bytes)
    }

    pub fn wait_writable(&self, deadline: Instant) -> io::Result<()> {
        loop {
            let ready = self.poll_ready(PollFlags::POLLOUT, deadline)?;
            if ready.intersects(PollFlags::POLLERR | PollFlags::POLLHUP) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if ready.contains(PollFlags::POLLOUT) {
                return Ok(());
            }
        }
    }

    pub(crate) fn poll_ready(
        &self,
        interests: PollFlags,
        deadline: Instant,
    ) -> io::Result<PollFlags> {
        let fd = self.as_fd().ok_or_else(closed)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(PollFlags::empty());
        }
        let millis = remaining
            .as_nanos()
            .div_ceil(1_000_000)
            .min(i32::MAX as u128);
        let timeout = PollTimeout::try_from(millis).expect("poll timeout fits i32");
        let mut descriptors = [PollFd::new(fd, interests)];
        if poll(&mut descriptors, timeout)? == 0 {
            return Ok(PollFlags::empty());
        }
        let ready = descriptors[0]
            .revents()
            .expect("poll returns known event flags");
        if ready.contains(PollFlags::POLLNVAL) {
            return Err(io::Error::from(nix::errno::Errno::EBADF));
        }
        Ok(ready)
    }

    pub fn resize(&mut self, size: Size) -> Result<(), PtyError> {
        let geometry = pty_size(size)?;
        self.endpoint
            .as_ref()
            .ok_or_else(closed)?
            .master
            .resize(geometry)
            .map_err(io::Error::other)
    }

    pub fn close(&mut self) {
        self.endpoint = None;
    }

    pub fn as_fd(&self) -> Option<BorrowedFd<'_>> {
        self.endpoint.as_ref().map(|endpoint| endpoint.io.as_fd())
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "PTY is closed")
}

fn pty_size(size: Size) -> Result<PtySize, PtyError> {
    size.validate()
        .map_err(|cause| io::Error::new(io::ErrorKind::InvalidInput, cause))?;
    Ok(PtySize {
        rows: size.rows,
        cols: size.cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

pub struct PtyChild {
    child: std::process::Child,
    exit: Option<Exit>,
}

impl PtyChild {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<Exit>> {
        if self.exit.is_none() {
            self.exit = self.child.try_wait()?.map(exit_status);
        }
        Ok(self.exit)
    }

    pub(crate) fn kill_and_reap(&mut self) -> io::Result<Exit> {
        if let Some(exit) = self.try_wait()? {
            return Ok(exit);
        }
        match self.child.kill() {
            Ok(()) => {}
            Err(cause) if cause.raw_os_error() == Some(nix::libc::ESRCH) => {}
            Err(cause) => return Err(cause),
        }
        let exit = exit_status(self.child.wait()?);
        self.exit = Some(exit);
        Ok(exit)
    }
}

fn exit_status(status: std::process::ExitStatus) -> Exit {
    match status.signal() {
        Some(signal) => Exit::Signal(signal),
        None => Exit::Code(
            status
                .code()
                .expect("Unix status contains a code or signal"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::io::ErrorKind;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::time::{Duration, Instant};

    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    use super::{Command, Exit, Pty, PtyChild};
    use crate::Size;

    const SIZE: Size = Size { rows: 24, cols: 80 };
    const TIMEOUT: Duration = Duration::from_secs(5);

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    struct OwnedChild(PtyChild);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let pid =
                    Pid::from_raw(i32::try_from(self.0.pid()).expect("Unix child PID fits pid_t"));
                let _ = kill(pid, Signal::SIGKILL);
                let deadline = Instant::now() + TIMEOUT;
                while Instant::now() < deadline && matches!(self.0.try_wait(), Ok(None)) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }

    fn reap(child: &mut OwnedChild) -> Exit {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(exit) = child.0.try_wait().unwrap() {
                return exit;
            }
            assert!(Instant::now() < deadline, "the PTY child did not exit");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn read_until(pty: &mut Pty, mut done: impl FnMut(&[u8], bool) -> bool) -> Vec<u8> {
        let deadline = Instant::now() + TIMEOUT;
        let mut output = Vec::new();
        let mut buf = [0; 256];
        loop {
            let eof = match pty.try_read(&mut buf) {
                Ok(0) => true,
                Ok(count) => {
                    output.extend_from_slice(&buf[..count]);
                    false
                }
                Err(cause)
                    if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
                {
                    false
                }
                Err(cause) => panic!("reading fixture PTY: {cause}"),
            };
            if done(&output, eof) {
                return output;
            }
            assert!(
                !eof && Instant::now() < deadline,
                "waiting for fixture output: {output:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn read_to_eof(pty: &mut Pty) -> Vec<u8> {
        read_until(pty, |_, eof| eof)
    }

    #[test]
    fn default_working_directory_comes_from_the_caller_even_outside_home() {
        let caller = std::env::current_dir().unwrap().canonicalize().unwrap();
        let home = std::path::Path::new("/");
        assert_ne!(
            caller, home,
            "the crate test runs outside the fixture home directory"
        );
        let mut command = shell("pwd -P");
        command.env("HOME", home);
        let mut pty = Pty::prepare(SIZE).unwrap();
        let mut child = OwnedChild(pty.spawn(&command).unwrap());
        let output = read_to_eof(&mut pty);
        assert_eq!(
            String::from_utf8(output)
                .unwrap()
                .trim_end_matches(['\r', '\n']),
            caller.to_str().unwrap()
        );
        assert_eq!(reap(&mut child), Exit::Code(0));
    }

    #[test]
    fn spawn_resolves_relative_working_directory_and_passes_literal_args_and_environment() {
        let caller = std::env::current_dir().unwrap();
        let expected_cwd = caller.join("src").canonicalize().unwrap();
        let inherited = std::env::var_os("PATH").expect("the test harness inherits PATH");
        let literal = "assignment '$x' backticks 世界";
        let native = b"raw-\xff";
        let mut command = shell(
            "printf '%s\n' \"$1\" \"$CAFLEET_PTY_TEST_VALUE\" \"$3\"; [ \"$PATH\" = \"$2\" ] || exit 11; pwd -P; exit 7",
        );
        command.args([
            OsString::from("fixture"),
            literal.into(),
            inherited,
            OsString::from_vec(native.to_vec()),
        ]);
        command.current_dir("src");
        command.env("CAFLEET_PTY_TEST_VALUE", "literal-$x");

        let mut pty = Pty::prepare(SIZE).unwrap();
        assert!(pty.as_fd().is_some());
        let mut child = OwnedChild(pty.spawn(&command).unwrap());
        assert!(child.0.pid() > 0);
        assert!(pty.spawn(&command).is_err());
        let output = read_to_eof(&mut pty);
        let lines = output
            .strip_suffix(b"\n")
            .expect("the fixture prints newline-terminated output")
            .split(|&byte| byte == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                literal.as_bytes(),
                b"literal-$x",
                native,
                expected_cwd.as_os_str().as_bytes()
            ]
        );
        assert_eq!(reap(&mut child), Exit::Code(7));
        assert_eq!(child.0.try_wait().unwrap(), Some(Exit::Code(7)));
        assert!(pty.spawn(&command).is_err());
    }

    #[test]
    fn spawn_resolves_slash_paths_against_the_child_directory_and_bare_names_on_path() {
        for (case, executable, directory, path, expected) in [
            ("relative executable path", "bin/sh", "/", "/dev", Some(29)),
            ("missing relative executable", "bin/sh", "/dev", "/", None),
            ("bare command name", "sh", "/dev", "/bin", Some(29)),
        ] {
            let mut command = Command::new(executable);
            command.args(["-c", "exit 29"]);
            command.current_dir(directory);
            command.env("PATH", path);
            let mut pty = Pty::prepare(SIZE).unwrap();
            match pty.spawn(&command) {
                Ok(child) => {
                    let actual = reap(&mut OwnedChild(child));
                    assert_eq!(Some(actual), expected.map(Exit::Code), "{case}");
                }
                Err(cause) => assert_eq!(expected, None, "{case}: {cause}"),
            }
        }
    }

    #[test]
    fn spawn_rejects_an_invalid_working_directory_before_consuming_the_slave() {
        let missing = std::env::current_exe().unwrap().join("not-a-directory");
        let mut invalid = shell("exit 99");
        invalid.current_dir(missing);
        let mut pty = Pty::prepare(SIZE).unwrap();
        assert!(pty.spawn(&invalid).is_err());
        let mut child = OwnedChild(pty.spawn(&shell("printf 'started\n'")).unwrap());
        assert_eq!(
            String::from_utf8(read_to_eof(&mut pty)).unwrap().trim(),
            "started"
        );
        assert_eq!(reap(&mut child), Exit::Code(0));
    }

    #[test]
    fn spawn_rejects_empty_executables_and_invalid_native_arguments_or_environment() {
        let nul = OsString::from_vec(b"before\0after".to_vec());
        let mut bad_arg = shell("exit 99");
        bad_arg.args([nul.clone()]);
        let mut bad_name = shell("exit 99");
        bad_name.env("INVALID=NAME", "value");
        let mut empty_name = shell("exit 99");
        empty_name.env("", "value");
        let mut bad_value = shell("exit 99");
        bad_value.env("CAFLEET_PTY_TEST_VALUE", nul.clone());
        let mut pty = Pty::prepare(SIZE).unwrap();
        for (name, command) in [
            ("empty executable", Command::new("")),
            ("executable with NUL", Command::new(nul)),
            ("argument with NUL", bad_arg),
            ("environment name with equals", bad_name),
            ("empty environment name", empty_name),
            ("environment value with NUL", bad_value),
        ] {
            assert!(pty.spawn(&command).is_err(), "{name}");
            assert!(pty.as_fd().is_some(), "{name}");
        }
        let mut child = OwnedChild(pty.spawn(&shell("exit 0")).unwrap());
        assert_eq!(reap(&mut child), Exit::Code(0));
    }

    #[test]
    fn child_receives_exact_geometry_after_resize_and_both_streams_reach_the_master() {
        let one_column = Size { rows: 4, cols: 1 };
        let resized = Size { rows: 6, cols: 37 };
        let mut pty = Pty::prepare(one_column).unwrap();
        let mut child = OwnedChild(pty.spawn(&shell(
            "stty size; printf 'ready\n'; IFS= read -r line; stty size; printf 'stderr:%s\n' \"$line\" >&2",
        )).unwrap());

        let before = read_until(&mut pty, ready_line);
        assert!(String::from_utf8(before).unwrap().starts_with("4 1"));
        assert!(child.0.try_wait().unwrap().is_none());
        assert_eq!(
            pty.try_read(&mut [0; 16]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        pty.resize(resized).unwrap();
        assert_eq!(pty.try_write(b"ok\n").unwrap(), 3);
        let after = String::from_utf8(read_to_eof(&mut pty)).unwrap();
        assert!(after.lines().any(|line| line == "6 37"), "{after:?}");
        assert!(after.lines().any(|line| line == "stderr:ok"), "{after:?}");
        assert_eq!(reap(&mut child), Exit::Code(0));
    }

    #[test]
    fn closing_the_master_before_reaping_preserves_exact_signal_status() {
        let mut pty = Pty::prepare(SIZE).unwrap();
        let mut child = OwnedChild(
            pty.spawn(&shell("trap '' HUP; printf 'ready\n'; exec /bin/sleep 60"))
                .unwrap(),
        );
        read_until(&mut pty, ready_line);
        assert!(child.0.try_wait().unwrap().is_none());
        pty.close();
        pty.close();
        assert!(pty.as_fd().is_none());
        assert!(pty.try_write(b"x").is_err());
        assert!(child.0.try_wait().unwrap().is_none());
        let pid = Pid::from_raw(i32::try_from(child.0.pid()).unwrap());
        kill(pid, Signal::SIGTERM).unwrap();
        assert_eq!(reap(&mut child), Exit::Signal(Signal::SIGTERM as i32));
        assert_eq!(
            child.0.try_wait().unwrap(),
            Some(Exit::Signal(Signal::SIGTERM as i32))
        );
    }

    fn ready_line(bytes: &[u8], _: bool) -> bool {
        bytes.ends_with(b"\n") && bytes.windows(5).any(|part| part == b"ready")
    }
}
