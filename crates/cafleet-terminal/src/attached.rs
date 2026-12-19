use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;

use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::termios::{self, SetArg, Termios};

use crate::{InvalidSize, Size};

#[derive(Debug)]
pub enum TerminalError {
    Io {
        operation: &'static str,
        source: io::Error,
    },
    InvalidSize(InvalidSize),
    State(&'static str),
    Restore {
        first: Box<Self>,
        additional: Vec<Self>,
    },
}

impl TerminalError {
    fn io(operation: &'static str, source: impl Into<io::Error>) -> Self {
        Self::Io {
            operation,
            source: source.into(),
        }
    }

    fn with_restore(self, additional: Vec<Self>) -> Self {
        if additional.is_empty() {
            self
        } else {
            Self::Restore {
                first: Box::new(self),
                additional,
            }
        }
    }
}

impl fmt::Display for TerminalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { operation, source } => write!(formatter, "{operation}: {source}"),
            Self::InvalidSize(cause) => cause.fmt(formatter),
            Self::State(cause) => formatter.write_str(cause),
            Self::Restore { first, additional } => {
                first.fmt(formatter)?;
                for cause in additional {
                    write!(formatter, "; {cause}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for TerminalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::InvalidSize(cause) => Some(cause),
            Self::State(_) => None,
            Self::Restore { first, .. } => Some(first),
        }
    }
}

pub fn is_terminal(fd: &impl AsFd) -> bool {
    rustix::termios::isatty(fd)
}

pub fn size(fd: &impl AsFd) -> Result<Size, TerminalError> {
    let winsize = rustix::termios::tcgetwinsize(fd)
        .map_err(|cause| TerminalError::io("reading terminal size", cause))?;
    let size = Size {
        rows: winsize.ws_row,
        cols: winsize.ws_col,
    };
    size.validate().map_err(TerminalError::InvalidSize)?;
    Ok(size)
}

struct Endpoints {
    input: File,
    output: File,
    ready: bool,
}

enum Restore {
    Input(OFlag),
    Output(OFlag),
    Raw(Termios),
}

pub struct AttachedTerminal {
    terminal: File,
    endpoints: Option<Endpoints>,
    changes: Vec<Restore>,
}

impl AttachedTerminal {
    pub fn new(input: &impl AsFd) -> Result<Self, TerminalError> {
        Ok(Self {
            terminal: duplicate(input)
                .map_err(|cause| TerminalError::io("duplicating attached terminal", cause))?,
            endpoints: None,
            changes: Vec::new(),
        })
    }

    pub fn size(&self) -> Result<Size, TerminalError> {
        size(&self.terminal)
    }

    pub fn enter_raw(&mut self) -> Result<(), TerminalError> {
        if self
            .changes
            .iter()
            .any(|change| matches!(change, Restore::Raw(_)))
        {
            return Err(TerminalError::State(
                "attached terminal already entered raw mode",
            ));
        }
        let setup = (|| {
            let original = termios::tcgetattr(&self.terminal)
                .map_err(|cause| TerminalError::io("reading terminal attributes", cause))?;
            let mut raw = original.clone();
            termios::cfmakeraw(&mut raw);
            self.changes.push(Restore::Raw(original));
            termios::tcsetattr(&self.terminal, SetArg::TCSANOW, &raw)
                .map_err(|cause| TerminalError::io("entering raw terminal mode", cause))
        })();
        setup.map_err(|cause| cause.with_restore(self.restore_errors()))
    }

    pub fn configure_nonblocking(&mut self, output: &impl AsFd) -> Result<(), TerminalError> {
        self.configure_with(output, set_status)
    }

