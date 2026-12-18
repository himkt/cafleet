use super::{PtyIo, Result, ScreenSnapshot, Transport, ensure, error, io_error, nap_until};
use std::time::{Duration, Instant};

pub(super) const PREFIX: &str = "[cafleet #";
const QUIET: Duration = Duration::from_secs(1);
const CLEAR: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Activity {
    keyboard: u64,
    pointer: u64,
    submit: u64,
    resize: u64,
}

impl Activity {
    fn read(io: &Transport) -> Self {
        Self {
            keyboard: io.human_generation(),
            pointer: io.pointer_generation(),
            submit: io.manual_submit_generation(),
            resize: io.resize_generation(),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Draft {
    text: String,
    rows: u16,
    cols: u16,
    cursor: Option<(u16, u16)>,
    alternate: Option<bool>,
}

pub(super) struct Marker {
    exact_only: bool,
    armed: bool,
    occupied: bool,
    rendered: bool,
    suppressed: bool,
    expected: Option<String>,
    activity: Option<Activity>,
    quiet: Option<(Draft, Instant)>,
    empty: Option<Instant>,
    attempts: u8,
    last_attempt: Option<Instant>,
}

impl Marker {
    pub(super) fn new() -> Self {
        Self {
            exact_only: false,
            armed: false,
            occupied: false,
            rendered: false,
            suppressed: false,
            expected: None,
            activity: None,
            quiet: None,
            empty: None,
            attempts: 0,
            last_attempt: None,
        }
    }

    pub(super) fn director() -> Self {
        Self {
            exact_only: true,
            ..Self::new()
        }
    }

    pub(super) fn expected(&self) -> Option<&str> {
        self.expected.as_deref()
    }

    pub(super) fn busy(&self) -> bool {
        self.occupied
    }
    pub(super) fn blocked(&self) -> bool {
        self.suppressed
    }
    pub(super) fn attempts(&self) -> u8 {
        self.attempts
    }

    pub(super) fn stage(&mut self, literal: &str, transport: &Transport) {
        self.stage_after("", literal, transport);
    }

    pub(super) fn stage_after(&mut self, prefix: &str, literal: &str, transport: &Transport) {
        assert!(!self.busy(), "preview would overlap an occupied editor");
        assert!(
            prefix.is_empty() || self.exact_only,
            "appending requires exact verification"
        );
        assert!(
            literal.starts_with(PREFIX),
            "preview must start with the reserved marker"
        );
        *self = Self {
            exact_only: self.exact_only,
            armed: true,
            occupied: true,
            expected: Some(format!("{prefix}{literal}")),
            activity: Some(Activity::read(transport)),
            ..Self::new()
        };
    }

    pub(super) fn suppress(&mut self) {
        self.occupied = true;
        self.suppressed = true;
        self.quiet = None;
    }

    pub(super) fn released(&mut self) {
        *self = Self {
            exact_only: self.exact_only,
            armed: true,
            activity: self.activity,
            ..Self::new()
        };
    }

    pub(super) fn attempt(&mut self, now: Instant, proven_unwritten: bool) {
        assert!(self.attempts < 2 && !self.suppressed);
        self.attempts += 1;
        self.last_attempt = Some(now);
        self.quiet = None;
        if !proven_unwritten || self.attempts == 2 {
            self.suppress();
        }
    }

    pub(super) fn observe(
        &mut self,
        now: Instant,
        transport: &Transport,
        screen: &ScreenSnapshot,
        text: Option<&str>,
    ) -> bool {
        let activity = Activity::read(transport);
        if let Some(previous) = self.activity.replace(activity)
            && previous != activity
        {
            self.quiet = None;
            self.empty = None;
            if previous.submit != activity.submit && self.occupied {
                self.suppress();
            }
        }
        let Some(text) = text
            .filter(|_| !transport.manual_input_pending() && transport.preview_screen_current())
        else {
            self.quiet = None;
            self.empty = None;
            return false;
        };
        if text.is_empty() {
            self.quiet = None;
            if !self.occupied {
                self.armed = true;
                self.rendered = false;
            } else if self.rendered && now.duration_since(*self.empty.get_or_insert(now)) >= CLEAR {
                self.released();
            }
            return false;
        }
        self.empty = None;
        self.rendered = true;
        let matches = if self.exact_only {
            self.expected() == Some(text)
        } else {
            text.starts_with(PREFIX)
        };
        if !self.armed || self.suppressed || !matches {
            self.quiet = None;
            return false;
        }
        self.occupied = true;
        if !self.exact_only
            && let Some(expected) = &self.expected
        {
            if expected.len() > text.len() && expected.starts_with(text) {
                self.quiet = None;
                return false;
            }
            self.expected = None;
        }
        let draft = Draft {
            text: text.into(),
            rows: screen.rows,
            cols: screen.cols,
            cursor: screen.cursor,
            alternate: screen.alternate_screen,
        };
        if let Some((previous, since)) = &self.quiet
            && *previous == draft
        {
            return now.duration_since(*since) >= QUIET
                && self
                    .last_attempt
                    .is_none_or(|last| now.duration_since(last) >= QUIET);
        }
        self.quiet = Some((draft, now));
        false
    }
}

pub(super) fn close_paste(
    pty: &mut impl PtyIo,
    clock: &dyn crate::time::Clock,
    bytes: &[u8],
    written: usize,
) -> Result<()> {
    let closing = b"\x1b[201~";
    if !bytes.starts_with(b"\x1b[200~") {
        return Ok(());
    }
    ensure(written >= 6, "interrupted paste opening marker")?;
    let mut pending = &closing[written.saturating_sub(bytes.len() - closing.len())..];
    let deadline = clock.now() + Duration::from_millis(250);
    while !pending.is_empty() {
        ensure(clock.now() < deadline, "closing bracketed paste timed out")?;
        match pty.try_write(pending) {
            Ok(0) => return Err(error("closing bracketed paste made no progress")),
            Ok(n) => pending = &pending[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                nap_until(clock, deadline)
            }
            Err(e) => return Err(io_error(e)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{TerminalSize, TransportLimits, test_support::virtual_clock};
    use crate::time::Clock;

    #[test]
    fn marked_drafts_wait_for_quiet_and_rearm_only_after_release() {
        let clock = virtual_clock();
        let io = Transport::new(
            TerminalSize { rows: 20, cols: 80 },
            TransportLimits {
                input_bytes: 1024,
                display_bytes: 1024,
                bytes_per_tick: 128,
            },
            clock.clone(),
        )
        .unwrap();
        let screen = io.snapshot();
        let literal = "[cafleet #1 from #2] hello";
        for (text, eligible) in [
            (literal, true),
            ("[cafleet #1]", true),
            ("[cafleet #example", true),
            (" [cafleet #1]", false),
            ("> [cafleet #1]", false),
            ("[CAFLEET #1]", false),
        ] {
            let mut marker = Marker::new();
            let tick = |m: &mut Marker, text| m.observe(clock.now(), &io, &screen, Some(text));
            assert!(!tick(&mut marker, text));
            assert!(!tick(&mut marker, ""));
            assert!(!tick(&mut marker, text));
            clock.advance(QUIET);
            assert_eq!(tick(&mut marker, text), eligible, "{text}");
        }
        let mut m = Marker::new();
        m.stage(literal, &io);
        let see = |m: &mut Marker, text| m.observe(clock.now(), &io, &screen, Some(text));
        for text in ["", "", "[cafleet #1", "[cafleet #1", literal] {
            clock.advance(Duration::from_secs(121));
            assert!(!see(&mut m, text));
            assert!(m.busy());
        }
        clock.advance(QUIET);
        assert!(see(&mut m, literal));
        m.attempt(clock.now(), true);
        assert!(!see(&mut m, literal));
        clock.advance(QUIET);
        assert!(see(&mut m, literal));
        m.attempt(clock.now(), false);
        clock.advance(QUIET);
        assert!(!see(&mut m, "[cafleet #1 from #2] hello\n"));
        assert!(m.blocked());
        assert!(!see(&mut m, ""));
        clock.advance(CLEAR);
        assert!(!see(&mut m, ""));
        assert!(!m.busy());
    }
}
