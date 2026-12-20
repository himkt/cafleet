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
    use std::io;
    use std::panic::catch_unwind;

    use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
    use nix::pty::openpty;
    use nix::sys::termios::{LocalFlags, tcgetattr};

    use super::{AttachedTerminal, set_status};

    fn terminal_pair() -> (File, File) {
        let pair = openpty(None, None).unwrap();
        for fd in [&pair.master, &pair.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
        }
        (File::from(pair.master), File::from(pair.slave))
    }

    fn flags(fd: &File) -> OFlag {
        OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL).unwrap())
    }

    fn state(fd: &File) -> impl PartialEq + std::fmt::Debug {
        let attrs = tcgetattr(fd).unwrap();
        let local = attrs.local_flags;
        // macOS sets PENDIN when TCSANOW restores canonical input.
        #[cfg(target_os = "macos")]
        let local = local - LocalFlags::PENDIN;
        (
            attrs.input_flags,
            attrs.output_flags,
            attrs.control_flags,
            local,
            attrs.control_chars,
            flags(fd),
        )
    }

    #[test]
    fn partial_nonblocking_setup_rolls_back_both_streams_and_raw_mode() {
        let (_master, input) = terminal_pair();
        let (_other, output) = terminal_pair();
        let before = (state(&input), flags(&output));
        let mut attached = AttachedTerminal::new(&input).unwrap();
        attached.enter_raw().unwrap();
        let mut calls = 0;
        let result = attached.configure_with(&output, |file, status| {
            set_status(file, status)?;
            calls += 1;
            if calls == 2 {
                assert!(flags(&input).contains(OFlag::O_NONBLOCK));
                assert!(flags(&output).contains(OFlag::O_NONBLOCK));
                return Err(io::Error::other("output setup failed"));
            }
            Ok(())
        });
        assert_eq!(calls, 2);
        assert!(result.is_err());
        assert!(attached.endpoints().is_err());
        assert_eq!((state(&input), flags(&output)), before);
    }

    #[test]
    fn drop_restores_aliased_streams_on_unwind() {
        let (_master, slave) = terminal_pair();
        let alias = slave.try_clone().unwrap();
        let before = state(&slave);
        let panic = catch_unwind(|| {
            let mut attached = AttachedTerminal::new(&slave).unwrap();
            attached.configure_nonblocking(&alias).unwrap();
            attached.enter_raw().unwrap();
            let raw = tcgetattr(&slave).unwrap();
            assert!(
                !raw.local_flags
                    .intersects(LocalFlags::ICANON | LocalFlags::ECHO)
            );
            assert!(flags(&alias).contains(OFlag::O_NONBLOCK));
            std::panic::panic_any("fixture unwind");
        })
        .unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"fixture unwind"));
        assert_eq!(state(&slave), before);
    }
}