    fn configure_with(
        &mut self,
        output: &impl AsFd,
        mut set: impl FnMut(&File, OFlag) -> io::Result<()>,
    ) -> Result<(), TerminalError> {
        if self.endpoints.is_some() {
            return Err(TerminalError::State(
                "attached terminal endpoints already configured",
            ));
        }
        let setup = (|| {
            let input = duplicate(&self.terminal)
                .map_err(|cause| TerminalError::io("duplicating terminal input", cause))?;
            let output = duplicate(output)
                .map_err(|cause| TerminalError::io("duplicating terminal output", cause))?;
            let input_flags = status(&input)
                .map_err(|cause| TerminalError::io("reading terminal input flags", cause))?;
            let output_flags = status(&output)
                .map_err(|cause| TerminalError::io("reading terminal output flags", cause))?;
            let endpoints = self.endpoints.insert(Endpoints {
                input,
                output,
                ready: false,
            });
            self.changes.push(Restore::Input(input_flags));
            set(&endpoints.input, input_flags | OFlag::O_NONBLOCK)
                .map_err(|cause| TerminalError::io("configuring terminal input", cause))?;
            self.changes.push(Restore::Output(output_flags));
            set(&endpoints.output, output_flags | OFlag::O_NONBLOCK)
                .map_err(|cause| TerminalError::io("configuring terminal output", cause))?;
            endpoints.ready = true;
            Ok::<(), TerminalError>(())
        })();
        setup.map_err(|cause| cause.with_restore(self.restore_errors()))
    }

    pub fn endpoints(&mut self) -> Result<(Input<'_>, Output<'_>), TerminalError> {
        let endpoints = self
            .endpoints
            .as_mut()
            .filter(|endpoints| endpoints.ready)
            .ok_or(TerminalError::State(
                "attached terminal endpoints require successful setup",
            ))?;
        Ok((Input(&mut endpoints.input), Output(&mut endpoints.output)))
    }

    pub fn restore(&mut self) -> Result<(), TerminalError> {
        let mut errors = self.restore_errors().into_iter();
        match errors.next() {
            Some(first) => Err(first.with_restore(errors.collect())),
            None => Ok(()),
        }
    }

    fn restore_errors(&mut self) -> Vec<TerminalError> {
        if let Some(endpoints) = &mut self.endpoints {
            endpoints.ready = false;
        }
        let mut errors = Vec::new();
        for index in (0..self.changes.len()).rev() {
            let result = match &self.changes[index] {
                Restore::Input(flags) => {
                    let endpoints = self
                        .endpoints
                        .as_ref()
                        .expect("input flags belong to an endpoint");
                    set_status(&endpoints.input, *flags)
                        .map_err(|cause| TerminalError::io("restoring terminal input flags", cause))
                }
                Restore::Output(flags) => {
                    let endpoints = self
                        .endpoints
                        .as_ref()
                        .expect("output flags belong to an endpoint");
                    set_status(&endpoints.output, *flags).map_err(|cause| {
                        TerminalError::io("restoring terminal output flags", cause)
                    })
                }
                Restore::Raw(original) => {
                    termios::tcsetattr(&self.terminal, SetArg::TCSANOW, original).map_err(|cause| {
                        TerminalError::io("terminal restoration requires host recovery", cause)
                    })
                }
            };
            match result {
                Ok(()) => {
                    self.changes.remove(index);
                }
                Err(cause) => errors.push(cause),
            }
        }
        if self.changes.is_empty() {
            self.endpoints = None;
        }
        errors
    }
}

impl Drop for AttachedTerminal {
    fn drop(&mut self) {
        if let Err(cause) = self.restore() {
            let _ = writeln!(io::stderr().lock(), "{cause}");
        }
    }
}

fn duplicate(fd: &impl AsFd) -> io::Result<File> {
    fd.as_fd().try_clone_to_owned().map(File::from)
}

fn status(fd: &File) -> io::Result<OFlag> {
    Ok(OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL)?))
}

fn set_status(fd: &File, flags: OFlag) -> io::Result<()> {
    fcntl(fd, FcntlArg::F_SETFL(flags))?;
    Ok(())
}

pub struct Input<'a>(&'a mut File);

impl Read for Input<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.0.read(bytes)
    }
}

pub struct Output<'a>(&'a mut File);

