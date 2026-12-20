//! Drive a PTY and its screen model from the calling thread.
//!
//! ```
//! use cafleet_terminal::{Command, Session, Size, WaitFrom};
//! use std::time::{Duration, Instant};
//!
//! let mut command = Command::new("/bin/sh");
//! command.args([
//!     "-c",
//!     r#"stty -echo; printf 'ready\n'; IFS= read -r line; printf 'got:%s\n' "$line""#,
//! ]);
//! let mut session = Session::spawn(command, Size { rows: 24, cols: 80 })?;
//! let deadline = Instant::now() + Duration::from_secs(5);
//! session.wait_for(WaitFrom::Current, deadline, |view| view.contents().contains("ready"))?;
//! session.resize(Size { rows: 30, cols: 100 })?;
//! session.send(b"hello\n", deadline)?;
//! let reply = session.wait_for(WaitFrom::NextOutput, deadline, |view| {
//!     view.contents().contains("got:hello")
//! })?;
//! assert!(reply.view().contents().contains("got:hello"));
//! session.shutdown()?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::fmt;
use std::io::{self, ErrorKind};
use std::ops::{ControlFlow, Range};
use std::time::Instant;

use nix::poll::PollFlags;

use crate::pty::{Command, Exit, Pty, PtyChild};
use crate::screen::{ScreenModel, ScreenSnapshot, ScreenView};
use crate::{InvalidSize, Size};

const READ_CAPACITY: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitFrom {
    /// Evaluate the current model first, then evaluate each output step.
    Current,
    /// Begin evaluating at the first output step this call applies, including retained output.
    NextOutput,
}

#[derive(Debug)]
pub enum SessionError {
    Closed,
    InvalidSize(InvalidSize),
    Io(io::Error),
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => formatter.write_str("the session endpoint is closed"),
            Self::InvalidSize(cause) => cause.fmt(formatter),
            Self::Io(cause) => cause.fmt(formatter),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Closed => None,
            Self::InvalidSize(cause) => Some(cause),
            Self::Io(cause) => Some(cause),
        }
    }
}

#[derive(Debug)]
pub enum WaitError {
    Timeout,
    Closed,
    Eof { status: Option<Exit> },
    Io(io::Error),
}

impl fmt::Display for WaitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => formatter.write_str("the screen wait timed out"),
            Self::Closed => formatter.write_str("the session is closed"),
            Self::Eof {
                status: Some(status),
            } => write!(
                formatter,
                "the PTY reached EOF with child status {status:?}"
            ),
            Self::Eof { status: None } => {
                formatter.write_str("the PTY reached EOF while the direct child was running")
            }
            Self::Io(cause) => cause.fmt(formatter),
        }
    }
}

impl std::error::Error for WaitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(cause) => Some(cause),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct SendError {
    pub accepted: usize,
    pub kind: SendErrorKind,
}

#[derive(Debug)]
pub enum SendErrorKind {
    Timeout,
    Closed,
    Io(io::Error),
}

impl fmt::Display for SendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "send stopped after accepting {} bytes",
            self.accepted
        )?;
        match &self.kind {
            SendErrorKind::Timeout => formatter.write_str(" at the deadline"),
            SendErrorKind::Closed => formatter.write_str(" when the session endpoint closed"),
            SendErrorKind::Io(cause) => write!(formatter, " due to an I/O error ({cause})"),
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            SendErrorKind::Io(cause) => Some(cause),
            _ => None,
        }
    }
}

pub struct Session {
    core: SessionCore<Pty>,
    child: PtyChild,
}

impl Session {
    pub fn spawn(command: Command, size: Size) -> Result<Self, SessionError> {
        size.validate().map_err(SessionError::InvalidSize)?;
        let mut core = SessionCore::new(Pty::prepare(size).map_err(SessionError::Io)?, size)?;
        let child = core.io.spawn(&command).map_err(SessionError::Io)?;
        Ok(Self { core, child })
    }

    /// Send input bytes and report the exact prefix accepted by the PTY on failure.
    pub fn send(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), SendError> {
        self.core.send(bytes, deadline)
    }

    pub fn resize(&mut self, size: Size) -> Result<(), SessionError> {
        self.core.resize(size)
    }

