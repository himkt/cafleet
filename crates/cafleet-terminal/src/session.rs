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

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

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
        let fd = self
            .as_fd()
            .expect("an open session owns its PTY descriptor");
        let mut interests = PollFlags::empty();
        interests.set(PollFlags::POLLIN, read);
        interests.set(PollFlags::POLLOUT, write);
        let mut descriptors = [PollFd::new(fd, interests)];
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        let millis = remaining
            .as_nanos()
            .div_ceil(1_000_000)
            .min(i32::MAX as u128);
        let timeout = PollTimeout::try_from(millis).expect("poll timeout fits i32");
        poll(&mut descriptors, timeout)?;
        if descriptors[0]
            .revents()
            .is_some_and(|events| events.contains(PollFlags::POLLNVAL))
        {
            return Err(io::Error::from(nix::errno::Errno::EBADF));
        }
        Ok(())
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
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use nix::errno::Errno;
    use nix::sys::signal::{Signal, kill};
    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    use nix::unistd::Pid;

    use super::{SendErrorKind, Session, SessionError, WaitError, WaitFrom};
    use crate::Size;
    use crate::pty::{Command, Exit};

    const SIZE: Size = Size { rows: 4, cols: 24 };
    const TIMEOUT: Duration = Duration::from_secs(5);

    fn deadline() -> Instant {
        Instant::now() + TIMEOUT
    }

    fn shell(script: &str, size: Size) -> Session {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        Session::spawn(command, size).unwrap()
    }

    fn reap_direct_child(session: &mut Session) -> Exit {
        let until = deadline();
        loop {
            if let Some(exit) = session.child.try_wait().unwrap() {
                return exit;
            }
            assert!(Instant::now() < until, "fixture child did not exit");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn read_pending(session: &mut Session, expected: &[u8]) {
        let pending = &mut session.core.pending;
        let end = pending.start + expected.len();
        let until = deadline();
        while pending.end < end {
            let unread = &mut session.core.buffer[pending.end..end];
            match session.core.io.try_read(unread) {
                Ok(0) => panic!("fixture reached EOF before its pending output"),
                Ok(count) => pending.end += count,
                Err(cause)
                    if matches!(
                        cause.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    assert!(Instant::now() < until, "fixture output did not arrive");
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(cause) => panic!("reading fixture output: {cause}"),
            }
        }
        assert_eq!(&session.core.buffer[pending.clone()], expected);
    }

    #[test]
    fn current_checks_the_existing_screen_while_next_output_waits_for_a_new_step() {
        let mut session = shell(
            "stty -echo; printf 'ready\n'; IFS= read -r line; printf 'reply:%s\n' \"$line\"",
            SIZE,
        );
        assert_eq!(session.snapshot().view().contents(), "");
        let initial = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "ready" && view.cursor_position() == (1, 0)
            })
            .unwrap();

        let calls = Cell::new(0);
        let same = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                calls.set(calls.get() + 1);
                view.contents() == "ready"
            })
            .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(
            same.view().cursor_position(),
            initial.view().cursor_position()
        );

        let idle = session.wait_for(
            WaitFrom::NextOutput,
            Instant::now() + Duration::from_millis(60),
            |_| {
                calls.set(calls.get() + 1);
                true
            },
        );
        assert!(matches!(idle, Err(WaitError::Timeout)));
        assert_eq!(calls.get(), 1);
        assert_eq!(session.snapshot().view().contents(), "ready");

        session.send(b"hello\n", deadline()).unwrap();
        let reply = session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents().contains("reply:hello")
            })
            .unwrap();
        assert!(reply.view().contents().contains("reply:hello"));
        assert_eq!(initial.view().contents(), "ready");
    }

    #[test]
    fn continuous_output_checks_the_deadline_between_steps_and_can_be_retried() {
        let mut session = shell("while :; do printf 'tick\\r'; done", SIZE);
        session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents() == "tick"
            })
            .unwrap();
        let seen = Cell::new(0);
        let started = Instant::now();
        let result = session.wait_for(
            WaitFrom::NextOutput,
            started + Duration::from_millis(100),
            |view| {
                if view.contents() == "tick" {
                    seen.set(seen.get() + 1);
                }
                false
            },
        );
        assert!(matches!(result, Err(WaitError::Timeout)));
        assert!(
            seen.get() > 0,
            "the continuously writing child produced an observation"
        );
        assert!(
            started.elapsed() < TIMEOUT,
            "continuous output monopolized the wait"
        );
        assert!(session.snapshot().view().contents().starts_with("tick"));
        let matched = session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents() == "tick"
            })
            .unwrap();
        assert_eq!(matched.view().contents(), "tick");
    }

    #[test]
    fn predicate_returning_after_the_deadline_cannot_claim_a_match() {
        let mut session = shell(
            "stty -echo; printf 'waiting\n'; IFS= read -r line; printf 'ready'; IFS= read -r line",
            SIZE,
        );
        session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "waiting" && view.cursor_position() == (1, 0)
            })
            .unwrap();
        session.send(b"go\n", deadline()).unwrap();
        let expired = Instant::now() + Duration::from_millis(400);
        let evaluated = Cell::new(false);
        let result = session.wait_for(WaitFrom::NextOutput, expired, |view| {
            if view.contents() != "waiting\nready" {
                return false;
            }
            evaluated.set(true);
            std::thread::sleep(
                expired.saturating_duration_since(Instant::now()) + Duration::from_millis(10),
            );
            true
        });
        assert!(
            evaluated.get(),
            "the child output reached the predicate before its deadline"
        );
        assert!(matches!(result, Err(WaitError::Timeout)));
        let matched = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "waiting\nready"
            })
            .unwrap();
        assert_eq!(matched.view().contents(), "waiting\nready");
    }

    #[test]
    fn resize_applies_retained_output_at_the_old_width_before_resizing_the_child() {
        let initial = Size { rows: 4, cols: 12 };
        let resized = Size { rows: 6, cols: 24 };
        let mut session = shell(
            "stty -echo; printf 'ready'; IFS= read -r line; printf '\\rabcdefghijklZ'; IFS= read -r line; printf '\\r\\n'; stty size; printf '%s' \"$line\"",
            initial,
        );
        let ready = session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents() == "ready"
            })
            .unwrap();
        assert_eq!(ready.view().cursor_position(), (0, 5));
        assert_eq!(session.snapshot().view().contents(), "ready");
        session.send(b"draw\n", deadline()).unwrap();
        read_pending(&mut session, b"\rabcdefghijklZ");

        session.resize(resized).unwrap();
        let snapshot = session.snapshot();
        assert_eq!(snapshot.view().size(), resized);
        assert_eq!(
            snapshot
                .view()
                .rows(0, resized.cols)
                .take(2)
                .collect::<Vec<_>>(),
            ["abcdefghijkl", "Z"]
        );
        assert_eq!(ready.view().size(), initial);
        assert_eq!(ready.view().contents(), "ready");

        session.send(b"query\n", deadline()).unwrap();
        let reply = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents().contains("query")
            })
            .unwrap();
        assert!(reply.view().contents().contains("6 24"));
    }

    #[test]
    fn final_screen_can_match_and_remains_available_after_eof() {
        let mut session = shell(
            "stty -echo; printf 'begin'; IFS= read -r line; printf '\\rfinal'; exit 7",
            SIZE,
        );
        let initial = session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents() == "begin"
            })
            .unwrap();
        assert_eq!(initial.view().cursor_position(), (0, 5));
        session.send(b"finish\n", deadline()).unwrap();
        // macOS can keep the child in close until the master drains its output.
        read_pending(&mut session, b"\rfinal");
        assert_eq!(reap_direct_child(&mut session), Exit::Code(7));
        let matched = session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents() == "final"
            })
            .unwrap();
        assert_eq!(matched.view().contents(), "final");
        assert_eq!(initial.view().contents(), "begin");

        let result = session.wait_for(WaitFrom::NextOutput, deadline(), |_| false);
        assert!(matches!(
            result,
            Err(WaitError::Eof {
                status: Some(Exit::Code(7))
            })
        ));
        let error = session.send(b"x", deadline()).unwrap_err();
        assert_eq!(error.accepted, 0);
        assert!(matches!(error.kind, SendErrorKind::Closed));
        assert!(matches!(
            session.resize(Size { rows: 5, cols: 24 }),
            Err(SessionError::Closed)
        ));
        let frozen = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "final"
            })
            .unwrap();
        assert_eq!(frozen.view().contents(), "final");
        assert_eq!(session.shutdown().unwrap(), Exit::Code(7));
    }

    #[test]
    fn descendant_inheriting_the_slave_respects_the_wait_deadline_and_eof_status() {
        let mut session = shell(
            "stty -echo; trap '' HUP; (printf 'descendant ready\n'; exec /bin/sleep 2) & IFS= read -r line; exit 17",
            SIZE,
        );
        session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "descendant ready" && view.cursor_position() == (1, 0)
            })
            .unwrap();
        session.send(b"exit\n", deadline()).unwrap();
        assert_eq!(reap_direct_child(&mut session), Exit::Code(17));

        let held_open = session.wait_for(
            WaitFrom::NextOutput,
            Instant::now() + Duration::from_millis(100),
            |_| false,
        );
        let closed = match held_open {
            Err(WaitError::Timeout) => {
                session.wait_for(WaitFrom::NextOutput, deadline(), |_| false)
            }
            // macOS can revoke the terminal when the controlling session leader exits.
            #[cfg(target_os = "macos")]
            eof @ Err(WaitError::Eof { .. }) => eof,
            unexpected => {
                panic!("unexpected wait result while the descendant is live: {unexpected:?}")
            }
        };
        assert!(
            matches!(
                closed,
                Err(WaitError::Eof {
                    status: Some(Exit::Code(17))
                })
            ),
            "{closed:?}"
        );
    }

    #[test]
    fn shutdown_and_drop_reap_a_direct_child_that_ignores_hangup() {
        for (case, explicit) in [("shutdown", true), ("drop", false)] {
            let mut session = shell(
                "trap '' HUP; printf '%s\\n' \"$$\"; exec /bin/sleep 60",
                SIZE,
            );
            let ready = session
                .wait_for(WaitFrom::Current, deadline(), |view| {
                    view.cursor_position() == (1, 0)
                })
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
                assert!(
                    matches!(
                        session.wait_for(WaitFrom::Current, deadline(), |_| true),
                        Err(WaitError::Closed)
                    ),
                    "{case}"
                );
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

    mod scripted {
        use std::cell::RefCell;
        use std::collections::VecDeque;
        use std::io::{self, ErrorKind};
        use std::rc::Rc;

        use super::*;
        use crate::session::{SessionCore, SessionIo};

        type WriteStep = (&'static [u8], io::Result<usize>);

        #[derive(Default)]
        struct Script {
            reads: VecDeque<io::Result<&'static [u8]>>,
            writes: VecDeque<WriteStep>,
            resizes: VecDeque<(Size, io::Result<()>)>,
            accepted: Vec<u8>,
            read_calls: usize,
            write_calls: usize,
        }

        #[derive(Clone, Default)]
        struct ScriptedIo(Rc<RefCell<Script>>);

        impl SessionIo for ScriptedIo {
            fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                assert!(
                    bytes.len() <= 16 * 1024,
                    "read cap bounds the session buffer"
                );
                let mut script = self.0.borrow_mut();
                script.read_calls += 1;
                let read = script
                    .reads
                    .pop_front()
                    .unwrap_or_else(|| Err(ErrorKind::WouldBlock.into()))?;
                bytes[..read.len()].copy_from_slice(read);
                Ok(read.len())
            }

            fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let mut script = self.0.borrow_mut();
                script.write_calls += 1;
                let Some((expected, result)) = script.writes.pop_front() else {
                    return Err(ErrorKind::WouldBlock.into());
                };
                assert_eq!(bytes, expected);
                let count = result?;
                script.accepted.extend_from_slice(&bytes[..count]);
                Ok(count)
            }

            fn resize(&mut self, size: Size) -> io::Result<()> {
                let (expected, result) = self
                    .0
                    .borrow_mut()
                    .resizes
                    .pop_front()
                    .expect("a tested resize has a scripted outcome");
                assert_eq!(size, expected);
                result
            }

            fn wait_ready(&mut self, read: bool, write: bool, _: Instant) -> io::Result<()> {
                assert!(read || write);
                Ok(())
            }
        }

        #[test]
        fn short_writes_advance_only_by_the_accepted_prefix() {
            for (case, suffix, expected) in [
                ("complete suffix", Ok(3), None),
                ("zero write", Ok(0), Some(ErrorKind::WriteZero)),
                (
                    "source error",
                    Err(ErrorKind::PermissionDenied.into()),
                    Some(ErrorKind::PermissionDenied),
                ),
            ] {
                let io = ScriptedIo::default();
                io.0.borrow_mut()
                    .writes
                    .extend([(b"hello".as_slice(), Ok(2)), (b"llo".as_slice(), suffix)]);
                let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
                let result = core.send(b"hello", deadline());
                if let Some(expected) = expected {
                    let error = result.unwrap_err();
                    assert_eq!(error.accepted, 2, "{case}");
                    assert!(
                        matches!(error.kind, SendErrorKind::Io(cause) if cause.kind() == expected),
                        "{case}"
                    );
                    assert_eq!(io.0.borrow().accepted, b"he", "{case}");
                } else {
                    result.unwrap();
                    assert_eq!(io.0.borrow().accepted, b"hello", "{case}");
                }
                assert!(io.0.borrow().writes.is_empty(), "{case}");
                assert_eq!(io.0.borrow().write_calls, 2, "{case}");
            }
        }

        #[test]
        fn blocked_send_models_retained_output_before_reading_to_eof() {
            let io = ScriptedIo::default();
            {
                let mut script = io.0.borrow_mut();
                script.reads.extend([
                    Ok(b"ready\rretained".as_slice()),
                    Ok(b"\r\nremaining".as_slice()),
                    Ok(b"".as_slice()),
                ]);
                script.writes.extend([
                    (b"hello".as_slice(), Ok(2)),
                    (b"llo".as_slice(), Err(ErrorKind::WouldBlock.into())),
                ]);
            }
            let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
            let ready = core
                .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                    view.contents() == "ready"
                })
                .unwrap()
                .expect("first screen appears before EOF");
            assert_eq!(ready.view().contents(), "ready");

            let error = core.send(b"hello", deadline()).unwrap_err();
            assert_eq!(error.accepted, 2);
            assert!(matches!(error.kind, SendErrorKind::Closed));
            assert_eq!(io.0.borrow().accepted, b"he");
            assert!(io.0.borrow().reads.is_empty());
            let after = core.snapshot();
            assert_eq!(after.view().contents(), "retained\nremaining");
            assert_eq!(ready.view().contents(), "ready");

            let error = core.send(b"llo", deadline()).unwrap_err();
            assert_eq!(error.accepted, 0);
            assert!(matches!(error.kind, SendErrorKind::Closed));
            assert!(matches!(core.resize(SIZE), Err(SessionError::Closed)));
        }

        #[test]
        fn read_io_failure_keeps_its_source_in_wait_and_after_a_blocked_send() {
            let io = ScriptedIo::default();
            io.0.borrow_mut()
                .reads
                .push_back(Err(ErrorKind::InvalidData.into()));
            let mut core = SessionCore::new(io, SIZE).unwrap();
            assert!(matches!(
                core.wait_for(WaitFrom::NextOutput, deadline(), |_| true),
                Err(WaitError::Io(cause)) if cause.kind() == ErrorKind::InvalidData
            ));

            let io = ScriptedIo::default();
            io.0.borrow_mut()
                .reads
                .push_back(Err(ErrorKind::BrokenPipe.into()));
            io.0.borrow_mut().writes.extend([
                (b"hello".as_slice(), Ok(2)),
                (b"llo".as_slice(), Err(ErrorKind::WouldBlock.into())),
            ]);
            let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
            let error = core.send(b"hello", deadline()).unwrap_err();
            assert_eq!(error.accepted, 2);
            assert!(
                matches!(error.kind, SendErrorKind::Io(cause) if cause.kind() == ErrorKind::BrokenPipe)
            );
            assert_eq!(io.0.borrow().accepted, b"he");
        }

        #[test]
        fn resize_consumes_the_suffix_at_the_old_geometry_before_committing_new_size() {
            let old = Size { rows: 4, cols: 12 };
            let new = Size { rows: 5, cols: 24 };
            for (case, result, expected_size) in [
                ("success", Ok(()), new),
                (
                    "PTY resize error",
                    Err(ErrorKind::PermissionDenied.into()),
                    old,
                ),
            ] {
                let io = ScriptedIo::default();
                io.0.borrow_mut().reads.extend([
                    Ok(b"ready\rabcdefghijklZ".as_slice()),
                    Ok(b"tail".as_slice()),
                ]);
                let failed = result.is_err();
                io.0.borrow_mut().resizes.push_back((new, result));
                let mut core = SessionCore::new(io.clone(), old).unwrap();
                let ready = core
                    .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                        view.contents() == "ready"
                    })
                    .unwrap()
                    .expect("the first step matches");
                assert_eq!(ready.view().size(), old, "{case}");
                assert_eq!(io.0.borrow().read_calls, 1, "{case}");

                assert!(
                    core.resize(Size {
                        rows: 0,
                        cols: old.cols
                    })
                    .is_err(),
                    "{case}"
                );
                assert_eq!(
                    core.snapshot().view().contents(),
                    "ready",
                    "{case}: invalid dimensions preserve the suffix"
                );
                assert_eq!(io.0.borrow().resizes.len(), 1, "{case}");

                let result = core.resize(new);
                if failed {
                    assert!(
                        matches!(result, Err(SessionError::Io(cause)) if cause.kind() == ErrorKind::PermissionDenied),
                        "{case}"
                    );
                } else {
                    result.unwrap();
                }
                let resized = core.snapshot();
                assert_eq!(resized.view().size(), expected_size, "{case}");
                assert_eq!(
                    resized
                        .view()
                        .rows(0, expected_size.cols)
                        .take(2)
                        .collect::<Vec<_>>(),
                    ["abcdefghijkl", "Z"],
                    "{case}"
                );
                assert_eq!(
                    io.0.borrow().read_calls,
                    1,
                    "{case}: resize handles retained bytes"
                );
                assert!(io.0.borrow().resizes.is_empty(), "{case}");

                let next = core
                    .wait_for(WaitFrom::NextOutput, deadline(), |_| true)
                    .unwrap()
                    .expect("fresh output after resize");
                assert_eq!(
                    next.view()
                        .rows(0, expected_size.cols)
                        .take(2)
                        .collect::<Vec<_>>(),
                    ["abcdefghijkl", "Ztail"],
                    "{case}: retained suffix consumed exactly once"
                );
                assert_eq!(io.0.borrow().read_calls, 2, "{case}");
            }
        }

        #[test]
        fn next_output_can_match_the_first_retained_step_before_another_read() {
            let io = ScriptedIo::default();
            io.0.borrow_mut()
                .reads
                .extend([Ok(b"one\r\ntwo".as_slice()), Ok(b"\r\nthree".as_slice())]);
            let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
            let first = core
                .wait_for(WaitFrom::Current, deadline(), |view| {
                    view.contents() == "one"
                })
                .unwrap()
                .expect("the first read matches");
            assert_eq!(first.view().cursor_position(), (0, 3));

            let next = core
                .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                    view.contents() == "one"
                })
                .unwrap()
                .expect("the retained carriage return leaves the match visible");
            assert_eq!(next.view().cursor_position(), (0, 0));
            assert_eq!(io.0.borrow().read_calls, 1);
            assert_eq!(first.view().cursor_position(), (0, 3));

            let two = core
                .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                    view.contents().contains("two")
                })
                .unwrap()
                .expect("the remaining retained line matches");
            assert_eq!(two.view().contents(), "one\ntwo");
            assert_eq!(io.0.borrow().read_calls, 1);
        }

        #[test]
        fn expired_deadline_skips_io_and_predicates_but_an_empty_send_needs_no_io() {
            let io = ScriptedIo::default();
            let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
            let expired = Instant::now();
            core.send(b"", expired).unwrap();
            let error = core.send(b"hello", expired).unwrap_err();
            assert_eq!(error.accepted, 0);
            assert!(matches!(error.kind, SendErrorKind::Timeout));
            let result = core.wait_for(WaitFrom::Current, expired, |_| {
                panic!("an expired deadline excludes the predicate")
            });
            assert!(matches!(result, Err(WaitError::Timeout)));
            assert_eq!(io.0.borrow().read_calls, 0);
            assert_eq!(io.0.borrow().write_calls, 0);
        }
    }
}
