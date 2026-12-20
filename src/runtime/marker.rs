use super::preview::{Delivery, DeliveryReport, MessagePty, Preview, preview_transaction};
use super::transport::{DrainedInput, PreviewReadiness};
use super::{ByteInput, ProgrammaticWrite};
use super::{PtyIo, Result, ScreenSnapshot, Transport, ensure, error, io_error, nap_until};
use crate::coding_agent::detector::NotificationText;
use crate::coding_agent::terminal::LiteralFraming;
use crate::error::CafleetError;
use cafleet_terminal::input::{PASTE_END, PASTE_START};
use rusqlite::Connection;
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

pub(super) struct SubmissionController {
    staged: Option<Staged>,
    next_inspection: Option<((i64, usize), Instant)>,
}

pub(super) enum SubmissionOutcome {
    Occupied,
    Released,
    Enter(DeliveryReport),
}

pub(super) enum WrittenPart {
    Committed,
    AwaitingAccounting,
    Disarmed,
}

pub(super) enum AccountingResolution {
    Committed,
    Fenced,
}

pub(super) struct WriteEvidence {
    pub(super) message_id: i64,
    pub(super) part_index: usize,
    pub(super) sender_id: i64,
    pub(super) framing: LiteralFraming,
    pub(super) verified_chat: Option<u64>,
    pub(super) payload_boundary: u64,
    pub(super) activity: Activity,
}

impl WriteEvidence {
    pub(super) fn capture(
        message_id: i64,
        part_index: usize,
        sender_id: i64,
        framing: LiteralFraming,
        transport: &Transport,
        verified_chat: Option<u64>,
    ) -> Self {
        Self {
            message_id,
            part_index,
            sender_id,
            framing,
            verified_chat,
            payload_boundary: transport.screen_seq(),
            activity: Activity::read(transport),
        }
    }
}

struct Staged {
    message_id: i64,
    part_index: usize,
    sender_id: i64,
    framing: LiteralFraming,
    phase: SlotPhase,
    awaiting_accounting: bool,
    qualified_clearance: bool,
    original_submit: u64,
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

impl SubmissionController {
    pub(super) fn new() -> Self {
        Self {
            staged: None,
            next_inspection: None,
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

    pub(super) fn due(&mut self, now: Instant) -> bool {
        let Some(part) = self.occupied_part() else {
            self.next_inspection = None;
            return false;
        };
        if self
            .next_inspection
            .is_some_and(|(previous, at)| part == previous && now < at)
        {
            return false;
        }
        self.next_inspection = Some((part, now + Duration::from_millis(50)));
        true
    }

    #[cfg(test)]
    pub(super) fn wake(&self, now: Instant) -> Option<Instant> {
        let part = self.occupied_part()?;
        Some(
            self.next_inspection
                .filter(|(previous, _)| *previous == part)
                .map_or(now, |(_, at)| at),
        )
    }

    pub(super) fn requires_paste(&self) -> bool {
        self.staged
            .as_ref()
            .is_some_and(|draft| draft.framing == LiteralFraming::BracketedPaste)
    }

    #[cfg(test)]
    pub(super) fn stage(
        &mut self,
        message_id: i64,
        sender_id: i64,
        transport: &Transport,
        framing: LiteralFraming,
    ) {
        self.occupy(
            WriteEvidence::capture(
                message_id,
                0,
                sender_id,
                framing,
                transport,
                Some(transport.screen_seq()),
            ),
            transport,
            WrittenPart::Committed,
        );
    }

    #[cfg(test)]
    pub(super) fn hold_possible_write(
        &mut self,
        message_id: i64,
        sender_id: i64,
        transport: &Transport,
        framing: LiteralFraming,
        verified_chat: Option<u64>,
    ) {
        self.occupy(
            WriteEvidence::capture(message_id, 0, sender_id, framing, transport, verified_chat),
            transport,
            WrittenPart::Disarmed,
        );
    }

    pub(super) fn occupy(
        &mut self,
        evidence: WriteEvidence,
        transport: &Transport,
        state: WrittenPart,
    ) {
        assert!(!self.busy(), "message would overlap an occupied editor");
        let chat_proof = evidence.verified_chat.map(|sequence| {
            let proof = Arc::new(());
            transport.verify_preview_chat(sequence, &proof);
            proof
        });
        self.staged = Some(Staged {
            message_id: evidence.message_id,
            part_index: evidence.part_index,
            sender_id: evidence.sender_id,
            framing: evidence.framing,
            phase: if matches!(state, WrittenPart::Committed) {
                SlotPhase::AwaitingEnter
            } else {
                SlotPhase::AwaitingClearance {
                    submit_boundary: None,
                }
            },
            awaiting_accounting: matches!(state, WrittenPart::AwaitingAccounting),
            qualified_clearance: false,
            original_submit: evidence.activity.submit,
            chat_proof,
            payload_boundary: evidence.payload_boundary,
            verified_submit: evidence.activity.submit,
            activity: evidence.activity,
            observation_gap_count: None,
            quiet: None,
            attempts: 0,
        });
    }

    pub(super) fn resolve_accounting(
        &mut self,
        part: (i64, usize),
        resolution: AccountingResolution,
    ) {
        assert_eq!(self.occupied_part(), Some(part));
        let draft = self
            .staged
            .as_mut()
            .expect("accounting requires an occupied part");
        assert!(draft.awaiting_accounting);
        draft.awaiting_accounting = false;
        if matches!(resolution, AccountingResolution::Committed)
            && draft.activity.submit == draft.original_submit
        {
            draft.phase = SlotPhase::AwaitingEnter;
        }
    }

    pub(super) fn release_saved_clearance(&mut self) {
        if self
            .staged
            .as_ref()
            .is_some_and(|draft| draft.qualified_clearance && !draft.awaiting_accounting)
        {
            self.staged = None;
            self.next_inspection = None;
        }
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
                draft.phase = SlotPhase::AwaitingClearance {
                    submit_boundary: None,
                };
            }
            draft.activity = activity;
        }
        if let Some((submit, boundary)) = transport.verified_manual_submit()
            && submit == activity.submit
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
                if draft.awaiting_accounting {
                    draft.qualified_clearance = true;
                } else {
                    self.staged = None;
                }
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn reconcile(
        &mut self,
        turn: &Delivery<'_>,
        conn: &mut Connection,
        io: &mut MessagePty<'_, impl ByteInput, impl PtyIo>,
        preview: &Preview,
        proof: &DrainedInput,
        valid: &mut impl FnMut(&Connection) -> Result<bool>,
        blocked: &impl Fn() -> bool,
    ) -> Result<SubmissionOutcome> {
        let enter = self.observe(
            io.clock.now(),
            io.transport,
            &preview.screen,
            preview.inspection.notification(),
        );
        if !self.busy() {
            return Ok(SubmissionOutcome::Released);
        }
        if !enter || !turn.allow_enter {
            return Ok(SubmissionOutcome::Occupied);
        }
        let pane = turn.try_pane()?;
        if turn.pane.is_some() && pane.is_none() {
            self.reset_quiet();
            return Ok(SubmissionOutcome::Enter(DeliveryReport::held("pane_busy")));
        }
        let report = preview_transaction(conn, turn.deadline, valid, |tx| {
            if blocked()
                || !matches!(
                    io.transport
                        .preview_ready(proof, io.outer, io.pty, turn.deadline)?,
                    PreviewReadiness::Ready
                )
                || blocked()
            {
                self.reset_quiet();
                return Ok(DeliveryReport::held("draining"));
            }
            let write =
                io.transport
                    .write_preview(proof, io.pty, turn.plan.submit(), turn.deadline);
            if matches!(write, Err(CafleetError::DeadlineExceeded)) {
                return Ok(DeliveryReport::held("draining"));
            }
            self.attempt(
                io.transport,
                matches!(write, Ok(ProgrammaticWrite::Pending)),
            );
            drop(tx);
            let mut report = DeliveryReport::held("ready");
            let diagnostic = match write {
                Ok(ProgrammaticWrite::Partial { bytes }) => {
                    Some(format!("short message Enter write after {bytes} bytes"))
                }
                Err(cause) => Some(format!(
                    "uncertain message Enter write: {}",
                    cause.message()
                )),
                _ => None,
            };
            if let Some(diagnostic) = diagnostic {
                report.diagnostic = Some((
                    self.message_id().expect("Enter requires a staged message"),
                    diagnostic,
                ));
            }
            Ok(report)
        });
        if let Some(pane) = pane {
            pane.release()?;
        }
        Ok(SubmissionOutcome::Enter(
            report?.unwrap_or_else(|| DeliveryReport::held("draining")),
        ))
    }
}

#[cfg(test)]
type Marker = SubmissionController;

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
            self.forward(b"", &mut FakePty::new(b"\x1b[2J\x1b[H", 128));
        }

