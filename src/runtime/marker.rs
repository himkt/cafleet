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
    use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty, Observer};
    use crate::runtime::{TerminalSize, TransportLimits, test_support::virtual_clock};
    use crate::time::Clock;
    use std::sync::Arc;

    const LITERAL: &str =
        "[cafleet #42 from #2] resume your work if something was running | body: hello";

    struct Editor {
        clock: Arc<crate::time::test_support::TestClock>,
        io: Transport,
        marker: Marker,
    }

    impl Editor {
        fn new() -> Self {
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
            Self {
                clock,
                io,
                marker: Marker::new(),
            }
        }

        fn paint(&mut self) {
            self.io
                .tick(
                    &mut FakeInput::default(),
                    &mut FakePty::new(b"\x1b[2J\x1b[H", 128),
                    &mut FakeDisplay::default(),
                    &mut Observer::default(),
                )
                .unwrap();
        }

        fn observe(&mut self, text: Option<&str>, millis: u64) -> bool {
            self.clock.advance(Duration::from_millis(millis));
            self.marker
                .observe(self.clock.now(), &self.io, &self.io.snapshot(), text)
        }
    }

    #[test]
    fn marker_requires_a_staged_draft_fresh_output_and_a_quiet_chat_editor() {
        let mut editor = Editor::new();
        editor.paint();
        assert!(!editor.observe(Some(LITERAL), 2000));
        assert!(!editor.marker.busy());
        editor.marker.stage(42, LITERAL, &editor.io);
        assert!(!editor.observe(Some(LITERAL), 2000));
        editor.paint();
        assert!(!editor.observe(Some(LITERAL), 0));
        assert!(!editor.observe(None, 900));
        assert!(!editor.observe(Some(LITERAL), 5000));
        assert!(!editor.observe(Some(LITERAL), 999));
        assert!(editor.observe(Some(LITERAL), 1));
    }

    #[test]
    fn marker_keeps_an_unseen_draft_occupied_and_disarms_on_edit() {
        let mut editor = Editor::new();
        editor.marker.stage(42, LITERAL, &editor.io);
        for _ in 0..2 {
            editor.paint();
            assert!(!editor.observe(Some(""), 2000));
            assert!(editor.marker.busy());
        }
        editor.paint();
        assert!(!editor.observe(Some(&format!("{LITERAL} edited")), 0));
        assert!(!editor.observe(Some(LITERAL), 5000));
        assert!(editor.marker.busy());
        editor.paint();
        assert!(!editor.observe(Some(""), 0));
        assert!(!editor.marker.busy());
    }

    #[test]
    fn marker_allows_one_zero_byte_enter_retry_after_another_quiet_second() {
        let mut editor = Editor::new();
        editor.marker.stage(42, LITERAL, &editor.io);
        editor.paint();
        assert!(!editor.observe(Some(LITERAL), 0));
        assert!(editor.observe(Some(LITERAL), 1000));
        editor.marker.attempt(&editor.io, true);
        assert!(!editor.observe(Some(LITERAL), 0));
        assert!(!editor.observe(Some(LITERAL), 999));
        assert!(editor.observe(Some(LITERAL), 1));
        editor.marker.attempt(&editor.io, true);
        editor.paint();
        assert!(!editor.observe(Some(LITERAL), 2000));
        assert!(!editor.observe(Some(LITERAL), 2000));
        assert!(editor.marker.busy());
    }
}
