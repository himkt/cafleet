use super::preview::{HeadPlan, Planning};
use super::{PtyIo, Result, ScreenSnapshot, Transport, ensure, error, io_error, nap_until};
use crate::coding_agent::detector::NotificationText;
use crate::coding_agent::terminal::LiteralFraming;
use cafleet_terminal::input::{PASTE_END, PASTE_START};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LONG_QUIET: Duration = Duration::from_secs(600);

pub(super) fn notification_header(message_id: i64, sender_id: i64) -> String {
    format!("[cafleet #{message_id} from #{sender_id}]")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Activity {
    editor: u64,
    keyboard: u64,
    pointer: u64,
    submit: u64,
    resize: u64,
}

impl Activity {
    pub(super) fn read(io: &Transport) -> Self {
        Self {
            editor: io.editor_input_generation(),
            keyboard: io.human_generation(),
            pointer: io.pointer_generation(),
            submit: io.manual_submit_generation(),
            resize: io.resize_generation(),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Cursor {
    rows: u16,
    cols: u16,
    position: (u16, u16),
    alternate: Option<bool>,
}

enum Candidate {
    LeadingHeader,
    OtherText,
    Empty,
}

struct Quiet {
    cursor: Cursor,
    editor: NotificationText,
    since: Instant,
}

enum SlotPhase {
    AwaitingEnter,
    AwaitingClearance { submit_boundary: Option<u64> },
}

pub(super) struct Marker {
    staged: Option<Staged>,
    fenced: bool,
    pub(super) planning: Option<Planning>,
    pub(super) owner: Option<MessageOwner>,
}

pub(super) struct MessageOwner {
    pub(super) plan: HeadPlan,
    pub(super) written: usize,
}

struct Staged {
    message_id: i64,
    part_index: usize,
    sender_id: i64,
    framing: LiteralFraming,
    phase: SlotPhase,
    chat_proof: Option<Arc<()>>,
    payload_boundary: u64,
    verified_submit: u64,
    activity: Activity,
    observation_gap_count: Option<u64>,
    quiet: Option<Quiet>,
    attempts: u8,
}

impl Staged {
    fn disarm(&mut self) {
        if matches!(self.phase, SlotPhase::AwaitingEnter) {
            self.phase = SlotPhase::AwaitingClearance {
                submit_boundary: None,
            };
        }
        self.quiet = None;
    }

    fn submitted(&mut self, boundary: u64) {
        self.phase = SlotPhase::AwaitingClearance {
            submit_boundary: Some(boundary),
        };
        self.quiet = None;
    }

    fn candidate(&self, screen_seq: u64, editor: &NotificationText) -> Option<Candidate> {
        if screen_seq <= self.payload_boundary {
            return None;
        }
        match self.phase {
            SlotPhase::AwaitingEnter if !editor.text.is_empty() => {
                let header = notification_header(self.message_id, self.sender_id);
                if editor.text.starts_with(&header) {
                    Some(Candidate::LeadingHeader)
                } else if editor.complete || !header.starts_with(&editor.text) {
                    Some(Candidate::OtherText)
                } else {
                    None
                }
            }
            SlotPhase::AwaitingClearance {
                submit_boundary: Some(boundary),
            } if screen_seq > boundary && editor.complete && editor.text.is_empty() => {
                Some(Candidate::Empty)
            }
            _ => None,
        }
    }
}

impl Marker {
    pub(super) fn new() -> Self {
        Self {
            staged: None,
            fenced: false,
            planning: None,
            owner: None,
        }
    }

    pub(super) fn message_id(&self) -> Option<i64> {
        self.staged.as_ref().map(|draft| draft.message_id)
    }

    pub(super) fn busy(&self) -> bool {
        self.staged.is_some()
    }

    pub(super) fn occupied_part(&self) -> Option<(i64, usize)> {
        self.staged
            .as_ref()
            .map(|slot| (slot.message_id, slot.part_index))
    }

    pub(super) fn blocks_explicit(&self) -> bool {
        self.busy() || self.owner.is_some()
    }

    pub(super) fn lose_owner(&mut self) {
        self.owner = None;
        self.planning = None;
        self.cancel();
    }

    pub(super) fn requires_paste(&self) -> bool {
        self.staged
            .as_ref()
            .is_some_and(|draft| draft.framing == LiteralFraming::BracketedPaste)
    }

    pub(super) fn stage(
        &mut self,
        message_id: i64,
        sender_id: i64,
        transport: &Transport,
        framing: LiteralFraming,
    ) {
        self.occupy(
            message_id,
            sender_id,
            transport,
            framing,
            SlotPhase::AwaitingEnter,
            Some(transport.screen_seq()),
        );
    }

    pub(super) fn hold_possible_write(
        &mut self,
        message_id: i64,
        sender_id: i64,
        transport: &Transport,
        framing: LiteralFraming,
        verified_chat: Option<u64>,
    ) {
        self.occupy(
            message_id,
            sender_id,
            transport,
            framing,
            SlotPhase::AwaitingClearance {
                submit_boundary: None,
            },
            verified_chat,
        );
    }

    fn occupy(
        &mut self,
        message_id: i64,
        sender_id: i64,
        transport: &Transport,
        framing: LiteralFraming,
        phase: SlotPhase,
        verified_chat: Option<u64>,
    ) {
        assert!(!self.busy(), "message would overlap an occupied editor");
        let chat_proof = verified_chat.map(|sequence| {
            let proof = Arc::new(());
            transport.verify_preview_chat(sequence, &proof);
            proof
        });
        self.staged = Some(Staged {
            message_id,
            part_index: self.owner.as_ref().map_or(0, |owner| owner.written),
            sender_id,
            framing,
            phase,
            chat_proof,
            payload_boundary: transport.screen_seq(),
            verified_submit: transport.manual_submit_generation(),
            activity: Activity::read(transport),
            observation_gap_count: None,
            quiet: None,
            attempts: 0,
        });
    }

    pub(super) fn cancel(&mut self) {
        if let Some(draft) = self.staged.as_mut() {
            draft.disarm();
        }
    }

    pub(super) fn reset_quiet(&mut self) {
        if let Some(draft) = self.staged.as_mut() {
            draft.quiet = None;
            draft.chat_proof = None;
        }
    }

    pub(super) fn track_observation_gaps(&mut self, count: u64) {
        if let Some(draft) = self.staged.as_mut()
            && draft
                .observation_gap_count
                .replace(count)
                .is_some_and(|previous| previous != count)
        {
            self.reset_quiet();
        }
    }

    pub(super) fn track(&mut self, transport: &Transport) {
        let Some(draft) = self.staged.as_mut() else {
            return;
        };
        let activity = Activity::read(transport);
        if draft.activity != activity {
            draft.quiet = None;
            if draft.activity.submit != activity.submit {
                draft.disarm();
            }
            draft.activity = activity;
        }
        if let Some((submit, boundary)) = transport.verified_manual_submit()
            && submit > draft.verified_submit
        {
            draft.verified_submit = submit;
            draft.submitted(boundary);
        }
        if transport.manual_input_pending() || !transport.preview_screen_current() {
            draft.quiet = None;
        }
        if !transport.observation_complete()
            || (draft.framing == LiteralFraming::BracketedPaste && !transport.bracketed_paste())
        {
            draft.chat_proof = None;
            draft.quiet = None;
        }
    }

    pub(super) fn fence(&mut self) {
        self.lose_owner();
        self.fenced = true;
    }

    pub(super) fn fenced(&self) -> bool {
        self.fenced
    }

    pub(super) fn attempt(&mut self, transport: &Transport, proven_unwritten: bool) {
        let draft = self
            .staged
            .as_mut()
            .expect("Enter requires a staged message");
        assert!(matches!(draft.phase, SlotPhase::AwaitingEnter) && draft.attempts < 2);
        draft.attempts += 1;
        draft.quiet = None;
        if !proven_unwritten {
            draft.submitted(transport.screen_seq());
        } else if draft.attempts == 2 {
            draft.disarm();
        }
    }

    pub(super) fn observe(
        &mut self,
        now: Instant,
        transport: &Transport,
        screen: &ScreenSnapshot,
        editor: Option<&NotificationText>,
    ) -> bool {
        self.track(transport);
        let Some(draft) = self.staged.as_mut() else {
            return false;
        };
        if transport.manual_input_pending() {
            return false;
        }
        let Some(editor) = editor.filter(|_| {
            transport.preview_screen_current()
                && transport.observation_complete()
                && (draft.framing != LiteralFraming::BracketedPaste || transport.bracketed_paste())
        }) else {
            draft.chat_proof = None;
            draft.quiet = None;
            return false;
        };
        let Some(position) = screen.cursor else {
            draft.chat_proof = None;
            draft.quiet = None;
            return false;
        };
        let chat_proof = draft.chat_proof.get_or_insert_with(|| Arc::new(()));
        transport.verify_preview_chat(screen.screen_seq, chat_proof);
        match draft.candidate(screen.screen_seq, editor) {
            Some(Candidate::LeadingHeader) => {
                draft.quiet = None;
                return true;
            }
            Some(Candidate::Empty) => {
                self.staged = None;
                return false;
            }
            Some(Candidate::OtherText) => {}
            None => {
                draft.quiet = None;
                return false;
            }
        }
        let cursor = Cursor {
            rows: screen.rows,
            cols: screen.cols,
            position,
            alternate: screen.alternate_screen,
        };
        if let Some(quiet) = &draft.quiet
            && quiet.cursor == cursor
            && quiet.editor == *editor
        {
            return now.duration_since(quiet.since) >= LONG_QUIET;
        }
        draft.quiet = Some(Quiet {
            cursor,
            editor: editor.clone(),
            since: now,
        });
        false
    }
}

pub(super) fn close_paste(
    pty: &mut impl PtyIo,
    clock: &dyn crate::time::Clock,
    bytes: &[u8],
    written: usize,
) -> Result<()> {
    if !bytes.starts_with(PASTE_START) {
        return Ok(());
    }
    ensure(
        written >= PASTE_START.len(),
        "interrupted paste opening marker",
    )?;
    let mut pending = &PASTE_END[written.saturating_sub(bytes.len() - PASTE_END.len())..];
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
    use crate::coding_agent::detector::NotificationText;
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
            self.paint_bytes(b"\x1b[2J\x1b[H");
        }

        fn paint_bytes(&mut self, bytes: &[u8]) {
            self.io
                .tick(
                    &mut FakeInput::default(),
                    &mut FakePty::new(bytes, 128),
                    &mut FakeDisplay::default(),
                    &mut Observer::default(),
                )
                .unwrap();
        }

        fn stage(&mut self) {
            self.marker.stage(42, 2, &self.io, LiteralFraming::Plain);
        }

        fn resize(&mut self, cols: u16) {
            self.io
                .resize(&mut FakePty::new(b"", 128), TerminalSize { rows: 20, cols })
                .unwrap();
        }

        fn manual_enter(&mut self) {
            self.forward(b"\r", &mut FakePty::new(b"", 128));
            assert_eq!(self.io.manual_submit_generation(), 1);
        }

        fn forward(&mut self, bytes: &[u8], pty: &mut FakePty) {
            self.io
                .tick(
                    &mut FakeInput::new(bytes, 128),
                    pty,
                    &mut FakeDisplay::default(),
                    &mut Observer::default(),
                )
                .unwrap();
        }

        fn observe(&mut self, text: Option<&str>, millis: u64) -> bool {
            let text = text.map(NotificationText::for_test);
            self.observe_notification(text.as_ref(), millis)
        }

        fn observe_notification(&mut self, text: Option<&NotificationText>, millis: u64) -> bool {
            self.clock.advance(Duration::from_millis(millis));
            self.marker
                .observe(self.clock.now(), &self.io, &self.io.snapshot(), text)
        }
    }

    #[test]
    fn matching_header_submits_on_the_first_fresh_verified_observation() {
        let mut editor = Editor::new();
        editor.paint();
        assert!(!editor.observe(Some(LITERAL), 2000));
        assert!(!editor.marker.busy());
        editor.stage();
        assert!(!editor.observe(Some(LITERAL), 2000));
        editor.paint();
        assert!(!editor.observe(None, 0));
        assert!(editor.observe(Some(LITERAL), 0));
    }

    #[test]
    fn header_identity_and_completeness_select_the_quiet_threshold() {
        for (name, visible, complete, threshold) in [
            ("exact header only", "[cafleet #42 from #2]", true, Some(0)),
            (
                "clipped tail",
                "[cafleet #42 from #2] short",
                false,
                Some(0),
            ),
            (
                "changed tail",
                "[cafleet #42 from #2] changed",
                true,
                Some(0),
            ),
            (
                "wrong message",
                "[cafleet #43 from #2]",
                true,
                Some(600_000),
            ),
            ("wrong sender", "[cafleet #42 from #3]", true, Some(600_000)),
            (
                "padded message",
                "[cafleet #042 from #2]",
                true,
                Some(600_000),
            ),
            (
                "leading space",
                " [cafleet #42 from #2]",
                false,
                Some(600_000),
            ),
            (
                "header after draft",
                "draft [cafleet #42 from #2]",
                true,
                Some(600_000),
            ),
            ("visible mismatch", "[cafleet #43", false, Some(600_000)),
            ("complete short draft", "[cafleet #42", true, Some(600_000)),
            ("partial header", "[cafleet #42 from #2", false, None),
            ("empty", "", true, None),
        ] {
            let mut editor = Editor::new();
            editor.stage();
            editor.paint();
            let mut text = NotificationText::for_test(visible);
            text.complete = complete;
            assert_eq!(
                editor.observe_notification(Some(&text), 0),
                threshold == Some(0),
                "{name}"
            );
            match threshold {
                Some(0) => {}
                Some(millis) => {
                    assert!(
                        !editor.observe_notification(Some(&text), millis - 1),
                        "{name}"
                    );
                    assert!(editor.observe_notification(Some(&text), 1), "{name}");
                }
                None => {
                    assert!(!editor.observe_notification(Some(&text), 600_001), "{name}");
                    assert!(editor.marker.busy(), "{name}");
                }
            }
        }
    }

    #[test]
    fn quiet_period_restarts_with_changed_text_or_human_input() {
        for (name, input) in [
            ("visible replacement", None),
            ("keyboard input", Some(b"x".as_slice())),
            ("pointer input", Some(b"\x1b[<35;4;5M".as_slice())),
        ] {
            let mut editor = Editor::new();
            editor.stage();
            editor.paint();
            let original = "first draft";
            let replacement = if input.is_some() {
                original
            } else {
                "replacement draft"
            };
            assert!(!editor.observe(Some(original), 0), "{name}");
            assert!(!editor.observe(Some(original), 599_999), "{name}");
            if let Some(input) = input {
                let mut pty = FakePty::new(b"", 128);
                editor.forward(input, &mut pty);
                assert_eq!(pty.written, input, "{name}");
            }
            editor.paint();
            assert!(!editor.observe(Some(replacement), 1), "{name}");
            assert!(!editor.observe(Some(replacement), 599_999), "{name}");
            assert!(editor.observe(Some(replacement), 1), "{name}");
        }
    }

    #[test]
    fn other_text_quiet_time_restarts_after_editor_or_eligibility_changes() {
        for name in [
            "cursor movement",
            "resize",
            "observation gap",
            "unreadable editor",
        ] {
            let mut editor = Editor::new();
            let draft = "unchanged draft";
            editor.stage();
            editor.paint();
            editor.marker.track_observation_gaps(0);
            assert!(!editor.observe(Some(draft), 0), "{name}");
            assert!(!editor.observe(Some(draft), 599_999), "{name}");
            match name {
                "cursor movement" => editor.paint_bytes(b"\x1b[2;1H"),
                "resize" => {
                    editor.resize(65);
                    editor.paint();
                }
                "observation gap" => editor.marker.track_observation_gaps(1),
                "unreadable editor" => assert!(!editor.observe(None, 0), "{name}"),
                _ => unreachable!("{name}"),
            }
            assert!(!editor.observe(Some(draft), 1), "{name}");
            assert!(!editor.observe(Some(draft), 599_999), "{name}");
            assert!(editor.observe(Some(draft), 1), "{name}");
        }
    }

    #[test]
    fn an_identical_size_and_skipped_inspections_preserve_other_text_quiet_time() {
        let mut editor = Editor::new();
        let draft = "unchanged draft";
        editor.stage();
        editor.paint();
        assert!(!editor.observe(Some(draft), 0));
        editor.clock.advance(Duration::from_millis(599_999));
        editor.resize(80);
        assert!(editor.observe(Some(draft), 1));
    }

    #[test]
    fn marker_keeps_a_blank_occupied_and_replacements_eligible_until_submit() {
        let mut editor = Editor::new();
        editor.stage();
        for _ in 0..2 {
            editor.paint();
            assert!(!editor.observe(Some(""), 600_000));
            assert!(editor.marker.busy());
        }
        let draft = "synthetic private draft";
        assert!(!editor.observe(Some(draft), 0));
        assert!(!editor.observe(Some(draft), 599_999));
        assert!(editor.observe(Some(draft), 1));
    }

    #[test]
    fn zero_byte_enter_retries_once_using_the_current_editor_rule() {
        for (name, retry_draft, quiet_ms) in [
            ("same header and frame", LITERAL, 0),
            ("replacement draft", "different draft", 600_000),
        ] {
            let mut editor = Editor::new();
            editor.stage();
            editor.paint();
            assert!(editor.observe(Some(LITERAL), 0), "{name}");
            editor.marker.attempt(&editor.io, true);
            if quiet_ms == 0 {
                assert!(editor.observe(Some(retry_draft), 50), "{name}");
            } else {
                editor.paint();
                assert!(!editor.observe(Some(retry_draft), 50), "{name}");
                assert!(!editor.observe(Some(retry_draft), quiet_ms - 1), "{name}");
                assert!(editor.observe(Some(retry_draft), 1), "{name}");
            }
            editor.marker.attempt(&editor.io, true);
            editor.paint();
            assert!(!editor.observe(Some(LITERAL), 50), "{name}");
            assert!(!editor.observe(Some(""), 50), "{name}");
            assert!(editor.marker.busy(), "{name}");
        }
    }

    #[test]
    fn zero_byte_enter_restarts_elapsed_quiet_time_for_unchanged_other_text() {
        let mut editor = Editor::new();
        let draft = "different draft";
        editor.stage();
        editor.paint();
        assert!(!editor.observe(Some(draft), 0));
        assert!(editor.observe(Some(draft), 600_000));
        editor.marker.attempt(&editor.io, true);
        assert!(!editor.observe(Some(draft), 50));
        assert!(!editor.observe(Some(draft), 599_999));
        assert!(editor.observe(Some(draft), 1));
    }

    #[test]
    fn manual_enter_releases_an_unseen_message_only_from_verified_chat() {
        for (name, verify_chat) in [
            ("verified chat", true),
            ("dialog after skipped proof", false),
        ] {
            let mut editor = Editor::new();
            editor.io.set_preview_submit(b"\r");
            editor.stage();
            editor.paint();
            assert!(!editor.observe(Some(""), 0), "{name}");
            if !verify_chat {
                editor.marker.reset_quiet();
            }
            editor.manual_enter();
            if !verify_chat {
                assert!(!editor.observe(None, 0), "{name}");
            }
            editor.paint();
            assert!(!editor.observe(Some(""), 0), "{name}");
            assert_eq!(editor.marker.busy(), !verify_chat, "{name}");
        }
    }

    #[test]
    fn a_possible_partial_write_stays_disarmed_until_manual_submit_and_fresh_empty_chat() {
        let mut editor = Editor::new();
        editor.io.set_preview_submit(b"\r");
        editor
            .marker
            .hold_possible_write(42, 2, &editor.io, LiteralFraming::Plain, None);
        editor.paint();
        assert!(!editor.observe(Some(LITERAL), 600_001));
        editor.paint();
        assert!(!editor.observe(Some(""), 600_001));
        assert!(editor.marker.busy());

        editor.manual_enter();
        assert!(!editor.observe(Some(""), 600_001));
        assert!(editor.marker.busy());
        editor.paint();
        assert!(!editor.observe(Some(""), 0));
        assert!(!editor.marker.busy());
    }

    #[test]
    fn resize_requires_a_fresh_verified_editor_before_enter_and_release() {
        let mut editor = Editor::new();
        editor.stage();
        editor.resize(65);
        editor.paint();
        let mut partial = NotificationText::for_test("[cafleet #42 from #2");
        partial.complete = false;
        assert!(!editor.observe_notification(Some(&partial), 600_000));
        assert!(editor.marker.busy());
        editor.paint();
        assert!(!editor.observe(Some(""), 0));
        assert!(editor.marker.busy());
        editor.resize(80);
        assert!(!editor.observe(Some(LITERAL), 1));
        editor.paint();
        assert!(editor.observe(Some(LITERAL), 0));
        editor.marker.attempt(&editor.io, false);
        assert!(!editor.observe(Some(""), 1000));
        assert!(editor.marker.busy());
        editor.paint();
        assert!(!editor.observe(Some(""), 0));
        assert!(!editor.marker.busy());
    }

    #[test]
    fn release_requires_fresh_complete_empty_chat_after_a_possible_enter() {
        let mut editor = Editor::new();
        editor.stage();
        editor.paint();
        assert!(editor.observe(Some(LITERAL), 0));
        editor.marker.attempt(&editor.io, false);
        editor.resize(65);
        assert!(!editor.observe(Some(""), 2000));
        assert!(editor.marker.busy());
        editor.paint();
        let mut clipped_empty = NotificationText::for_test("");
        clipped_empty.complete = false;
        assert!(!editor.observe_notification(Some(&clipped_empty), 0));
        assert!(!editor.observe(None, 0));
        assert!(!editor.observe(Some(LITERAL), 0));
        assert!(editor.marker.busy());
        editor.paint();
        assert!(!editor.observe(Some(""), 0));
        assert!(!editor.marker.busy());
        editor.paint();
        assert!(!editor.observe(Some(LITERAL), 2000));
    }

    #[test]
    fn split_manual_submit_uses_the_screen_at_the_last_forwarded_byte() {
        for (name, resize_before_last_byte) in [
            ("short write completes before resize", false),
            ("short write completes after resize", true),
        ] {
            let mut editor = Editor::new();
            let mut pty = FakePty::new(b"", 128);
            editor.io.set_preview_submit(b"xyx");
            editor.stage();
            editor.paint();
            assert!(!editor.observe(Some(""), 0), "{name}");
            let verified_seq = editor.io.screen_seq();
            editor.forward(b"x", &mut pty);
            assert_eq!(pty.written, b"x", "{name}");
            assert_eq!(editor.io.manual_submit_generation(), 0, "{name}");

            pty.blocked = true;
            editor.forward(b"yx", &mut pty);
            assert_eq!(editor.io.manual_submit_generation(), 1, "{name}");
            assert_eq!(editor.io.verified_manual_submit(), None, "{name}");
            assert_eq!(pty.written, b"x", "{name}");
            pty.blocked = false;
            pty.max_write = 1;
            editor.forward(b"", &mut pty);
            assert_eq!(pty.written, b"xy", "{name}");
            assert_eq!(editor.io.verified_manual_submit(), None, "{name}");

            if resize_before_last_byte {
                editor.resize(65);
            }
            editor.forward(b"", &mut pty);
            assert_eq!(pty.written, b"xyx", "{name}");
            if !resize_before_last_byte {
                editor.resize(65);
            }
            editor.paint();
            assert!(!editor.observe(None, 0), "{name}");
            assert_eq!(
                editor.io.verified_manual_submit(),
                (!resize_before_last_byte).then_some((1, verified_seq)),
                "{name}"
            );
            editor.paint();
            assert!(!editor.observe(Some(""), 0), "{name}");
            assert_eq!(editor.marker.busy(), resize_before_last_byte, "{name}");
        }
    }

    #[test]
    fn manual_enter_on_an_unseen_draft_uses_chat_proof_from_its_resize_generation() {
        for (name, resize_first, verify_after_resize, releases) in [
            ("verified Enter then resize", false, false, true),
            ("resize then unverified Enter", true, false, false),
            ("resize then verified Enter", true, true, true),
        ] {
            let mut editor = Editor::new();
            editor.io.set_preview_submit(b"\r");
            editor.stage();
            editor.paint();
            assert!(!editor.observe(Some(""), 0), "{name}");
            if resize_first {
                editor.resize(65);
                if verify_after_resize {
                    editor.paint();
                    assert!(!editor.observe(Some(""), 0), "{name}");
                }
            }
            editor.manual_enter();
            if !resize_first {
                editor.resize(65);
            }
            editor.paint();
            assert!(!editor.observe(None, 2000), "{name}");
            assert!(editor.marker.busy(), "{name}");
            editor.paint();
            assert!(!editor.observe(Some(""), 0), "{name}");
            assert_eq!(editor.marker.busy(), !releases, "{name}");
        }
    }

    #[test]
    fn resize_preserves_cancellation_and_the_enter_attempt_budget() {
        for (name, retry) in [
            ("ownership loss", false),
            ("storage fence", false),
            ("possible write", false),
            ("zero-byte write", true),
        ] {
            let mut editor = Editor::new();
            editor.stage();
            editor.paint();
            assert!(editor.observe(Some(LITERAL), 0), "{name}");
            match name {
                "ownership loss" => editor.marker.cancel(),
                "storage fence" => editor.marker.fence(),
                _ => editor.marker.attempt(&editor.io, retry),
            }
            editor.resize(65);
            editor.paint();
            assert!(!editor.observe(Some("clipped non-prefix"), 0), "{name}");
            editor.paint();
            assert_eq!(editor.observe(Some(LITERAL), 0), retry, "{name}");
            if retry {
                editor.marker.attempt(&editor.io, true);
                editor.resize(80);
                editor.paint();
                assert!(!editor.observe(Some(LITERAL), 0), "{name}");
                assert!(!editor.observe(Some(LITERAL), 1000), "{name}");
            }
            assert!(editor.marker.busy(), "{name}");
        }
    }
}