    /// Snapshot the modeled screen without polling the PTY.
    pub fn snapshot(&self) -> ScreenSnapshot {
        self.core.snapshot()
    }

    /// Return the screen at the matching step and retain the remaining output for the next call.
    pub fn wait_for(
        &mut self,
        from: WaitFrom,
        deadline: Instant,
        predicate: impl FnMut(ScreenView<'_>) -> bool,
    ) -> Result<ScreenSnapshot, WaitError> {
        match self.core.wait_for(from, deadline, predicate)? {
            Some(snapshot) => Ok(snapshot),
            None => {
                check_deadline(deadline)?;
                let status = self.child.try_wait().map_err(WaitError::Io)?;
                Err(WaitError::Eof { status })
            }
        }
    }

    /// Close the PTY and reap the direct child, killing it if it remains live.
    /// This operation can block until process termination.
    pub fn shutdown(&mut self) -> Result<Exit, SessionError> {
        self.core.state = EndpointState::Shutdown;
        self.core.io.close();
        self.child.kill_and_reap().map_err(SessionError::Io)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

trait SessionIo {
    fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize>;
    fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize>;
    fn resize(&mut self, size: Size) -> io::Result<()>;
    fn wait_ready(&mut self, read: bool, write: bool, deadline: Instant) -> io::Result<()>;
}

impl SessionIo for Pty {
    fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        Pty::try_read(self, bytes)
    }

    fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        Pty::try_write(self, bytes)
    }

    fn resize(&mut self, size: Size) -> io::Result<()> {
        Pty::resize(self, size)
    }

    fn wait_ready(&mut self, read: bool, write: bool, deadline: Instant) -> io::Result<()> {
        let mut interests = PollFlags::empty();
        interests.set(PollFlags::POLLIN, read);
        interests.set(PollFlags::POLLOUT, write);
        self.poll_ready(interests, deadline).map(|_| ())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EndpointState {
    Open,
    Eof,
    Shutdown,
}

struct SessionCore<I: SessionIo> {
    io: I,
    screen: ScreenModel,
    buffer: Box<[u8; READ_CAPACITY]>,
    pending: Range<usize>,
    state: EndpointState,
}

impl<I: SessionIo> SessionCore<I> {
    fn new(io: I, size: Size) -> Result<Self, SessionError> {
        Ok(Self {
            io,
            screen: ScreenModel::new(size).map_err(SessionError::InvalidSize)?,
            buffer: Box::new([0; READ_CAPACITY]),
            pending: 0..0,
            state: EndpointState::Open,
        })
    }

    fn send(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), SendError> {
        let mut accepted = 0;
        self.send_remaining(bytes, deadline, &mut accepted)
            .map_err(|kind| SendError { accepted, kind })
    }

    fn send_remaining(
        &mut self,
        bytes: &[u8],
        deadline: Instant,
        accepted: &mut usize,
    ) -> Result<(), SendErrorKind> {
        if self.state != EndpointState::Open {
            return Err(SendErrorKind::Closed);
        }
        while *accepted < bytes.len() {
            check_deadline(deadline).map_err(|_| SendErrorKind::Timeout)?;
            match self.io.try_write(&bytes[*accepted..]) {
                Ok(0) => return Err(SendErrorKind::Io(ErrorKind::WriteZero.into())),
                Ok(count) => {
                    assert!(
                        count <= bytes.len() - *accepted,
                        "the PTY accepted at most the offered bytes"
                    );
                    *accepted += count;
                }
                Err(cause) if cause.kind() == ErrorKind::Interrupted => {}
                Err(cause) if cause.kind() == ErrorKind::WouldBlock => {
                    self.make_write_room(deadline)?
                }
                Err(cause) => return Err(SendErrorKind::Io(cause)),
            }
        }
        Ok(())
    }

    fn make_write_room(&mut self, deadline: Instant) -> Result<(), SendErrorKind> {
        let _ = self
            .observe_pending(deadline, &mut |_| false)
            .map_err(|_| SendErrorKind::Timeout)?;
        check_deadline(deadline).map_err(|_| SendErrorKind::Timeout)?;
        match self.read_output() {
            Ok(0) => Err(SendErrorKind::Closed),
            Ok(_) => {
                let _ = self
                    .observe_pending(deadline, &mut |_| false)
                    .map_err(|_| SendErrorKind::Timeout)?;
                Ok(())
            }
            Err(cause) if cause.kind() == ErrorKind::Interrupted => Ok(()),
            Err(cause) if cause.kind() == ErrorKind::WouldBlock => {
                check_deadline(deadline).map_err(|_| SendErrorKind::Timeout)?;
                self.wait_ready(true, deadline).map_err(SendErrorKind::Io)
            }
            Err(cause) => Err(SendErrorKind::Io(cause)),
        }
    }

    fn resize(&mut self, size: Size) -> Result<(), SessionError> {
        if self.state != EndpointState::Open {
            return Err(SessionError::Closed);
        }
        size.validate().map_err(SessionError::InvalidSize)?;
        self.screen
            .feed(&self.buffer[std::mem::take(&mut self.pending)]);
        self.io.resize(size).map_err(SessionError::Io)?;
        self.screen
            .resize(size)
            .expect("validated screen dimensions");
        Ok(())
    }

    fn snapshot(&self) -> ScreenSnapshot {
        self.screen.snapshot()
    }

    fn wait_for(
        &mut self,
        from: WaitFrom,
        deadline: Instant,
        mut predicate: impl FnMut(ScreenView<'_>) -> bool,
    ) -> Result<Option<ScreenSnapshot>, WaitError> {
        if self.state == EndpointState::Shutdown {
            return Err(WaitError::Closed);
        }
        if from == WaitFrom::Current
            && let Some(snapshot) = evaluate(self.screen.view(), deadline, &mut predicate)?
        {
            return Ok(Some(snapshot));
        }
        loop {
            if let Some(snapshot) = self.observe_pending(deadline, &mut predicate)? {
                return Ok(Some(snapshot));
            }
            if self.state == EndpointState::Eof {
                return Ok(None);
            }
            check_deadline(deadline)?;
            match self.read_output() {
                Ok(_) => {}
                Err(cause) if cause.kind() == ErrorKind::Interrupted => {}
                Err(cause) if cause.kind() == ErrorKind::WouldBlock => {
                    check_deadline(deadline)?;
                    self.wait_ready(false, deadline).map_err(WaitError::Io)?;
                }
                Err(cause) => return Err(WaitError::Io(cause)),
            }
        }
    }

    fn read_output(&mut self) -> io::Result<usize> {
        assert!(
            self.pending.is_empty(),
            "retained output is processed before reading again"
        );
        let count = self.io.try_read(self.buffer.as_mut())?;
        assert!(
            count <= READ_CAPACITY,
            "the PTY filled at most its read buffer"
        );
        if count == 0 {
            self.state = EndpointState::Eof;
        }
        self.pending = 0..count;
        Ok(count)
    }

    fn observe_pending(
        &mut self,
        deadline: Instant,
        predicate: &mut impl FnMut(ScreenView<'_>) -> bool,
    ) -> Result<Option<ScreenSnapshot>, DeadlineReached> {
        check_deadline(deadline)?;
        let start = self.pending.start;
        let bytes = &self.buffer[self.pending.clone()];
        let steps = self.screen.feed_observed(bytes, |view, consumed| {
            self.pending.start = start + consumed;
            match evaluate(view, deadline, predicate) {
                Ok(None) => ControlFlow::Continue(()),
                result => ControlFlow::Break(result),
            }
        });
        match steps {
            ControlFlow::Continue(()) => Ok(None),
            ControlFlow::Break((_, result)) => result,
        }
    }

    fn wait_ready(&mut self, write: bool, deadline: Instant) -> io::Result<()> {
        match self.io.wait_ready(true, write, deadline) {
            Err(cause) if cause.kind() == ErrorKind::Interrupted => Ok(()),
            result => result,
        }
    }
}

struct DeadlineReached;

impl From<DeadlineReached> for WaitError {
    fn from(_: DeadlineReached) -> Self {
        Self::Timeout
    }
}

fn check_deadline(deadline: Instant) -> Result<(), DeadlineReached> {
    if Instant::now() >= deadline {
        Err(DeadlineReached)
    } else {
        Ok(())
    }
}

fn evaluate(
    view: ScreenView<'_>,
    deadline: Instant,
    predicate: &mut impl FnMut(ScreenView<'_>) -> bool,
) -> Result<Option<ScreenSnapshot>, DeadlineReached> {
    check_deadline(deadline)?;
    let matched = predicate(view);
    check_deadline(deadline)?;
    Ok(matched.then(|| view.snapshot()))
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind, Read};
    use std::time::{Duration, Instant};

    use nix::errno::Errno;
    use nix::sys::signal::{Signal, kill};
    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    use nix::unistd::Pid;

    use super::WaitFrom::{Current, NextOutput};
    use super::{SendErrorKind, Session, SessionCore, SessionError, SessionIo, WaitError};
    use crate::Size;
    use crate::pty::{Command, Exit};

    const SIZE: Size = Size { rows: 4, cols: 24 };

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    fn shell(script: &str) -> Session {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        Session::spawn(command, SIZE).unwrap()
    }

    #[test]
    fn retained_output_matches_after_reap_and_freezes_at_eof() {
        let mut session = shell(
            "stty -echo; trap '' HUP; (printf ready; exec /bin/sleep 2) & read -r line; printf '!'; exit 17",
        );
        let ready = session
            .wait_for(Current, deadline(), |v| v.contents() == "ready")
            .unwrap();
        session.send(b"exit\n", deadline()).unwrap();
        // macOS can block the child's close until the master drains its output.
        let until = deadline();
        loop {
            assert!(Instant::now() < until, "missing final byte");
            match session.core.read_output() {
                Ok(1) => break,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    session.core.wait_ready(false, until).unwrap()
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                other => panic!("reading final byte: {other:?}"),
            }
        }
        while session.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < until, "fixture child did not exit");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(session.child.try_wait().unwrap(), Some(Exit::Code(17)));
        let last = session.wait_for(NextOutput, deadline(), |_| true).unwrap();
        assert_eq!(last.view().contents(), "ready!");
        assert_eq!(ready.view().contents(), "ready");

        let short = Instant::now() + Duration::from_millis(100);
        let closed = match session.wait_for(NextOutput, short, |_| false) {
            Err(WaitError::Timeout) => session.wait_for(NextOutput, deadline(), |_| false),
            // macOS can revoke the terminal when the controlling session leader exits.
            #[cfg(target_os = "macos")]
            eof @ Err(WaitError::Eof { .. }) => eof,
            unexpected => panic!("wait while descendant is live: {unexpected:?}"),
        };
        assert!(matches!(
            closed,
            Err(WaitError::Eof {
                status: Some(Exit::Code(17))
            })
        ));
        let frozen = session.wait_for(Current, deadline(), |_| true).unwrap();
        assert_eq!(frozen.view().contents(), "ready!");
    }

    #[test]
    fn shutdown_and_drop_reap_a_direct_child_that_ignores_hangup() {
        for (case, explicit) in [("shutdown", true), ("drop", false)] {
            let mut session = shell("trap '' HUP; printf '%s\\n' \"$$\"; exec /bin/sleep 60");
            let ready = session
                .wait_for(Current, deadline(), |view| view.cursor_position() == (1, 0))
                .unwrap();
            let text = ready.view().contents();
            let pid = Pid::from_raw(text.parse::<i32>().unwrap());

            if explicit {
                let status = session.shutdown().unwrap();
                assert_eq!(status, Exit::Signal(Signal::SIGKILL as i32), "{case}");
                assert_eq!(session.shutdown().unwrap(), status, "{case}");
                assert_eq!(session.snapshot().view().contents(), text, "{case}");
                let error = session.send(b"x", deadline()).unwrap_err();
                assert_eq!(error.accepted, 0, "{case}");
                assert!(matches!(error.kind, SendErrorKind::Closed), "{case}");
                assert!(
                    matches!(session.resize(SIZE), Err(SessionError::Closed)),
                    "{case}"
                );
                let wait = session.wait_for(Current, deadline(), |_| true);
                assert!(matches!(wait, Err(WaitError::Closed)), "{case}");
            }
            drop(session);
            let observed = waitpid(pid, Some(WaitPidFlag::WNOHANG));
            if observed == Ok(WaitStatus::StillAlive) {
                kill(pid, Signal::SIGKILL).unwrap();
                waitpid(pid, None).unwrap();
            }
            assert_eq!(observed, Err(Errno::ECHILD), "{case}");
        }
    }

    #[derive(Default)]
    struct Endpoint {
        output: &'static [u8],
        wrote_prefix: bool,
        refuse_resize: bool,
        requested: Option<Size>,
    }

    impl SessionIo for Endpoint {
        fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.output.read(bytes)
        }

        fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.wrote_prefix {
                assert_eq!(bytes, b"llo");
                return Err(ErrorKind::WouldBlock.into());
            }
            assert_eq!(bytes, b"hello");
            self.wrote_prefix = true;
            Ok(2)
        }

        fn resize(&mut self, size: Size) -> io::Result<()> {
            self.requested = Some(size);
            if self.refuse_resize {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        }

        fn wait_ready(&mut self, _: bool, _: bool, _: Instant) -> io::Result<()> {
            panic!("the fixture always has output or EOF")
        }
    }

    fn buffered() -> SessionCore<Endpoint> {
        let mut core = SessionCore::new(Endpoint::default(), Size { rows: 2, cols: 6 }).unwrap();
        core.io.output = b"ready\rabcdefg";
        core.read_output().unwrap();
        core.io.output = b"tail";
        core
    }

    #[test]
    fn late_match_times_out_and_retry_resumes_before_the_retained_carriage_return() {
        let mut core = buffered();
        let cutoff = Instant::now() + Duration::from_millis(100);
        let late = core.wait_for(NextOutput, cutoff, |view| {
            assert_eq!(view.contents(), "ready");
            std::thread::sleep(cutoff.saturating_duration_since(Instant::now()));
            true
        });
        assert!(matches!(late, Err(WaitError::Timeout)));
        let current = core
            .wait_for(Current, deadline(), |_| true)
            .unwrap()
            .unwrap();
        let next = core
            .wait_for(NextOutput, deadline(), |_| true)
            .unwrap()
            .unwrap();
        assert_eq!(current.view().cursor_position(), (0, 5));
        assert_eq!(next.view().cursor_position(), (0, 0));
        let expired = core.send(b"hello", cutoff).unwrap_err();
        assert_eq!(expired.accepted, 0);
        assert!(matches!(expired.kind, SendErrorKind::Timeout));
        assert!(!core.io.wrote_prefix);
    }

    #[test]
    fn blocked_send_models_retained_then_fresh_output_and_reports_partial_progress_at_eof() {
        let mut core = buffered();
        let error = core.send(b"hello", deadline()).unwrap_err();
        assert_eq!(error.accepted, 2);
        assert!(matches!(error.kind, SendErrorKind::Closed));
        assert_eq!(core.snapshot().view().contents(), "abcdefgtail");
        let retry = core.send(b"llo", deadline()).unwrap_err();
        assert_eq!(retry.accepted, 0);
        assert!(matches!(retry.kind, SendErrorKind::Closed));
        assert!(matches!(core.resize(SIZE), Err(SessionError::Closed)));
    }

    #[test]
    fn resize_consumes_the_suffix_once_at_the_old_width_and_commits_only_on_success() {
        for (case, refused) in [("success", false), ("refused", true)] {
            let mut core = buffered();
            let old = core.snapshot().view().size();
            core.io.refuse_resize = refused;
            let result = core.resize(SIZE);
            assert_eq!(core.io.requested, Some(SIZE), "{case}");
            match result {
                Ok(()) => assert!(!refused, "{case}"),
                Err(SessionError::Io(e)) => {
                    assert!(refused && e.kind() == ErrorKind::PermissionDenied, "{case}")
                }
                Err(e) => panic!("{case}: {e}"),
            }
            let expected = if refused { old } else { SIZE };
            let grid = core.snapshot();
            assert_eq!(grid.view().size(), expected, "{case}");
            let rows = grid
                .view()
                .rows(0, expected.cols)
                .take(2)
                .collect::<Vec<_>>();
            assert_eq!(rows, ["abcdef", "g"], "{case}");
            let next = core
                .wait_for(NextOutput, deadline(), |_| true)
                .unwrap()
                .expect(case);
            assert_eq!(next.view().cursor_position(), (1, 5), "{case}");
        }
    }
}