        fn stage(&mut self) {
            self.marker.stage(42, 2, &self.io, LiteralFraming::Plain);
        }

        fn resize(&mut self, cols: u16) {
            self.io
                .resize(&mut FakePty::new(b"", 128), TerminalSize { rows: 20, cols })
                .unwrap();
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
    fn only_a_visible_leading_header_allows_immediate_submit() {
        let cases = [
            ("leading header", "[cafleet #42 from #2] short", true),
            ("clipped header", "[cafleet #42 from #2", false),
        ];
        for (name, prefix, ready) in cases {
            let mut editor = Editor::new();
            editor.stage();
            editor.paint();
            let mut text = NotificationText::for_test(prefix);
            text.complete = false;
            assert_eq!(editor.observe_notification(Some(&text), 0), ready, "{name}");
            if !ready {
                assert!(!editor.observe_notification(Some(&text), 600_001), "{name}");
                assert!(editor.marker.busy(), "{name}");
            }
        }
    }

    #[test]
    fn human_input_restarts_the_quiet_period_for_a_different_sender() {
        let draft = Some("[cafleet #42 from #3]");
        let cases = [("key", b"x".as_slice()), ("pointer", b"\x1b[<35;4;5M")];
        for (name, input) in cases {
            let mut editor = Editor::new();
            editor.stage();
            editor.paint();
            assert!(!editor.observe(draft, 0), "{name}");
            assert!(!editor.observe(draft, 599_999), "{name}");
            let mut pty = FakePty::new(b"", 128);
            editor.forward(input, &mut pty);
            assert_eq!(pty.written, input, "{name}");
            editor.paint();
            assert!(!editor.observe(draft, 1), "{name}");
            assert!(!editor.observe(draft, 599_999), "{name}");
            assert!(editor.observe(draft, 1), "{name}");
        }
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

        editor.forward(b"\r", &mut FakePty::new(b"", 128));
        assert_eq!(editor.io.manual_submit_generation(), 1);
        assert!(!editor.observe(Some(""), 600_001));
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
}