impl Write for Output<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::panic::catch_unwind;

    use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
    use nix::pty::{Winsize, openpty};
    use nix::sys::termios::{LocalFlags, Termios, cfgetispeed, cfgetospeed, tcgetattr};

    use super::{AttachedTerminal, is_terminal, set_status, size};
    use crate::Size;

    const GEOMETRY: Size = Size { rows: 19, cols: 73 };

    fn terminal_pair() -> (File, File) {
        let pair = openpty(
            Some(&Winsize {
                ws_row: GEOMETRY.rows,
                ws_col: GEOMETRY.cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .unwrap();
        for fd in [&pair.master, &pair.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
        }
        (File::from(pair.master), File::from(pair.slave))
    }

    fn flags(fd: &File) -> OFlag {
        OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL).unwrap())
    }

    fn comparable_local_flags(local: LocalFlags) -> LocalFlags {
        // macOS sets PENDIN when TCSANOW restores canonical input.
        #[cfg(target_os = "macos")]
        let local = local - LocalFlags::PENDIN;
        local
    }

    fn assert_restored(fd: &File, before: &Termios, status: OFlag, case: &str) {
        let after = tcgetattr(fd).unwrap();
        assert_eq!(after.input_flags, before.input_flags, "{case}: input flags");
        assert_eq!(
            after.output_flags, before.output_flags,
            "{case}: output flags"
        );
        assert_eq!(
            after.control_flags, before.control_flags,
            "{case}: control flags"
        );
        assert_eq!(
            comparable_local_flags(after.local_flags),
            comparable_local_flags(before.local_flags),
            "{case}: local flags"
        );
        assert_eq!(
            after.control_chars, before.control_chars,
            "{case}: control characters"
        );
        assert_eq!(
            cfgetispeed(&after),
            cfgetispeed(before),
            "{case}: input speed"
        );
        assert_eq!(
            cfgetospeed(&after),
            cfgetospeed(before),
            "{case}: output speed"
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            after.line_discipline, before.line_discipline,
            "{case}: line discipline"
        );
        let mutable_status = OFlag::O_NONBLOCK | OFlag::O_APPEND | OFlag::O_ASYNC;
        assert_eq!(
            flags(fd) & mutable_status,
            status & mutable_status,
            "{case}: file status"
        );
    }

    fn read_byte(mut source: impl Read) -> u8 {
        let mut byte = [0];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match source.read(&mut byte) {
                Ok(1) => return byte[0],
                Err(cause)
                    if matches!(
                        cause.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                result => panic!("unexpected fixture read result: {result:?}"),
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fixture byte did not arrive"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn construction_and_size_queries_leave_the_attached_terminal_unchanged() {
        let (_master, slave) = terminal_pair();
        let before = tcgetattr(&slave).unwrap();
        let status = flags(&slave);
        let null = File::open("/dev/null").unwrap();
        assert!(is_terminal(&slave));
        assert!(!is_terminal(&null));
        assert!(size(&null).is_err());
        assert_eq!(size(&slave).unwrap(), GEOMETRY);
        let mut attached = AttachedTerminal::new(&slave).unwrap();
        assert_eq!(attached.size().unwrap(), GEOMETRY);
        assert!(attached.endpoints().is_err());
        assert_restored(&slave, &before, status, "created owner");
        drop(attached);
        assert_restored(&slave, &before, status, "dropped owner");
    }

    #[test]
    fn explicit_restore_recovers_aliased_streams_in_either_setup_order() {
        for (case, raw_first) in [("member order", true), ("Director order", false)] {
            let (_master, slave) = terminal_pair();
            let alias = slave.try_clone().unwrap();
            let before = tcgetattr(&slave).unwrap();
            let status = flags(&slave);
            assert!(!status.contains(OFlag::O_NONBLOCK), "{case}");

            let mut attached = AttachedTerminal::new(&slave).unwrap();
            if raw_first {
                attached.enter_raw().unwrap();
                attached.configure_nonblocking(&alias).unwrap();
            } else {
                attached.configure_nonblocking(&alias).unwrap();
                attached.enter_raw().unwrap();
            }
            let raw = tcgetattr(&slave).unwrap();
            assert!(
                !raw.local_flags
                    .intersects(LocalFlags::ICANON | LocalFlags::ECHO),
                "{case}"
            );
            assert_eq!(flags(&slave), status | OFlag::O_NONBLOCK, "{case}");
            assert_eq!(flags(&alias), status | OFlag::O_NONBLOCK, "{case}");

            for _ in 0..2 {
                attached.restore().unwrap();
                assert_restored(&slave, &before, status, case);
                assert_restored(&alias, &before, status, case);
            }
            drop(attached);
            assert_restored(&alias, &before, status, case);
        }
    }

    #[test]
    fn configured_endpoints_lend_both_streams_for_nonblocking_io() {
        let (mut master, slave) = terminal_pair();
        let alias = slave.try_clone().unwrap();
        let before = tcgetattr(&slave).unwrap();
        let status = flags(&slave);
        let mut attached = AttachedTerminal::new(&slave).unwrap();
        attached.enter_raw().unwrap();
        attached.configure_nonblocking(&alias).unwrap();
        let (mut input, mut output) = attached.endpoints().unwrap();
        assert_eq!(
            input.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        master.write_all(b"i").unwrap();
        assert_eq!(read_byte(input), b'i');
        output.write_all(b"o").unwrap();
        output.flush().unwrap();
        set_status(&master, flags(&master) | OFlag::O_NONBLOCK).unwrap();
        assert_eq!(read_byte(&mut master), b'o');
        drop(attached);
        assert_restored(&slave, &before, status, "configured endpoints");
    }

    #[test]
    fn partial_nonblocking_setup_restores_both_original_statuses() {
        for (case, alias_streams) in [
            ("aliased descriptions", true),
            ("independent descriptions", false),
        ] {
            let (_master, slave) = terminal_pair();
            let (_other_master, other_slave) = terminal_pair();
            let output = if alias_streams {
                slave.try_clone().unwrap()
            } else {
                other_slave
            };
            let input_status = flags(&slave);
            let output_status = flags(&output);
            let original = tcgetattr(&slave).unwrap();
            let mut attached = AttachedTerminal::new(&slave).unwrap();
            attached.enter_raw().unwrap();

            let mut attempted_nonblocking = 0;
            let configured = attached.configure_with(&output, |file, status| {
                if status.contains(OFlag::O_NONBLOCK) {
                    attempted_nonblocking += 1;
                    if attempted_nonblocking == 2 {
                        assert!(
                            flags(&slave).contains(OFlag::O_NONBLOCK),
                            "{case}: input changes first"
                        );
                        return Err(io::Error::from_raw_os_error(nix::libc::EIO));
                    }
                }
                set_status(file, status)
            });
            assert!(configured.is_err(), "{case}");
            assert_eq!(attempted_nonblocking, 2, "{case}");
            assert!(attached.endpoints().is_err(), "{case}");
            assert_eq!(flags(&slave), input_status, "{case}: input rollback");
            assert_eq!(flags(&output), output_status, "{case}: output rollback");
            drop(attached);
            assert_restored(&slave, &original, input_status, case);
        }
    }

    #[test]
    fn drop_restores_aliased_streams_on_scope_exit_and_unwind() {
        for (case, unwind) in [("normal scope exit", false), ("unwind", true)] {
            let (_master, slave) = terminal_pair();
            let alias = slave.try_clone().unwrap();
            let before = tcgetattr(&slave).unwrap();
            let status = flags(&slave);

            let outcome = catch_unwind(|| {
                let mut attached = AttachedTerminal::new(&slave).unwrap();
                attached.configure_nonblocking(&alias).unwrap();
                attached.enter_raw().unwrap();
                assert!(flags(&alias).contains(OFlag::O_NONBLOCK), "{case}");
                if unwind {
                    std::panic::panic_any("fixture unwind");
                }
            });
            match outcome {
                Ok(()) => assert!(!unwind, "{case}"),
                Err(panic) => assert_eq!(
                    panic.downcast_ref::<&str>(),
                    Some(&"fixture unwind"),
                    "{case}"
                ),
            }
            assert_restored(&slave, &before, status, case);
            assert_restored(&alias, &before, status, case);
        }
    }
}
